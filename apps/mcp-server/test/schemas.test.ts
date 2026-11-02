/**
 * Unit tests: every tool's input schema (strict, with its refinements),
 * template validation against packages/rule-schema, and the run wrapper
 * refusing invalid input before any API call.
 */
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { ApiClient } from "../src/api.js";
import { keyForRequest } from "../src/http.js";
import { runTool } from "../src/server.js";
import { TOOLS, TOOL_NAMES, baseObject, findTool, type ToolContext } from "../src/tools.js";
import { canonicalJson, validateTemplate } from "../src/validate.js";

const here = dirname(fileURLToPath(import.meta.url));
/** Repo root, from dist/apps/mcp-server/test. */
const repo = resolve(here, "../../../../../..");
const golden = JSON.parse(readFileSync(resolve(repo, "packages/rule-schema/fixtures/golden.json"), "utf8"));
const goldenSteps = JSON.parse(readFileSync(resolve(repo, "packages/rule-schema/fixtures/golden_steps.json"), "utf8"));

/** One valid input per tool; a new tool must add one here. */
const VALID: Record<string, Record<string, unknown>> = {
  whoami: {},
  list_templates: { published: true, page: 1, page_size: 10 },
  get_template: { id: 4 },
  validate_template: { template: golden },
  create_template: { template: golden },
  publish_template: { id: 4 },
  list_python_modules: { query: "phone" },
  dry_run_template: { template_id: 4, rows: [{ email: "a@x.test" }] },
  upload_file: { file: { filename: "c.csv", content: "email\na@x.test\n" } },
  preflight_file: { template_id: 4, source_id: 7 },
  get_preflight: { id: 3 },
  start_job: { template_id: 4, source_id: 7, execution_mode: "test" },
  pause_job: { job_id: 1 },
  resume_job: { job_id: 1 },
  cancel_job: { job_id: 1 },
  get_job_progress: { job_id: 1 },
  list_jobs: { status: "running" },
  list_packages: { page_size: 5 },
  list_schedules: {},
  trigger_schedule: { schedule_id: 2 },
  suggest_mapping: { columns: ["email", { name: "age", type: "integer" }], sample_rows: [{ email: "a@x.test", age: 3 }] },
  list_exceptions: { job_id: 1, cursor: "12:4" }
};

function rejects(tool: string, input: unknown, why: string) {
  const t = findTool(tool)!;
  assert.equal(t.input.safeParse(input).success, false, `${tool} should reject: ${why}`);
}

test("every tool has a sample input, a strict object schema and a description", () => {
  assert.deepEqual([...TOOL_NAMES].sort(), Object.keys(VALID).sort());
  assert.equal(new Set(TOOL_NAMES).size, TOOL_NAMES.length, "tool names are unique");
  for (const t of TOOLS) {
    assert.match(t.name, /^[a-z][a-z_]{2,40}$/);
    assert.ok(t.description.length > 20, `${t.name} has a description`);
    assert.equal(baseObject(t.input)._def.unknownKeys, "strict", `${t.name} rejects unknown keys`);
    const ok = t.input.safeParse(VALID[t.name]);
    assert.ok(ok.success, `${t.name} accepts its sample: ${ok.success ? "" : JSON.stringify(ok.error.issues)}`);
    rejects(t.name, { ...VALID[t.name], unexpected: 1 }, "unknown key");
  }
});

test("the brief's tool set is all present", () => {
  for (const name of [
    "list_templates",
    "get_template",
    "create_template",
    "publish_template",
    "list_python_modules",
    "dry_run_template",
    "preflight_file",
    "upload_file",
    "start_job",
    "pause_job",
    "resume_job",
    "cancel_job",
    "get_job_progress",
    "list_packages",
    "trigger_schedule",
    "suggest_mapping",
    "list_exceptions"
  ]) {
    assert.ok(findTool(name), name);
  }
});

test("read-only tools say so and cancel is marked destructive", () => {
  for (const name of ["whoami", "list_templates", "get_template", "list_jobs", "get_job_progress", "list_exceptions", "list_packages"]) {
    assert.equal(findTool(name)!.annotations.readOnlyHint, true, name);
  }
  assert.equal(findTool("cancel_job")!.annotations.destructiveHint, true);
  assert.notEqual(findTool("start_job")!.annotations.readOnlyHint, true);
});

test("ids, pages and cursors are bounded", () => {
  rejects("get_template", { id: 0 }, "zero id");
  rejects("get_template", { id: -3 }, "negative id");
  rejects("get_template", { id: 1.5 }, "fractional id");
  rejects("get_template", { id: "4" }, "string id");
  rejects("list_templates", { page_size: 101 }, "page size above 100");
  rejects("list_templates", { page: 0 }, "page 0");
  rejects("list_templates", { template_key: "bad key!" }, "template key pattern");
  rejects("list_exceptions", { cursor: "12" }, "cursor without row");
  rejects("list_exceptions", { kind: "everything" }, "unknown kind");
  rejects("list_jobs", { status: "done" }, "unknown status");
  rejects("list_packages", { status: "archived" }, "unknown batch status");
});

test("start_job needs one source and an explicit confirmation for live", () => {
  rejects("start_job", { template_id: 4, execution_mode: "test" }, "no source");
  rejects(
    "start_job",
    { template_id: 4, execution_mode: "test", source_id: 7, file: { filename: "a.csv", content: "x" } },
    "two sources"
  );
  rejects("start_job", { template_id: 4, source_id: 7, execution_mode: "live" }, "live without confirm_live");
  rejects("start_job", { template_id: 4, source_id: 7, execution_mode: "live", confirm_live: false }, "confirm_live false");
  rejects("start_job", { template_id: 4, source_id: 7, execution_mode: "standard" }, "API mode names are not tool modes");
  rejects("start_job", { template_id: 4, source_id: 7, execution_mode: "test", limit_records: 10_001 }, "limit above 10,000");
  assert.ok(findTool("start_job")!.input.safeParse({ template_id: 4, source_id: 7, execution_mode: "live", confirm_live: true }).success);
});

test("file inputs: one content source, known extensions", () => {
  rejects("upload_file", { file: { filename: "a.exe", content: "x" } }, "extension");
  rejects("upload_file", { file: { filename: "../a.csv", content: "x" } }, "path in the name");
  rejects("upload_file", { file: { filename: "a.csv" } }, "no content");
  rejects("upload_file", { file: { filename: "a.csv", content: "x", content_base64: "eA==" } }, "two contents");
  rejects("upload_file", { file: { filename: "a.csv", content_base64: "not base64!" } }, "bad base64");
  assert.ok(findTool("upload_file")!.input.safeParse({ file: { filename: "pkg.tar.gz", content_base64: "H4sI" } }).success);
});

test("dry_run_template takes exactly one template and at most 20 rows", () => {
  rejects("dry_run_template", { rows: [{}] }, "no template");
  rejects("dry_run_template", { template_id: 4, template: golden, rows: [{}] }, "both");
  rejects("dry_run_template", { template_id: 4, rows: [] }, "no rows");
  rejects("dry_run_template", { template_id: 4, rows: Array.from({ length: 21 }, () => ({})) }, "21 rows");
  rejects("dry_run_template", { template_id: 4, rows: ["a,b"] }, "rows must be objects");
});

test("suggest_mapping limits sample rows and columns", () => {
  rejects("suggest_mapping", { columns: [], sample_rows: [] }, "no columns");
  rejects("suggest_mapping", { columns: ["a"], sample_rows: Array.from({ length: 21 }, () => ({})) }, "21 rows");
  rejects("suggest_mapping", { columns: [{ name: "a", type: "string", extra: 1 }], sample_rows: [] }, "strict column objects");
});

test("validateTemplate accepts the golden templates and rejects invalid ones", () => {
  assert.deepEqual(validateTemplate(golden), { valid: true, issues: [] });
  assert.equal(validateTemplate(goldenSteps).valid, true);

  const noPreprocess = { ...golden };
  delete (noPreprocess as Record<string, unknown>).preprocess;
  const r1 = validateTemplate(noPreprocess);
  assert.equal(r1.valid, false);
  assert.ok(r1.issues.some((i) => i.source === "json-schema" && /preprocess/.test(i.message)), JSON.stringify(r1.issues));

  const both = { ...golden, steps: goldenSteps.steps };
  assert.equal(validateTemplate(both).valid, false, "mapping+destination and steps together");

  const extra = { ...golden, run_this: "rm -rf /" };
  const r3 = validateTemplate(extra);
  assert.equal(r3.valid, false);
  assert.ok(r3.issues.some((i) => /additional/.test(i.message) && /run_this/.test(i.message)));

  const oauth = structuredClone(golden);
  oauth.destination.auth = { type: "oauth2_client", secretRef: "crm.secret" };
  const r4 = validateTemplate(oauth);
  assert.equal(r4.valid, false);
  assert.ok(r4.issues.some((i) => i.source === "rule-schema" && /tokenUrl/.test(i.path)), JSON.stringify(r4.issues));

  for (const bad of [null, [], "template", 3]) assert.equal(validateTemplate(bad).valid, false);
});

test("canonicalJson ignores key order but not values", () => {
  assert.equal(canonicalJson({ a: 1, b: { c: [1, { d: 2, e: 3 }] } }), canonicalJson({ b: { c: [1, { e: 3, d: 2 }] }, a: 1 }));
  assert.notEqual(canonicalJson({ a: [1, 2] }), canonicalJson({ a: [2, 1] }));
  assert.notEqual(canonicalJson({ a: 1 }), canonicalJson({ a: "1" }));
});

function noApiContext(): ToolContext & { calls: number } {
  const ctx = {
    calls: 0,
    api: new ApiClient({
      baseUrl: "http://api.invalid",
      apiKey: "mpk_test000000_" + "x".repeat(40),
      fetchImpl: (async () => {
        ctx.calls += 1;
        throw new Error("the API must not be called");
      }) as typeof fetch
    }),
    allowLive: true,
    maxUploadBytes: 1024,
    pollIntervalMs: 1
  };
  return ctx;
}

test("runTool refuses invalid input and invalid templates before calling the API", async () => {
  const ctx = noApiContext();
  const bad = await runTool(findTool("start_job")!, { template_id: 4, source_id: 7, execution_mode: "live" }, ctx);
  assert.equal(bad.isError, true);
  const body = JSON.parse((bad.content[0] as { text: string }).text);
  assert.equal(body.error.code, "invalid_input");
  assert.ok(body.error.issues.some((i: { path: string }) => i.path === "confirm_live"));

  const invalidTemplate = await runTool(findTool("create_template")!, { template: { id: "x", name: "x" } }, ctx);
  assert.equal(invalidTemplate.isError, true);
  assert.equal(JSON.parse((invalidTemplate.content[0] as { text: string }).text).error.code, "template_invalid");

  const dry = await runTool(findTool("dry_run_template")!, { template: { id: "x" }, rows: [{}] }, ctx);
  assert.equal(JSON.parse((dry.content[0] as { text: string }).text).error.code, "template_invalid");

  const tooBig = await runTool(findTool("upload_file")!, { file: { filename: "a.csv", content: "x".repeat(2048) } }, ctx);
  assert.match(JSON.parse((tooBig.content[0] as { text: string }).text).error.message, /at most 1024/);

  const pathRefused = await runTool(findTool("upload_file")!, { file: { filename: "a.csv", path: "/etc/passwd" } }, ctx);
  assert.match(JSON.parse((pathRefused.content[0] as { text: string }).text).error.message, /disabled/);

  const ok = await runTool(findTool("validate_template")!, { template: golden }, ctx);
  assert.equal(JSON.parse((ok.content[0] as { text: string }).text).valid, true);
  assert.equal(ctx.calls, 0, "no API call was made");
});

test("live jobs can be switched off by the operator", async () => {
  const ctx = { ...noApiContext(), allowLive: false };
  const r = await runTool(findTool("start_job")!, { template_id: 4, source_id: 7, execution_mode: "live", confirm_live: true }, ctx);
  assert.match(JSON.parse((r.content[0] as { text: string }).text).error.message, /MIGRATION_MCP_ALLOW_LIVE/);
});

test("the HTTP host authenticates every caller", () => {
  const key = "mpk_abcdefghij_" + "k".repeat(40);
  const opts = { apiKey: "mpk_server0000_" + "s".repeat(40), hostToken: "shared-token-123" };
  assert.equal(keyForRequest(undefined, opts), null);
  assert.equal(keyForRequest("Basic abc", opts), null);
  assert.equal(keyForRequest("Bearer wrong-token", opts), null);
  assert.equal(keyForRequest(`Bearer ${key}`, opts), key, "pass-through key");
  assert.equal(keyForRequest("Bearer shared-token-123", opts), opts.apiKey, "host token uses the server key");
  assert.equal(keyForRequest("Bearer shared-token-123", { apiKey: opts.apiKey }), null, "no token configured");
});

test("the API client only accepts service-account keys", () => {
  assert.throws(() => new ApiClient({ baseUrl: "http://x", apiKey: "eyJhbGciOiJSUzI1NiJ9.jwt" }), /mpk_/);
});
