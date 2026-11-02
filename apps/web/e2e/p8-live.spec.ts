/**
 * P8 qualification on a live stack with the harness destination fixture
 * (docs/evidence/P8_QUALIFICATION_2026-11-02.md). Skipped unless P8_LIVE=1:
 * it creates templates that send to http://destination-fixture:8099.
 *
 * - Upload a file: CSV, JSON and XML files are matched to their template
 *   automatically; a .tar.gz package lists each file with its own template.
 * - A started CSV job shows live x of y, %, rate and ETA.
 * - Jobs → Running now shows jobs running in parallel and how they share
 *   one destination's limit.
 *
 * Screenshots go to P8_SHOTS_DIR when set.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";

import { request, type APIRequestContext, type Page } from "@playwright/test";

import { test, expect } from "./fixtures";

const API = process.env.API_BASE_URL || "http://localhost:8080";
const EMAIL = process.env.E2E_EMAIL || "admin@example.com";
const PASSWORD = process.env.E2E_PASSWORD || "admin123";
const DEST = "http://destination-fixture:8099";
const SHOTS = process.env.P8_SHOTS_DIR;
const RUN = Math.random().toString(36).slice(2, 8);

test.skip(!process.env.P8_LIVE, "P8 live qualification: set P8_LIVE=1 against a stack with the harness overlay");

type Ctx = { api: APIRequestContext; token: string };

async function apiCtx(): Promise<Ctx> {
  const api = await request.newContext({ baseURL: API });
  const login = await api.post("/auth/login", { data: { email: EMAIL, password: PASSWORD } });
  const { token } = await login.json();
  return { api, token };
}

async function publish(ctx: Ctx, key: string, name: string, source: Record<string, unknown>, cols: string[], extra: Record<string, unknown> = {}) {
  const schema = {
    id: key,
    version: 1,
    name,
    source,
    preprocess: [],
    mapping: { payload: Object.fromEntries(cols.map((c) => [c.replace(/^@/, ""), { $from: c }])) },
    destination: { type: "http", method: "POST", url: `${DEST}/v1/p8ui`, headers: { "X-Tenant": `p8-ui-${RUN}` }, idempotencyHeader: "Idempotency-Key" },
    ...extra
  };
  const h = { Authorization: `Bearer ${ctx.token}` };
  const created = await (await ctx.api.post("/rule-templates", { headers: h, data: { name, schema_json: schema, template_key: key } })).json();
  expect(created.id, JSON.stringify(created)).toBeTruthy();
  await ctx.api.post(`/rule-templates/${created.id}/publish`, { headers: h });
  return created.id as number;
}

function tarGz(files: Record<string, string>): Buffer {
  const blocks: Buffer[] = [];
  for (const [name, text] of Object.entries(files)) {
    const data = Buffer.from(text);
    const hd = Buffer.alloc(512);
    hd.write(name, 0);
    hd.write("0000644\0", 100);
    hd.write("0000000\0", 108);
    hd.write("0000000\0", 116);
    hd.write(data.length.toString(8).padStart(11, "0") + "\0", 124);
    hd.write(Math.floor(Date.now() / 1000).toString(8).padStart(11, "0") + "\0", 136);
    hd.write("        ", 148);
    hd.write("0", 156);
    hd.write("ustar\0", 257);
    hd.write("00", 263);
    let sum = 0;
    for (const b of hd) sum += b;
    hd.write(sum.toString(8).padStart(6, "0") + "\0 ", 148);
    blocks.push(hd, data, Buffer.alloc((512 - (data.length % 512)) % 512));
  }
  blocks.push(Buffer.alloc(1024));
  return zlib.gzipSync(Buffer.concat(blocks));
}

async function signIn(page: Page, token: string) {
  await page.addInitScript((t) => {
    window.localStorage.setItem("migration.jwt", t);
    window.localStorage.setItem("migration.workspace", "operator");
    window.localStorage.setItem("mp-theme", "light");
  }, token);
}

async function shot(page: Page, name: string) {
  if (!SHOTS) return;
  fs.mkdirSync(SHOTS, { recursive: true });
  await page.screenshot({ path: path.join(SHOTS, name) });
}

function tmp(name: string, content: string | Buffer): string {
  const p = path.join(os.tmpdir(), `p8-${RUN}-${name}`);
  fs.writeFileSync(p, content);
  return p;
}

test.describe.configure({ mode: "serial" });

let ctx: Ctx;
const ids: Record<string, number> = {};

test.beforeAll(async () => {
  ctx = await apiCtx();
  // Start from a plain fixture: an earlier harness scenario may have left
  // OAuth2 or fault rules on (destination-oauth2 does).
  const fixture = await request.newContext({ baseURL: process.env.HARNESS_DEST_ADMIN || "http://localhost:18099" });
  await fixture.post("/_admin/reset");
  await fixture.put("/_admin/config", { data: { idempotency: true, unique_business_key: false, idempotency_header: "Idempotency-Key" } });
  await fixture.put("/_admin/faults", { data: [] });
  const csvCols = [`guest_${RUN}`, "email", "phone"];
  ids.csv = await publish(ctx, `p8ui_csv_${RUN}`, `P8 UI guests ${RUN}`, { type: "csv", schema: csvCols.map((n) => ({ name: n, type: "string" })), options: { header: true, delimiter: "," } }, csvCols, {
    mapping: { payload: { external_id: { $from: `guest_${RUN}` }, email: { $from: "email" }, phone: { $from: "phone" } } }
  });
  const jsonCols = [`booking_${RUN}`, "nights"];
  ids.json = await publish(ctx, `p8ui_json_${RUN}`, `P8 UI bookings ${RUN}`, { type: "json", schema: jsonCols.map((n) => ({ name: n, type: "string" })) }, jsonCols, {
    mapping: { payload: { external_id: { $from: `booking_${RUN}` }, nights: { $from: "nights" } } }
  });
  ids.xml = await publish(ctx, `p8ui_xml_${RUN}`, `P8 UI rates ${RUN}`, { type: "xml", options: { recordTag: `rate${RUN}` }, schema: [{ name: "@code", type: "string" }, { name: "amount", type: "string" }] }, ["@code", "amount"], {
    mapping: { payload: { external_id: { $from: "@code" }, amount: { $from: "amount" } } }
  });
});

test("Upload a file: CSV, JSON and XML are matched to their template; a CSV job shows live progress", async ({ page }) => {
  test.setTimeout(240_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await signIn(page, ctx.token);
  const rows = Array.from({ length: 400 }, (_, i) => `G-${RUN}-${i},g${i}@x.test,+35191234${String(i).padStart(4, "0")}`).join("\n");
  const files: [string, string, string][] = [
    ["json", "bookings.json", JSON.stringify(Array.from({ length: 5 }, (_, i) => ({ [`booking_${RUN}`]: `B-${RUN}-${i}`, nights: String(i + 1) })))],
    ["xml", "rates.xml", `<rates>${Array.from({ length: 5 }, (_, i) => `<rate${RUN} code="R-${RUN}-${i}"><amount>${i}</amount></rate${RUN}>`).join("")}</rates>`],
    ["csv", "guests.csv", `guest_${RUN},email,phone\n${rows}\n`]
  ];
  for (const [kind, name, content] of files) {
    await page.goto("/jobs");
    await page.getByTestId("upload-a-file").click();
    await page.getByTestId("upload-input").setInputFiles(tmp(name, content));
    const select = page.getByLabel("Template for this file");
    await expect(select).toBeVisible({ timeout: 30_000 });
    await expect(select, `${kind} file matched automatically`).toHaveValue(String(ids[kind]), { timeout: 15_000 });
    await expect(page.getByText(/Matched automatically/)).toBeVisible();
    await shot(page, `upload-automatch-${kind}.png`);
  }
  // Start the CSV (still in the dialog) as a full run.
  await page.getByRole("radio", { name: /full run/i }).click();
  await page.getByTestId("start-job").click();
  await page.waitForURL(/\/jobs\/\d+/);
  const progress = page.getByTestId("job-progress");
  await expect(progress).toBeVisible();
  await expect(progress).toContainText(/of\s+400/, { timeout: 15_000 });
  await expect(progress).toContainText(/%/);
  await expect(page.getByTestId("job-eta")).toBeVisible();
  await page.waitForTimeout(6_000);
  await shot(page, "job-live-progress.png");
  await expect
    .poll(async () => (await page.getByTestId("job-status").getAttribute("data-status"))?.trim(), { timeout: 180_000, intervals: [2000] })
    .toMatch(/succeeded/);
  // DEF-022: the band agrees with the final status without waiting for its next poll.
  await expect(progress).toContainText(/400\s*of\s+400/, { timeout: 3_000 });
  await shot(page, "job-finished.png");
});

test("Upload a file: a .tar.gz package lists each file with its own template", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await signIn(page, ctx.token);
  const pkg = tarGz({
    "manifest.json": JSON.stringify({ version: 1, batchId: `p8ui-${RUN}`, stages: [
      { id: "guests", file: "guests.csv", templateKey: `p8ui_csv_${RUN}` },
      { id: "bookings", file: "bookings.json", templateKey: `p8ui_json_${RUN}`, dependsOn: ["guests"] }
    ] }),
    "guests.csv": `guest_${RUN},email,phone\nPK-${RUN}-1,a@x.test,+351\n`,
    "bookings.json": JSON.stringify([{ [`booking_${RUN}`]: `PB-${RUN}-1`, nights: "2" }])
  });
  await page.goto("/jobs");
  await page.getByTestId("upload-a-file").click();
  await page.getByTestId("upload-input").setInputFiles(tmp("wave.tar.gz", pkg));
  await expect(page.getByLabel("Template for guests.csv")).toHaveValue(String(ids.csv), { timeout: 30_000 });
  await expect(page.getByLabel("Template for bookings.json")).toHaveValue(String(ids.json));
  await shot(page, "upload-package.png");
  await page.getByTestId("start-job").click();
  await page.waitForURL(/\/batches\/\d+/);
  await shot(page, "package-started.png");
});

test("Running now shows parallel jobs and how they share one destination", async ({ page }) => {
  test.setTimeout(180_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await signIn(page, ctx.token);
  const h = { Authorization: `Bearer ${ctx.token}` };
  const quota = { key: `p8ui-${RUN}`, requestsPerSecond: 10 };
  const started: number[] = [];
  for (const n of [1, 2]) {
    const id = await publish(ctx, `p8ui_par${n}_${RUN}`, `P8 UI parallel ${n} ${RUN}`, { type: "csv", schema: [{ name: "external_id", type: "string" }], options: { header: true, delimiter: "," } }, ["external_id"], {
      execution: { rows: "independent", maxParallelRows: 4 },
      destination: { type: "http", method: "POST", url: `${DEST}/v1/p8par`, headers: { "X-Tenant": `p8-ui-${RUN}` }, idempotencyHeader: "Idempotency-Key", quota }
    });
    const csv = "external_id\n" + Array.from({ length: 300 }, (_, i) => `P${n}-${RUN}-${i}`).join("\n") + "\n";
    const up = await (await ctx.api.post("/files", { headers: h, multipart: { file: { name: `par${n}-${RUN}.csv`, mimeType: "text/csv", buffer: Buffer.from(csv) } } })).json();
    const job = await (await ctx.api.post("/jobs", { headers: h, data: { rule_template_id: id, source_ref: up.source_ref } })).json();
    started.push(job.id);
  }
  await page.goto("/jobs");
  for (const id of started) await expect(page.getByText(new RegExp(`#${id}\\b`)).first()).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText(/in parallel/i).first()).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText(new RegExp(`p8ui-${RUN}`)).first()).toBeVisible({ timeout: 30_000 });
  await page.waitForTimeout(8_000);
  await shot(page, "jobs-running-now.png");
});

test("Designer: OAuth2 Test connection passes and Save version keeps auth, idempotency header and quota", async ({ page }) => {
  test.setTimeout(180_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await signIn(page, ctx.token);
  const h = { Authorization: `Bearer ${ctx.token}` };
  const clientId = `p8-client-${RUN}`;
  const clientSecret = `p8-cs-${RUN}-0123456789abcdef`;
  const fixture = await request.newContext({ baseURL: process.env.HARNESS_DEST_ADMIN || "http://localhost:18099" });
  await fixture.post("/_admin/reset");
  await fixture.put("/_admin/config", { data: { idempotency: true, idempotency_header: "Idempotency-Key", oauth_client_id: clientId, oauth_client_secret: clientSecret, oauth_expires_in: 3600 } });
  await ctx.api.put(`/secrets/p8_oauth_${RUN}`, { headers: h, data: { value: clientSecret, label: "P8 OAuth2 client secret" } });
  const auth = { type: "oauth2_client", tokenUrl: `${DEST}/oauth/token`, clientId, secretRef: `p8_oauth_${RUN}`, scope: "guests.write" };
  const quota = { key: `p8oauth-${RUN}`, requestsPerSecond: 20 };
  const id = await publish(ctx, `p8ui_oauth_${RUN}`, `P8 UI OAuth2 ${RUN}`, { type: "csv", schema: [{ name: "external_id", type: "string" }], options: { header: true, delimiter: "," } }, ["external_id"], {
    destination: { type: "http", method: "POST", url: `${DEST}/v1/p8oauth`, headers: { "X-Tenant": `p8-ui-${RUN}` }, auth, idempotencyHeader: "Idempotency-Key", quota }
  });
  await page.goto(`/templates/${id}`);
  await page.getByRole("tab", { name: "Settings" }).click();
  await expect(page.getByText(/Also kept on save: .*idempotencyHeader.*quota/)).toBeVisible({ timeout: 20_000 });
  await page.getByRole("button", { name: /Test connection/ }).click();
  await expect(page.getByRole("status").filter({ hasText: /Passed/ })).toBeVisible({ timeout: 30_000 });
  await shot(page, "designer-oauth-test-connection.png");
  // An edit in the designer, then Save version.
  await page.locator("select").filter({ has: page.locator('option[value="continue"]') }).first().selectOption("continue");
  await page.getByRole("button", { name: "Save version" }).click();
  await page.waitForURL((u) => /\/templates\/\d+$/.test(u.pathname) && !u.pathname.endsWith(`/${id}`), { timeout: 30_000 });
  const newId = Number(page.url().split("/").pop());
  const saved = await (await ctx.api.get(`/rule-templates/${newId}`, { headers: h })).json();
  const steps = saved.schema_json.steps ?? [{ destination: saved.schema_json.destination, onFailure: saved.schema_json.onFailure }];
  const dest = steps[0].destination;
  expect(dest.auth, "auth kept on save").toEqual(auth);
  expect(dest.idempotencyHeader, "idempotency header kept on save").toBe("Idempotency-Key");
  expect(dest.quota, "quota kept on save").toEqual(quota);
  expect(JSON.stringify(saved.schema_json)).toContain("continue");
  // The saved version runs through OAuth2 end to end.
  await ctx.api.post(`/rule-templates/${newId}/publish`, { headers: h });
  const csv = "external_id\n" + Array.from({ length: 5 }, (_, i) => `O-${RUN}-${i}`).join("\n") + "\n";
  const up = await (await ctx.api.post("/files", { headers: h, multipart: { file: { name: `oauth-${RUN}.csv`, mimeType: "text/csv", buffer: Buffer.from(csv) } } })).json();
  const job = await (await ctx.api.post("/jobs", { headers: h, data: { rule_template_id: newId, source_ref: up.source_ref } })).json();
  await expect
    .poll(async () => (await (await ctx.api.get(`/jobs/${job.id}`, { headers: h })).json()).status, { timeout: 120_000, intervals: [1000] })
    .toBe("succeeded");
  const receipts = await (await fixture.get(`/_admin/receipts?tenant=p8-ui-${RUN}&entity=p8oauth`)).json();
  expect(receipts.length).toBe(5);
  const oauth = await (await fixture.get("/_admin/oauth")).json();
  expect(JSON.stringify(oauth)).toContain(clientId);
});

// BL-007: run while `p8_live.py run admission` has jobs queued behind ADMISSION_MAX_RUNNING=1.
test("Jobs page shows the queue with places and bands (BL-007)", async ({ page }) => {
  test.skip(!process.env.P8_QUEUE, "set P8_QUEUE=1 while the admission check has jobs queued");
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await signIn(page, ctx.token);
  await page.goto("/jobs");
  await expect(page.getByText(/Waiting to start · \d+/)).toBeVisible({ timeout: 60_000 });
  await expect(page.getByText(/^No\. 1$/).first()).toBeVisible();
  await page.waitForTimeout(3_000);
  await shot(page, "jobs-waiting-to-start.png");
});
