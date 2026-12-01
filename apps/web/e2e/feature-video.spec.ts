/**
 * Feature video recording. Skipped unless FEATURE_VIDEO=1.
 *
 * Walks through the README feature tour in the UI, on the same demo stack and
 * synthetic data as e2e/readme-screenshots.spec.ts (run
 * `python3 scripts/readme_demo_data.py` first), and records each chapter with
 * captions. `scripts/video/build_tour.py` assembles the video.
 *
 *   cd apps/web && FEATURE_VIDEO=1 VIDEO_REC_DIR=/tmp/rec npx playwright test e2e/feature-video.spec.ts
 *
 * Like the screenshot run it changes demo data as a person would (starts jobs,
 * corrects a record, saves a version, exports and imports a release). No
 * credential value or API key is typed or shown. Notifications need a webhook
 * receiver on host port 18555 to show as delivered.
 */
import fs from "node:fs";
import path from "node:path";

import { request, type APIRequestContext, type Browser, type Locator, type Page } from "@playwright/test";

import { test, expect } from "./fixtures";
import { CURSOR_SCRIPT, Hand, Recorder } from "./video/recorder";

const API = process.env.API_BASE_URL || "http://localhost:8080";
const WEB = process.env.PLAYWRIGHT_BASE_URL || "http://localhost:3000";
const GRAFANA = process.env.GRAFANA_URL || "http://localhost:3001";
const EMAIL = process.env.E2E_EMAIL || "admin@example.com";
const PASSWORD = process.env.E2E_PASSWORD || "admin123";
const REC = process.env.VIDEO_REC_DIR || path.resolve(__dirname, "../../../tests/harness/out/video-rec");
const FILES = process.env.README_FILES_DIR || path.resolve(__dirname, "../../../tests/harness/out/readme-files");
const CAMPAIGN = "CRS cutover wave 1";
const VIEWPORT = { width: 1536, height: 864 };

test.skip(!process.env.FEATURE_VIDEO, "feature video: set FEATURE_VIDEO=1 against the demo stack");
test.describe.configure({ mode: "serial" });
// Screencast frames are only full resolution (1920x1080) with a forced device scale factor.
test.use({ viewport: VIEWPORT, deviceScaleFactor: 1.25, actionTimeout: 20_000, launchOptions: { args: ["--force-device-scale-factor=1.25"] } });
test.setTimeout(300_000);

let api: APIRequestContext;
let token = "";
const ids = { campaign: 0, jobs: {} as Record<string, number>, templates: {} as Record<string, number> };

async function get<T = any>(p: string): Promise<T> {
  const r = await api.get(p, { headers: { Authorization: `Bearer ${token}` } });
  expect(r.ok(), `${p}: ${r.status()}`).toBeTruthy();
  return r.json();
}

async function post<T = any>(p: string, data: unknown): Promise<T> {
  const r = await api.post(p, { headers: { Authorization: `Bearer ${token}` }, data });
  expect(r.ok(), `${p}: ${r.status()} ${await r.text()}`).toBeTruthy();
  return r.json();
}

async function jobFor(filename: string): Promise<number> {
  const page = await get(`/jobs?campaign_id=${ids.campaign}&q=${encodeURIComponent(filename)}&page=1&page_size=50&status=all`);
  const hits = (page.items as any[]).filter((j) => j.source?.filename === filename).map((j) => j.id as number);
  expect(hits.length, `no job for ${filename}; run scripts/readme_demo_data.py`).toBeGreaterThan(0);
  return Math.min(...hits);
}

async function templateId(key: string, version?: number): Promise<number> {
  const list = await get(`/rule-templates?template_key=${key}`);
  const items = (list.items ?? list) as any[];
  const t = version ? items.find((x) => x.version === version) : items.sort((a, b) => b.version - a.version)[0];
  expect(t, `template ${key}`).toBeTruthy();
  return t.id;
}

test.beforeAll(async () => {
  api = await request.newContext({ baseURL: API });
  const login = await api.post("/auth/login", { data: { email: EMAIL, password: PASSWORD } });
  token = (await login.json()).token;
  const camps = await get("/campaigns");
  ids.campaign = (camps.items as any[]).find((c) => c.name === CAMPAIGN)?.id;
  expect(ids.campaign, "demo campaign; run scripts/readme_demo_data.py").toBeTruthy();
  ids.jobs.wave1 = await jobFor("profiles_wave1.csv");
  ids.jobs.stays = await jobFor("stays_wave1.csv");
  ids.jobs.loyalty = await jobFor("loyalty_wave1.csv");
  ids.templates.profiles = await templateId("crs_profiles", 2);
  ids.templates.stays = await templateId("crs_stays");
  ids.templates.rooms = await templateId("crs_room_types");
  fs.mkdirSync(REC, { recursive: true });
});

async function prime(page: Page, ws: string, theme: "light" | "dark" = "light", tok = token) {
  await page.addInitScript(
    ([t, w, th, c]) => {
      window.localStorage.setItem("migration.jwt", t);
      window.localStorage.setItem("migration.workspace", w);
      window.localStorage.setItem("mp-theme", th);
      window.localStorage.setItem("migration.campaign", c);
    },
    [tok, ws, theme, String(ids.campaign)]
  );
}

async function newPage(browser: Browser): Promise<Page> {
  const ctx = await browser.newContext({ viewport: VIEWPORT, deviceScaleFactor: 1.25 });
  const page = await ctx.newPage();
  await page.addInitScript(CURSOR_SCRIPT);
  return page;
}

/** Wait for the shell and its first data. */
async function settle(page: Page, wait = 1200) {
  await page.locator('aside[aria-label="Workspace"] nav a').first().waitFor({ state: "visible", timeout: 20_000 });
  await page.waitForLoadState("networkidle", { timeout: 6_000 }).catch(() => undefined);
  await page.waitForTimeout(wait);
}

/** Open a page; the load itself is cut from the recording. */
async function go(page: Page, rec: Recorder | null, url: string, wait = 1200) {
  rec?.cut();
  await page.goto(url);
  await settle(page, wait);
  rec?.uncut();
}

/** Start recording a chapter. */
async function record(page: Page, id: string): Promise<Recorder> {
  const rec = new Recorder(page, path.join(REC, id), id);
  await rec.start();
  return rec;
}

/** Wait while the video plays `factor` times faster. */
async function fast(page: Page, rec: Recorder, ms: number, factor = 4) {
  rec.speed(factor);
  await page.waitForTimeout(ms);
  rec.speed(1);
}

async function scrollTop(el: Locator) {
  await el.evaluate((node) => {
    let p: HTMLElement | null = node as HTMLElement;
    while (p && !(p.scrollHeight > p.clientHeight + 2 && /(auto|scroll)/.test(getComputedStyle(p).overflowY))) p = p.parentElement;
    if (p) p.scrollTop = 0;
  });
}

/** A node of the designer's Links view, and the id of a body field there. */
const linkNode = (page: Page, id: string) => page.locator(`[data-link-node=${JSON.stringify(id)}]`);
const bodyField = (p: string) => `body:${JSON.stringify(p.split("."))}`;

async function panelTo(page: Page, text: string | RegExp) {
  await page.getByText(text).first().evaluate((n) => n.scrollIntoView({ block: "start", behavior: "smooth" }));
  await page.waitForTimeout(900);
}

test.beforeEach(async ({ page }) => {
  await page.addInitScript(CURSOR_SCRIPT);
});

// ------------------------------------------------------------------ 01 sign in, workspaces, themes

test("01 sign in, workspaces and themes", async ({ browser }) => {
  const page = await newPage(browser);
  const hand = new Hand(page);
  await page.addInitScript(() => window.localStorage.setItem("mp-theme", "light"));
  await page.goto(`${WEB}/login`);
  await page.waitForTimeout(1500);
  const rec = await record(page, "01-sign-in");
  try {
    rec.cap("Sign in with your email and password.");
    await page.waitForTimeout(900);
    await hand.type(page.getByLabel(/email/i), EMAIL, 55);
    await hand.type(page.getByLabel(/password/i), PASSWORD, 70);
    await hand.click(page.getByRole("button", { name: /sign in/i }), 200);
    rec.cut();
    await settle(page, 1500);
    rec.uncut();
    rec.cap("You land in the first workspace your role allows. This is the migration operator's overview.");
    await hand.point(page.locator('aside[aria-label="Workspace"] nav a').first());
    await page.waitForTimeout(2600);
    rec.cap("Switch workspace from the bottom of the sidebar.");
    await hand.click(page.getByTestId("workspace-switcher"), 900);
    const list = page.getByRole("listbox", { name: "Switch workspace" });
    await list.waitFor();
    rec.cap("One workspace per kind of user: operator, designer, coordinator, executive, administrator.");
    await hand.point(list.getByText(/Mapping designer/).first());
    await page.waitForTimeout(2200);
    await hand.click(list.getByText(/Mapping designer/).first(), 300);
    rec.cut();
    await settle(page, 1500);
    rec.uncut();
    rec.cap("The sidebar follows the workspace. Your role decides what you may do, and the API checks every action.");
    await hand.point(page.locator('aside[aria-label="Workspace"] nav a').nth(1));
    await page.waitForTimeout(3000);
    await hand.click(page.getByTestId("workspace-switcher"), 700);
    await hand.click(page.getByRole("listbox", { name: "Switch workspace" }).getByText(/Migration operator/).first(), 300);
    rec.cut();
    await settle(page, 1200);
    rec.uncut();
    rec.cap("Light, dark, or match your system.");
    await hand.click(page.getByRole("radio", { name: "Dark" }), 2200);
    await hand.click(page.getByRole("radio", { name: "Light" }), 1500);
  } finally {
    await rec.stop();
    await page.context().close();
  }
});

// ------------------------------------------------------------------ 02 jobs

test("02 jobs: running now, capacity and history", async ({ page }) => {
  const hand = new Hand(page);
  // Two jobs on the same destination account (quota crs-inventory, 4/s) next to the long reservations job.
  for (const f of ["room_inventory_a.csv", "room_inventory_b.csv"]) {
    const r = await api.post("/files", {
      headers: { Authorization: `Bearer ${token}` },
      multipart: { file: { name: f, mimeType: "text/csv", buffer: fs.readFileSync(path.join(FILES, f)) } }
    });
    const up = await r.json();
    await post("/jobs", { rule_template_id: ids.templates.rooms, source_ref: up.source_ref, campaign_id: ids.campaign });
  }
  await prime(page, "operator");
  await page.waitForTimeout(30_000); // rate and ETA appear once a few progress samples exist
  await page.goto("/jobs");
  await settle(page, 5000);
  const rec = await record(page, "02-jobs");
  try {
    rec.cap("Jobs: running work first, live. Here three jobs run in parallel.");
    await hand.point(page.getByText(/Running now/).first());
    await page.waitForTimeout(2500);
    rec.cap("Each job's progress, rate, failures and time left, refreshed every 5 seconds.");
    await hand.point(page.locator("a", { hasText: /CRS room types/ }).first(), 0.5, 0.5);
    await page.waitForTimeout(1200);
    await hand.glide(1100, 300);
    await page.waitForTimeout(3500);
    rec.cap("One capacity bar per destination: its rate limit, and how the running jobs share it.");
    await hand.point(page.getByText(/limit 4\/s/).first());
    await page.waitForTimeout(4000);
    rec.cap("All jobs: click a status chip, or search by template, file or job number.");
    await hand.click(page.getByRole("button", { name: /^Succeeded/ }), 1200);
    await hand.type(page.getByPlaceholder("Template, file or #id"), "room", 90);
    await page.waitForTimeout(2200);
    await hand.click(page.getByRole("button", { name: /^All/ }).first(), 600);
    await hand.type(page.getByPlaceholder("Template, file or #id"), "", 0);
    await page.waitForTimeout(1500);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 03 upload a file, 05 edit and retry

/**
 * A fresh wave of 12 synthetic guest profiles. Profile numbers are new on
 * every run; the fifth record has no external id, which the destination
 * rejects, so there is one failed record to correct.
 */
function testWave(): string {
  const run = Date.now().toString(36).slice(-4).toUpperCase();
  const first = ["joao", "maria", "pedro", "ines", "tiago", "sofia", "miguel", "lucia", "carlos", "emma", "liam", "chloe"];
  const last = ["almeida", "schmidt", "santos", "garcia", "brown", "ferreira", "dubois", "pereira", "costa", "muller", "smith", "lopez"];
  const country = ["es", "fr", "pt", "de", "gb"];
  const lines = ["external_id,profile_number,first_name,last_name,email,phone,country,passport_no,points,arrival_date"];
  first.forEach((f, i) => {
    const n = `${run}-${String(201 + i).padStart(4, "0")}`;
    const ext = i === 4 ? "" : `G-${n}`;
    const name = (s: string) => s[0].toUpperCase() + s.slice(1);
    lines.push([ext, `T${n}`, `  ${f} `, `${last[i]} `, `${name(f)}.${name(last[i])}${201 + i}@Example.test`,
      ["0912 345 2%02d", "+34 612 345 2%02d", "00447700900%03d"][i % 3].replace(/%0(\d)d/, (_, w) => String(i).padStart(Number(w), "0")),
      country[i % 5], ` X${String(201 + i).padStart(7, "0")} `, String(((201 + i) * 397) % 9000), `2026-12-${String((i % 28) + 6).padStart(2, "0")}`].join(","));
  });
  const file = path.join(FILES, "profiles_wave2_test.csv");
  fs.writeFileSync(file, lines.join("\n") + "\n");
  return file;
}

test("03 upload a file, 05 edit and retry", async ({ page }) => {
  const hand = new Hand(page);
  page.on("dialog", (d) => d.accept());
  await prime(page, "operator");
  await page.goto("/jobs");
  await settle(page, 1500);
  let rec = await record(page, "03-upload");
  let jobId = 0;
  try {
    rec.cap("Every job starts in one dialog: Upload a file.");
    await page.waitForTimeout(800);
    await hand.click(page.getByRole("button", { name: "Upload a file" }), 1200);
    rec.cap("CSV, TSV, JSON, NDJSON, XML, or a .tar.gz or .zip package.");
    await hand.point(page.getByText(/Choose a file/i).first()).catch(() => undefined);
    await page.waitForTimeout(1800);
    await page.mouse.down();
    await page.mouse.up();
    await page.getByTestId("upload-input").setInputFiles(testWave());
    await expect(page.getByText(/Matched automatically/)).toBeVisible({ timeout: 30_000 });
    rec.cap("The template is picked for you, from the file's columns.");
    await hand.point(page.getByText(/Matched automatically/).first());
    await page.waitForTimeout(3000);
    rec.cap("Test run sends the first 100 records, marked as a test.");
    await hand.click(page.getByRole("radio", { name: /Test run/ }), 600);
    await expect(page.getByText(/Checked every record against/)).toBeVisible({ timeout: 60_000 });
    rec.cap("Every record was checked against the template. Nothing has been sent yet.");
    await hand.point(page.getByText(/Checked every record against/).first());
    await page.waitForTimeout(3200);
    rec.cap("Start the test run.");
    await hand.click(page.getByTestId("start-job"), 200);
    await page.waitForURL(/\/jobs\/\d+/, { timeout: 30_000 });
    jobId = Number(page.url().match(/\/jobs\/(\d+)/)![1]);
    ids.jobs.test = jobId;
    rec.cap("The job page opens and shows progress live.");
    rec.speed(3);
    await expect(page.getByTestId("job-status")).toHaveAttribute("data-status", /succeeded|failed/, { timeout: 120_000 });
    await page.waitForTimeout(3000);
    rec.speed(1);
    rec.cap("Eleven records went through. The destination rejected one: it has no external id.");
    await hand.point(page.getByTestId("job-status"));
    await page.waitForTimeout(3500);
  } finally {
    await rec.stop();
  }

  rec = await record(page, "05-edit-retry");
  try {
    rec.cap("In a test run, a failed record can be corrected and sent again. Open the failed row.");
    await hand.click(page.getByRole("button", { name: /^Failed/ }).first(), 1000);
    await hand.click(page.getByRole("button", { name: /^Open row \d+/ }).first(), 1500);
    rec.cap("The inspector shows exactly what was sent and what came back.");
    await page.waitForTimeout(3000);
    rec.cap("Edit and retry lists each value as read, and the value to send.");
    await hand.click(page.getByTestId("edit-and-retry"), 300);
    await page.getByTestId("correction-panel").waitFor();
    await page.waitForTimeout(2200);
    const profileNumber = await page.locator('input[id$="-profile_number"]').inputValue();
    rec.cap("Fill in the missing external id, and say why.");
    await hand.type(page.locator('input[id$="-external_id"]'), `G-${profileNumber.slice(1)}`, 80);
    await hand.type(page.getByPlaceholder("Reason for the correction (optional)"), "external id missing in the PMS export", 35);
    await page.waitForTimeout(800);
    await scrollTop(page.getByTestId("correction-panel"));
    rec.cap("Check the payload preview, then retry this row.");
    await hand.point(page.getByTestId("retry-corrected-row"));
    await page.waitForTimeout(1800);
    await hand.click(page.getByTestId("retry-corrected-row"), 300);
    await fast(page, rec, 10_000, 5);
    await go(page, rec, `/jobs/${jobId}?row=4`, 2000);
    rec.cap("The Attempts tab keeps the retry and the evidence it replaced. Every revision is audited.");
    await hand.click(page.getByRole("tab", { name: /Attempts/ }), 3500);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 04 job page

test("04 job page: live progress, records, activity, reconciliation", async ({ page }) => {
  const hand = new Hand(page);
  const live = (await get("/jobs/running")).items.find((j: any) => j.template_name === "CRS reservations" && j.status === "running");
  await prime(page, "operator");
  await page.goto(`/jobs/${live?.id ?? 223}`);
  await settle(page, 6000);
  const rec = await record(page, "04-job-page");
  try {
    rec.cap("The job page: everything about one job on one screen. This one has 100,000 records.");
    await hand.point(page.getByTestId("job-status"));
    await page.waitForTimeout(3200);
    rec.cap("Records done, time left with the clock time it finishes, the current rate and the SLA state.");
    await hand.glide(620, 260);
    await page.waitForTimeout(3800);
    rec.cap("Five counters: succeeded, failed, unresolved, in flight and remaining.");
    await hand.glide(620, 370);
    await page.waitForTimeout(3200);
    rec.cap("On the right: records per second against the destination's quota.");
    await hand.glide(1290, 330);
    await page.waitForTimeout(3800);
    rec.cap("While a job runs you can pause or cancel it.");
    await hand.point(page.getByRole("button", { name: /^Pause/ }).first()).catch(() => undefined);
    await page.waitForTimeout(2600);

    await go(page, rec, `/jobs/${ids.jobs.wave1}`, 1500);
    rec.cap("Every record is listed. Click a row number to see exactly what was sent and received.");
    await hand.click(page.getByRole("button", { name: /^Open row 3$/ }), 1800);
    rec.cap("Request, response, source and attempts, for every record.");
    await hand.click(page.getByRole("tab", { name: /^Response/ }).first(), 2600).catch(() => undefined);
    await page.keyboard.press("Escape");
    await page.waitForTimeout(600);

    rec.cap("Activity tells the job's story in words.");
    const act = page.getByRole("tab", { name: /^Activity/ }).first();
    if (await act.isVisible().catch(() => false)) await hand.click(act, 3600);
    else await go(page, rec, `/jobs/${ids.jobs.wave1}?tab=activity`, 3600);

    rec.cap("Reconciliation checks what the destination actually holds, record by record.");
    const recon = page.getByRole("tab", { name: /^Reconciliation/ }).first();
    if (await recon.isVisible().catch(() => false)) await hand.click(recon, 3600);
    else await go(page, rec, `/jobs/${ids.jobs.wave1}?tab=reconciliation`, 3600);
    rec.cap("The evidence is sealed with a checksum on first download. Later downloads must match it.");
    await hand.point(page.getByRole("button", { name: "Evidence CSV" }));
    await page.waitForTimeout(3600);
    rec.cap("Run again starts a new job on the same file, with the template version you choose.");
    await hand.click(page.getByRole("button", { name: /Run again/ }), 3800);
    await hand.click(page.getByRole("button", { name: "Cancel" }).last(), 600);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 06 exceptions

test("06 exceptions grouped by cause", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "operator");
  await page.goto(`/jobs/${ids.jobs.loyalty}`);
  await settle(page, 1500);
  const rec = await record(page, "06-exceptions");
  try {
    rec.cap("This job has records the destination refused. Every one of them is in Exceptions.");
    await hand.point(page.getByRole("link", { name: /in Exceptions/ }).first());
    await page.waitForTimeout(2500);
    await hand.click(page.getByRole("link", { name: /in Exceptions/ }).first(), 200);
    rec.cut();
    await page.waitForURL(/\/exceptions/);
    await page.waitForTimeout(2500);
    rec.uncut();
    rec.cap("Exceptions are grouped by cause, largest first. Fix a cause once, not record by record.");
    await hand.glide(330, 330);
    await page.waitForTimeout(3000);
    await hand.click(page.locator("button", { hasText: "409" }).first(), 1500);
    rec.cap("Each cause shows its records, a suggested fix and the actions that fit.");
    await hand.glide(900, 300);
    await page.waitForTimeout(3600);
    rec.cap("Retry all, assign to someone, or resolve with a reason.");
    await hand.point(page.getByRole("button", { name: /Retry all/ }).first()).catch(() => undefined);
    await page.waitForTimeout(3000);
    rec.cap("Records with an unknown outcome are never retried in bulk: check the destination first.");
    await hand.click(page.locator("button", { hasText: "503" }).first(), 3800).catch(() => undefined);
    await go(page, rec, `/exceptions?job_id=${ids.jobs.stays}`, 2000);
    rec.cap("A child record whose parent is not migrated yet is blocked, and sent when the parent lands.");
    await hand.glide(800, 380);
    await page.waitForTimeout(4200);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 07 template designer

test("07 template designer", async ({ page }) => {
  const hand = new Hand(page);
  page.on("dialog", (d) => d.accept());
  await prime(page, "designer");
  await page.goto(`/templates/${ids.templates.profiles}`);
  await settle(page, 2000);
  const rec = await record(page, "07-designer");
  try {
    rec.cap("A template says how each source record becomes API calls. Load a sample file to see real values.");
    await hand.point(page.getByText(/Sample file/).first()).catch(() => undefined);
    await page.waitForTimeout(1200);
    await page.locator('input[type="file"]').first().setInputFiles(path.join(FILES, "profiles_wave2_test.csv"));
    await hand.click(page.getByRole("button", { name: "Replace", exact: true }), 4000);
    rec.cap("The Links view draws the whole mapping: file fields on the left, what is sent on the right, and the steps on each link.");
    await hand.click(page.getByRole("button", { name: "Links", exact: true }), 2200);
    await expect(page.getByTestId("links-canvas")).toBeVisible();
    await hand.point(linkNode(page, "src:email"));
    await page.waitForTimeout(1200);
    await hand.point(linkNode(page, `dst:${bodyField("email")}`));
    await page.waitForTimeout(2600);

    rec.cap("Click a file field, then a destination, to link them directly. No step needed.");
    await hand.click(linkNode(page, "src:profile_number"), 1200);
    await hand.click(linkNode(page, "new-destination"), 900);
    const mapDialog = page.getByRole("dialog");
    await hand.point(mapDialog.getByRole("textbox", { name: "Name" }));
    await page.waitForTimeout(900);
    await hand.click(mapDialog.getByRole("button", { name: "Map", exact: true }), 1800);
    rec.cap("One file field can feed several destination fields.");
    await hand.click(linkNode(page, "new-destination"), 900);
    await hand.type(page.getByRole("dialog").getByRole("textbox", { name: "Name" }), "member_id", 90);
    await hand.click(page.getByRole("dialog").getByRole("button", { name: "Map", exact: true }), 1800);
    await page.keyboard.press("Escape");
    await page.waitForTimeout(800);

    rec.cap("Add a step on a link, so the value goes from the file field, through the step, to the destination.");
    const memberLink = `${bodyField("member_id")}|0|profile_number`;
    const mid = await page.getByTestId(`rf__edge-${memberLink}`).locator(".react-flow__edge-interaction")
      .evaluate((el) => { const b = el.getBoundingClientRect(); return { x: b.x + b.width / 2, y: b.y + b.height / 2 }; });
    await hand.glide(mid.x, mid.y);
    await page.waitForTimeout(900);
    await hand.click(page.getByTestId(`link-tools-${memberLink}`).getByRole("button", { name: "+ Step" }), 1000);
    await hand.type(page.getByLabel("Search transformations"), "lower", 110);
    await page.waitForTimeout(700);
    await hand.click(page.locator("button:not([data-link-node])", { hasText: "Lower case" }).first(), 1500);
    await hand.point(linkNode(page, `step:${bodyField("member_id")}#0`));
    await page.waitForTimeout(2200);
    rec.cap("Each step shows the value after it. The Rows view lists the same pipelines, one row per field.");
    await hand.point(linkNode(page, `dst:${bodyField("member_id")}`));
    await page.waitForTimeout(1800);
    await hand.click(page.getByRole("button", { name: "Rows", exact: true }), 2600);
    await hand.glide(560, 420);
    await page.waitForTimeout(1600);

    rec.cap("+ Step adds a transformation: built-in steps, your Python library, inline Python, or Protect.");
    await hand.click(page.getByRole("button", { name: "Add a transformation to email" }), 2200);
    await hand.type(page.getByLabel("Search transformations"), "replace", 110);
    await page.waitForTimeout(900);
    await hand.click(page.locator("button", { hasText: "Find and replace" }).first(), 900);
    rec.cap("Fill in its settings. The result is tested on your sample as you type.");
    await hand.type(page.getByRole("textbox", { name: /Find/ }), "\\.test$", 110);
    await hand.type(page.getByRole("textbox", { name: /Replace with/ }), ".example", 110);
    await page.waitForTimeout(3200);

    rec.cap("A Python library step: its settings come from the function's parameters.");
    await hand.click(page.locator("button", { hasText: "loyalty_tier" }).filter({ hasText: "GOLD" }).first(), 3800);
    rec.cap("Or write Python inline. It runs in an isolated sandbox.");
    await hand.click(page.locator("button", { hasText: "Python" }).filter({ hasText: "Joao Almeida" }).first(), 4000);
    // The passport field is on the next page of fields at this window height.
    const enc = page.locator("button", { hasText: /Encrypt · guest/ }).first();
    if (!(await enc.isVisible().catch(() => false))) await hand.click(page.getByRole("button", { name: "Next", exact: true }).first(), 1200);
    rec.cap("A Protect step encrypts the value with a data key. Previews show a placeholder, never the secret.");
    await hand.click(enc, 4200);

    rec.cap("Preview renders sample records exactly as a job would, and sends nothing.");
    await hand.click(page.getByRole("tab", { name: "Preview" }), 600);
    await hand.click(page.getByRole("button", { name: "Run preview" }), 4500);

    rec.cap("Settings: method, URL, what to do when a call fails, and authentication.");
    await hand.click(page.getByRole("tab", { name: "Settings" }), 2000);
    await page.waitForTimeout(1500);
    rec.cap("Test connection checks the URL and credential without creating anything.");
    await hand.click(page.getByRole("button", { name: "Test connection" }), 3500);
    await panelTo(page, /^Destination · main/);
    await page.waitForTimeout(2200);
    rec.cap("Record identity: the business key child templates use to find this record.");
    await panelTo(page, /^Record identity/);
    await hand.glide(1200, 400);
    await page.waitForTimeout(3600);
    rec.cap("Import an OpenAPI operation to set the URL and fields, or let AI suggest a mapping.");
    await panelTo(page, /OpenAPI operation/);
    await hand.glide(1200, 360);
    await page.waitForTimeout(3600);

    // A child template: guest_id comes from a migrated parent record.
    await go(page, rec, `/templates/${ids.templates.stays}`, 2000);
    rec.cap("A child template can take a value from a migrated parent record, looked up by business key.");
    await hand.click(page.locator("button", { hasText: "guest_id" }).last(), 4200);
    rec.cap("Save version, then Publish. Only published versions can run.");
    await hand.click(page.getByRole("tab", { name: "Settings" }), 600);
    const onDup = page.locator("select").filter({ has: page.locator('option[value="first_wins"]') }).first();
    await hand.select(onDup, (await onDup.inputValue()) === "first_wins" ? "fail" : "first_wins");
    await hand.click(page.getByRole("button", { name: "Save version" }), 2500);
    await hand.click(page.getByRole("button", { name: "Publish" }), 3000);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 08 python library

test("08 python library", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "designer");
  await page.goto("/python-library");
  await settle(page, 1500);
  const rec = await record(page, "08-python");
  try {
    rec.cap("Plug-and-play Python: import a .py file once, and each function becomes a step any template can use.");
    await hand.type(page.getByPlaceholder("Search name or function"), "hotel_helpers", 70);
    await page.waitForTimeout(1200);
    await hand.click(page.locator("td", { hasText: /^hotel_helpers$/ }).first(), 2200);
    rec.cap("Versions never change once stored.");
    await hand.click(page.getByRole("tab", { name: /Versions/ }), 2600);
    rec.cap("Used by: which templates use which version. A new import never changes a published template.");
    await hand.click(page.getByRole("tab", { name: /Used by/ }), 3800);
    rec.cap("Import a new version. Problems are listed with their line number.");
    await hand.click(page.getByRole("button", { name: "Import .py file" }), 800);
    await page.locator('input[type="file"][accept*=".py"]').setInputFiles(path.join(FILES, "hotel_helpers.py"));
    await page.waitForTimeout(3500);
    await hand.click(page.getByRole("button", { name: "Cancel" }), 600);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 09 template versions

test("09 template versions", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "designer");
  await page.goto(`/templates/${ids.templates.profiles}/versions`);
  await settle(page, 1500);
  const rec = await record(page, "09-versions");
  try {
    rec.cap("Every save is a new version. One is active: the one new uploads, schedules and plans use.");
    await hand.glide(420, 330);
    await page.waitForTimeout(3200);
    rec.cap("Select a version to compare it with the one before, and see the jobs that ran it.");
    await hand.click(page.locator("button", { hasText: /^v1/ }).first(), 3800);
    rec.cap("Roll back: make an earlier version active. A reason is required.");
    await hand.click(page.getByRole("button", { name: "Make v1 active" }).first(), 600);
    await hand.type(page.getByPlaceholder(/rolling back/), "Rollback drill: CRS asked for upper-case last names", 30);
    await page.waitForTimeout(1200);
    await hand.click(page.getByRole("button", { name: "Make v1 active" }).last(), 2200);
    rec.cut();
    await page.locator("button", { hasText: /^v2/ }).first().click();
    await page.getByRole("button", { name: "Make v2 active" }).first().click();
    await page.getByPlaceholder(/rolling back/).fill("Drill finished: back to v2 (title-case last names, loyalty tier)");
    await page.getByRole("button", { name: "Make v2 active" }).last().click();
    await page.waitForTimeout(2000);
    await page.goto(`/templates/${ids.templates.profiles}/activity`);
    await settle(page, 1500);
    rec.uncut();
    rec.cap("Activity lists every change to the template, with before, after and the reason.");
    await hand.click(page.locator("tr, li, button", { hasText: /active/i }).first(), 4200).catch(() => undefined);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 10 packages, plans and dependencies

test("10 packages, plans and dependencies", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "operator");
  await page.goto("/jobs");
  await settle(page, 1200);
  const rec = await record(page, "10-packages");
  try {
    rec.cap("For files that depend on each other: upload a package, a .tar.gz with a manifest.");
    await hand.click(page.getByRole("button", { name: "Upload a file" }), 900);
    await page.getByTestId("upload-input").setInputFiles(path.join(FILES, "crs-wave1-inventory.tar.gz"));
    await expect(page.getByText(/Package contents/)).toBeVisible({ timeout: 30_000 });
    rec.cap("Each file gets its own template and its place in the run order.");
    await hand.point(page.getByText(/Package contents/).first());
    await page.waitForTimeout(3600);
    await hand.click(page.getByTestId("start-job"), 200);
    rec.cut();
    await page.waitForURL(/\/batches\/\d+/, { timeout: 30_000 });
    await page.waitForTimeout(15_000);
    await page.reload();
    await settle(page, 2500);
    rec.uncut();
    rec.cap("The package page shows its dependency graph and stages.");
    await hand.glide(700, 420);
    await page.waitForTimeout(4000);

    await prime(page, "coordinator");
    const offers = (await get(`/batches?campaign_id=${ids.campaign}`)).items.find((b: any) => b.batch_key === "crs-wave1-offers");
    await go(page, rec, `/batches/${offers.id}`, 1500);
    rec.cap("A file can require what an earlier package provides. Prerequisites shows what it waited for.");
    await hand.click(page.getByRole("tab", { name: /Prerequisites/ }), 4000);

    const plans = (await get(`/plans?campaign_id=${ids.campaign}`)).items as any[];
    const plan = plans.find((p) => p.name === "CRS cutover" && p.status === "published") ?? plans.find((p) => p.name === "CRS cutover");
    await go(page, rec, `/plans/${plan.id}`, 2000);
    rec.cap("Plans are designed up front. Files that arrive early wait for their prerequisites.");
    await hand.glide(700, 400);
    await page.waitForTimeout(4000);

    await go(page, rec, "/dependencies", 2500);
    rec.cap("Dependencies shows the whole campaign as one graph, each box with its state in words.");
    await hand.glide(600, 420);
    await page.waitForTimeout(3600);
    rec.cap("Click a box: why it is or is not satisfied, and the completion that qualified it.");
    await hand.click(page.locator(".react-flow__node", { hasText: "rate-plans@1" }).first(), 4200);
    await hand.click(page.getByRole("tab", { name: /Attempts/ }), 3000);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 11 schedules and watched sources

test("11 watched sources and schedules", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "admin");
  await page.goto("/connectors");
  await settle(page, 1500);
  const existing = (await get("/connectors")).items.find((c: any) => c.name === "CRS nightly drop");
  const rec = await record(page, "11-schedules");
  try {
    rec.cap("A watched source is a bucket prefix (S3 or MinIO) or an SFTP folder.");
    await hand.select(page.getByLabel(/Connector type/), "watched_prefix");
    await hand.type(page.getByLabel(/Display name/), "CRS nightly drop", 60);
    await hand.type(page.getByLabel(/^Bucket/), "migration", 60);
    await hand.type(page.getByLabel(/^Prefix/), "orgs/1/incoming/crs/", 45);
    rec.cap("Priority rules give matching files a band: P0 runs first, P2 last.");
    await hand.click(page.getByText("Advanced JSON"), 600);
    const json = page.getByLabel(/Configuration JSON/);
    const cfg = JSON.parse(await json.inputValue());
    cfg.priority_rules = [{ pattern: "*.vip.csv", priority: "P0" }, { pattern: "bulk-*", priority: "P2" }];
    await hand.point(json);
    await json.fill(JSON.stringify(cfg, null, 2));
    await page.waitForTimeout(3600);
    if (!existing) await hand.click(page.getByRole("button", { name: /^Add (source|connection)$/ }), 1500);

    await prime(page, "operator");
    const sched = (await get("/schedules")).items.find((s: any) => s.name === "CRS nightly guests");
    await go(page, rec, "/schedules/new", 1500);
    rec.cap("A schedule checks the source and starts one job per new file, or one package per archive.");
    await hand.type(page.getByLabel(/Schedule name/), "CRS nightly guests", 60);
    const tpl = page.getByLabel(/Published template/);
    await hand.select(tpl, { label: (await tpl.locator("option", { hasText: "CRS guest profiles" }).first().textContent()) ?? "" });
    await hand.select(page.getByLabel(/Source connector/), { label: "CRS nightly drop (watched_prefix)" });
    rec.cap("Pick a preset or a cron expression, and a timezone.");
    await hand.click(page.getByRole("button", { name: "Daily at 2:00" }), 500);
    await hand.type(page.getByLabel(/Timezone/), "Europe/Lisbon", 60);
    await page.waitForTimeout(2200);
    if (!sched) await hand.click(page.getByRole("button", { name: "Create enabled schedule" }), 2000);
    await go(page, rec, "/schedules", 1500);
    rec.cap("The list shows when each schedule runs next, with Pause and Run now.");
    await hand.glide(900, 260);
    await page.waitForTimeout(3800);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 12 notifications and SLA

test("12 notifications and SLA targets", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "admin");
  await page.goto("/settings/notifications");
  await settle(page, 1500);
  const rec = await record(page, "12-notifications");
  try {
    rec.cap("Notifications tell people when work needs them: webhook, Slack-compatible webhook, or email.");
    const card = page.locator("div", { has: page.getByText("CRS on-call", { exact: true }) }).filter({ has: page.getByRole("button", { name: "Send test" }) }).last();
    await card.scrollIntoViewIfNeeded();
    await hand.point(page.getByText("CRS on-call", { exact: true }).first());
    await page.waitForTimeout(2800);
    rec.cap("Pick the events: a job failed, stalled, or is at risk of missing its SLA. Send test checks the channel.");
    await hand.click(card.getByRole("button", { name: "Send test" }), 3800);
    rec.cap("SLA targets: a job is at risk when its expected finish lands after the deadline.");
    await hand.click(page.getByRole("tab", { name: "Stall and SLA thresholds" }), 1200);
    const tplSelect = page.locator("select").filter({ has: page.locator('option[value="crs_stays"]') }).first();
    await hand.select(tplSelect, "crs_stays");
    await hand.type(page.locator('input[type="number"]').last(), "120", 120);
    await hand.click(page.getByRole("button", { name: "Set target" }), 2600);
    rec.cap("Recent deliveries shows every message and its attempts. Messages never carry record data.");
    await hand.click(page.getByRole("tab", { name: "Recent deliveries" }), 4000);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 13 executive

test("13 executive overview", async ({ browser }) => {
  const page = await newPage(browser);
  const hand = new Hand(page);
  const login = await api.post("/auth/login", { data: { email: "viewer@example.com", password: "demo1234" } });
  const viewerToken = (await login.json()).token;
  await prime(page, "executive", "light", viewerToken);
  await page.goto(`${WEB}/`);
  await settle(page, 3000);
  const rec = await record(page, "13-executive");
  try {
    rec.cap("The executive workspace: read-only progress for one campaign.");
    await hand.glide(500, 250);
    await page.waitForTimeout(3000);
    rec.cap("How much is migrated, how much is reconciled at the destination, and when it will finish.");
    await hand.glide(900, 300);
    await page.waitForTimeout(4200);
    rec.cap("What needs attention, by business object. No page here changes data.");
    await hand.glide(700, 560);
    await page.waitForTimeout(4000);
    await go(page, rec, `${WEB}/campaigns`, 2000);
    rec.cap("Campaigns lists every campaign's progress.");
    await hand.glide(700, 300);
    await page.waitForTimeout(3600);
  } finally {
    await rec.stop();
    await page.context().close();
  }
});

// ------------------------------------------------------------------ 14 activity

test("14 activity audit trail", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "admin");
  await page.goto("/activity");
  await settle(page, 1500);
  const rec = await record(page, "14-activity");
  try {
    rec.cap("Activity: who did what, when, and what changed. Append-only and hash-chained.");
    await hand.glide(700, 380);
    await page.waitForTimeout(3200);
    rec.cap("Filter by who, item, campaign, time or text.");
    await hand.select(page.locator("#main-content").getByLabel("Campaign", { exact: true }), "");
    await hand.click(page.getByRole("button", { name: "Templates", exact: true }), 800);
    await hand.type(page.getByPlaceholder(/Search: job #48/), "CRS guest profiles", 45);
    await page.waitForTimeout(2000);
    rec.cap("Select an entry: who, when, from where, and what changed, before and after.");
    await hand.click(page.getByText(/Saved CRS guest profiles v2/).first(), 4200);
    rec.cap("Export the filtered entries as CSV, or re-check the chain's integrity.");
    await hand.point(page.getByRole("button", { name: "Export CSV" }));
    await page.waitForTimeout(3000);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 15 releases

test("15 releases between installations", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "designer");
  await page.goto("/releases");
  await settle(page, 1500);
  const rec = await record(page, "15-releases");
  try {
    rec.cap("Development, UAT and Production are separate installations. They exchange release bundles.");
    await hand.click(page.getByRole("tab", { name: /Bindings/ }), 1200);
    rec.cap("Bindings map logical names to this installation's URLs and credential names.");
    await hand.glide(800, 360);
    await page.waitForTimeout(3600);
    rec.cap("Export a release: pick templates and plans, add a label and the commit.");
    await hand.click(page.getByRole("tab", { name: /Export and import/ }), 1000);
    await hand.click(page.locator("label", { hasText: "CRS guest profiles" }).first().locator("input"), 400);
    await hand.click(page.locator("label", { hasText: "CRS stays" }).first().locator("input"), 400);
    await hand.type(page.getByPlaceholder("Wave 1 customers"), "CRS wave 1 profiles and stays", 40);
    await hand.type(page.getByPlaceholder("abc1234"), "e5f602d", 70);
    rec.cap("Bundles carry definitions and Python transforms. Never credentials, data or history.");
    await hand.point(page.getByRole("button", { name: "Export and download" }));
    await page.waitForTimeout(2200);
    const [download] = await Promise.all([page.waitForEvent("download"), hand.click(page.getByRole("button", { name: "Export and download" }), 300)]);
    const bundle = path.join(FILES, "release-bundle.json");
    await download.saveAs(bundle);
    await page.waitForTimeout(1500);

    await prime(page, "admin");
    await go(page, rec, "/releases", 1200);
    rec.cap("On the target installation, the bundle is verified before anything is stored.");
    await hand.click(page.getByRole("tab", { name: /Export and import/ }), 800);
    await page.locator('input[type="file"]').last().setInputFiles(bundle);
    await page.waitForTimeout(2500);
    await page.getByText("Import a release").scrollIntoViewIfNeeded();
    await hand.point(page.getByRole("button", { name: /^Import/ }).last());
    await page.waitForTimeout(3000);
    await hand.click(page.getByRole("button", { name: /^Import/ }).last(), 2500);
    const rel = (await get("/releases")).items.sort((a: any, b: any) => b.id - a.id)[0];
    await go(page, rec, `/releases/${rel.id}`, 1500);
    rec.cap("Activate it, and its versions become the active ones for new work. UAT and Production need an approval first.");
    await hand.click(page.getByRole("button", { name: /^Activate/ }), 3000).catch(() => undefined);
    rec.cut();
    await page.reload();
    await settle(page, 2000);
    rec.uncut();
    await hand.glide(700, 380);
    await page.waitForTimeout(3000);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 16 administration

test("16 administration", async ({ page }) => {
  const hand = new Hand(page);
  await prime(page, "admin");
  await page.goto("/settings/destination-credentials");
  await settle(page, 1500);
  const rec = await record(page, "16-admin");
  try {
    rec.cap("Destination credentials hold the tokens and secrets templates use. Values are write-only.");
    await hand.type(page.getByPlaceholder("Search name or type"), "crs_", 80);
    await page.waitForTimeout(1000);
    await hand.click(page.getByText("crs_api_token", { exact: true }).first(), 1200);
    rec.cap("See when each was rotated and by whom, and which templates use it. Rotate or revoke in one click.");
    await hand.glide(1100, 380);
    await page.waitForTimeout(4200);

    await go(page, rec, "/settings/data-keys", 1500);
    rec.cap("Data keys encrypt and tokenize field values. The platform generates them; nobody can read them.");
    await hand.click(page.getByText("guest-pii", { exact: true }).first(), 4200);

    await go(page, rec, "/settings/service-accounts", 1500);
    rec.cap("Service accounts give agents, the MCP server and CI a role and scoped, expiring API keys.");
    await hand.click(page.getByText(/^p8-agent-/).first(), 4200);

    await go(page, rec, "/settings", 1200);
    rec.cap("Bring any OpenAI-compatible model for AI mapping. Sample rows are PII-redacted first.");
    await page.getByText("AI mapping provider").scrollIntoViewIfNeeded();
    await hand.point(page.getByText("AI mapping provider").first());
    await page.waitForTimeout(4000);
  } finally {
    await rec.stop();
  }
});

// ------------------------------------------------------------------ 18 observability

test("18 observability", async ({ page }) => {
  const hand = new Hand(page);
  const left = {
    datasource: "prometheus",
    queries: [{ refId: "A", datasource: { type: "prometheus", uid: "prometheus" }, expr: "sum(rate(rows_committed_total[1m]))", legendFormat: "records committed / s" }],
    range: { from: "now-1h", to: "now" }
  };
  await page.goto(`${GRAFANA}/explore?orgId=1&theme=light&left=${encodeURIComponent(JSON.stringify(left))}`);
  await page.waitForTimeout(8000);
  const rec = await record(page, "18-observability");
  try {
    rec.cap("Metrics, logs and traces ship with the stack: Prometheus, Loki, Tempo and Grafana.");
    await hand.glide(700, 300);
    await page.waitForTimeout(3600);
    rec.cap("Here: records the destination accepted per second, across all jobs.");
    await hand.glide(1000, 420);
    await page.waitForTimeout(4200);
  } finally {
    await rec.stop();
  }
});
