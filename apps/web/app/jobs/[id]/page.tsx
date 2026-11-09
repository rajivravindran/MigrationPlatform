"use client";

import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";

import { Chip, Tabs, relativeTime } from "@/components/ops";
import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { ReconciliationPanel } from "@/components/reconciliation";
import { Button, ErrorState, LoadingState, formatDateTime } from "@/components/ui";
import { apiDownload, apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";
import { RunAgainDialog } from "@/components/run-again";
import { formatBytes, sourceSummary, type JobSource } from "@/lib/job-source";
import {
  PRIORITY_SOURCE_LABEL,
  SLA_LABEL,
  etaText,
  fairShareText,
  fmt,
  modeLabel,
  percent,
  queueText,
  rateText,
  shortDuration,
  slaTone,
  type IntakeFields,
  type JobLiveProgress,
  type JobProgress,
  type QueueInfo
} from "@/lib/progress";

import { Drawer, FilterChip, JobStatusChip, PriorityBadge, ProgressBar, SearchBox, displayStatus, errorMessage } from "../_components/bits";
import { Inspector, explainFailure, recordLabel, rowStatusLabel, rowTone, type JobRow } from "./inspector";

type Job = {
  id: number;
  status: JobLiveProgress["status"];
  totals_json: { processed?: number; failed?: number; unresolved?: number; total?: number };
  rule_template_id: number;
  rule_template_version?: number | null;
  template_name?: string | null;
  started_at?: string;
  finished_at?: string;
  batch_id?: number | null;
  source?: JobSource;
  source_ref?: JobSource;
  last_error?: string | null;
  export_status?: "pending" | "succeeded" | "failed" | null;
  export_error?: string | null;
  campaign_name?: string | null;
  environment?: string | null;
  execution_mode?: "standard" | "test";
  progress?: JobProgress;
  queue?: QueueInfo;
} & IntakeFields;

type RowsPage = {
  items: JobRow[];
  total: number;
  counts: { all: number; succeeded: number; failed: number; unresolved: number; blocked?: number; in_flight: number; skipped?: number };
  counts_exact?: boolean;
};

type ActivityItem = { at: string; source: string; action: string; actor?: string | null; text: string };

const ROW_PX = 37;
const ROW_FILTERS = [
  ["all", "All"],
  ["succeeded", "Succeeded"],
  ["failed", "Failed"],
  ["unresolved", "Unresolved"],
  ["blocked", "Blocked"],
  ["in_flight", "In flight"]
] as const;
type RowFilter = (typeof ROW_FILTERS)[number][0];

function resultText(r: JobRow): string {
  if (r.status === "failed" || r.status === "unresolved" || r.status === "blocked") return r.last_error ?? explainFailure(r)?.headline ?? "";
  if (r.status === "succeeded") {
    const resp = r.response_json;
    if (resp && typeof resp === "object" && !Array.isArray(resp)) {
      const id = Object.entries(resp as Record<string, unknown>).find(([k, v]) => /(^id$|_id$|Id$)/.test(k) && (typeof v === "string" || typeof v === "number"));
      if (id) return `${id[0]} ${String(id[1])}`;
    }
    return "accepted";
  }
  return r.status === "running" ? "sent, awaiting response" : "not started";
}

/* ----- Records ----- */

function RecordsTab({ jobId, active, onOpen }: { jobId: string; active: boolean; onOpen: (r: JobRow) => void }) {
  const [filter, setFilter] = useState<RowFilter>("all");
  const [q, setQ] = useState("");
  const [page, setPage] = useState(1);
  const { ref, size } = usePageSize(ROW_PX, 8);
  const params = new URLSearchParams({ page: String(page), page_size: String(size) });
  if (filter !== "all") params.set("status", filter);
  if (q) params.set("q", q);
  const rows = useQuery({
    queryKey: ["job-rows-page", jobId, params.toString()],
    queryFn: () => apiFetch<RowsPage>(`/jobs/${jobId}/rows?${params}`),
    refetchInterval: active && !q ? 5000 : 30_000,
    placeholderData: keepPreviousData
  });
  const counts = rows.data?.counts;
  return (
    <div className="flex h-full min-h-0 flex-col" role="tabpanel" id="job-view-panel-records" aria-labelledby="job-view-tab-records">
      <div className="flex shrink-0 items-center gap-1.5 border-b border-slate-200 px-3 py-2">
        {ROW_FILTERS.map(([f, label]) => (
          <FilterChip
            key={f}
            active={filter === f}
            label={label}
            count={counts ? counts[f] ?? 0 : null}
            tone={f === "failed" ? "fail" : f === "unresolved" || f === "blocked" ? "warn" : undefined}
            onClick={() => {
              setFilter(f);
              setPage(1);
            }}
          />
        ))}
        <SearchBox
          className="ml-auto w-56"
          value={q}
          onChange={(v) => {
            setQ(v);
            setPage(1);
          }}
          placeholder="Row number, value or error"
          label="Find records"
        />
      </div>
      <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
        <table className="w-full table-fixed border-collapse text-[13px]">
          <thead>
            <tr className="bg-slate-50 text-left text-[12px] text-slate-500">
              <th className="w-[9%] px-3 py-1.5 font-semibold">Row</th>
              <th className="w-[24%] px-3 py-1.5 font-semibold">Record</th>
              <th className="w-[13%] px-3 py-1.5 font-semibold">Status</th>
              <th className="w-[7%] px-3 py-1.5 text-right font-semibold">Tries</th>
              <th className="px-3 py-1.5 font-semibold">Result</th>
              <th className="w-[12%] px-3 py-1.5 font-semibold">Updated</th>
            </tr>
          </thead>
          <tbody>
            {(rows.data?.items ?? []).map((r) => {
              const label = recordLabel(r);
              return (
                <tr
                  key={r.row_index}
                  className="h-[37px] cursor-pointer border-t border-slate-100 hover:bg-slate-50"
                  onClick={() => onOpen(r)}
                  data-testid={`row-${r.row_index}`}
                >
                  <td className="tnum px-3 text-slate-600">
                    <button type="button" className="text-brand-700 hover:underline" onClick={(e) => { e.stopPropagation(); onOpen(r); }} aria-label={`Open row ${r.row_index}`}>
                      {r.row_index.toLocaleString()}
                    </button>
                  </td>
                  <td className="truncate px-3 text-slate-900" title={label ? `${label.key}: ${label.value}` : undefined}>{label?.value ?? "—"}</td>
                  <td className="px-3"><Chip tone={rowTone(r.status)}>{rowStatusLabel(r.status)}</Chip></td>
                  <td className="tnum px-3 text-right text-slate-600">{r.attempts}</td>
                  <td className={clsx("truncate px-3 text-[12px]", r.status === "failed" ? "text-rose-700" : r.status === "unresolved" || r.status === "blocked" ? "text-amber-700" : "text-slate-600")} title={resultText(r)}>
                    {resultText(r)}
                  </td>
                  <td className="truncate px-3 text-[12px] text-slate-500">{relativeTime(r.updated_at)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
        {rows.data && rows.data.items.length === 0 ? (
          <div className="px-4 py-8 text-center text-[13px] text-slate-500">{q || filter !== "all" ? "No record matches." : "No records have been read yet."}</div>
        ) : null}
        {rows.error ? <div className="p-3"><ErrorState error={rows.error} retry={() => rows.refetch()} /></div> : null}
      </div>
      <Pager page={page} pageSize={size} total={rows.data?.total ?? 0} onPage={setPage} />
    </div>
  );
}

/* ----- Activity ----- */

function ActivityTab({ jobId, active }: { jobId: string; active: boolean }) {
  const [page, setPage] = useState(1);
  const { ref, size } = usePageSize(33, 10);
  const q = useQuery({
    queryKey: ["job-activity", jobId, page, size],
    queryFn: () => apiFetch<{ items: ActivityItem[]; total: number }>(`/jobs/${jobId}/timeline?page=${page}&page_size=${size}`),
    refetchInterval: active ? 10_000 : false,
    placeholderData: keepPreviousData
  });
  return (
    <div className="flex h-full min-h-0 flex-col" role="tabpanel" id="job-view-panel-activity" aria-labelledby="job-view-tab-activity">
      <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
        <ol>
          {(q.data?.items ?? []).map((e, i) => (
            <li key={`${e.at}-${i}`} className="flex h-[33px] items-center gap-3 border-b border-slate-100 px-4 text-[13px]">
              <span className="tnum w-36 shrink-0 text-slate-500" title={formatDateTime(e.at)}>
                {new Date(e.at).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", second: "2-digit" })}
              </span>
              <span className="truncate text-slate-800" title={e.text}>{e.text}</span>
            </li>
          ))}
        </ol>
        {q.data && q.data.items.length === 0 ? <div className="px-4 py-8 text-center text-[13px] text-slate-500">No activity recorded yet.</div> : null}
      </div>
      <Pager page={page} pageSize={size} total={q.data?.total ?? 0} onPage={setPage} />
    </div>
  );
}

/* ----- Right column ----- */

function ThroughputChart({ p }: { p?: JobLiveProgress }) {
  const series = p?.series ?? [];
  const dest = p?.destinations?.[0];
  const quota = dest ? dest.limit_rps / Math.max(1, dest.calls_per_record) : null;
  const top = Math.max(quota ?? 0, ...series.map((s) => s.rps), 1);
  const last = series.length ? series[series.length - 1].rps : null;
  return (
    <Panel title="Records per second" actions={<span className="text-[12px] text-slate-500">last {Math.round((p?.window_seconds ?? 300) / 60)} min{quota ? ` · quota ${fmt(quota)}/s` : ""}</span>} className="shrink-0">
      <div className="px-4 pb-2 pt-3">
        <div className="relative flex h-20 items-end gap-[2px]" role="img" aria-label={last === null ? "No throughput samples yet" : `Throughput ${rateText(last)} against a quota of ${quota ? fmt(quota) : "unknown"} per second`}>
          {quota ? <div className="absolute inset-x-0 border-t border-dashed border-amber-500" style={{ bottom: `${(quota / top) * 100}%` }} aria-hidden /> : null}
          {series.length === 0 ? (
            <div className="m-auto text-[12px] text-slate-500">{p?.status === "running" ? "Measuring…" : "No samples for this job."}</div>
          ) : (
            series.map((s, i) => (
              <div
                key={s.at}
                className={clsx("flex-1 rounded-t-sm", i === series.length - 1 ? "bg-brand-600" : "bg-brand-300")}
                style={{ height: `${Math.max(2, (s.rps / top) * 100)}%` }}
                title={`${new Date(s.at).toLocaleTimeString()} · ${rateText(s.rps)}`}
              />
            ))
          )}
        </div>
        {p?.capacity?.[0] && p.capacity[0].jobs.length > 1 ? (
          <div className="mt-1 truncate text-[11.5px] text-slate-600">
            Shares {p.capacity[0].destination} with {p.capacity[0].jobs.filter((j) => j.job_id !== p.id).map((j) => `#${j.job_id}`).join(", ")} · {Math.round(p.capacity[0].used_pct ?? 0)}% of its limit used
          </div>
        ) : null}
      </div>
    </Panel>
  );
}

function LatestFailures({ jobId, total, active, onOpen }: { jobId: string; total: number; active: boolean; onOpen: (r: JobRow) => void }) {
  const q = useQuery({
    queryKey: ["job-latest-failures", jobId],
    queryFn: () => apiFetch<RowsPage>(`/jobs/${jobId}/rows?status=failed&sort=recent&page=1&page_size=4`),
    refetchInterval: active ? 5000 : 30_000
  });
  return (
    <Panel
      title="Latest failures"
      className="min-h-0 flex-1"
      bodyClassName="overflow-hidden"
      actions={total > 0 ? <Link href={`/exceptions?job_id=${jobId}`} className="text-[12.5px] text-brand-700 hover:underline">All {fmt(total)} in Exceptions →</Link> : null}
    >
      {(q.data?.items ?? []).length === 0 ? (
        <div className="px-4 py-3 text-[13px] text-slate-500">No failed records.</div>
      ) : (
        <ul>
          {(q.data?.items ?? []).map((r) => (
            <li key={r.row_index} className="border-b border-slate-100 px-4 py-1.5">
              <button type="button" onClick={() => onOpen(r)} className="block w-full text-left">
                <div className="flex gap-2 text-[12.5px]">
                  <span className="truncate font-semibold text-slate-900">{recordLabel(r)?.value ?? "Record"} · row {r.row_index.toLocaleString()}</span>
                  <span className="ml-auto shrink-0 text-slate-500">{r.updated_at ? new Date(r.updated_at).toLocaleTimeString() : ""}</span>
                </div>
                <div className="truncate text-[12px] text-rose-700">{r.last_error ?? "failed"}</div>
              </button>
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

function RunDetails({ job, p }: { job: Job; p?: JobLiveProgress }) {
  const s = sourceSummary(job);
  const items: [string, React.ReactNode][] = [
    ["Source", [p?.file ?? s.filename ?? "—", p?.expected ? `${fmt(p.expected)} rows` : null, formatBytes(s.size)].filter(Boolean).join(" · ")],
    [
      "Destination",
      p?.destinations?.length
        ? p.destinations.map((d) => `${d.destination}${d.calls_per_record > 1 ? ` · ${d.calls_per_record} calls per record` : ""}`).join("; ")
        : "—"
    ],
    ["Campaign", job.campaign_name ?? "—"],
    ["Mode", `${job.execution_mode === "test" ? "Test" : "Standard"} · ${p?.mode?.rows === "independent" ? `parallel rows ×${p.mode.max_parallel_rows}` : "one row at a time"}`],
    [
      "Priority",
      <span key="p" title={job.priority_reason ?? undefined} data-testid="job-priority">
        <PriorityBadge band={job.priority} /> {PRIORITY_SOURCE_LABEL[job.priority_source ?? "default"] ?? job.priority_source}
        {job.priority_reason ? ` · ${job.priority_reason}` : ""}
        {job.queue_state === "admitted" && job.queued_at && job.admitted_at
          ? ` · waited ${shortDuration((new Date(job.admitted_at).getTime() - new Date(job.queued_at).getTime()) / 1000)} to start`
          : ""}
      </span>
    ],
    [
      "Template",
      <Link key="t" href={`/templates/${job.rule_template_id}`} className="text-brand-700 hover:underline">
        {job.template_name ?? `#${job.rule_template_id}`} v{job.rule_template_version}
      </Link>
    ]
  ];
  if (job.batch_id) items.push(["Package", <Link key="b" href={`/batches/${job.batch_id}`} className="text-brand-700 hover:underline">#{job.batch_id}</Link>]);
  return (
    <Panel className="shrink-0" bodyClassName="grid grid-cols-[88px_minmax(0,1fr)] gap-x-3 gap-y-1 px-4 py-2.5 text-[12.5px]">
      {items.map(([k, v]) => (
        <div key={k} className="contents">
          <span className="text-slate-500">{k}</span>
          <span className="truncate text-slate-800">{v}</span>
        </div>
      ))}
    </Panel>
  );
}

/* ----- Page ----- */

function JobDetail({ id }: { id: string }) {
  const client = useQueryClient();
  const search = useSearchParams();
  const canControl = useCan("control_job");
  const [view, setView] = useState<"records" | "activity" | "reconciliation">(search.get("tab") === "reconciliation" ? "reconciliation" : search.get("tab") === "activity" ? "activity" : "records");
  const [open, setOpen] = useState<JobRow | null>(null);

  const jobQ = useQuery({ queryKey: ["job", id], queryFn: () => apiFetch<Job>(`/jobs/${id}`), refetchInterval: 5000 });
  const active = ["pending", "running", "paused"].includes(jobQ.data?.status ?? "");
  const progQ = useQuery({
    queryKey: ["job-progress", id],
    queryFn: () => apiFetch<JobLiveProgress>(`/jobs/${id}/progress`),
    refetchInterval: active || !jobQ.data ? 5000 : 30_000
  });

  const fetchRow = useCallback(
    async (path: string) => {
      const res = await apiFetch<{ items: JobRow[] }>(`/jobs/${id}/rows?${path}`);
      return res.items[0] ?? null;
    },
    [id]
  );
  // ?row=N (links from Exceptions) opens that row's inspector.
  const linked = search.get("row");
  useEffect(() => {
    if (linked === null || !/^\d+$/.test(linked)) return;
    fetchRow(`cursor=${Number(linked) - 1}&limit=1`)
      .then((r) => r && r.row_index === Number(linked) && setOpen(r))
      .catch(() => undefined);
  }, [linked, fetchRow]);

  const refresh = () => {
    for (const k of ["job", "job-progress", "job-rows-page", "job-latest-failures", "job-activity"]) client.invalidateQueries({ queryKey: [k, id] });
  };
  // DEF-022: the status chip and the progress band poll separately; when the
  // job reaches a final status, refetch the counts at once so the page never
  // shows "Succeeded" next to "345 of 400 · 86%" until the next poll.
  const status = jobQ.data?.status;
  const lastStatus = useRef(status);
  useEffect(() => {
    const was = lastStatus.current;
    lastStatus.current = status;
    if (was && status && was !== status) {
      for (const k of ["job-progress", "job-rows-page", "job-latest-failures", "job-activity"]) client.invalidateQueries({ queryKey: [k, id] });
    }
  }, [status, client, id]);
  const control = (path: string, done: string) => ({
    mutationFn: () => apiFetch(`/jobs/${id}/${path}`, { method: "POST" }),
    onSuccess: () => {
      toast.success(done);
      refresh();
    },
    onError: (err: unknown) => toast.error(errorMessage(err))
  });
  const pause = useMutation(control("pause", "Paused"));
  const resume = useMutation(control("resume", "Resumed"));
  const cancel = useMutation(control("cancel", "Cancelled"));
  const retryAll = useMutation(control("retry-failed", "Retrying failed rows"));
  const retryExport = useMutation(control("export", "Export restarted"));
  const retryOne = useMutation({
    mutationFn: ({ rowIndex, fromStart, confirmNotApplied }: { rowIndex: number; fromStart?: boolean; confirmNotApplied?: boolean }) =>
      apiFetch(`/jobs/${id}/rows/${rowIndex}/retry`, { method: "POST", body: JSON.stringify({ from_start: fromStart ?? false, confirm_not_applied: confirmNotApplied ?? false }) }),
    onSuccess: (_r, v) => {
      toast.success(`Row ${v.rowIndex} queued for retry${v.fromStart ? " (from start)" : ""}`);
      refresh();
      client.invalidateQueries({ queryKey: ["job-row-steps", id, v.rowIndex] });
      window.setTimeout(() => fetchRow(`cursor=${v.rowIndex - 1}&limit=1`).then((r) => r && setOpen((cur) => (cur?.row_index === r.row_index ? r : cur))), 1500);
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  const nextFailed = useQuery({
    queryKey: ["job-next-failed", id, open?.row_index],
    queryFn: () => fetchRow(`status=failed&cursor=${open?.row_index}&limit=1`),
    enabled: !!open
  });

  const p = progQ.data;
  const job = jobQ.data;
  const pct = p ? percent(p.done, p.expected) : null;
  const terminal = job ? ["succeeded", "failed", "cancelled"].includes(job.status) : false;
  const failedTotal = (p?.failed ?? 0) + (p?.unresolved ?? 0);
  const kpis = useMemo(
    () =>
      p
        ? ([
            ["Succeeded", fmt(p.processed), "accepted by the destination", "text-emerald-700"],
            ["Failed", fmt(p.failed), p.failed ? "see Exceptions" : "none so far", "text-rose-700"],
            ["Unresolved", fmt(p.unresolved), "outcome being checked", "text-amber-700"],
            ["In flight", fmt(p.in_flight), "sent, awaiting response", "text-slate-950"],
            ["Remaining", p.remaining === null ? "—" : fmt(p.remaining), p.remaining === null ? "total not known yet" : "not started yet", "text-slate-950"]
          ] as const)
        : [],
    [p]
  );

  if (jobQ.isLoading) return <LoadingState label="Loading job" />;
  if (jobQ.error || !job) return <ErrorState error={jobQ.error} retry={() => jobQ.refetch()} />;
  const name = job.template_name ?? p?.template_name ?? `Template #${job.rule_template_id}`;
  const started = job.started_at ? new Date(job.started_at) : null;

  const header = (
    <div className="flex items-start gap-4">
      <div className="min-w-0">
        <div className="flex items-baseline gap-3">
          <nav aria-label="Breadcrumb" className="shrink-0 text-[13px] text-slate-500">
            <Link href="/jobs" className="hover:underline">Jobs</Link> › <span aria-current="page">Job #{job.id}</span>
          </nav>
          <h1 className="truncate text-[22px] font-semibold text-slate-950" data-testid="job-title">{name}</h1>
        </div>
        <div className="truncate text-[13px] text-slate-600">
          {p?.file ?? sourceSummary(job).filename ?? "source"} → {p?.destination ?? "destination"} · template v{job.rule_template_version}
          {started ? ` · started ${started.toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}` : " · not started"}
          {p?.created_by_email ? ` by ${p.created_by_email}` : ""}
          {job.execution_mode === "test" ? " · test run" : ""}
        </div>
      </div>
      <div className="ml-auto flex shrink-0 items-center gap-2">
        <span data-testid="job-status" data-status={job.status}>
          {displayStatus(job) === "queued" ? (
            <JobStatusChip status="queued" suffix={job.queue_position ? `No. ${job.queue_position}` : undefined} />
          ) : (
            <JobStatusChip status={job.status} suffix={job.status === "running" ? modeLabel(p?.mode) : undefined} />
          )}
        </span>
        {canControl && job.status === "running" ? <Button size="sm" variant="secondary" onClick={() => pause.mutate()} disabled={pause.isPending}>Pause</Button> : null}
        {canControl && job.status === "paused" ? <Button size="sm" variant="secondary" onClick={() => resume.mutate()} disabled={resume.isPending}>Resume</Button> : null}
        {canControl && active ? (
          <Button size="sm" variant="danger" onClick={() => window.confirm("Cancel this job? In-flight calls may finish; completed writes are not undone.") && cancel.mutate()}>
            Cancel
          </Button>
        ) : null}
        {canControl && terminal && (p?.failed ?? 0) > 0 ? <Button size="sm" onClick={() => retryAll.mutate()} disabled={retryAll.isPending}>Retry failed</Button> : null}
        {terminal ? (
          <Button size="sm" variant="secondary" onClick={() => apiDownload(`/jobs/${job.id}/results`, `job-${job.id}-results.csv`).catch((err) => toast.error(errorMessage(err)))}>
            Download results
          </Button>
        ) : null}
        {terminal && failedTotal > 0 ? (
          <Button size="sm" variant="secondary" title="Failed and unresolved rows only" onClick={() => apiDownload(`/jobs/${job.id}/results?failed=true`, `job-${job.id}-failed.csv`).catch((err) => toast.error(errorMessage(err)))}>
            Download failures
          </Button>
        ) : null}
        {canControl && job.export_status === "failed" ? <Button size="sm" variant="secondary" onClick={() => retryExport.mutate()}>Retry export</Button> : null}
        {canControl && terminal ? <RunAgainDialog jobId={job.id} /> : null}
      </div>
    </div>
  );

  return (
    <FitPage header={header}>
      {job.last_error || job.export_status === "failed" ? (
        <div className="shrink-0 truncate rounded-md border border-rose-200 bg-rose-50 px-3 py-1.5 text-[12.5px] text-rose-800" data-testid="job-error" title={job.last_error ?? job.export_error ?? undefined}>
          {job.last_error
            ? `The job stopped before every record was read: ${job.last_error}`
            : `The results export failed (the job outcome is unaffected): ${job.export_error ?? ""}`}
        </div>
      ) : null}

      <section aria-label="Progress" className="shrink-0 rounded-lg border border-slate-200 bg-white px-4 py-2.5" data-testid="job-progress">
        <div className="flex flex-wrap items-end gap-x-8 gap-y-1">
          <div className="min-w-0">
            <span className="tnum text-[26px] font-semibold leading-none text-slate-950">{fmt(p?.done ?? 0)}</span>
            <span className="ml-2 text-[14px] text-slate-600">
              {p?.expected ? `of ${fmt(p.expected)} records · ${pct?.toFixed(pct >= 99.95 ? 0 : 1)}%` : "records processed · total not known yet"}
            </span>
          </div>
          <div className="ml-auto flex gap-8 text-[12px] text-slate-500">
            <div>
              <div className="tnum text-[16px] font-semibold text-slate-950" data-testid="job-eta">{p ? etaText(p) : "—"}</div>
              {p?.completes_at && active ? `left (ETA ${new Date(p.completes_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })})` : "left"}
            </div>
            <div>
              <div className="tnum text-[16px] font-semibold text-slate-950">{rateText(p?.rate_rps)}</div>
              current rate
            </div>
            <div>
              <div className="tnum text-[16px] font-semibold text-slate-950">{shortDuration(p?.elapsed_seconds)}</div>
              {terminal ? "took" : "elapsed"}
            </div>
            {job.progress?.sla ? (
              <div title={job.progress.sla.reason}>
                <div className="pt-0.5"><Chip tone={slaTone(job.progress.sla.state)}>{SLA_LABEL[job.progress.sla.state]}</Chip></div>
                SLA
              </div>
            ) : null}
          </div>
        </div>
        <ProgressBar className="mt-2" size="lg" pct={pct ?? (terminal ? 100 : null)} failedPct={p?.expected ? (failedTotal / p.expected) * 100 : 0} />
        {displayStatus(job) === "queued" ? (
          <div className="mt-1 truncate text-[12px] text-slate-700" data-testid="job-queued" title={fairShareText(job.queue)}>
            Waiting to start: {queueText(job.queue_position ?? p?.queue_position, job.queue)} · waiting {shortDuration(p?.queue_wait_seconds)}. {fairShareText(job.queue)}
          </div>
        ) : null}
        {job.progress?.stalled ? (
          <div className="mt-1 text-[12px] text-amber-700" data-testid="job-stalled">
            No record has reached an outcome since {formatDateTime(job.progress.stalled.since)} (threshold {job.progress.stalled.threshold_minutes} min).
          </div>
        ) : null}
      </section>

      <div className="grid shrink-0 grid-cols-5 gap-3">
        {kpis.map(([label, value, hint, tone]) => (
          <div key={label} className="rounded-lg border border-slate-200 bg-white px-3 py-2">
            <div className="text-[12px] text-slate-500">{label}</div>
            <div className={clsx("tnum text-[20px] font-semibold leading-tight", tone)}>{value}</div>
            <div className="truncate text-[11.5px] text-slate-500">{hint}</div>
          </div>
        ))}
      </div>

      <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-[minmax(0,1fr)_320px] xl:grid-cols-[minmax(0,1fr)_360px]">
        <section aria-label="Records" className="flex min-h-0 flex-col overflow-hidden rounded-lg border border-slate-200 bg-white">
          <div className="shrink-0 px-4 pt-1.5">
            <Tabs
              idBase="job-view"
              value={view}
              onChange={setView}
              tabs={[
                { id: "records", label: "Records" },
                { id: "activity", label: "Activity" },
                { id: "reconciliation", label: "Reconciliation" }
              ]}
            />
          </div>
          <div className="min-h-0 flex-1">
            {view === "records" ? <RecordsTab jobId={id} active={active} onOpen={setOpen} /> : null}
            {view === "activity" ? <ActivityTab jobId={id} active={active} /> : null}
            {view === "reconciliation" ? (
              <div className="h-full overflow-y-auto p-4" role="tabpanel" id="job-view-panel-reconciliation" aria-labelledby="job-view-tab-reconciliation">
                <ReconciliationPanel
                  jobId={id}
                  terminal={terminal}
                  canOperate={canControl}
                  onOpenRow={(rowIndex) => fetchRow(`cursor=${rowIndex - 1}&limit=1`).then((r) => r && setOpen(r))}
                />
              </div>
            ) : null}
          </div>
        </section>
        <div className="hidden min-h-0 flex-col gap-3 lg:flex">
          <ThroughputChart p={p} />
          <LatestFailures jobId={id} total={failedTotal} active={active} onOpen={setOpen} />
          <RunDetails job={job} p={p} />
        </div>
      </div>

      {open ? (
        <Drawer title={`Row ${open.row_index.toLocaleString()} · ${recordLabel(open)?.value ?? name}`} onClose={() => setOpen(null)}>
          <Inspector
            jobId={id}
            row={open}
            purpose={name}
            templateVersion={job.rule_template_version}
            testMode={job.execution_mode === "test"}
            onRetry={(opts) => (canControl ? retryOne.mutate({ rowIndex: open.row_index, ...opts }) : toast.error("Your role cannot retry rows."))}
            hasNextFailed={!!nextFailed.data}
            onNextFailed={() => nextFailed.data && setOpen(nextFailed.data)}
          />
        </Drawer>
      ) : null}
    </FitPage>
  );
}

export default function JobDetailPage({ params }: { params: { id: string } }) {
  return (
    <Suspense fallback={<LoadingState label="Loading job" />}>
      <JobDetail id={params.id} />
    </Suspense>
  );
}
