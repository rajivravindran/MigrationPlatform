/**
 * The tool catalogue. Each tool has a strict Zod input schema (unknown
 * keys rejected) that is checked before the handler runs, so no input
 * reaches the API unvalidated; template JSON is additionally validated
 * against packages/rule-schema (see validate.ts). Results are compact and
 * paginated (see compact.ts).
 */
import { readFile, realpath, stat } from "node:fs/promises";
import { basename, isAbsolute, resolve, sep } from "node:path";

import { z } from "zod";

import { ApiClient, ApiError } from "./api.js";
import {
  MAX_PAGE_SIZE,
  clampPage,
  compactException,
  compactJob,
  compactTemplate,
  pageArray,
  pageFromApi,
  pick,
  truncate
} from "./compact.js";
import { MAX_ISSUES, assertValidTemplate, canonicalJson, validateTemplate } from "./validate.js";

export type ToolContext = {
  api: ApiClient;
  /** False when the operator disabled live jobs (MIGRATION_MCP_ALLOW_LIVE=false). */
  allowLive: boolean;
  /** Largest file upload_file / start_job accept, in bytes. */
  maxUploadBytes: number;
  /** Directory `file.path` may read from; unset = local paths refused. */
  uploadDir?: string;
  /** Delay between preflight status polls. */
  pollIntervalMs: number;
};

export type ToolAnnotations = {
  readOnlyHint?: boolean;
  destructiveHint?: boolean;
  idempotentHint?: boolean;
  openWorldHint?: boolean;
};

export type ToolDef = {
  name: string;
  title: string;
  description: string;
  /** The full input schema: a strict object, possibly with refinements. */
  input: z.ZodTypeAny;
  annotations: ToolAnnotations;
  /** Receives input already parsed by `input`. */
  run: (args: any, ctx: ToolContext) => Promise<unknown>;
};

/** The strict object under any refinements, for the tool listing. */
export function baseObject(schema: z.ZodTypeAny): z.ZodObject<z.ZodRawShape> {
  let s: z.ZodTypeAny = schema;
  while (s instanceof z.ZodEffects) s = s.innerType();
  if (!(s instanceof z.ZodObject)) throw new Error("tool input schemas must be objects");
  return s;
}

/** Defines a tool with its input type inferred from the schema. */
function tool<S extends z.ZodTypeAny>(def: {
  name: string;
  title: string;
  description: string;
  input: S;
  annotations: ToolAnnotations;
  run: (args: z.infer<S>, ctx: ToolContext) => Promise<unknown>;
}): ToolDef {
  return def as unknown as ToolDef;
}

// ---------------------------------------------------------------------------
// Shared input pieces
// ---------------------------------------------------------------------------

const id = z.number().int().positive().max(Number.MAX_SAFE_INTEGER);
const page = z.number().int().min(1).max(100_000).optional().describe("1-based page (default 1)");
const pageSize = z.number().int().min(1).max(MAX_PAGE_SIZE).optional().describe(`Items per page (default 20, at most ${MAX_PAGE_SIZE})`);
const templateKey = z.string().regex(/^[A-Za-z0-9_.-]{1,128}$/, "letters, digits, '_', '.' or '-' (1-128)");
const jsonObject = z.record(z.unknown());
const shortText = (max: number) => z.string().trim().min(1).max(max);
/** Same file kinds the API accepts on upload (see sources::format_from_filename). */
const FILE_NAME = /^[^/\\\u0000]{1,255}\.(csv|tsv|txt|json|jsonl|ndjson|xml|tar\.gz|tgz|zip)$/i;

const fileInput = z
  .object({
    filename: z.string().regex(FILE_NAME, "a file name ending in .csv, .tsv, .txt, .json, .jsonl, .ndjson, .xml, .tar.gz, .tgz or .zip"),
    content: z.string().optional().describe("File content as UTF-8 text (CSV, JSON, XML)"),
    content_base64: z.string().regex(/^[A-Za-z0-9+/=\s]*$/, "base64").optional().describe("File content as base64 (archives, other encodings)"),
    path: z.string().min(1).max(1024).optional().describe("A file inside the server's MIGRATION_MCP_UPLOAD_DIR (only when the operator set it)")
  })
  .strict()
  .refine((f) => [f.content, f.content_base64, f.path].filter((v) => v !== undefined).length === 1, {
    message: "give exactly one of content, content_base64 or path"
  });
type FileInput = z.infer<typeof fileInput>;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

type TemplateRow = Record<string, unknown> & { id: number; template_key: string; version: number; name: string; published: boolean; schema_json: unknown };

async function getTemplateRow(api: ApiClient, templateId: number): Promise<TemplateRow> {
  return api.get<TemplateRow>(`/rule-templates/${templateId}`);
}

function issuesSummary(template: unknown) {
  const r = validateTemplate(template);
  return { valid: r.valid, issue_count: r.issues.length, issues: r.issues.slice(0, MAX_ISSUES) };
}

async function readFileInput(f: FileInput, ctx: ToolContext): Promise<{ filename: string; bytes: Uint8Array }> {
  let bytes: Uint8Array;
  if (f.content !== undefined) {
    bytes = new TextEncoder().encode(f.content);
  } else if (f.content_base64 !== undefined) {
    bytes = Buffer.from(f.content_base64.replace(/\s+/g, ""), "base64");
  } else {
    if (!ctx.uploadDir) {
      throw new Error("local file paths are disabled on this server; send content or content_base64 (the operator can set MIGRATION_MCP_UPLOAD_DIR)");
    }
    const root = await realpath(ctx.uploadDir);
    const wanted = isAbsolute(f.path!) ? f.path! : resolve(root, f.path!);
    const real = await realpath(wanted).catch(() => {
      throw new Error(`file not found in the upload directory: ${f.path}`);
    });
    if (real !== root && !real.startsWith(root + sep)) {
      throw new Error("path is outside the upload directory");
    }
    const st = await stat(real);
    if (!st.isFile()) throw new Error("path is not a file");
    if (st.size > ctx.maxUploadBytes) throw new Error(`file is ${st.size} bytes; this server accepts at most ${ctx.maxUploadBytes}`);
    bytes = new Uint8Array(await readFile(real));
  }
  if (bytes.byteLength === 0) throw new Error("the file is empty");
  if (bytes.byteLength > ctx.maxUploadBytes) {
    throw new Error(`file is ${bytes.byteLength} bytes; this server accepts at most ${ctx.maxUploadBytes}`);
  }
  return { filename: basename(f.filename), bytes };
}

async function uploadFile(f: FileInput, ctx: ToolContext) {
  const { filename, bytes } = await readFileInput(f, ctx);
  const up = await ctx.api.upload<{ source_id: number; source_ref: Record<string, unknown> }>(filename, bytes);
  return { source_id: up.source_id, ...pick(up.source_ref, ["filename", "size", "sha256"]) };
}

const PREFLIGHT_DONE = new Set(["completed", "failed"]);

function compactPreflight(p: Record<string, unknown>, issuesPage?: number, issuesPageSize?: number) {
  const summary = (p.summary ?? {}) as Record<string, unknown>;
  const issues = Array.isArray(summary.issues) ? (summary.issues as Record<string, unknown>[]) : [];
  const paged = pageArray(
    issues.map((i) => truncate(pick(i, ["kind", "severity", "row", "line", "field", "step", "message"]), 300)),
    issuesPage,
    issuesPageSize
  );
  const done = PREFLIGHT_DONE.has(String(p.status));
  return {
    ...pick(p, ["id", "status", "rule_template_id", "rule_template_version", "source_id", "last_error", "created_at", "finished_at"]),
    done,
    summary: pick(summary, [
      "verdict",
      "records",
      "parse_errors",
      "parse_stopped",
      "ingest_stops_at_row",
      "rows_with_errors",
      "evaluated",
      "evaluated_with_errors",
      "errors",
      "warnings",
      "issue_counts",
      "issues_truncated",
      "columns",
      "coverage"
    ]),
    issues: paged,
    next_step: done ? undefined : `still ${String(p.status)}; call get_preflight with id ${String(p.id)} in a few seconds`
  };
}

function compactDryRun(r: Record<string, unknown>) {
  const rows = Array.isArray(r.rows) ? (r.rows as Record<string, unknown>[]) : [];
  return {
    ...pick(r, ["engine", "python_evaluated", "truncated", "warnings", "expectations"]),
    rows: rows.map((row) => ({
      ...pick(row, ["index", "error"]),
      steps: (Array.isArray(row.steps) ? (row.steps as Record<string, unknown>[]) : []).map((s) => ({
        ...pick(s, ["step", "method", "url", "payload", "errors", "not_reached", "response_source"]),
        placeholders: Array.isArray(s.placeholders) ? s.placeholders.length : 0,
        trace_errors: (Array.isArray(s.traces) ? (s.traces as Record<string, unknown>[]) : [])
          .filter((t) => t.error)
          .map((t) => pick(t, ["location", "error"]))
      }))
    }))
  };
}

function compactProgress(p: Record<string, unknown>) {
  const series = Array.isArray(p.series) ? (p.series as unknown[]) : [];
  const capacity = Array.isArray(p.capacity) ? (p.capacity as Record<string, unknown>[]) : [];
  return {
    ...pick(p, [
      "expected",
      "expected_basis",
      "processed",
      "failed",
      "unresolved",
      "done",
      "read",
      "in_flight",
      "remaining",
      "rate_rps",
      "eta_seconds",
      "eta_status",
      "eta_reason",
      "completes_at",
      "elapsed_seconds",
      "destination",
      "counts_source"
    ]),
    recent_rate: series.slice(-10),
    capacity: capacity.map((c) => pick(c, ["destination", "limit_rps", "used_rps", "used_pct"]))
  };
}

async function jobAction(ctx: ToolContext, jobId: number, action: "pause" | "resume" | "cancel") {
  const job = await ctx.api.post<Record<string, unknown>>(`/jobs/${jobId}/${action}`);
  return { job: compactJob(job) };
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

export const TOOLS: ToolDef[] = [
  tool({
    name: "whoami",
    title: "Who am I",
    description: "The service account this server acts as: its name, role and organization. Call first to know which tools your role allows.",
    input: z.object({}).strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (_args, ctx) => {
      const me = await ctx.api.get<Record<string, unknown>>("/auth/me");
      return pick(me, ["id", "kind", "service_account", "role", "org_id", "api_key_id"]);
    }
  }),

  tool({
    name: "list_templates",
    title: "List templates",
    description:
      "Rule templates of the organization, one row per template (its latest version, or with published=true the active version). With template_key, every version of that template, newest first. Compact rows; use get_template for the JSON.",
    input: z
      .object({
        published: z.boolean().optional().describe("Only published (true) or only drafts (false)"),
        template_key: templateKey.optional().describe("List every version of this template"),
        query: z.string().trim().max(200).optional().describe("Text in the name or key"),
        page,
        page_size: pageSize
      })
      .strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const res = await ctx.api.get<{ items: Record<string, unknown>[] }>("/rule-templates", {
        published: a.published,
        template_key: a.template_key,
        limit: 500
      });
      const q = a.query?.toLowerCase();
      const rows = res.items.filter((t) => !q || `${String(t.name)} ${String(t.template_key)}`.toLowerCase().includes(q));
      return pageArray(rows.map(compactTemplate), a.page, a.page_size);
    }
  }),

  tool({
    name: "get_template",
    title: "Get a template version",
    description: "One template version by id: metadata, its rule-template JSON (schema_json) and whether that JSON passes packages/rule-schema.",
    input: z
      .object({
        id: id.describe("Template version id (rule_template_id)"),
        include_schema: z.boolean().optional().describe("Include schema_json (default true)")
      })
      .strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const t = await getTemplateRow(ctx.api, a.id);
      return {
        ...compactTemplate(t),
        ...(a.include_schema === false ? {} : { schema_json: t.schema_json }),
        validation: issuesSummary(t.schema_json)
      };
    }
  }),

  tool({
    name: "validate_template",
    title: "Validate template JSON",
    description:
      "Checks rule-template JSON against packages/rule-schema (the JSON Schema the API uses plus the rule-schema cross-field rules) without sending it anywhere. create_template, publish_template and dry_run_template run the same check and refuse invalid JSON.",
    input: z.object({ template: jsonObject.describe("Rule-template JSON") }).strict(),
    annotations: { readOnlyHint: true, idempotentHint: true, openWorldHint: false },
    run: async (a) => issuesSummary(a.template)
  }),

  tool({
    name: "create_template",
    title: "Save a template (idempotent)",
    description:
      "Saves rule-template JSON as a draft after validating it against packages/rule-schema. Idempotent: if a version of the template (key = template_key or the JSON's id) already has exactly this JSON, that version is returned and nothing is created; if the template exists with different JSON a new draft version is added; otherwise the template is created. Drafts cannot run until published.",
    input: z
      .object({
        template: jsonObject.describe("Rule-template JSON (validated before anything is sent)"),
        name: shortText(200).optional().describe("Display name (default: the JSON's name)"),
        template_key: templateKey.optional().describe("Template key (default: the JSON's id)")
      })
      .strict(),
    annotations: { idempotentHint: true },
    run: async (a, ctx) => {
      assertValidTemplate(a.template);
      const tpl = a.template as { id: string; name: string };
      const key = a.template_key ?? templateKey.parse(tpl.id);
      const name = a.name ?? tpl.name;
      const findSame = async () => {
        const versions = await ctx.api.get<{ items: TemplateRow[] }>("/rule-templates", { template_key: key, limit: 500 });
        const wanted = canonicalJson(a.template);
        return { versions: versions.items, same: versions.items.find((v) => canonicalJson(v.schema_json) === wanted) };
      };
      const { versions, same } = await findSame();
      if (same) {
        return { outcome: "unchanged", template: compactTemplate(same), next_step: same.published ? "already published" : `dry_run_template with template_id ${same.id}, then publish_template` };
      }
      let row: TemplateRow;
      let outcome: "created" | "new_version";
      if (versions.length > 0) {
        row = await ctx.api.post<TemplateRow>(`/rule-templates/${versions[0].id}/versions`, { name, schema_json: a.template });
        outcome = "new_version";
      } else {
        try {
          row = await ctx.api.post<TemplateRow>("/rule-templates", { template_key: key, name, schema_json: a.template });
          outcome = "created";
        } catch (e) {
          // Created concurrently by another call: fall back to the same rules.
          if (!(e instanceof ApiError && e.status === 409)) throw e;
          const again = await findSame();
          if (again.same) return { outcome: "unchanged", template: compactTemplate(again.same) };
          row = await ctx.api.post<TemplateRow>(`/rule-templates/${again.versions[0].id}/versions`, { name, schema_json: a.template });
          outcome = "new_version";
        }
      }
      return { outcome, template: compactTemplate(row), next_step: `dry_run_template with template_id ${row.id}, then publish_template` };
    }
  }),

  tool({
    name: "publish_template",
    title: "Publish a template version",
    description:
      "Publishes a draft version so jobs can use it; idempotent (an already published version is returned as is). Its JSON is re-validated against packages/rule-schema first. A version published by an API key may run test executions only: live jobs need a version a person published or activated.",
    input: z.object({ id: id.describe("Template version id") }).strict(),
    annotations: { idempotentHint: true },
    run: async (a, ctx) => {
      const t = await getTemplateRow(ctx.api, a.id);
      assertValidTemplate(t.schema_json);
      if (t.published) return { outcome: "already_published", template: compactTemplate(t) };
      const row = await ctx.api.post<TemplateRow>(`/rule-templates/${a.id}/publish`);
      return {
        outcome: "published",
        template: compactTemplate(row),
        note: "Test executions can use it now. A live job needs a person to publish or activate this version."
      };
    }
  }),

  tool({
    name: "list_python_modules",
    title: "List Python library modules",
    description: "Python library modules templates can call in field pipelines ($steps with lib), with their latest version and functions (name, parameters, first line of the docstring).",
    input: z.object({ query: z.string().trim().max(200).optional().describe("Text in a module or function name"), page, page_size: pageSize }).strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const p = clampPage(a.page, a.page_size);
      const res = await ctx.api.get<{ items: Record<string, unknown>[]; total: number }>("/python-modules", {
        q: a.query,
        limit: p.pageSize,
        offset: (p.page - 1) * p.pageSize
      });
      const items = res.items.map((m) => ({
        ...pick(m, ["name", "description", "latest_version", "version_count", "used_by_count"]),
        functions: (Array.isArray(m.functions) ? (m.functions as Record<string, unknown>[]) : []).map((f) =>
          truncate(pick(f, ["name", "params", "doc"]), 200)
        )
      }));
      return pageFromApi(items, p.page, p.pageSize, res.total);
    }
  }),

  tool({
    name: "dry_run_template",
    title: "Dry-run a template on sample rows",
    description:
      "Previews up to 20 sample rows through the real transform path (preprocessing, Python, mapping) and returns the payloads each step would send. Never calls a destination. Give a saved template_id or unsaved template JSON (validated against packages/rule-schema first). Do this before every job.",
    input: z
      .object({
        template_id: id.optional().describe("A saved template version"),
        template: jsonObject.optional().describe("Unsaved rule-template JSON"),
        rows: z.array(jsonObject).min(1).max(20).describe("Sample source records (column -> value)"),
        responses: z.record(jsonObject).optional().describe("{stepName: response body} standing in for each step's reply"),
        expected: z.array(jsonObject).max(20).optional().describe("Expected payloads per row, {stepName: payload}"),
        fixture_id: id.optional().describe("Saved fixture supplying responses / expectations")
      })
      .strict()
      .refine((a) => (a.template_id === undefined) !== (a.template === undefined), {
        message: "give exactly one of template_id or template"
      }),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const template = a.template ?? (await getTemplateRow(ctx.api, a.template_id!)).schema_json;
      assertValidTemplate(template);
      const res = await ctx.api.post<Record<string, unknown>>("/dry-run", {
        template,
        rows: a.rows,
        responses: a.responses,
        expected: a.expected,
        fixture_id: a.fixture_id
      });
      return truncate(compactDryRun(res), 400);
    }
  }) as ToolDef,

  tool({
    name: "upload_file",
    title: "Upload a source file",
    description: "Uploads a source file (CSV, JSON, XML or a .tar.gz package) and returns its source_id for preflight_file and start_job.",
    input: z.object({ file: fileInput }).strict(),
    annotations: { idempotentHint: true },
    run: async (a, ctx) => uploadFile(a.file, ctx)
  }),

  tool({
    name: "preflight_file",
    title: "Preflight a file against a template",
    description:
      "Checks a whole uploaded file against a template version (parse errors, columns, types, mapping and Python on every row) without calling a destination. Waits up to wait_seconds for the result; if still running, poll get_preflight.",
    input: z
      .object({
        template_id: id.describe("Template version id (draft or published)"),
        source_id: id.optional().describe("An uploaded file"),
        file: fileInput.optional().describe("Upload this file first"),
        evaluate_rows: z.number().int().min(1).max(10_000_000).optional().describe("Evaluate mapping/Python on at most this many rows"),
        fixture_id: id.optional(),
        wait_seconds: z.number().int().min(0).max(120).optional().describe("How long to wait for the result (default 20)"),
        issues_page_size: pageSize
      })
      .strict()
      .refine((a) => (a.source_id === undefined) !== (a.file === undefined), { message: "give exactly one of source_id or file" }),
    annotations: { readOnlyHint: false, idempotentHint: false },
    run: async (a, ctx) => {
      const sourceId = a.source_id ?? (await uploadFile(a.file!, ctx)).source_id;
      let p = await ctx.api.post<Record<string, unknown>>("/preflight", {
        rule_template_id: a.template_id,
        source_ref: { source_id: sourceId },
        evaluate_rows: a.evaluate_rows,
        fixture_id: a.fixture_id
      });
      const deadline = Date.now() + (a.wait_seconds ?? 20) * 1000;
      while (!PREFLIGHT_DONE.has(String(p.status)) && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, ctx.pollIntervalMs));
        p = await ctx.api.get<Record<string, unknown>>(`/preflight/${String(p.id)}`);
      }
      return compactPreflight(p, 1, a.issues_page_size);
    }
  }) as ToolDef,

  tool({
    name: "get_preflight",
    title: "Get a preflight result",
    description: "Status and summary of a preflight run, with its issues paged.",
    input: z.object({ id, issues_page: page, issues_page_size: pageSize }).strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => compactPreflight(await ctx.api.get<Record<string, unknown>>(`/preflight/${a.id}`), a.issues_page, a.issues_page_size)
  }),

  tool({
    name: "start_job",
    title: "Start a job",
    description:
      "Starts a migration job of a published template version on an uploaded file (source_id) or a file sent with the call. execution_mode \"test\" (default choice for agents) lets failed rows be corrected and retried one at a time; \"live\" is a full run and needs confirm_live: true and a template version a person published or activated. limit_records runs only the first N records.",
    input: z
      .object({
        template_id: id.describe("Published template version id"),
        execution_mode: z.enum(["test", "live"]).describe("test: correctable test execution; live: a full run"),
        source_id: id.optional(),
        file: fileInput.optional().describe("Upload this file and run it"),
        limit_records: z.number().int().min(1).max(10_000).optional().describe("Run only the first N records (uploaded files)"),
        campaign_id: id.optional(),
        confirm_live: z.literal(true).optional().describe("Required for execution_mode live")
      })
      .strict()
      .refine((a) => (a.source_id === undefined) !== (a.file === undefined), { message: "give exactly one of source_id or file" })
      .refine((a) => a.execution_mode !== "live" || a.confirm_live === true, {
        message: "a live job needs confirm_live: true (run a test execution first)",
        path: ["confirm_live"]
      }),
    annotations: { destructiveHint: false, idempotentHint: false, openWorldHint: true },
    run: async (a, ctx) => {
      if (a.execution_mode === "live" && !ctx.allowLive) {
        throw new Error("live jobs are disabled on this MCP server (MIGRATION_MCP_ALLOW_LIVE=false); use execution_mode test or ask a person to start it");
      }
      const sourceId = a.source_id ?? (await uploadFile(a.file!, ctx)).source_id;
      const job = await ctx.api.post<Record<string, unknown>>("/jobs", {
        rule_template_id: a.template_id,
        source_ref: { source_id: sourceId },
        execution_mode: a.execution_mode === "live" ? "standard" : "test",
        limit_records: a.limit_records,
        campaign_id: a.campaign_id
      });
      return { job: compactJob(job), source_id: sourceId, next_step: `get_job_progress with job_id ${String(job.id)}; list_exceptions with job_id when it finishes` };
    }
  }) as ToolDef,

  tool({
    name: "pause_job",
    title: "Pause a job",
    description: "Pauses a running job (rows in flight finish). 409 if it is not running.",
    input: z.object({ job_id: id }).strict(),
    annotations: { idempotentHint: true },
    run: async (a, ctx) => jobAction(ctx, a.job_id, "pause")
  }),

  tool({
    name: "resume_job",
    title: "Resume a job",
    description: "Resumes a paused job. 409 if it is not paused.",
    input: z.object({ job_id: id }).strict(),
    annotations: { idempotentHint: true },
    run: async (a, ctx) => jobAction(ctx, a.job_id, "resume")
  }),

  tool({
    name: "cancel_job",
    title: "Cancel a job",
    description: "Cancels a pending, running or paused job. Cannot be undone; rows already sent stay sent. 409 once finished.",
    input: z.object({ job_id: id }).strict(),
    annotations: { destructiveHint: true, idempotentHint: true },
    run: async (a, ctx) => jobAction(ctx, a.job_id, "cancel")
  }),

  tool({
    name: "get_job_progress",
    title: "Get job progress",
    description: "A job's status and counts plus live figures while it runs: processed of expected, failed, unresolved, rate, ETA and its share of each destination's limit.",
    input: z.object({ job_id: id }).strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const [job, progress] = await Promise.all([
        ctx.api.get<Record<string, unknown>>(`/jobs/${a.job_id}`),
        ctx.api.get<Record<string, unknown>>(`/jobs/${a.job_id}/progress`).catch((e: unknown) => {
          if (e instanceof ApiError && e.status === 404) return null;
          throw e;
        })
      ]);
      const finished = ["succeeded", "failed", "cancelled"].includes(String(job.status));
      return {
        job: compactJob(job),
        progress: progress ? compactProgress(progress) : null,
        sla: truncate(pick((job.progress ?? {}) as Record<string, unknown>, ["eta_seconds", "eta_status", "sla", "stalled", "throughput"]), 200),
        next_step: finished ? `list_exceptions with job_id ${a.job_id}` : "poll again in a few seconds"
      };
    }
  }),

  tool({
    name: "list_jobs",
    title: "List jobs",
    description: "Jobs, newest first, with status, mode, template and counts. Filter by status, template (id or key) or text.",
    input: z
      .object({
        status: z.enum(["all", "running", "pending", "paused", "succeeded", "failed", "cancelled"]).optional(),
        template: z.string().trim().max(128).optional().describe("Template id or key"),
        query: z.string().trim().max(200).optional().describe("Template name, file name or #job id"),
        page,
        page_size: pageSize
      })
      .strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const p = clampPage(a.page, a.page_size);
      const res = await ctx.api.get<{ items: Record<string, unknown>[]; total: number; counts?: unknown }>("/jobs", {
        page: p.page,
        page_size: p.pageSize,
        status: a.status,
        template_id: a.template,
        q: a.query
      });
      return { ...pageFromApi(res.items.map(compactJob), p.page, p.pageSize, res.total), counts: res.counts };
    }
  }),

  tool({
    name: "list_packages",
    title: "List packages (batches)",
    description: "Packages (batches of files run as staged jobs), newest first. Pages by cursor: pass next_cursor back as cursor.",
    input: z
      .object({
        status: z.enum(["pending", "running", "succeeded", "failed", "partial", "quarantined"]).optional(),
        campaign_id: id.optional(),
        cursor: id.optional().describe("next_cursor from the previous page"),
        page_size: pageSize
      })
      .strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const { pageSize: limit } = clampPage(1, a.page_size);
      const res = await ctx.api.get<{ items: Record<string, unknown>[] }>("/batches", {
        limit,
        cursor: a.cursor,
        status: a.status,
        campaign_id: a.campaign_id
      });
      const items = res.items.map((b) => ({
        ...pick(b, ["id", "batch_key", "status", "schedule_id", "plan_id", "campaign_name", "environment", "created_at", "started_at", "finished_at"]),
        error_message: truncate(b.error_message),
        filename: (b.source_ref as Record<string, unknown> | undefined)?.filename
      }));
      const last = res.items[res.items.length - 1];
      return {
        items,
        page_size: limit,
        has_more: res.items.length === limit,
        next_cursor: res.items.length === limit && last ? String(last.id) : null
      };
    }
  }),

  tool({
    name: "list_schedules",
    title: "List schedules",
    description: "Schedules (watched sources that start jobs on a cron) with their template, next and last run.",
    input: z.object({ query: z.string().trim().max(200).optional(), page, page_size: pageSize }).strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const res = await ctx.api.get<{ items: Record<string, unknown>[] }>("/schedules");
      const q = a.query?.toLowerCase();
      const rows = res.items
        .filter((s) => !q || String(s.name).toLowerCase().includes(q))
        .map((s) =>
          pick(s, ["id", "name", "enabled", "rule_template_id", "rule_template_version", "connector_id", "plan_id", "timezone", "overlap_policy", "next_run_at", "last_run_at"])
        );
      return pageArray(rows, a.page, a.page_size);
    }
  }),

  tool({
    name: "trigger_schedule",
    title: "Trigger a schedule now",
    description: "Runs a schedule once now, as if its time had come. It uses the schedule's own template and source, configured by a person.",
    input: z.object({ schedule_id: id }).strict(),
    annotations: { idempotentHint: false, openWorldHint: true },
    run: async (a, ctx) => ctx.api.post(`/schedules/${a.schedule_id}/trigger`)
  }),

  tool({
    name: "suggest_mapping",
    title: "Suggest a mapping (LLM draft)",
    description:
      "Asks the organization's configured LLM for a rule-template draft from source columns and sample rows. The draft is returned with its packages/rule-schema validation and is NOT saved: review it, dry-run it, then create_template.",
    input: z
      .object({
        columns: z
          .array(z.union([shortText(200), z.object({ name: shortText(200), type: z.string().max(40).optional() }).strict()]))
          .min(1)
          .max(500),
        sample_rows: z.array(jsonObject).max(20).describe("10 to 20 sample rows work best"),
        instructions: z.string().trim().max(4000).optional(),
        spec_id: id.optional().describe("Imported OpenAPI spec to target"),
        operation_id: z.string().trim().max(200).optional(),
        source_type: z.enum(["csv", "json", "xml"]).optional()
      })
      .strict(),
    annotations: { readOnlyHint: true, idempotentHint: false, openWorldHint: true },
    run: async (a, ctx) => {
      const res = await ctx.api.post<{ template: unknown; model?: string; redacted?: boolean }>("/mapping-suggestions", {
        columns: a.columns.map((c) => (typeof c === "string" ? { name: c } : c)),
        sample_rows: a.sample_rows,
        instructions: a.instructions,
        spec_id: a.spec_id,
        operation_id: a.operation_id,
        source_type: a.source_type
      });
      return {
        draft: res.template,
        model: res.model,
        redacted: res.redacted,
        validation: issuesSummary(res.template),
        saved: false,
        next_step: "review the draft, dry_run_template it with sample rows, then create_template"
      };
    }
  }),

  tool({
    name: "list_exceptions",
    title: "List exceptions",
    description:
      "Records that need attention (failed, unresolved, or reconciliation mismatched / missing / unverifiable), newest job first, with the error and state. Pages by cursor: pass next_cursor back as cursor.",
    input: z
      .object({
        job_id: id.optional(),
        kind: z.enum(["all", "failed", "unresolved", "mismatched", "missing", "unverifiable"]).optional(),
        state: z.enum(["open", "resolved", "all"]).optional().describe("Default open"),
        cursor: z.string().regex(/^\d{1,18}:\d{1,18}$/, "job_id:row_index").optional(),
        page_size: pageSize
      })
      .strict(),
    annotations: { readOnlyHint: true, idempotentHint: true },
    run: async (a, ctx) => {
      const { pageSize: limit } = clampPage(1, a.page_size);
      const res = await ctx.api.get<{ items: Record<string, unknown>[]; next_cursor?: string | null; counts?: unknown }>("/exceptions", {
        job_id: a.job_id,
        kind: a.kind,
        state: a.state,
        cursor: a.cursor,
        limit
      });
      return {
        items: res.items.map(compactException),
        page_size: limit,
        has_more: res.next_cursor != null,
        next_cursor: res.next_cursor ?? null,
        counts: res.counts
      };
    }
  })
];

export const TOOL_NAMES = TOOLS.map((t) => t.name);

export function findTool(name: string): ToolDef | undefined {
  return TOOLS.find((t) => t.name === name);
}
