/**
 * README screenshots (docs/images/readme). Skipped unless README_SHOTS=1.
 *
 * Runs against a live stack with the harness overlay (`make harness-up`) and
 * the synthetic demo data of `python3 tests/harness/p8_live.py run demo` plus
 * `python3 scripts/readme_demo_data.py` (a hotel CRS cutover). Each test
 * performs the steps the README describes, in the UI, and saves a 1440x900
 * light-theme screenshot (plus a dark one for the theme section). Shots are
 * written as full-colour PNGs; `python3 scripts/compress_png.py
 * docs/images/readme` reduces them to 256 colours afterwards.
 *
 *   cd apps/web && README_SHOTS=1 npx playwright test e2e/readme-screenshots.spec.ts
 *
 * It changes demo data as a person would: it starts jobs (two parallel
 * inventory jobs, a test run, a package), corrects and retries a record,
 * saves and publishes a version of "CRS stays", switches the active version
 * of "CRS guest profiles" to v1 and back, creates the "CRS nightly drop"
 * source and the "CRS nightly guests" schedule (once), sets an SLA target,
 * sends a test notification, and exports, imports and activates a release.
 *
 * Secrets are never captured: credential values and API keys are not typed
 * or shown on any page captured here (a key is shown only once, right after
 * it is issued, and no key is issued here). The "Send test" notification
 * needs a webhook receiver on host port 18555 to show as delivered.
 */
import fs from "node:fs";
import path from "node:path";

import { request, type APIRequestContext, type Locator, type Page } from "@playwright/test";

import { test, expect } from "./fixtures";

const API = process.env.API_BASE_URL || "http://localhost:8080";
const WEB = process.env.PLAYWRIGHT_BASE_URL || "http://localhost:3000";
const GRAFANA = process.env.GRAFANA_URL || "http://localhost:3001";
const EMAIL = process.env.E2E_EMAIL || "admin@example.com";
const PASSWORD = process.env.E2E_PASSWORD || "admin123";
const OUT = process.env.README_SHOTS_DIR || path.resolve(__dirname, "../../../docs/images/readme");
const FILES = process.env.README_FILES_DIR || path.resolve(__dirname, "../../../tests/harness/out/readme-files");
const CAMPAIGN = "CRS cutover wave 1";

test.skip(!process.env.README_SHOTS, "README screenshots: set README_SHOTS=1 against the demo stack");
test.describe.configure({ mode: "serial" });
test.use({ viewport: { width: 1440, height: 900 }, actionTimeout: 20_000 });
test.setTimeout(180_000);

type Ids = {
  campaign: number;
  jobs: Record<string, number>;
  templates: Record<string, number>;
  running: number[];
};

let api: APIRequestContext;
let token = "";
const ids: Ids = { campaign: 0, jobs: {}, templates: {}, running: [] };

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

/** The job of the demo campaign that ran `filename` (the first one). */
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
  ids.templates.profiles1 = await templateId("crs_profiles", 1);
  ids.templates.profiles = await templateId("crs_profiles", 2);
  ids.templates.stays = await templateId("crs_stays");
  ids.templates.rooms = await templateId("crs_room_types");
  fs.mkdirSync(OUT, { recursive: true });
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

/** Open a page and wait for the shell and its first data. */
async function open(page: Page, url: string, wait = 1200) {
  await page.goto(url);
  await page.locator('aside[aria-label="Workspace"] nav a').first().waitFor({ state: "visible", timeout: 20_000 });
  await page.waitForLoadState("networkidle", { timeout: 6_000 }).catch(() => undefined);
  await page.waitForTimeout(wait);
}

/** Save a screenshot: the whole window, a clip rectangle, or one element. */
async function shot(page: Page, name: string, opts: { clip?: { x: number; y: number; width: number; height: number }; el?: Locator; mask?: Locator[] } = {}) {
  const file = path.join(OUT, `${name}.png`);
  await page.waitForTimeout(300);
  if (opts.el) await opts.el.screenshot({ path: file, mask: opts.mask });
  else await page.screenshot({ path: file, clip: opts.clip, mask: opts.mask });
}

// ------------------------------------------------------------------ 1. sign in, workspaces, themes

test("sign in", async ({ browser }) => {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await ctx.newPage();
  await page.addInitScript(() => window.localStorage.setItem("mp-theme", "light"));
  await page.goto(`${WEB}/login`);
  await page.getByLabel(/email/i).fill(EMAIL);
  await page.waitForTimeout(500);
  // Captured before the password is typed.
  await shot(page, "sign-in", { clip: { x: 0, y: 0, width: 1440, height: 400 } });
  await page.getByLabel(/password/i).fill(PASSWORD);
  await page.getByRole("button", { name: /sign in/i }).click();
  await page.locator('aside[aria-label="Workspace"] nav a').first().waitFor();
  await ctx.close();
});

test("workspace switcher and themes", async ({ page }) => {
  await prime(page, "operator");
  await open(page, "/");
  await shot(page, "theme-light");
  await page.getByTestId("workspace-switcher").click();
  await page.getByRole("listbox", { name: "Switch workspace" }).waitFor();
  await shot(page, "workspace-switcher", { clip: { x: 0, y: 470, width: 560, height: 430 } });
  await page.keyboard.press("Escape");
  // The theme toggle in the top bar.
  await page.getByRole("radio", { name: "Dark" }).click();
  await page.waitForTimeout(600);
  await shot(page, "theme-dark");
});

// ------------------------------------------------------------------ 2. jobs

test("jobs: running now, capacity and history", async ({ page }) => {
  // Two jobs on the same destination account (quota crs-inventory, 4/s) next to the long reservations job.
  for (const f of ["room_inventory_a.csv", "room_inventory_b.csv"]) {
    const r = await api.post("/files", {
      headers: { Authorization: `Bearer ${token}` },
      multipart: { file: { name: f, mimeType: "text/csv", buffer: fs.readFileSync(path.join(FILES, f)) } }
    });
    const up = await r.json();
    const job = await post("/jobs", { rule_template_id: ids.templates.rooms, source_ref: up.source_ref, campaign_id: ids.campaign });
    ids.running.push(job.id);
  }
  await prime(page, "operator");
  await page.waitForTimeout(32_000); // rate and ETA appear once a few progress samples exist
  await open(page, "/jobs", 6000);
  await shot(page, "jobs-running-now");
  await page.getByPlaceholder("Template, file or #id").fill("CRS");
  await page.getByRole("button", { name: /^Failed/ }).click();
  await page.waitForTimeout(1500);
  await shot(page, "jobs-history-filters", { clip: { x: 188, y: 390, width: 1252, height: 510 } });
});

// ------------------------------------------------------------------ 3-5. upload a file, job page, edit & retry

/**
 * A fresh wave of 12 synthetic guest profiles. Profile numbers are new on
 * every run (the template's record identity refuses a key already migrated in
 * the campaign); the fifth record has no external id, which the destination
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

test("upload a file: CSV test run, then edit and retry the failed record", async ({ page }) => {
  await prime(page, "operator");
  await open(page, "/jobs");
  await page.getByRole("button", { name: "Upload a file" }).click();
  await page.getByTestId("upload-input").setInputFiles(testWave());
  await expect(page.getByText(/Matched automatically/)).toBeVisible({ timeout: 30_000 });
  await page.getByRole("radio", { name: /Test run/ }).click();
  await expect(page.getByText(/Checked every record against/)).toBeVisible({ timeout: 60_000 });
  await shot(page, "upload-csv-automatch");
  await page.getByTestId("start-job").click();
  await page.waitForURL(/\/jobs\/\d+/, { timeout: 30_000 });
  const jobId = Number(page.url().match(/\/jobs\/(\d+)/)![1]);
  ids.jobs.test = jobId;
  await expect(page.getByTestId("job-status")).toHaveAttribute("data-status", /succeeded|failed/, { timeout: 120_000 });
  await page.waitForTimeout(3000);
  // The record without an external id was rejected (422). Open it in the row inspector.
  await page.getByRole("button", { name: /^Failed/ }).first().click();
  await page.waitForTimeout(1000);
  await page.getByRole("button", { name: /^Open row \d+/ }).first().click();
  await page.getByTestId("edit-and-retry").click();
  await page.getByTestId("correction-panel").waitFor();
  const profileNumber = await page.locator('input[id$="-profile_number"]').inputValue();
  await page.locator('input[id$="-external_id"]').fill(`G-${profileNumber.slice(1)}`);
  await page.getByPlaceholder("Reason for the correction (optional)").fill("external id missing in the PMS export");
  await page.waitForTimeout(2500);
  await scrollTop(page.getByTestId("correction-panel"));
  await shot(page, "edit-and-retry");
  await page.getByTestId("retry-corrected-row").click();
  await page.waitForTimeout(10_000);
  await open(page, `/jobs/${jobId}?row=4`, 2000);
  await page.getByRole("tab", { name: /Attempts/ }).click();
  await page.waitForTimeout(1500);
  await shot(page, "edit-and-retry-done");
});

// ------------------------------------------------------------------ 7. template designer

/** The designer's right-hand panel (Step / Add a transformation / Field / Settings / Preview), as a clip. */
const SIDE = { x: 984, y: 140, width: 456, height: 740 };

/** Scroll the designer's side panel so `text` is at its top. */
async function panelTo(page: Page, text: string | RegExp) {
  await page.getByText(text).first().evaluate((n) => n.scrollIntoView({ block: "start" }));
  await page.waitForTimeout(500);
}

test("designer: pipelines, steps, preview, settings", async ({ page }) => {
  await prime(page, "designer");
  await open(page, `/templates/${ids.templates.profiles}`, 2000);
  // Sample file: every field shows its value after each step.
  await page.locator('input[type="file"]').first().setInputFiles(path.join(FILES, "profiles_wave2_test.csv"));
  await page.getByRole("button", { name: "Replace", exact: true }).click({ timeout: 15_000 });
  await page.waitForTimeout(5000);
  await shot(page, "designer-pipelines");
  // The same template in the Links view, then back to Rows for the steps below.
  await page.getByRole("button", { name: "Links", exact: true }).click();
  await page.getByTestId("links-canvas").waitFor();
  await page.waitForTimeout(1500);
  await shot(page, "designer-links");
  await page.getByRole("button", { name: "Rows", exact: true }).click();
  await page.waitForTimeout(800);

  // + Step on a field, then a built-in transformation from the panel.
  await page.getByRole("button", { name: "Add a transformation to email" }).click({ timeout: 10_000 });
  await page.waitForTimeout(800);
  await shot(page, "designer-add-step");
  await page.getByLabel("Search transformations").fill("replace");
  await page.locator("button", { hasText: "Find and replace" }).first().click();
  await page.getByRole("textbox", { name: /Find/ }).fill("\\.test$");
  await page.getByRole("textbox", { name: /Replace with/ }).fill(".example");
  await page.waitForTimeout(3000);
  await shot(page, "designer-builtin-step");

  // A Python library step: its settings come from the function's parameters.
  await page.locator("button", { hasText: "loyalty_tier" }).filter({ hasText: "GOLD" }).first().click();
  await page.waitForTimeout(2500);
  await shot(page, "designer-library-step", { clip: SIDE });

  // A Protect step: Encrypt with a data key; previews show a placeholder.
  await page.locator("button", { hasText: /Encrypt · guest/ }).first().click();
  await page.waitForTimeout(1500);
  await shot(page, "designer-protect-step", { clip: SIDE });

  // Inline Python on display_name.
  await page.locator("button", { hasText: "Python" }).filter({ hasText: "Joao Almeida" }).first().click();
  await page.waitForTimeout(2500);
  await shot(page, "designer-inline-python", { clip: SIDE });

  await page.getByRole("tab", { name: "Preview" }).click();
  await page.getByRole("button", { name: "Run preview" }).click();
  await page.waitForTimeout(5000);
  await shot(page, "designer-preview");

  // Settings: destination, authentication, Test connection, record identity, OpenAPI, AI mapping.
  await page.getByRole("tab", { name: "Settings" }).click();
  await page.waitForTimeout(1000);
  await page.getByRole("button", { name: "Test connection" }).click();
  await page.waitForTimeout(4000);
  await panelTo(page, /^Destination · main/);
  await shot(page, "designer-test-connection", { clip: SIDE });
  const authType = page.locator("select").filter({ has: page.locator('option[value="oauth2_client"]') }).first();
  await authType.selectOption("oauth2_client");
  await page.locator("select").filter({ has: page.locator('option[value="crs_oauth_client"]') }).first().selectOption("crs_oauth_client");
  await page.getByRole("textbox", { name: "Token URL" }).fill("https://auth.crs.example.test/oauth/token");
  await page.getByRole("textbox", { name: "Client ID" }).fill("migration-platform");
  await page.getByRole("textbox", { name: "Scope" }).fill("profiles.write");
  await panelTo(page, /^Authentication/);
  await shot(page, "designer-oauth2", { clip: SIDE });
  await panelTo(page, /^Record identity/);
  await shot(page, "designer-record-identity", { clip: SIDE });
  await panelTo(page, /OpenAPI operation/);
  const specSelect = page.locator("select").filter({ hasText: "pick a spec" }).first();
  await specSelect.selectOption({ label: "CRS API (synthetic)" }).catch(async () => {
    const opts = await specSelect.locator("option").allTextContents();
    await specSelect.selectOption({ label: opts.find((o) => o.includes("CRS API")) ?? opts[1] });
  });
  await page.waitForTimeout(1500);
  await panelTo(page, /OpenAPI operation/);
  await shot(page, "designer-openapi-ai", { clip: SIDE });
});

test("designer: parent lookup, save and publish a version", async ({ page }) => {
  page.on("dialog", (d) => d.accept());
  await prime(page, "designer");
  await open(page, `/templates/${ids.templates.stays}`, 2000);
  await page.locator("button", { hasText: "guest_id" }).last().click();
  await page.waitForTimeout(1500);
  await shot(page, "designer-lookup");
  // A change to save: Settings → Record identity → Same key twice (toggled, so every run changes it).
  await page.getByRole("tab", { name: "Settings" }).click();
  const onDup = page.locator("select").filter({ has: page.locator('option[value="first_wins"]') }).first();
  await onDup.selectOption((await onDup.inputValue()) === "first_wins" ? "fail" : "first_wins");
  await page.waitForTimeout(1000);
  await page.getByRole("button", { name: "Save version" }).click();
  await page.waitForTimeout(3000);
  await page.getByRole("button", { name: "Publish" }).click();
  await page.waitForTimeout(3000);
});

/** Scroll the nearest scrolling ancestor of an element back to its top. */
async function scrollTop(el: Locator) {
  await el.evaluate((node) => {
    let p: HTMLElement | null = node as HTMLElement;
    while (p && !(p.scrollHeight > p.clientHeight + 2 && /(auto|scroll)/.test(getComputedStyle(p).overflowY))) p = p.parentElement;
    if (p) p.scrollTop = 0;
  });
}

test("upload a file: a package with a template per file", async ({ page }) => {
  await prime(page, "operator");
  await open(page, "/jobs");
  await page.getByRole("button", { name: "Upload a file" }).click();
  await page.getByTestId("upload-input").setInputFiles(path.join(FILES, "crs-wave1-inventory.tar.gz"));
  await expect(page.getByText(/Package contents/)).toBeVisible({ timeout: 30_000 });
  await page.waitForTimeout(1500);
  await shot(page, "upload-package");
  await page.getByTestId("start-job").click();
  await page.waitForURL(/\/batches\/\d+/, { timeout: 30_000 });
  ids.jobs.package = Number(page.url().match(/\/batches\/(\d+)/)![1]);
  await page.waitForTimeout(15_000);
  await page.reload();
  await page.waitForTimeout(2500);
  await shot(page, "package-detail");
});

test("job page: live progress, records, activity, reconciliation, run again", async ({ page }) => {
  const live = (await get("/jobs/running")).items.find((j: any) => j.template_name === "CRS reservations" && j.status === "running");
  await prime(page, "operator");
  await open(page, `/jobs/${live?.id ?? 223}`, 6000);
  await shot(page, "job-live-progress");

  await open(page, `/jobs/${ids.jobs.wave1}`);
  await page.getByRole("button", { name: /^Open row 3$/ }).click();
  await page.waitForTimeout(1500);
  await shot(page, "job-row-inspector");
  await page.keyboard.press("Escape");

  await open(page, `/jobs/${ids.jobs.wave1}?tab=activity`);
  await shot(page, "job-activity");
  await open(page, `/jobs/${ids.jobs.wave1}?tab=reconciliation`, 2000);
  await shot(page, "job-reconciliation");
  // Downloads: sealed evidence and the results file.
  for (const name of ["Evidence CSV", "Download results"]) {
    const [dl] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name }).click()]);
    expect(await dl.failure()).toBeNull();
  }
  await page.getByRole("button", { name: /Run again/ }).click();
  await page.waitForTimeout(1000);
  await shot(page, "job-run-again");
  await page.getByRole("button", { name: "Cancel" }).last().click();
});

// ------------------------------------------------------------------ 6. exceptions

test("exceptions grouped by cause", async ({ page }) => {
  await prime(page, "operator");
  // From the job page: "All N in Exceptions" opens the queue filtered to that job.
  await open(page, `/jobs/${ids.jobs.loyalty}`);
  await page.getByRole("link", { name: /in Exceptions/ }).first().click();
  await page.waitForURL(/\/exceptions/);
  await page.waitForTimeout(2500);
  await page.locator("button", { hasText: "409" }).first().click();
  await page.waitForTimeout(1500);
  await shot(page, "exceptions-by-cause");
  // Children waiting for their parent record (R10 $lookup).
  await open(page, `/exceptions?job_id=${ids.jobs.stays}`, 2000);
  await shot(page, "exceptions-waiting-parent");
});

// ------------------------------------------------------------------ 8-9. python library, versions

test("python library", async ({ page }) => {
  await prime(page, "designer");
  await open(page, "/python-library");
  await page.getByPlaceholder("Search name or function").fill("hotel_helpers");
  await page.waitForTimeout(1200);
  await page.locator("td", { hasText: /^hotel_helpers$/ }).first().click();
  await page.waitForTimeout(1200);
  await page.getByRole("tab", { name: /Versions/ }).click();
  await page.waitForTimeout(800);
  await shot(page, "python-library");
  await page.getByRole("tab", { name: /Used by/ }).click();
  await page.waitForTimeout(800);
  await shot(page, "python-library-used-by", { clip: { x: 960, y: 170, width: 480, height: 420 } });
  await page.getByRole("button", { name: "Import .py file" }).click();
  await page.locator('input[type="file"][accept*=".py"]').setInputFiles(path.join(FILES, "hotel_helpers.py"));
  await page.waitForTimeout(1500);
  await shot(page, "python-import");
  await page.getByRole("button", { name: "Cancel" }).click();
});

test("template versions: compare, make active, activity", async ({ page }) => {
  await prime(page, "designer");
  await open(page, `/templates/${ids.templates.profiles}/versions`);
  await shot(page, "template-versions");
  // Roll back: make v1 active with a reason, then make v2 active again.
  await page.locator("button", { hasText: /^v1/ }).first().click();
  await page.waitForTimeout(800);
  await page.getByRole("button", { name: "Make v1 active" }).first().click();
  await page.getByPlaceholder(/rolling back/).fill("Rollback drill: CRS asked for upper-case last names");
  await page.waitForTimeout(500);
  await shot(page, "template-make-active");
  await page.getByRole("button", { name: "Make v1 active" }).last().click();
  await page.waitForTimeout(2000);
  await page.locator("button", { hasText: /^v2/ }).first().click();
  await page.getByRole("button", { name: "Make v2 active" }).first().click();
  await page.getByPlaceholder(/rolling back/).fill("Drill finished: back to v2 (title-case last names, loyalty tier)");
  await page.getByRole("button", { name: "Make v2 active" }).last().click();
  await page.waitForTimeout(2000);
  await open(page, `/templates/${ids.templates.profiles}/activity`);
  await page.locator("tr, li, button", { hasText: /active/i }).first().click().catch(() => undefined);
  await page.waitForTimeout(1000);
  await shot(page, "template-activity");
});

// ------------------------------------------------------------------ 10. packages, plans, dependencies

test("packages, plans and the dependency graph", async ({ page }) => {
  await prime(page, "coordinator");
  await open(page, "/batches");
  await shot(page, "packages");
  const offers = (await get(`/batches?campaign_id=${ids.campaign}`)).items.find((b: any) => b.batch_key === "crs-wave1-offers");
  await open(page, `/batches/${offers.id}`);
  await page.getByRole("tab", { name: /Prerequisites/ }).click();
  await page.waitForTimeout(1200);
  await shot(page, "package-prerequisites");
  const plans = (await get(`/plans?campaign_id=${ids.campaign}`)).items as any[];
  const plan = plans.find((p) => p.name === "CRS cutover" && p.status === "published") ?? plans.find((p) => p.name === "CRS cutover");
  await open(page, `/plans/${plan.id}`, 2000);
  await shot(page, "plan-progress");
  await open(page, "/dependencies", 2500);
  await shot(page, "dependencies-graph");
  await page.locator(".react-flow__node", { hasText: "rate-plans@1" }).first().click();
  await page.waitForTimeout(2000);
  await shot(page, "dependencies-panel");
  await page.getByRole("tab", { name: /Attempts/ }).click();
  await page.waitForTimeout(1000);
  await shot(page, "dependencies-history", { clip: { x: 900, y: 56, width: 540, height: 844 } });
});

// ------------------------------------------------------------------ 11. schedules and watched sources

test("watched source and schedule", async ({ page }) => {
  await prime(page, "admin");
  await open(page, "/connectors");
  const existing = (await get("/connectors")).items.find((c: any) => c.name === "CRS nightly drop");
  await page.getByLabel(/Connector type/).selectOption("watched_prefix");
  await page.getByLabel(/Display name/).fill("CRS nightly drop");
  await page.getByLabel(/^Bucket/).fill("migration");
  await page.getByLabel(/^Prefix/).fill("orgs/1/incoming/crs/");
  await page.getByText("Advanced JSON").click();
  const json = page.getByLabel(/Configuration JSON/);
  const cfg = JSON.parse(await json.inputValue());
  cfg.priority_rules = [{ pattern: "*.vip.csv", priority: "P0" }, { pattern: "bulk-*", priority: "P2" }];
  await json.fill(JSON.stringify(cfg, null, 2));
  await page.waitForTimeout(600);
  await shot(page, "sources-watched-prefix");
  if (!existing) {
    await page.getByRole("button", { name: /^Add (source|connection)$/ }).click();
    await page.waitForTimeout(1500);
  }

  await prime(page, "operator");
  await open(page, "/schedules/new");
  const sched = (await get("/schedules")).items.find((s: any) => s.name === "CRS nightly guests");
  await page.getByLabel(/Schedule name/).fill("CRS nightly guests");
  await page.getByLabel(/Published template/).selectOption({ label: (await page.getByLabel(/Published template/).locator("option", { hasText: "CRS guest profiles" }).first().textContent()) ?? "" });
  await page.getByLabel(/Source connector/).selectOption({ label: "CRS nightly drop (watched_prefix)" });
  await page.getByRole("button", { name: "Daily at 2:00" }).click();
  await page.getByLabel(/Timezone/).fill("Europe/Lisbon");
  await page.waitForTimeout(800);
  await shot(page, "schedule-new");
  if (!sched) {
    await page.getByRole("button", { name: "Create enabled schedule" }).click();
    await page.waitForTimeout(2000);
  }
  await open(page, "/schedules");
  await shot(page, "schedules", { clip: { x: 188, y: 56, width: 1252, height: 400 } });
});

// ------------------------------------------------------------------ 12. notifications and SLA

test("notifications and SLA targets", async ({ page }) => {
  await prime(page, "admin");
  await open(page, "/settings/notifications");
  const card = page.locator("div", { has: page.getByText("CRS on-call", { exact: true }) }).filter({ has: page.getByRole("button", { name: "Send test" }) }).last();
  await card.scrollIntoViewIfNeeded();
  await card.getByRole("button", { name: "Send test" }).click();
  await page.waitForTimeout(4000);
  await page.reload();
  await page.waitForTimeout(2500);
  await page.getByText("CRS on-call", { exact: true }).first().scrollIntoViewIfNeeded();
  await page.waitForTimeout(500);
  await shot(page, "notifications-channels");
  await page.getByRole("tab", { name: "Stall and SLA thresholds" }).click();
  await page.waitForTimeout(1500);
  // A target for CRS stays: every version of the template, from job creation to finish.
  const tplSelect = page.locator("select").filter({ has: page.locator('option[value="crs_stays"]') }).first();
  await tplSelect.selectOption("crs_stays");
  await page.locator('input[type="number"]').last().fill("120");
  await page.getByRole("button", { name: "Set target" }).click();
  await page.waitForTimeout(1500);
  await shot(page, "notifications-sla");
  await page.getByRole("tab", { name: "Recent deliveries" }).click();
  await page.waitForTimeout(1500);
  await shot(page, "notifications-deliveries");
});

// ------------------------------------------------------------------ 13. executive

test("executive overview (read-only)", async ({ browser }) => {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await ctx.newPage();
  const login = await api.post("/auth/login", { data: { email: "viewer@example.com", password: "demo1234" } });
  const viewerToken = (await login.json()).token;
  await prime(page, "executive", "light", viewerToken);
  await open(page, "/", 3000);
  await shot(page, "executive-overview");
  await open(page, "/campaigns", 2000);
  await shot(page, "executive-campaigns");
  await ctx.close();
});

// ------------------------------------------------------------------ 14. activity

test("activity: audit trail with before and after", async ({ page }) => {
  await prime(page, "admin");
  await open(page, "/activity");
  // The campaign filter starts at the top bar's campaign; templates belong to no campaign.
  await page.locator("#main-content").getByLabel("Campaign", { exact: true }).selectOption("");
  await page.getByRole("button", { name: "Templates", exact: true }).click();
  await page.getByPlaceholder(/Search: job #48/).fill("CRS guest profiles");
  await page.waitForTimeout(2000);
  await page.getByText(/Saved CRS guest profiles v2/).first().click();
  await page.waitForTimeout(1200);
  await shot(page, "activity");
  const [csv] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name: "Export CSV" }).click()]);
  expect(await csv.failure()).toBeNull();
});

// ------------------------------------------------------------------ 15. releases

test("releases: export, verify, import, activate", async ({ page }) => {
  await prime(page, "designer");
  await open(page, "/releases");
  await page.getByRole("tab", { name: /Bindings/ }).click();
  await page.waitForTimeout(1000);
  await shot(page, "releases-bindings");
  await page.getByRole("tab", { name: /Export and import/ }).click();
  await page.waitForTimeout(1000);
  await page.locator("label", { hasText: "CRS guest profiles" }).first().locator("input").check();
  await page.locator("label", { hasText: "CRS stays" }).first().locator("input").check();
  await page.getByPlaceholder("Wave 1 customers").fill("CRS wave 1 profiles and stays");
  await page.getByPlaceholder("abc1234").fill("f9effb1");
  await page.getByText("Export a release").scrollIntoViewIfNeeded();
  await shot(page, "releases-export");
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name: "Export and download" }).click()]);
  const bundle = path.join(FILES, "release-bundle.json");
  await download.saveAs(bundle);
  await page.waitForTimeout(1500);

  // Import (administrators): the bundle is verified before anything is stored.
  await prime(page, "admin");
  await open(page, "/releases");
  await page.getByRole("tab", { name: /Export and import/ }).click();
  await page.locator('input[type="file"]').last().setInputFiles(bundle);
  await page.waitForTimeout(3000);
  await page.getByText("Import a release").scrollIntoViewIfNeeded();
  await shot(page, "releases-import-verify");
  await page.getByRole("button", { name: /^Import/ }).last().click();
  await page.waitForTimeout(3000);
  const rel = (await get("/releases")).items.sort((a: any, b: any) => b.id - a.id)[0];
  await open(page, `/releases/${rel.id}`);
  await page.getByRole("button", { name: /^Activate/ }).click().catch(() => undefined);
  await page.waitForTimeout(3000);
  await page.reload();
  await page.waitForTimeout(2000);
  await shot(page, "release-detail");
});

// ------------------------------------------------------------------ 16. administration

test("administration", async ({ page }) => {
  await prime(page, "admin");
  await open(page, "/settings/destination-credentials");
  await page.getByPlaceholder("Search name or type").fill("crs_");
  await page.waitForTimeout(1200);
  await page.getByText("crs_api_token", { exact: true }).first().click();
  await page.waitForTimeout(1200);
  await shot(page, "admin-credentials");
  await page.getByRole("button", { name: "Add credential" }).click();
  await page.waitForTimeout(800);
  // Captured with the value field empty: credential values are never typed into a screenshot.
  await shot(page, "admin-credential-add");
  await page.keyboard.press("Escape");

  await open(page, "/settings/data-keys");
  await page.getByText("guest-pii", { exact: true }).first().click();
  await page.waitForTimeout(1200);
  await shot(page, "admin-data-keys");

  await open(page, "/settings/service-accounts");
  await page.getByText(/^p8-agent-/).first().click();
  await page.waitForTimeout(1200);
  await shot(page, "admin-service-accounts");

  await open(page, "/settings");
  await page.getByText("AI mapping provider").scrollIntoViewIfNeeded();
  await page.waitForTimeout(500);
  await shot(page, "admin-settings");
});

// ------------------------------------------------------------------ 18. observability

test("grafana dashboard", async ({ page }) => {
  await page.goto(`${GRAFANA}/d/mp-overview?orgId=1&from=now-3h&to=now&theme=light&kiosk`);
  await page.waitForTimeout(8000);
  await shot(page, "grafana-overview");
  // Explore: rows the destination accepted per second, by job (metrics the orchestrator exports).
  const left = {
    datasource: "prometheus",
    queries: [{ refId: "A", datasource: { type: "prometheus", uid: "prometheus" }, expr: "sum(rate(rows_committed_total[1m]))", legendFormat: "records committed / s" }],
    range: { from: "now-1h", to: "now" }
  };
  await page.goto(`${GRAFANA}/explore?orgId=1&theme=light&left=${encodeURIComponent(JSON.stringify(left))}`);
  await page.waitForTimeout(8000);
  await shot(page, "grafana-explore");
});
