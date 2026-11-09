"use client";

import { useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import { ChevronRight } from "lucide-react";
import { useState } from "react";

import { Chip, JsonView, Tabs, Tag } from "@/components/ops";
import { CorrectionAttempts, CorrectionPanel } from "@/components/row-correction";
import { Button, formatDateTime } from "@/components/ui";
import { apiFetch } from "@/lib/api";

export type JobRow = {
  row_index: number;
  status: "pending" | "running" | "succeeded" | "failed" | "unresolved" | "blocked" | "skipped";
  attempts: number;
  last_error?: string | null;
  row_json?: Record<string, unknown> | null;
  payload_json?: unknown;
  response_json?: unknown;
  updated_at?: string;
  /** Input revision the outcome came from; null is the record as read. */
  input_revision?: number | null;
};

export type JobRowStep = {
  step_index: number;
  step_name: string;
  status: string;
  attempts: number;
  request_url?: string;
  request_json?: unknown;
  response_status?: number;
  response_json?: unknown;
  last_error?: string;
  updated_at: string;
};


export const UNRESOLVED_CONFIRM =
  "The destination may already have applied this record: the last call's outcome is unknown and the destination " +
  "has no deduplication or lookup policy. Check the destination first. Send it again only if the record is NOT there.";

export function confirmNotApplied(rowIndex: number) {
  return window.confirm(`Row ${rowIndex}: ${UNRESOLVED_CONFIRM}\n\nI checked and it was not applied. Retry now?`);
}

export function rowTone(s: JobRow["status"]) {
  if (s === "succeeded") return "ok" as const;
  if (s === "failed") return "fail" as const;
  if (s === "unresolved" || s === "blocked") return "warn" as const;
  return "neutral" as const;
}

export function rowStatusLabel(s: JobRow["status"]) {
  switch (s) {
    case "succeeded":
      return "Succeeded";
    case "failed":
      return "Failed";
    case "unresolved":
      return "Unresolved";
    case "blocked":
      return "Blocked";
    case "running":
      return "In flight";
    case "pending":
      return "Queued";
    default:
      return s;
  }
}

/** HTTP status from a CallEndpoint error ("status 404: …" / "retryable 503: …"). */
export function httpStatusFromError(error?: string | null): number | undefined {
  if (!error) return undefined;
  const match = error.match(/\b(?:status|retryable|HTTP)\s+(\d{3})\b/i);
  if (!match) return undefined;
  const code = Number(match[1]);
  return code >= 100 && code <= 599 ? code : undefined;
}

/** Plain-language failure summary and what to do next. */
export function explainFailure(row: JobRow): { headline: string; action: string } | null {
  if (row.status === "unresolved") {
    return { headline: "The destination's answer is unknown for this record.", action: "Check the destination for the record before retrying. Retrying blindly could create a duplicate." };
  }
  if (row.status === "blocked") {
    return {
      headline: "Not sent: the parent record it references is not migrated yet.",
      action: "Migrate or fix the parent named below, then retry. Records whose parent is confirmed during the job are retried at its end."
    };
  }
  if (row.status === "skipped" && (row.last_error ?? "").startsWith("duplicate business key (first wins)")) {
    return { headline: "Already migrated under the same business key; not sent.", action: "No action needed: the earlier record represents it." };
  }
  if (row.status !== "failed") return null;
  const err = row.last_error ?? "";
  const http = httpStatusFromError(err);
  if (/render|template|missing field|\$from/i.test(err)) return { headline: "The payload could not be built from this record.", action: "Correct the source record or the mapping, then retry this row." };
  if (http === 400 || http === 422) return { headline: "The destination rejected the record as invalid.", action: "Correct the source value named in the response, then retry this row." };
  if (http === 401 || http === 403) return { headline: "The destination refused the credentials.", action: "Fix the destination secret, then retry failed rows." };
  if (http === 404) return { headline: "The destination path was not found.", action: "Check the template's URL and path parameters, then retry." };
  if (http === 409) return { headline: "The destination reports a conflict for this record.", action: "Look up the existing record before retrying; a retry may duplicate it." };
  if (http === 429) return { headline: "The destination throttled this call.", action: "Retry failed rows once the rate limit window has passed." };
  if (http && http >= 500) return { headline: "The destination returned a server error.", action: "Retry failed rows once the destination is healthy." };
  return { headline: "This record failed.", action: "Read the response, correct the source if needed, then retry this row." };
}

/** The first source column with a short value, used as the record's name in the list. */
export function recordLabel(row: JobRow): { key: string; value: string } | null {
  const data = row.row_json;
  if (!data || typeof data !== "object") return null;
  const entries = Object.entries(data);
  const preferred = entries.find(([k]) => /^(name|full_?name|title|display_?name|email|id|external_?id|key)$/i.test(k));
  const pick = preferred ?? entries.find(([, v]) => typeof v === "string" && (v as string).length > 0 && (v as string).length <= 60);
  if (!pick) return null;
  const v = pick[1];
  return { key: pick[0], value: typeof v === "string" ? v : JSON.stringify(v) };
}

/* ----- Row inspector (opened in a side panel) ----- */

type InspectorTab = "request" | "response" | "source" | "attempts" | "correct";

export function Inspector({
  jobId,
  row,
  purpose,
  templateVersion,
  testMode,
  onRetry,
  onNextFailed,
  hasNextFailed
}: {
  jobId: string;
  row: JobRow;
  purpose: string;
  templateVersion?: number | null;
  testMode: boolean;
  onRetry: (opts: { fromStart?: boolean; confirmNotApplied?: boolean }) => void;
  onNextFailed: () => void;
  hasNextFailed: boolean;
}) {
  const [tab, setTab] = useState<InspectorTab>("request");
  const [stepIdx, setStepIdx] = useState<number | null>(null);
  const stepsQ = useQuery({
    queryKey: ["job-row-steps", jobId, row.row_index],
    queryFn: () => apiFetch<{ items: JobRowStep[] }>(`/jobs/${jobId}/rows/${row.row_index}/steps`)
  });
  const steps = stepsQ.data?.items ?? [];
  const multi = steps.length > 0;
  const current = multi ? steps[stepIdx ?? Math.max(0, steps.findIndex((s) => s.status !== "succeeded"))] ?? steps[steps.length - 1] : null;
  const explained = explainFailure(row);
  const idBase = `row-${row.row_index}`;
  const request = multi ? current?.request_json : row.payload_json;
  const response = multi ? current?.response_json : row.response_json;
  const url = multi ? current?.request_url : undefined;
  const http = multi ? current?.response_status : httpStatusFromError(row.last_error);
  const sent = row.status !== "pending";
  const correctable = testMode && (row.status === "failed" || row.status === "unresolved");

  return (
    <div className="px-5 py-4" id={`${idBase}-inspector`}>
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          {explained ? (
            <>
              <div className="text-[15px] text-slate-950">{explained.headline} <span className="text-slate-700">{explained.action}</span></div>
            </>
          ) : (
            <div className="text-[15px] text-slate-950">{row.status === "succeeded" ? "The destination accepted this record." : "This record has not been sent yet."}</div>
          )}
          <div className="mt-0.5 text-[13px] text-slate-500">
            {testMode ? (
              <span className="mr-2 align-middle">
                <Tag>Test mode</Tag>
              </span>
            ) : null}
            Row {row.row_index} · {purpose}
            {templateVersion ? ` v${templateVersion}` : ""}
            {multi ? ` · Step ${(current?.step_index ?? 0) + 1} of ${steps.length}` : " · 1 step"}
          </div>
        </div>
        <div className="flex shrink-0 flex-wrap gap-2">
          {correctable ? (
            <Button size="sm" onClick={() => setTab("correct")} data-testid="edit-and-retry">
              Edit and retry
            </Button>
          ) : null}
          {row.status === "failed" || row.status === "blocked" ? (
            <>
              <Button size="sm" variant={correctable ? "secondary" : "default"} onClick={() => onRetry({})}>Retry this row</Button>
              <Button
                size="sm"
                variant="secondary"
                title="Re-runs every step, including ones that already succeeded. Only safe if earlier calls are idempotent."
                onClick={() => window.confirm("Retry from the first step? Previously successful destination calls will run again and must be idempotent.") && onRetry({ fromStart: true })}
              >
                Retry from start
              </Button>
            </>
          ) : null}
          {row.status === "unresolved" ? (
            <Button size="sm" variant="secondary" title={UNRESOLVED_CONFIRM} onClick={() => confirmNotApplied(row.row_index) && onRetry({ confirmNotApplied: true })}>
              Not applied — retry
            </Button>
          ) : null}
          {hasNextFailed ? (
            <Button size="sm" variant="ghost" onClick={onNextFailed}>
              Next failed row <ChevronRight className="h-3.5 w-3.5" />
            </Button>
          ) : null}
        </div>
      </div>

      <div className="mt-4">
        <Tabs
          idBase={idBase}
          value={tab}
          onChange={setTab}
          tabs={[
            { id: "request", label: "Request" },
            { id: "response", label: "Response" },
            { id: "source", label: "Source" },
            { id: "attempts", label: "Attempts", count: row.attempts },
            ...(correctable ? [{ id: "correct" as const, label: "Edit & retry" }] : [])
          ]}
        />
      </div>

      {multi && (tab === "request" || tab === "response") ? (
        <div className="mt-3 flex flex-wrap items-center gap-2 text-[13px] text-slate-500">
          <span>Step</span>
          <div className="flex gap-1" role="group" aria-label="Select API step">
            {steps.map((s, i) => (
              <button
                key={s.step_index}
                type="button"
                onClick={() => setStepIdx(i)}
                aria-pressed={current?.step_index === s.step_index}
                className={clsx(
                  "rounded px-2 py-0.5 ring-1",
                  current?.step_index === s.step_index ? "bg-slate-100 text-slate-950 ring-slate-300" : "text-slate-500 ring-transparent hover:text-slate-800"
                )}
              >
                {s.step_index + 1}. {s.step_name}
                <span className={clsx("ml-1.5", s.status === "succeeded" ? "text-emerald-600" : s.status === "failed" ? "text-rose-600" : s.status === "unresolved" ? "text-amber-600" : "text-slate-500")}>{s.status}</span>
              </button>
            ))}
          </div>
        </div>
      ) : null}

      <div className="mt-3" role="tabpanel" id={`${idBase}-panel-${tab}`} aria-labelledby={`${idBase}-tab-${tab}`}>
        {tab === "request" ? (
          <div>
            <div className="mb-2 flex flex-wrap items-center justify-between gap-2 text-[13px]">
              <div className="min-w-0 truncate text-slate-700">
                {url ? (
                  <>
                    <span className="font-mono text-xs font-semibold text-slate-900">{current?.step_name ? "" : ""}</span>
                    <span className="font-mono text-xs text-slate-900">{url}</span>
                  </>
                ) : (
                  <span className="text-slate-500">{sent ? "Destination URL is not recorded for single-step runs." : "Not dispatched."}</span>
                )}
              </div>
              <div className="text-slate-500">
                {multi && current ? `Step ${current.step_index + 1} · ${current.step_name} · Attempt ${current.attempts}` : `Attempt ${row.attempts}`}
              </div>
            </div>
            <JsonView value={sent ? request : null} empty={sent ? "Request was not captured for this record." : "No request was sent."} label="Request payload" />
            <p className="mt-2 text-xs text-slate-500">{sent ? "Actual sent payload · Authorization header redacted" : "Shown once the record is dispatched; previews are not evidence of dispatch."}</p>
          </div>
        ) : null}
        {tab === "response" ? (
          <div>
            <div className="mb-2 flex flex-wrap items-center gap-3 text-[13px]">
              {http ? (
                <Chip tone={http >= 200 && http < 300 ? "ok" : http >= 500 || http === 429 ? "warn" : "fail"} icon={false}>
                  HTTP {http}
                </Chip>
              ) : (
                <span className="text-slate-500">No HTTP status recorded</span>
              )}
              {(multi ? current?.last_error : row.last_error) ? (
                <span className="min-w-0 flex-1 break-words text-rose-700" data-testid="row-error">
                  {multi ? current?.last_error : row.last_error}
                </span>
              ) : null}
            </div>
            <JsonView value={sent ? response : null} empty={sent ? "No response body was recorded." : "No request was sent, so there is no response."} label="Response body" />
          </div>
        ) : null}
        {tab === "source" ? (
          <div className="grid gap-3 md:grid-cols-[minmax(0,1fr)_minmax(0,1fr)]">
            <div>
              <div className="mb-2 text-[13px] text-slate-500">{row.input_revision ? `Columns as last sent (corrected, revision ${row.input_revision})` : "Original columns"}</div>
              {row.row_json && Object.keys(row.row_json).length ? (
                <dl className="divide-y divide-slate-200 rounded-md border border-slate-300 bg-slate-50">
                  {Object.entries(row.row_json).map(([k, v]) => (
                    <div key={k} className="grid grid-cols-[minmax(120px,0.4fr)_minmax(0,1fr)] gap-3 px-3 py-1.5 text-[13px]">
                      <dt className="truncate font-mono text-xs text-slate-500" title={k}>{k}</dt>
                      <dd className="min-w-0 break-words text-slate-900">{v === null || v === undefined ? <span className="text-slate-500">empty</span> : typeof v === "string" ? v : JSON.stringify(v)}</dd>
                    </div>
                  ))}
                </dl>
              ) : (
                <div className="rounded-md border border-dashed border-slate-300 px-4 py-6 text-center text-sm text-slate-500">The source record was not retained for this row.</div>
              )}
            </div>
            <div>
              <div className="mb-2 text-[13px] text-slate-500">Raw record as read</div>
              <JsonView value={row.row_json ?? null} empty="The source record was not retained for this row." label="Raw source record" />
            </div>
          </div>
        ) : null}
        {tab === "attempts" ? (
          <div>
            {stepsQ.isLoading ? <div className="text-sm text-slate-500">Loading attempts…</div> : null}
            <ol className="divide-y divide-slate-200 rounded-md border border-slate-300 bg-slate-50">
              {(multi ? steps : [null]).map((s, i) => (
                <li key={i} className="flex flex-wrap items-center gap-3 px-3 py-2 text-[13px]">
                  <span className="text-slate-900">{s ? `${s.step_index + 1}. ${s.step_name}` : "Destination call"}</span>
                  <Chip tone={rowTone((s ? (s.status as JobRow["status"]) : row.status))}>{s ? s.status : rowStatusLabel(row.status)}</Chip>
                  <span className="tnum text-slate-500">{s ? s.attempts : row.attempts} attempt{(s ? s.attempts : row.attempts) === 1 ? "" : "s"}</span>
                  {s?.response_status ? <span className="text-slate-500">HTTP {s.response_status}</span> : null}
                  <span className="ml-auto text-slate-500">{formatDateTime(s ? s.updated_at : row.updated_at)}</span>
                </li>
              ))}
            </ol>
            <p className="mt-2 text-xs text-slate-500">
              The Request and Response tabs show the latest attempt per step. A retry from corrected input keeps the evidence it replaced; those retries are listed below with their input revision.
            </p>
            <CorrectionAttempts jobId={jobId} rowIndex={row.row_index} />
          </div>
        ) : null}
        {tab === "correct" && correctable ? <CorrectionPanel jobId={jobId} rowIndex={row.row_index} onRetried={() => setTab("attempts")} /> : null}
      </div>
    </div>
  );
}
