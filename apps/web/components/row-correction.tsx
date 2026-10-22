"use client";

/*
 * UX-04: correct a failed row of a test execution and retry just that row.
 * The API enforces everything shown here (test executions only, validation,
 * resume/restart policy, recovery decisions, idempotent retries); the panel
 * only explains and collects the operator's choices.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";

import { Chip, JsonView, type ChipTone } from "@/components/ops";
import { Button, Input, formatDateTime } from "@/components/ui";
import { ApiError, apiFetch } from "@/lib/api";

type Revision = {
  revision: number;
  base_revision: number | null;
  row_json: Record<string, unknown>;
  changed_fields: string[];
  note?: string | null;
  created_by_email?: string | null;
  created_at?: string | null;
};

type InputsResponse = {
  execution_mode: string;
  row_status: string;
  editable: boolean;
  not_editable_reason?: string | null;
  retry_blocked_reason?: string | null;
  current_revision: number;
  latest_revision: number;
  template: { id: number; version: number };
  preprocessed: boolean;
  declared_fields: { name: string; type: string }[];
  revisions: Revision[];
};

type FieldError = { field: string; message: string };

type StepPlan = {
  step_index: number;
  step_name: string;
  method?: string | null;
  action: "reuse" | "send" | "resend" | "blocked";
  previous_status?: string | null;
  affected_by: string[];
  url?: string | null;
  headers: Record<string, string>;
  payload: unknown;
  errors: string[];
  notes: string[];
};

type Plan = {
  mode: Mode;
  steps: StepPlan[];
  reuse_steps: string[];
  resume_allowed: boolean;
  resume_blocked_reason?: string | null;
  errors: string[];
};

type Preview = {
  valid: boolean;
  field_errors: FieldError[];
  input_revision?: number | null;
  template: { id: number; version: number };
  preprocessed: boolean;
  plan: Plan | null;
  recovery: { required: boolean; reason?: string | null; in_flight: boolean };
  dispatchable: boolean;
};

export type RowRetry = {
  id: number;
  request_id: string;
  input_revision: number;
  mode: Mode;
  recovery_decision?: string | null;
  reused_steps: string[];
  prior_evidence: {
    row?: { status?: string; attempts?: number; last_error?: string | null; payload_json?: unknown; response_json?: unknown; input_revision?: number | null };
    steps?: { step_name: string; status: string; response_status?: number | null; request_json?: unknown; response_json?: unknown; last_error?: string | null }[];
  };
  status: "queued" | "not_started" | "succeeded" | "failed" | "unresolved";
  last_error?: string | null;
  payload_json?: unknown;
  response_json?: unknown;
  requested_by_email?: string | null;
  requested_at: string;
  finished_at?: string | null;
};

type LedgerAttempt = {
  attempt_id: string;
  step_index: number;
  step_name?: string | null;
  attempt_no: number;
  started_at: string;
  finished_at?: string | null;
  outcome?: string | null;
  http_status?: number | null;
  error?: string | null;
};

type Mode = "resume" | "restart";

const ACTION_LABEL: Record<StepPlan["action"], { label: string; tone: ChipTone }> = {
  reuse: { label: "Kept, not sent", tone: "neutral" },
  send: { label: "Will send", tone: "info" },
  resend: { label: "Will send again", tone: "warn" },
  blocked: { label: "Changed by edit", tone: "fail" }
};

function display(v: unknown): string {
  if (v === null || v === undefined) return "";
  return typeof v === "string" ? v : JSON.stringify(v);
}

/** Parse the grid text back into the JSON kind of the value being corrected. */
function parseCell(text: string, original: unknown, declared?: string): { value: unknown; error?: string } {
  const textual = typeof original === "string" || ((original === null || original === undefined) && (!declared || declared === "string" || declared === "datetime"));
  if (textual) return { value: text };
  if (text.trim() === "") return { value: null };
  try {
    return { value: JSON.parse(text) };
  } catch {
    const kind = typeof original === "number" ? "a number" : typeof original === "boolean" ? "true or false" : "a JSON value";
    return { value: text, error: `Enter ${kind}.` };
  }
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

function newRequestId() {
  return typeof crypto !== "undefined" && "randomUUID" in crypto ? crypto.randomUUID() : `req-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

/** Column/value grid, validation, payload preview and "Retry this row". */
export function CorrectionPanel({ jobId, rowIndex, onRetried }: { jobId: string; rowIndex: number; onRetried: () => void }) {
  const client = useQueryClient();
  const base = `/jobs/${jobId}/rows/${rowIndex}`;
  const inputsQ = useQuery({ queryKey: ["row-inputs", jobId, rowIndex], queryFn: () => apiFetch<InputsResponse>(`${base}/inputs`) });
  const inputs = inputsQ.data;
  const latest = inputs?.revisions[inputs.revisions.length - 1];
  const original = inputs?.revisions[0];
  const declared = useMemo(() => Object.fromEntries((inputs?.declared_fields ?? []).map((f) => [f.name, f.type])), [inputs]);

  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [mode, setMode] = useState<Mode>("resume");
  const [notApplied, setNotApplied] = useState(false);
  const [note, setNote] = useState("");
  const [serverErrors, setServerErrors] = useState<FieldError[]>([]);
  const requestIds = useRef<Map<string, string>>(new Map());

  // Start from the latest revision whenever a new one appears (a refetch of
  // the same revision keeps edits in progress).
  const latestJson = latest ? JSON.stringify(latest.row_json) : "";
  useEffect(() => {
    if (!latestJson) return;
    const row = JSON.parse(latestJson) as Record<string, unknown>;
    setDrafts(Object.fromEntries(Object.entries(row).map(([k, v]) => [k, display(v)])));
    setServerErrors([]);
  }, [latest?.revision, latestJson]);

  const parsed = useMemo(() => {
    const values: Record<string, unknown> = {};
    const errors: Record<string, string> = {};
    if (!latest) return { values, errors };
    for (const [k, orig] of Object.entries(latest.row_json)) {
      if (!(k in drafts)) continue;
      const cell = parseCell(drafts[k], orig, declared[k]);
      if (cell.error) errors[k] = cell.error;
      else if (!same(cell.value, orig)) values[k] = cell.value;
    }
    return { values, errors };
  }, [drafts, latest, declared]);
  const changed = Object.keys(parsed.values);
  const clientInvalid = Object.keys(parsed.errors).length > 0;

  // Debounced preview of exactly what a retry would send.
  const previewKey = JSON.stringify({ values: parsed.values, mode, base: latest?.revision });
  const [debouncedKey, setDebouncedKey] = useState(previewKey);
  useEffect(() => {
    const t = setTimeout(() => setDebouncedKey(previewKey), 350);
    return () => clearTimeout(t);
  }, [previewKey]);
  const previewQ = useQuery({
    queryKey: ["row-preview", jobId, rowIndex, debouncedKey],
    enabled: !!latest && !!inputs?.editable && !clientInvalid,
    queryFn: () => {
      const k = JSON.parse(debouncedKey) as { values: Record<string, unknown>; mode: Mode; base: number };
      const body = Object.keys(k.values).length ? { values: k.values, base_revision: k.base, mode: k.mode } : { revision: k.base, mode: k.mode };
      return apiFetch<Preview>(`${base}/preview`, { method: "POST", body: JSON.stringify(body) });
    }
  });
  const preview = previewQ.data;
  const plan = preview?.plan;
  const fieldErrors: Record<string, string> = { ...parsed.errors };
  for (const e of [...(preview?.field_errors ?? []), ...serverErrors]) if (e.field) fieldErrors[e.field] = e.message;
  const recordErrors = [...(preview?.field_errors ?? []), ...serverErrors].filter((e) => !e.field).map((e) => e.message);

  const retry = useMutation({
    mutationFn: async () => {
      if (!latest) throw new Error("Nothing to retry.");
      setServerErrors([]);
      let revision = latest.revision;
      if (changed.length) {
        const saved = await apiFetch<{ revision: Revision }>(`${base}/inputs`, {
          method: "POST",
          body: JSON.stringify({ base_revision: latest.revision, values: parsed.values, note: note || undefined })
        });
        revision = saved.revision.revision;
      }
      const decision = preview?.recovery.required && notApplied ? "not_applied" : undefined;
      // One request id per intended retry: a double click or a resubmission
      // after a lost response cannot dispatch the row twice.
      const key = `${revision}:${mode}:${decision ?? ""}`;
      const requestId = requestIds.current.get(key) ?? newRequestId();
      requestIds.current.set(key, requestId);
      const res = await apiFetch<{ retry: RowRetry; duplicate: boolean }>(`${base}/inputs/${revision}/retry`, {
        method: "POST",
        body: JSON.stringify({ request_id: requestId, mode, recovery_decision: decision })
      });
      return { ...res, key };
    },
    onSuccess: (res) => {
      requestIds.current.delete(res.key);
      setNote("");
      setNotApplied(false);
      client.setQueryData<{ retries: RowRetry[]; operations: LedgerAttempt[] } | undefined>(["row-attempts", jobId, rowIndex], (old) =>
        old ? { ...old, retries: [res.retry, ...old.retries.filter((r) => r.id !== res.retry.id)] } : old
      );
      client.invalidateQueries({ queryKey: ["row-attempts", jobId, rowIndex] });
      client.invalidateQueries({ queryKey: ["row-inputs", jobId, rowIndex] });
      client.invalidateQueries({ queryKey: ["job-rows", jobId] });
      client.invalidateQueries({ queryKey: ["job-row-steps", jobId, rowIndex] });
      toast.success(res.duplicate ? `Row ${rowIndex}: this retry was already submitted (attempt #${res.retry.id})` : `Row ${rowIndex} queued for retry from revision ${res.retry.input_revision}`);
      onRetried();
    },
    onError: (err) => {
      const details = err instanceof ApiError ? (err.details as { fields?: FieldError[] } | undefined) : undefined;
      if (details?.fields) setServerErrors(details.fields);
      client.invalidateQueries({ queryKey: ["row-inputs", jobId, rowIndex] });
      toast.error(err instanceof Error ? err.message : String(err));
    }
  });

  if (inputsQ.isLoading) return <div className="text-sm text-slate-500">Loading the record…</div>;
  if (inputsQ.error) return <div className="text-sm text-rose-700">{String(inputsQ.error)}</div>;
  if (!inputs || !latest) return <div className="text-sm text-slate-500">The source record was not retained for this row.</div>;
  if (!inputs.editable) return <div className="text-sm text-slate-500">This row cannot be corrected: {inputs.not_editable_reason}.</div>;

  const recoveryMissing = !!preview?.recovery.required && !notApplied;
  const blockedReason = inputs.retry_blocked_reason ?? (preview?.recovery.in_flight ? "A destination call for this row is still in flight." : null);
  const canRetry = !retry.isPending && !clientInvalid && !!preview && preview.valid && !!plan && (mode === "restart" || plan.resume_allowed) && !recoveryMissing && !blockedReason && !previewQ.isFetching;

  return (
    <div className="space-y-4" data-testid="correction-panel">
      <div className="text-[13px] text-slate-600">
        Revision {latest.revision}
        {latest.revision > 0 ? ` · corrected by ${latest.created_by_email ?? "unknown user"} ${formatDateTime(latest.created_at)}` : " · the record as read"}
        {inputs.current_revision !== latest.revision ? ` · last run used revision ${inputs.current_revision}` : ""}
        {" · "}template v{inputs.template.version}
        {inputs.preprocessed ? <span className="block text-amber-700">This template preprocesses rows: these are the preprocessed values, and a retry does not preprocess again.</span> : null}
      </div>

      <div className="overflow-hidden rounded-md border border-slate-300">
        <div className="grid grid-cols-[minmax(110px,0.3fr)_minmax(0,0.35fr)_minmax(0,0.5fr)] gap-3 bg-slate-100 px-3 py-1.5 text-[11.5px] font-semibold uppercase tracking-wide text-slate-500" aria-hidden>
          <span>Column</span>
          <span>As read</span>
          <span>Value to send</span>
        </div>
        <ul className="divide-y divide-slate-200 bg-white">
          {Object.entries(latest.row_json).map(([k, v]) => {
            const err = fieldErrors[k];
            const edited = k in parsed.values;
            const id = `fix-${rowIndex}-${k}`;
            return (
              <li key={k} className={clsx("grid grid-cols-[minmax(110px,0.3fr)_minmax(0,0.35fr)_minmax(0,0.5fr)] items-start gap-3 px-3 py-1.5 text-[13px]", edited && "bg-amber-50/60")}>
                <label htmlFor={id} className="truncate pt-2 font-mono text-xs text-slate-600" title={k}>
                  {k}
                  {declared[k] ? <span className="ml-1 text-slate-400">{declared[k]}</span> : null}
                </label>
                <span className="min-w-0 break-words pt-2 text-slate-500">{display(original?.row_json[k]) || <em>empty</em>}</span>
                <div>
                  <Input
                    id={id}
                    value={drafts[k] ?? display(v)}
                    onChange={(e) => setDrafts((d) => ({ ...d, [k]: e.target.value }))}
                    aria-invalid={!!err}
                    aria-describedby={err ? `${id}-err` : undefined}
                    className={clsx("min-h-8 py-1 font-mono text-xs", err && "border-rose-400")}
                  />
                  {err ? <div id={`${id}-err`} className="mt-0.5 text-xs text-rose-700">{err}</div> : null}
                </div>
              </li>
            );
          })}
        </ul>
      </div>
      {recordErrors.length ? <div className="text-sm text-rose-700">{recordErrors.join(" ")}</div> : null}

      <fieldset className="flex flex-wrap items-center gap-4 text-[13px] text-slate-700">
        <legend className="sr-only">Retry mode</legend>
        <label className="inline-flex items-center gap-1.5">
          <input type="radio" name={`mode-${rowIndex}`} checked={mode === "resume"} onChange={() => setMode("resume")} />
          Resume at the failed step
        </label>
        <label className="inline-flex items-center gap-1.5">
          <input type="radio" name={`mode-${rowIndex}`} checked={mode === "restart"} onChange={() => setMode("restart")} />
          Restart the chain (earlier steps are sent again)
        </label>
      </fieldset>
      {mode === "resume" && plan && !plan.resume_allowed ? (
        <div className="rounded-md border border-amber-300/60 bg-amber-50 px-3 py-2 text-[13px] text-amber-800">{plan.resume_blocked_reason}</div>
      ) : null}

      <div>
        <div className="mb-2 flex items-center justify-between text-[13px] text-slate-500">
          <span>Payload preview · edited input, template v{inputs.template.version}</span>
          {previewQ.isFetching ? <span>Updating…</span> : null}
        </div>
        {clientInvalid ? <div className="text-sm text-slate-500">Fix the highlighted values to preview the payload.</div> : null}
        {previewQ.error ? <div className="text-sm text-rose-700">{String(previewQ.error)}</div> : null}
        {plan ? (
          <ol className="space-y-3" aria-label="Steps this retry would run">
            {plan.steps.map((s) => (
              <li key={s.step_index} className="rounded-md border border-slate-200 bg-white p-3">
                <div className="mb-2 flex flex-wrap items-center gap-2 text-[13px]">
                  <span className="text-slate-900">{s.step_index + 1}. {s.step_name}</span>
                  <Chip tone={ACTION_LABEL[s.action].tone} icon={false}>{ACTION_LABEL[s.action].label}</Chip>
                  {s.method || s.url ? <span className="min-w-0 truncate font-mono text-xs text-slate-600">{s.method} {s.url}</span> : null}
                </div>
                {s.affected_by.length ? <div className="mb-1 text-xs text-amber-800">Affected by: {s.affected_by.join(", ")}</div> : null}
                {s.errors.map((e) => (
                  <div key={e} className="mb-1 text-xs text-rose-700">{e}</div>
                ))}
                <JsonView value={s.payload} empty="No payload." label={`Payload for ${s.step_name}`} maxHeight={200} />
                {s.notes.map((n) => (
                  <div key={n} className="mt-1 text-xs text-slate-500">{n}</div>
                ))}
              </li>
            ))}
          </ol>
        ) : null}
      </div>

      {preview?.recovery.required ? (
        <label className="flex items-start gap-2 rounded-md border border-amber-300/60 bg-amber-50 px-3 py-2 text-[13px] text-amber-900">
          <input type="checkbox" className="mt-0.5" checked={notApplied} onChange={(e) => setNotApplied(e.target.checked)} />
          <span>
            {preview.recovery.reason}. I checked the destination and it was <strong>not</strong> applied; send it again.
          </span>
        </label>
      ) : null}

      <div className="flex flex-wrap items-center gap-3">
        {changed.length ? (
          <Input className="min-h-8 max-w-sm py-1 text-xs" placeholder="Reason for the correction (optional)" value={note} onChange={(e) => setNote(e.target.value)} aria-label="Reason for the correction" />
        ) : null}
        <Button size="sm" onClick={() => retry.mutate()} disabled={!canRetry} data-testid="retry-corrected-row">
          {retry.isPending ? "Retrying…" : "Retry this row"}
        </Button>
        <span className="text-xs text-slate-500">
          {blockedReason ??
            (changed.length
              ? `Saves revision ${latest.revision + 1} (${changed.join(", ")}) and retries only row ${rowIndex}. The original record and earlier attempts are kept.`
              : `Retries only row ${rowIndex} from revision ${latest.revision}.`)}
        </span>
      </div>
    </div>
  );
}

const RETRY_TONE: Record<RowRetry["status"], ChipTone> = { queued: "info", not_started: "neutral", succeeded: "ok", failed: "fail", unresolved: "warn" };

/** Correction retries (each with the evidence it replaced) and ledger sends for one row. */
export function CorrectionAttempts({ jobId, rowIndex }: { jobId: string; rowIndex: number }) {
  const q = useQuery({
    queryKey: ["row-attempts", jobId, rowIndex],
    queryFn: () => apiFetch<{ retries: RowRetry[]; operations: LedgerAttempt[] }>(`/jobs/${jobId}/rows/${rowIndex}/attempts`),
    refetchInterval: (query) => (query.state.data?.retries.some((r) => r.status === "queued") ? 2000 : false)
  });
  const retries = q.data?.retries ?? [];
  const ops = q.data?.operations ?? [];
  if (!retries.length && !ops.length) return null;
  return (
    <div className="mt-4 space-y-4">
      {retries.length ? (
        <div>
          <div className="mb-2 text-[13px] text-slate-500">Retries from corrected input</div>
          <ol className="divide-y divide-slate-200 rounded-md border border-slate-300 bg-slate-50" data-testid="correction-attempts">
            {retries.map((r) => (
              <li key={r.id} className="px-3 py-2 text-[13px]">
                <div className="flex flex-wrap items-center gap-3">
                  <span className="text-slate-900">Attempt #{r.id}</span>
                  <Chip tone={RETRY_TONE[r.status]}>{r.status.replace("_", " ")}</Chip>
                  <span className="text-slate-500">
                    revision {r.input_revision} · {r.mode === "restart" ? "restarted chain" : "resumed"}
                    {r.reused_steps.length ? ` (kept ${r.reused_steps.join(", ")})` : ""}
                    {r.recovery_decision ? " · confirmed not applied" : ""}
                  </span>
                  <span className="ml-auto text-slate-500">{r.requested_by_email ?? "unknown user"} · {formatDateTime(r.requested_at)}</span>
                </div>
                {r.last_error ? <div className="mt-1 break-words text-xs text-rose-700">{r.last_error}</div> : null}
                <details className="mt-1">
                  <summary className="cursor-pointer text-xs text-slate-500">Evidence this attempt replaced (status {r.prior_evidence.row?.status ?? "unknown"})</summary>
                  <div className="mt-2 grid gap-2 md:grid-cols-2">
                    <JsonView value={r.prior_evidence.row?.payload_json ?? null} empty="No request was recorded." label={`Earlier request, attempt #${r.id}`} maxHeight={200} />
                    <JsonView value={r.prior_evidence.row?.response_json ?? null} empty="No response was recorded." label={`Earlier response, attempt #${r.id}`} maxHeight={200} />
                  </div>
                  {r.prior_evidence.steps?.length ? (
                    <ul className="mt-2 text-xs text-slate-600">
                      {r.prior_evidence.steps.map((s) => (
                        <li key={s.step_name}>
                          {s.step_name}: {s.status}
                          {s.response_status ? ` · HTTP ${s.response_status}` : ""}
                          {s.last_error ? ` · ${s.last_error}` : ""}
                        </li>
                      ))}
                    </ul>
                  ) : null}
                </details>
              </li>
            ))}
          </ol>
        </div>
      ) : null}
      {ops.length ? (
        <div>
          <div className="mb-2 text-[13px] text-slate-500">Destination sends (operation ledger)</div>
          <ol className="divide-y divide-slate-200 rounded-md border border-slate-300 bg-slate-50">
            {ops.map((o) => (
              <li key={o.attempt_id} className="flex flex-wrap items-center gap-3 px-3 py-1.5 text-[13px]">
                <span className="text-slate-900">{o.step_index + 1}. {o.step_name ?? "step"} · send {o.attempt_no}</span>
                <span className="text-slate-500">{o.outcome ?? "in flight"}</span>
                {o.http_status ? <span className="text-slate-500">HTTP {o.http_status}</span> : null}
                {o.error ? <span className="min-w-0 flex-1 truncate text-xs text-rose-700" title={o.error}>{o.error}</span> : null}
                <span className="ml-auto text-slate-500">{formatDateTime(o.started_at)}</span>
              </li>
            ))}
          </ol>
        </div>
      ) : null}
    </div>
  );
}
