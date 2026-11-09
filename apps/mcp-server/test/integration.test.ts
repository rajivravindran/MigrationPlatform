/**
 * Integration: the MCP server against a stubbed Migration Platform API,
 * driven by a real MCP client over each transport — in-memory (every
 * tool), streamable HTTP (the host and its authentication) and stdio (the
 * built binary as an agent would start it).
 */
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { dirname, resolve } from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";

import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";

import { ApiClient } from "../src/api.js";
import { startHttpHost } from "../src/http.js";
import { createServer as createMcpServer } from "../src/server.js";
import { TOOL_NAMES } from "../src/tools.js";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "../../../../../..");
const golden = JSON.parse(readFileSync(resolve(repo, "packages/rule-schema/fixtures/golden.json"), "utf8"));
const KEY = "mpk_agentkey01_" + "a".repeat(40);

// ---------------------------------------------------------------------------
// Stub API
// ---------------------------------------------------------------------------

type Tpl = { id: number; org_id: number; template_key: string; version: number; name: string; schema_json: unknown; published: boolean; approved: boolean; created_at: string };
type Seen = { method: string; path: string; body?: unknown };

class StubApi {
  seen: Seen[] = [];
  templates: Tpl[] = [];
  jobs = new Map<number, Record<string, unknown>>();
  preflightPolls = 0;
  nextId = 100;
  server!: Server;
  url = "";

  constructor() {
    // A template a person published (approved for live jobs).
    this.templates.push({ id: 1, org_id: 1, template_key: "rt_seed", version: 1, name: "Seeded", schema_json: golden, published: true, approved: true, created_at: "2026-11-01T00:00:00Z" });
  }

  count(method: string, path: RegExp) {
    return this.seen.filter((s) => s.method === method && path.test(s.path)).length;
  }

  async start() {
    this.server = createServer((req, res) => void this.handle(req, res));
    await new Promise<void>((r) => this.server.listen(0, "127.0.0.1", r));
    this.url = `http://127.0.0.1:${(this.server.address() as AddressInfo).port}`;
  }

  stop() {
    return new Promise<void>((r) => this.server.close(() => r()));
  }

  private send(res: ServerResponse, status: number, body: unknown) {
    res.writeHead(status, { "content-type": "application/json" });
    res.end(JSON.stringify(body));
  }

  private err(res: ServerResponse, status: number, code: string, message: string) {
    this.send(res, status, { error: { code, message } });
  }

  private row(t: Tpl) {
    const { approved: _a, ...rest } = t;
    return rest;
  }

  private async handle(req: IncomingMessage, res: ServerResponse) {
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c as Buffer);
    const raw = Buffer.concat(chunks).toString("utf8");
    const url = new URL(req.url!, "http://stub");
    const path = url.pathname;
    const method = req.method!;
    const json = (req.headers["content-type"] ?? "").includes("application/json") && raw ? JSON.parse(raw) : undefined;
    this.seen.push({ method, path: path + url.search, body: json });
    if (req.headers.authorization !== `Bearer ${KEY}`) return this.err(res, 401, "unauthorized", "unauthorized");
    const q = url.searchParams;
    let m: RegExpMatchArray | null;

    if (method === "GET" && path === "/auth/me") {
      return this.send(res, 200, { id: 9, email: null, org_id: 1, role: "editor", kind: "service", service_account: "agent", api_key_id: 3 });
    }
    if (method === "GET" && path === "/rule-templates") {
      const key = q.get("template_key");
      let items = this.templates.filter((t) => (!key || t.template_key === key) && (q.get("published") === null || String(t.published) === q.get("published")));
      items = items.sort((a, b) => b.version - a.version);
      if (!key) items = items.filter((t, i) => items.findIndex((u) => u.template_key === t.template_key) === i);
      return this.send(res, 200, { items: items.map((t) => this.row(t)) });
    }
    if (method === "POST" && path === "/rule-templates") {
      if (this.templates.some((t) => t.template_key === json.template_key)) return this.err(res, 409, "conflict", "exists");
      const t: Tpl = { id: this.nextId++, org_id: 1, template_key: json.template_key, version: 1, name: json.name, schema_json: json.schema_json, published: false, approved: false, created_at: "2026-11-02T00:00:00Z" };
      this.templates.push(t);
      return this.send(res, 200, this.row(t));
    }
    if ((m = path.match(/^\/rule-templates\/(\d+)$/)) && method === "GET") {
      const t = this.templates.find((x) => x.id === Number(m![1]));
      return t ? this.send(res, 200, this.row(t)) : this.err(res, 404, "not_found", "not found");
    }
    if ((m = path.match(/^\/rule-templates\/(\d+)\/versions$/)) && method === "POST") {
      const base = this.templates.find((x) => x.id === Number(m![1]))!;
      const version = Math.max(...this.templates.filter((t) => t.template_key === base.template_key).map((t) => t.version)) + 1;
      const t: Tpl = { ...base, id: this.nextId++, version, name: json.name, schema_json: json.schema_json, published: false, approved: false };
      this.templates.push(t);
      return this.send(res, 200, this.row(t));
    }
    if ((m = path.match(/^\/rule-templates\/(\d+)\/publish$/)) && method === "POST") {
      const t = this.templates.find((x) => x.id === Number(m![1]))!;
      t.published = true; // published by the key: not approved for live
      return this.send(res, 200, this.row(t));
    }
    if (method === "GET" && path === "/python-modules") {
      const items = [{ name: "hotel_helpers", description: "Hotel data", latest_version: "2", version_count: 2, used_by_count: 1, functions: [{ name: "normalize_phone", params: [{ name: "default_country", default: "PT" }], doc: "Phone number in E.164. ".repeat(30) }] }];
      return this.send(res, 200, { items, total: 1, limit: Number(q.get("limit")), offset: Number(q.get("offset")) });
    }
    if (method === "POST" && path === "/dry-run") {
      return this.send(res, 200, {
        engine: "transform-worker",
        python_evaluated: true,
        truncated: false,
        warnings: [],
        rows: json.rows.map((r: unknown, index: number) => ({ index, input: r, preprocessed: r, steps: [{ step: "main", method: "POST", url: "https://example.test/v1", headers: { a: 1 }, payload: r, placeholders: [], errors: [], traces: [{ location: "email", error: "bad email" }] }] })),
        previews: ["old shape"]
      });
    }
    if (method === "POST" && path === "/files") {
      const filename = /filename="([^"]+)"/.exec(raw)?.[1];
      return this.send(res, 200, { source_id: 7, source_ref: { type: "minio", source_id: 7, bucket: "migration", key: "uploads/1/ab/abc", size: raw.length, sha256: "abc", filename } });
    }
    if (method === "POST" && path === "/preflight") {
      this.preflightPolls = 0;
      return this.send(res, 200, { id: 31, status: "pending", rule_template_id: json.rule_template_id, source_id: json.source_ref.source_id });
    }
    if (method === "GET" && path === "/preflight/31") {
      this.preflightPolls += 1;
      if (this.preflightPolls < 2) return this.send(res, 200, { id: 31, status: "running" });
      const issues = Array.from({ length: 45 }, (_, i) => ({ kind: "type_mismatch", severity: "error", row: i + 1, field: "age", message: "not an integer", internal: "x" }));
      return this.send(res, 200, { id: 31, status: "completed", summary: { verdict: "failed", records: 45, errors: 45, warnings: 0, issues, issue_counts: { type_mismatch: 45 } } });
    }
    if (method === "POST" && path === "/jobs") {
      const t = this.templates.find((x) => x.id === json.rule_template_id);
      if (!t?.published) return this.err(res, 400, "bad_request", "template is not published");
      if (json.execution_mode === "standard" && !t.approved) {
        return this.err(res, 403, "forbidden", "forbidden: an API key may start a live (standard) job only on a template version a person published or activated");
      }
      const job = { id: this.nextId++, status: "pending", execution_mode: json.execution_mode, rule_template_id: t.id, rule_template_version: t.version, totals_json: { total: 2, processed: 0 }, source_ref: json.source_ref, created_at: "2026-11-02T00:00:00Z" };
      this.jobs.set(job.id, job);
      return this.send(res, 200, job);
    }
    if (method === "GET" && path === "/jobs") {
      const items = [...this.jobs.values()];
      return this.send(res, 200, { items, total: items.length, page: Number(q.get("page")), page_size: Number(q.get("page_size")), counts: { all: items.length } });
    }
    if ((m = path.match(/^\/jobs\/(\d+)$/)) && method === "GET") {
      const j = this.jobs.get(Number(m[1]));
      return j ? this.send(res, 200, { ...j, progress: { eta_seconds: 30, eta_status: "available", internal: "x" } }) : this.err(res, 404, "not_found", "not found");
    }
    if ((m = path.match(/^\/jobs\/(\d+)\/progress$/)) && method === "GET") {
      return this.send(res, 200, { processed: 5, expected: 10, failed: 1, rate_rps: 2.5, eta_seconds: 2, series: Array.from({ length: 60 }, (_, i) => ({ at: i, rps: 1 })), capacity: [{ destination: "example.test", limit_rps: 50, used_rps: 2, used_pct: 4, jobs: [] }] });
    }
    if ((m = path.match(/^\/jobs\/(\d+)\/(pause|resume|cancel)$/)) && method === "POST") {
      const j = this.jobs.get(Number(m[1]));
      if (!j) return this.err(res, 404, "not_found", "not found");
      if (m[2] === "resume" && j.status !== "paused") return this.err(res, 409, "conflict", "the job is not paused");
      j.status = { pause: "paused", resume: "running", cancel: "cancelled" }[m[2]]!;
      return this.send(res, 200, j);
    }
    if (method === "GET" && path === "/batches") {
      const limit = Number(q.get("limit"));
      const cursor = Number(q.get("cursor") ?? 1e9);
      const all = [5, 4, 3, 2, 1].map((id) => ({ id, batch_key: `pkg-${id}`, status: "succeeded", source_ref: { filename: `pkg-${id}.tar.gz` }, manifest_json: { big: "x".repeat(5000) } }));
      return this.send(res, 200, { items: all.filter((b) => b.id < cursor).slice(0, limit) });
    }
    if (method === "GET" && path === "/schedules") {
      return this.send(res, 200, { items: [{ id: 2, name: "Nightly guests", enabled: true, rule_template_id: 1, rule_template_version: 1, connector_id: 3, spec_json: { cron: "0 2 * * *" } }] });
    }
    if (method === "POST" && path === "/schedules/2/trigger") return this.send(res, 200, { id: 2, triggered: true });
    if (method === "POST" && path === "/mapping-suggestions") {
      // An LLM draft that is not valid: no preprocess.
      return this.send(res, 200, { template: { id: "rt_llm", version: 1, name: "LLM", source: { type: "csv" }, mapping: { payload: {} }, destination: { type: "http", method: "POST", url: "https://x.test" } }, model: "test-model", redacted: true });
    }
    if (method === "GET" && path === "/exceptions") {
      const items = [{ job_id: 9, row_index: 0, kind: "failed", state: "open", last_error: "HTTP 500 ".repeat(200), row_json: { secretish: "ignored" } }];
      return this.send(res, 200, { items, next_cursor: q.get("cursor") ? null : "9:0", counts: { open: { failed: 1 } } });
    }
    return this.err(res, 404, "not_found", `stub has no ${method} ${path}`);
  }
}

// ---------------------------------------------------------------------------

let stub: StubApi;
let client: Client;

function parse(r: unknown): any {
  const res = r as { content: { type: string; text: string }[]; isError?: boolean };
  return { ...JSON.parse(res.content[0].text), _isError: res.isError === true };
}

async function call(name: string, args: Record<string, unknown> = {}) {
  return parse(await client.callTool({ name, arguments: args }));
}

before(async () => {
  stub = new StubApi();
  await stub.start();
  const server = createMcpServer({ api: new ApiClient({ baseUrl: stub.url, apiKey: KEY }), allowLive: true, maxUploadBytes: 1 << 20, pollIntervalMs: 5 });
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await server.connect(serverSide);
  client = new Client({ name: "test-agent", version: "1.0.0" });
  await client.connect(clientSide);
});

after(async () => {
  await client?.close();
  await stub?.stop();
});

test("tools/list exposes every tool with a strict JSON input schema", async () => {
  const { tools } = await client.listTools();
  assert.deepEqual(tools.map((t) => t.name).sort(), [...TOOL_NAMES].sort());
  for (const t of tools) {
    assert.equal(t.inputSchema.type, "object", t.name);
    assert.equal((t.inputSchema as { additionalProperties?: unknown }).additionalProperties, false, `${t.name} is strict`);
  }
  const start = tools.find((t) => t.name === "start_job")!;
  const props = start.inputSchema.properties as Record<string, { enum?: string[] }>;
  assert.deepEqual(props.execution_mode.enum, ["test", "live"]);
  assert.equal(tools.find((t) => t.name === "cancel_job")!.annotations?.destructiveHint, true);
});

test("the SDK rejects unknown arguments before the tool runs", async () => {
  const before = stub.seen.length;
  const r = await client.callTool({ name: "get_template", arguments: { id: 1, sneaky: true } });
  assert.equal(r.isError, true);
  assert.equal(stub.seen.length, before, "no API call");
});

test("whoami and template listing are compact", async () => {
  const me = await call("whoami");
  assert.equal(me.service_account, "agent");
  assert.equal(me.role, "editor");
  const list = await call("list_templates", { page_size: 5 });
  assert.equal(list.total, 1);
  assert.equal(list.items[0].template_key, "rt_seed");
  assert.equal(list.items[0].schema_json, undefined, "no template JSON in a list");
  assert.equal(list.items[0].destination, golden.destination.url);
  const one = await call("get_template", { id: 1 });
  assert.equal(one.validation.valid, true);
  assert.deepEqual(one.schema_json, golden);
});

test("create_template validates, is idempotent and versions changed JSON", async () => {
  const before = stub.count("POST", /^\/rule-templates/);
  const invalid = await call("create_template", { template: { ...golden, preprocess: undefined, id: "rt_new" } });
  assert.equal(invalid._isError, true);
  assert.equal(invalid.error.code, "template_invalid");
  assert.equal(stub.count("POST", /^\/rule-templates/), before, "an invalid template is never sent");

  const tpl = { ...golden, id: "rt_agent", name: "Agent template" };
  const first = await call("create_template", { template: tpl });
  assert.equal(first.outcome, "created");
  assert.equal(first.template.template_key, "rt_agent");
  const reordered = Object.fromEntries(Object.entries(tpl).reverse());
  const again = await call("create_template", { template: reordered });
  assert.equal(again.outcome, "unchanged", "same JSON in another key order is the same version");
  assert.equal(again.template.id, first.template.id);
  assert.equal(stub.count("POST", /^\/rule-templates$/), 1);

  const changed = await call("create_template", { template: { ...tpl, name: "Agent template v2" } });
  assert.equal(changed.outcome, "new_version");
  assert.equal(changed.template.version, 2);
  assert.equal(stub.count("POST", /^\/rule-templates\/\d+\/versions$/), 1);
});

test("publish_template re-validates and is idempotent", async () => {
  const draft = stub.templates.find((t) => t.template_key === "rt_agent" && t.version === 2)!;
  const p1 = await call("publish_template", { id: draft.id });
  assert.equal(p1.outcome, "published");
  assert.match(p1.note, /person/);
  const p2 = await call("publish_template", { id: draft.id });
  assert.equal(p2.outcome, "already_published");
  assert.equal(stub.count("POST", new RegExp(`^/rule-templates/${draft.id}/publish$`)), 1);

  // A stored version whose JSON no longer validates is not published.
  const broken = { ...draft, id: 999, version: 3, published: false, schema_json: { id: "rt_agent" } };
  stub.templates.push(broken);
  const p3 = await call("publish_template", { id: 999 });
  assert.equal(p3.error.code, "template_invalid");
  assert.equal(stub.count("POST", /^\/rule-templates\/999\/publish$/), 0);
});

test("dry_run_template validates first and returns compact rows", async () => {
  const r = await call("dry_run_template", { template_id: 1, rows: [{ email: "a@x.test" }, { email: "b@x.test" }] });
  assert.equal(r.engine, "transform-worker");
  assert.equal(r.rows.length, 2);
  assert.deepEqual(r.rows[0].steps[0].payload, { email: "a@x.test" });
  assert.equal(r.rows[0].steps[0].headers, undefined, "headers are dropped");
  assert.deepEqual(r.rows[0].steps[0].trace_errors, [{ location: "email", error: "bad email" }]);
  assert.equal(r.previews, undefined);
  const sent = stub.seen.filter((s) => s.path === "/dry-run").pop()!;
  assert.deepEqual((sent.body as { template: unknown }).template, golden);

  const before = stub.count("POST", /^\/dry-run$/);
  const bad = await call("dry_run_template", { template: { id: "x", version: 1 }, rows: [{}] });
  assert.equal(bad.error.code, "template_invalid");
  assert.equal(stub.count("POST", /^\/dry-run$/), before, "unvalidated JSON is never executed");
});

test("preflight_file uploads, waits for the result and pages issues", async () => {
  const r = await call("preflight_file", { template_id: 1, file: { filename: "guests.csv", content: "email,age\na@x.test,x\n" }, wait_seconds: 5, issues_page_size: 10 });
  assert.equal(r.done, true);
  assert.equal(r.summary.verdict, "failed");
  assert.equal(r.issues.items.length, 10);
  assert.equal(r.issues.total, 45);
  assert.equal(r.issues.has_more, true);
  assert.equal(r.issues.items[0].internal, undefined);
  const page5 = await call("get_preflight", { id: 31, issues_page: 5, issues_page_size: 10 });
  assert.equal(page5.issues.items.length, 5);
  assert.equal(page5.issues.has_more, false);
});

test("jobs: test runs start, live needs a person-approved version, control and progress", async () => {
  const test1 = await call("start_job", { template_id: 1, execution_mode: "test", file: { filename: "c.csv", content: "email\na@x.test\n" }, limit_records: 1 });
  assert.equal(test1.job.execution_mode, "test");
  assert.equal(test1.source_id, 7);
  const sent = stub.seen.filter((s) => s.method === "POST" && s.path === "/jobs").pop()!.body as Record<string, unknown>;
  assert.deepEqual(sent, { rule_template_id: 1, source_ref: { source_id: 7 }, execution_mode: "test", limit_records: 1 });

  const jobsBefore = stub.count("POST", /^\/jobs$/);
  const unconfirmed = await call("start_job", { template_id: 1, execution_mode: "live", source_id: 7 });
  assert.equal(unconfirmed.error.code, "invalid_input");
  assert.equal(stub.count("POST", /^\/jobs$/), jobsBefore, "refused before the API");

  const agentPublished = stub.templates.find((t) => t.template_key === "rt_agent" && t.published)!;
  const refused = await call("start_job", { template_id: agentPublished.id, execution_mode: "live", source_id: 7, confirm_live: true });
  assert.equal(refused._isError, true);
  assert.equal(refused.error.status, 403);
  assert.match(refused.error.message, /person/);

  const live = await call("start_job", { template_id: 1, execution_mode: "live", source_id: 7, confirm_live: true });
  assert.equal(live.job.execution_mode, "standard");
  const jobId = live.job.id;

  const progress = await call("get_job_progress", { job_id: jobId });
  assert.equal(progress.job.id, jobId);
  assert.equal(progress.progress.processed, 5);
  assert.equal(progress.progress.recent_rate.length, 10, "series trimmed to the last 10 points");
  assert.deepEqual(Object.keys(progress.progress.capacity[0]).sort(), ["destination", "limit_rps", "used_pct", "used_rps"]);
  assert.equal(progress.sla.internal, undefined);

  assert.equal((await call("pause_job", { job_id: jobId })).job.status, "paused");
  assert.equal((await call("resume_job", { job_id: jobId })).job.status, "running");
  const conflict = await call("resume_job", { job_id: jobId });
  assert.equal(conflict.error.status, 409);
  assert.equal((await call("cancel_job", { job_id: jobId })).job.status, "cancelled");

  const list = await call("list_jobs", { page_size: 2 });
  assert.equal(list.items.length, 2);
  assert.equal(list.total, 2);
  assert.equal(list.items[0].source_ref, undefined, "compact job rows");
});

test("packages, schedules, python modules, mapping suggestions and exceptions", async () => {
  const p1 = await call("list_packages", { page_size: 2 });
  assert.deepEqual(p1.items.map((b: { id: number }) => b.id), [5, 4]);
  assert.equal(p1.next_cursor, "4");
  assert.equal(p1.items[0].manifest_json, undefined);
  assert.equal(p1.items[0].filename, "pkg-5.tar.gz");
  const p2 = await call("list_packages", { page_size: 2, cursor: Number(p1.next_cursor) });
  assert.deepEqual(p2.items.map((b: { id: number }) => b.id), [3, 2]);

  const s = await call("list_schedules");
  assert.equal(s.items[0].name, "Nightly guests");
  assert.equal(s.items[0].spec_json, undefined);
  assert.equal((await call("trigger_schedule", { schedule_id: 2 })).triggered, true);

  const mods = await call("list_python_modules", { page_size: 5 });
  assert.equal(mods.items[0].functions[0].name, "normalize_phone");
  assert.ok(mods.items[0].functions[0].doc.length < 300, "docstrings are truncated");
  assert.ok(stub.seen.some((x) => x.path.startsWith("/python-modules?limit=5&offset=0")));

  const draft = await call("suggest_mapping", { columns: ["email"], sample_rows: [{ email: "a@x.test" }] });
  assert.equal(draft.saved, false);
  assert.equal(draft.validation.valid, false, "the LLM draft is checked against packages/rule-schema");
  assert.ok(draft.validation.issues.some((i: { message: string }) => /preprocess/.test(i.message)));
  const sentSuggest = stub.seen.filter((x) => x.path === "/mapping-suggestions").pop()!.body as { columns: unknown };
  assert.deepEqual(sentSuggest.columns, [{ name: "email" }]);

  const ex = await call("list_exceptions", { page_size: 1 });
  assert.equal(ex.next_cursor, "9:0");
  assert.equal(ex.items[0].row_json, undefined, "record contents are not returned");
  assert.ok(ex.items[0].last_error.length < 600, "errors are truncated");
  const ex2 = await call("list_exceptions", { cursor: ex.next_cursor });
  assert.equal(ex2.has_more, false);
});

test("API errors come back as compact tool errors", async () => {
  const r = await call("get_template", { id: 424242 });
  assert.equal(r._isError, true);
  assert.equal(r.error.status, 404);
  assert.equal(r.error.code, "not_found");
});

// ---------------------------------------------------------------------------
// Streamable HTTP and stdio
// ---------------------------------------------------------------------------

test("streamable HTTP host: authenticated callers only, pass-through key", async () => {
  const host = await startHttpHost({
    host: "127.0.0.1",
    port: 0,
    apiBaseUrl: stub.url,
    apiKey: KEY,
    hostToken: "host-token-for-tests",
    context: { allowLive: false, maxUploadBytes: 1 << 20, pollIntervalMs: 5 },
    log: () => {}
  });
  const base = `http://127.0.0.1:${(host.address() as AddressInfo).port}`;
  try {
    assert.equal((await fetch(`${base}/healthz`)).status, 200);
    const anon = await fetch(`${base}/mcp`, { method: "POST", headers: { "content-type": "application/json", accept: "application/json, text/event-stream" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }) });
    assert.equal(anon.status, 401);
    assert.equal((await fetch(`${base}/mcp`)).status, 405);

    for (const bearer of [KEY, "host-token-for-tests"]) {
      const http = new Client({ name: "http-agent", version: "1.0.0" });
      await http.connect(new StreamableHTTPClientTransport(new URL(`${base}/mcp`), { requestInit: { headers: { authorization: `Bearer ${bearer}` } } }));
      const { tools } = await http.listTools();
      assert.equal(tools.length, TOOL_NAMES.length);
      const me = parse(await http.callTool({ name: "whoami", arguments: {} }));
      assert.equal(me.service_account, "agent");
      // allowLive=false on this host.
      const live = parse(await http.callTool({ name: "start_job", arguments: { template_id: 1, execution_mode: "live", source_id: 7, confirm_live: true } }));
      assert.match(live.error.message, /MIGRATION_MCP_ALLOW_LIVE/);
      await http.close();
    }

    // A key the API does not know is refused by the API, not the host.
    const other = new Client({ name: "x", version: "1" });
    await other.connect(new StreamableHTTPClientTransport(new URL(`${base}/mcp`), { requestInit: { headers: { authorization: `Bearer mpk_unknown000_${"z".repeat(40)}` } } }));
    const r = parse(await other.callTool({ name: "whoami", arguments: {} }));
    assert.equal(r.error.status, 401);
    await other.close();
  } finally {
    await new Promise<void>((r) => host.close(() => r()));
  }
});

test("stdio: the built binary serves tools to an MCP client", async () => {
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [resolve(here, "../src/index.js")],
    env: { ...process.env, MIGRATION_API_URL: stub.url, MIGRATION_API_KEY: KEY } as Record<string, string>,
    stderr: "pipe"
  });
  const stdio = new Client({ name: "stdio-agent", version: "1.0.0" });
  await stdio.connect(transport);
  try {
    const { tools } = await stdio.listTools();
    assert.equal(tools.length, TOOL_NAMES.length);
    const me = parse(await stdio.callTool({ name: "whoami", arguments: {} }));
    assert.equal(me.kind, "service");
  } finally {
    await stdio.close();
  }
});

test("stdio: refuses to start without a service-account key", async () => {
  const { spawnSync } = await import("node:child_process");
  const r = spawnSync(process.execPath, [resolve(here, "../src/index.js")], { env: { PATH: process.env.PATH ?? "" }, encoding: "utf8", timeout: 10_000 });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /MIGRATION_API_KEY is required/);
  const jwt = spawnSync(process.execPath, [resolve(here, "../src/index.js")], { env: { PATH: process.env.PATH ?? "", MIGRATION_API_KEY: "eyJ.jwt.token" }, encoding: "utf8", timeout: 10_000 });
  assert.equal(jwt.status, 1);
  assert.match(jwt.stderr, /mpk_/);
});
