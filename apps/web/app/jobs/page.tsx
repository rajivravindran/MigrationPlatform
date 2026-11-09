"use client";

import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import { ChevronLeft, ChevronRight, Upload, X } from "lucide-react";
import Link from "next/link";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { Suspense, useCallback, useMemo, useState } from "react";

import { relativeTime } from "@/components/ops";
import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Button, ErrorState } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCampaign, withFilter } from "@/lib/campaign";
import { useCan } from "@/lib/can";
import { sourceListLabel, type JobSource } from "@/lib/job-source";
import {
  PRIORITY_SOURCE_LABEL,
  etaText,
  fairShareText,
  fmt,
  modeLabel,
  percent,
  progressText,
  rateText,
  shortDuration,
  type Capacity,
  type IntakeFields,
  type LiveJob,
  type QueueInfo
} from "@/lib/progress";

import { FilterChip, JobStatusChip, PriorityBadge, ProgressBar, SearchBox, SHARE_COLORS, displayStatus } from "./_components/bits";
import { UploadDialog } from "./_components/UploadDialog";

type Job = {
  id: number;
  rule_template_id: number;
  rule_template_version?: number | null;
  template_name?: string | null;
  status: LiveJob["status"];
  totals_json: { processed?: number; failed?: number; unresolved?: number; total?: number; expected?: number };
  expected_rows?: number | null;
  started_at?: string | null;
  finished_at?: string | null;
  paused_at?: string | null;
  created_at?: string;
  batch_id?: number | null;
  source?: JobSource;
  source_ref?: JobSource;
  execution_mode?: "standard" | "test";
} & IntakeFields;

type Running = { items: LiveJob[]; combined_rps: number; sample_seconds?: number; queue?: QueueInfo };

type JobsPage = {
  items: Job[];
  total: number;
  counts: Record<string, number>;
  page: number;
  page_size: number;
};

const FILTERS = [
  ["all", "All"],
  ["running", "Running"],
  ["paused", "Paused"],
  ["succeeded", "Succeeded"],
  ["failed", "Failed"],
  ["cancelled", "Cancelled"]
] as const;
type Filter = (typeof FILTERS)[number][0];

/** Rows of the Running now table shown at once; more are paged. */
const RUNNING_ROWS = 3;
/** Rows of the Waiting to start table shown at once; more are paged. */
const QUEUE_ROWS = 3;
/** Height of one All jobs row, for sizing the page to the panel. */
const ROW_PX = 37;

function duration(job: Job): string {
  if (!job.started_at) return "—";
  const start = new Date(job.started_at).getTime();
  if (job.status === "paused") return job.paused_at ? `paused ${new Date(job.paused_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}` : "paused";
  const end = job.finished_at ? new Date(job.finished_at).getTime() : Date.now();
  const text = shortDuration((end - start) / 1000);
  return job.finished_at ? text : `${text} so far`;
}

function Paging({ page, pages, total, rows, label, onPage }: { page: number; pages: number; total: number; rows: number; label: string; onPage: (p: number) => void }) {
  if (pages <= 1) return null;
  return (
    <span className="flex items-center gap-1 text-[12px] text-slate-600">
      <button type="button" aria-label={`Previous ${label}`} disabled={page === 0} onClick={() => onPage(page - 1)} className="rounded p-0.5 hover:bg-slate-100 disabled:opacity-40">
        <ChevronLeft className="h-4 w-4" />
      </button>
      {page * rows + 1}–{Math.min(total, (page + 1) * rows)} of {total}
      <button type="button" aria-label={`Next ${label}`} disabled={page >= pages - 1} onClick={() => onPage(page + 1)} className="rounded p-0.5 hover:bg-slate-100 disabled:opacity-40">
        <ChevronRight className="h-4 w-4" />
      </button>
    </span>
  );
}

/** Jobs waiting for a running-job slot (BL-007), in the order they start. */
function WaitingToStart({ queue }: { queue: QueueInfo }) {
  const [page, setPage] = useState(0);
  const items = queue.items ?? [];
  const pages = Math.max(1, Math.ceil(items.length / QUEUE_ROWS));
  const p = Math.min(page, pages - 1);
  const shown = items.slice(p * QUEUE_ROWS, (p + 1) * QUEUE_ROWS);
  return (
    <div className="border-t border-slate-200" data-testid="queue">
      <div className="flex items-center gap-3 px-4 py-1.5 text-[12px]">
        <span className="font-semibold text-slate-800">Waiting to start · {items.length}</span>
        <span className="hidden min-w-0 truncate text-slate-500 md:inline" title={fairShareText(queue)}>
          {queue.capped ? `at most ${queue.max_running} job${queue.max_running === 1 ? "" : "s"} run at once` : "no running-job limit set"} · {fairShareText(queue)}
        </span>
        <span className="ml-auto">
          <Paging page={p} pages={pages} total={items.length} rows={QUEUE_ROWS} label="queued jobs" onPage={setPage} />
        </span>
      </div>
      <table className="w-full table-fixed border-collapse text-[13px]">
        <thead>
          <tr className="bg-slate-50 text-left text-[12px] text-slate-500">
            <th className="w-[7%] px-4 py-1.5 font-semibold">Place</th>
            <th className="px-3 py-1.5 font-semibold">Job</th>
            <th className="w-[20%] px-3 py-1.5 font-semibold">Priority</th>
            <th className="w-[30%] px-3 py-1.5 font-semibold">Why</th>
            <th className="w-[12%] px-4 py-1.5 font-semibold">Waiting</th>
          </tr>
        </thead>
        <tbody>
          {shown.map((j) => (
            <tr key={j.id} className="border-t border-slate-100" data-testid={`queued-${j.id}`}>
              <td className="tnum px-4 py-1.5 font-semibold text-slate-800">{j.queue_position ? `No. ${j.queue_position}` : "—"}</td>
              <td className="truncate px-3 py-1.5">
                <Link href={`/jobs/${j.id}`} className="font-semibold text-brand-700 hover:underline">
                  #{j.id} · {j.template_name ?? `Template #${j.template_id}`}
                </Link>
                <span className="text-[12px] text-slate-500"> · {j.file}</span>
              </td>
              <td className="truncate px-3 py-1.5 text-[12px] text-slate-600">
                <PriorityBadge band={j.priority} /> {PRIORITY_SOURCE_LABEL[j.priority_source ?? "default"] ?? j.priority_source}
              </td>
              <td className="truncate px-3 py-1.5 text-[12px] text-slate-600" title={j.priority_reason ?? undefined}>{j.priority_reason ?? "—"}</td>
              <td className="tnum truncate px-4 py-1.5 text-slate-700">{shortDuration(j.queue_wait_seconds)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function RunningNow({ running, capacity }: { running?: Running; capacity?: Capacity[] }) {
  const [page, setPage] = useState(0);
  const items = running?.items ?? [];
  const pages = Math.max(1, Math.ceil(items.length / RUNNING_ROWS));
  const p = Math.min(page, pages - 1);
  const shown = items.slice(p * RUNNING_ROWS, (p + 1) * RUNNING_ROWS);
  const parallel = items.filter((j) => j.status === "running").length;
  const caps = [...(capacity ?? [])].sort((a, b) => b.used_rps - a.used_rps);
  const shownCaps = caps.slice(0, 2);
  const queued = running?.queue?.items?.length ?? 0;

  return (
    <Panel
      className="shrink-0"
      title={
        <span>
          Running now{items.length ? <span className="font-normal text-slate-500"> · {parallel} in parallel</span> : null}
          {queued ? <span className="font-normal text-slate-500"> · {queued} waiting</span> : null}
        </span>
      }
      actions={
        <>
          <span className="hidden text-[12px] text-slate-500 sm:inline">
            {items.length ? `combined ${rateText(running?.combined_rps)} · ` : ""}updates every 5 s
          </span>
          <Paging page={p} pages={pages} total={items.length} rows={RUNNING_ROWS} label="running jobs" onPage={setPage} />
        </>
      }
    >
      {items.length === 0 ? (
        <div className="px-4 py-4 text-[13px] text-slate-500" data-testid="running-empty">
          {running ? "Nothing is running. Jobs you start appear here with their progress, rate and ETA." : "Loading…"}
        </div>
      ) : (
        <table className="w-full table-fixed border-collapse text-[13px]" data-testid="running-now">
          <thead>
            <tr className="bg-slate-50 text-left text-[12px] text-slate-500">
              <th className="px-4 py-1.5 font-semibold">Job</th>
              <th className="w-[16%] px-3 py-1.5 font-semibold">Destination</th>
              <th className="w-[26%] px-3 py-1.5 font-semibold">Progress</th>
              <th className="w-[9%] px-3 py-1.5 text-right font-semibold">Rate</th>
              <th className="w-[8%] px-3 py-1.5 text-right font-semibold">Failed</th>
              <th className="w-[12%] px-4 py-1.5 font-semibold">ETA</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((j) => {
              const pct = percent(j.done, j.expected);
              const bad = j.failed + j.unresolved;
              return (
                <tr key={j.id} className="border-t border-slate-100 align-middle" data-testid={`running-${j.id}`}>
                  <td className="truncate px-4 py-1.5">
                    <Link href={`/jobs/${j.id}`} className="font-semibold text-brand-700 hover:underline">
                      #{j.id} · {j.template_name ?? `Template #${j.template_id}`}
                    </Link>{" "}
                    <PriorityBadge band={j.priority} title={j.priority_reason ?? undefined} />
                    <div className="truncate text-[12px] text-slate-500">
                      {j.file} · {j.status === "paused" ? "paused" : j.status === "pending" ? "starting" : modeLabel(j.mode)}
                      {j.execution_mode === "test" ? " · test" : ""}
                    </div>
                  </td>
                  <td className="truncate px-3 py-1.5 text-slate-700" title={j.destination ?? undefined}>{j.destination ?? "—"}</td>
                  <td className="px-3 py-1.5">
                    <ProgressBar pct={pct} failedPct={pct !== null && j.expected ? (bad / j.expected) * 100 : 0} />
                    <div className="tnum mt-0.5 truncate text-[12px] text-slate-600">{progressText(j.done, j.expected)}</div>
                  </td>
                  <td className="tnum px-3 py-1.5 text-right">{rateText(j.rate_rps)}</td>
                  <td className={clsx("tnum px-3 py-1.5 text-right", bad > 0 ? "text-rose-700" : "text-slate-500")}>{fmt(bad)}</td>
                  <td className="truncate px-4 py-1.5 text-slate-700" title={j.eta_reason ?? undefined}>{etaText(j)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      {running?.queue && queued > 0 ? <WaitingToStart queue={running.queue} /> : null}
      {shownCaps.length ? (
        <div className="grid gap-4 border-t border-slate-200 bg-slate-50 px-4 py-2 sm:grid-cols-2" data-testid="capacity">
          {shownCaps.map((c) => {
            const pct = c.limit_rps > 0 ? (c.used_rps / c.limit_rps) * 100 : 0;
            return (
              <div key={c.destination} className="min-w-0">
                <div className="flex justify-between gap-2 text-[12px]">
                  <span className="truncate font-semibold text-slate-800">
                    {c.destination} · limit {fmt(c.limit_rps)}/s{c.declared_limit ? "" : " (default)"}
                  </span>
                  <span className={clsx("shrink-0", pct >= 90 ? "font-semibold text-amber-700" : "text-slate-600")}>
                    {Math.round(pct)}% used — {c.jobs.length === 1 ? "1 job" : `shared by ${c.jobs.length} jobs`}
                  </span>
                </div>
                <div className="mt-1 flex h-2.5 overflow-hidden rounded-full bg-slate-200" role="img" aria-label={`${c.destination}: ${Math.round(pct)}% of the limit used`}>
                  {c.jobs.map((j, i) => (
                    <div
                      key={j.job_id}
                      className={clsx("h-full border-r-2 border-white", SHARE_COLORS[i % SHARE_COLORS.length])}
                      style={{ width: `${c.limit_rps > 0 ? Math.min(100, (j.rps / c.limit_rps) * 100) : 0}%` }}
                    />
                  ))}
                </div>
                <div className="mt-0.5 truncate text-[11.5px] text-slate-600">
                  {c.jobs.map((j) => `#${j.job_id} ${j.name ?? ""} ${rateText(j.rps)}`).join(" · ")}
                </div>
              </div>
            );
          })}
          {caps.length > 2 ? <div className="text-[11.5px] text-slate-500 sm:col-span-2">+{caps.length - 2} more destinations in use</div> : null}
        </div>
      ) : null}
    </Panel>
  );
}

function JobsPageInner() {
  const router = useRouter();
  const pathname = usePathname();
  const search = useSearchParams();
  const canStart = useCan("start_job");
  const { listFilter } = useCampaign();

  const status = (FILTERS.some(([f]) => f === search.get("status")) ? search.get("status") : "all") as Filter;
  const q = search.get("q") ?? "";
  const template = search.get("template") ?? search.get("template_id") ?? "";
  const uploadOpen = search.get("upload") === "1";
  const [page, setPage] = useState(1);
  const { ref: bodyRef, size: pageSize } = usePageSize(ROW_PX, 8);

  const setParam = useCallback(
    (patch: Record<string, string | null>) => {
      const next = new URLSearchParams(search.toString());
      for (const [k, v] of Object.entries(patch)) {
        if (v === null || v === "") next.delete(k);
        else next.set(k, v);
      }
      const qs = next.toString();
      router.replace(qs ? `${pathname}?${qs}` : pathname, { scroll: false });
      setPage(1);
    },
    [router, pathname, search]
  );

  const running = useQuery({
    queryKey: ["jobs-running"],
    queryFn: () => apiFetch<Running>("/jobs/running"),
    refetchInterval: 5000
  });
  const capacity = useQuery({
    queryKey: ["destinations-capacity"],
    queryFn: () => apiFetch<{ items: Capacity[] }>("/destinations/capacity"),
    refetchInterval: 5000
  });

  const params = new URLSearchParams({ page: String(page), page_size: String(pageSize) });
  if (status !== "all") params.set("status", status);
  if (q) params.set("q", q);
  if (template) params.set("template_id", template);
  const listPath = withFilter(`/jobs?${params}`, listFilter);
  const list = useQuery({
    queryKey: ["jobs-page", listPath],
    queryFn: () => apiFetch<JobsPage>(listPath),
    refetchInterval: 10_000,
    placeholderData: keepPreviousData
  });
  const templateName = useMemo(() => {
    if (!template) return null;
    const hit = list.data?.items.find((j) => String(j.rule_template_id) === template);
    return hit?.template_name ?? `#${template}`;
  }, [template, list.data]);

  const counts = list.data?.counts ?? {};
  const header = (
    <div className="flex items-center gap-4">
      <div className="min-w-0">
        <h1 className="text-2xl font-semibold text-slate-950">Jobs</h1>
        <p className="text-[13px] text-slate-600">Every run of a template against a source file. Running jobs first, then history.</p>
      </div>
      {canStart ? (
        <Button className="ml-auto" onClick={() => setParam({ upload: "1" })} data-testid="upload-a-file">
          <Upload className="h-4 w-4" aria-hidden /> Upload a file
        </Button>
      ) : null}
    </div>
  );

  return (
    <FitPage header={header}>
      <RunningNow running={running.data} capacity={capacity.data?.items} />

      <Panel
        className="flex-1"
        bodyClassName="flex flex-col"
        title={
          <span className="flex items-center gap-1.5">
            All jobs
            {templateName ? (
              <span className="ml-2 inline-flex items-center gap-1 rounded-full bg-slate-100 px-2 py-0.5 text-[12px] font-normal text-slate-700">
                Template {templateName}
                <button type="button" aria-label="Show every template" onClick={() => setParam({ template: null, template_id: null })} className="rounded-full p-0.5 hover:bg-slate-200">
                  <X className="h-3 w-3" />
                </button>
              </span>
            ) : null}
          </span>
        }
        actions={
          <div className="flex min-w-0 items-center gap-1.5">
            <div className="hidden items-center gap-1.5 lg:flex" role="group" aria-label="Filter by status">
              {FILTERS.map(([f, label]) => (
                <FilterChip key={f} active={status === f} label={label} count={counts[f] ?? (list.data ? 0 : null)} tone={f === "failed" ? "fail" : f === "paused" ? "warn" : undefined} onClick={() => setParam({ status: f === "all" ? null : f })} />
              ))}
            </div>
            <select
              aria-label="Filter by status"
              className="rounded-md border border-slate-300 bg-white px-2 py-1 text-[13px] lg:hidden"
              value={status}
              onChange={(e) => setParam({ status: e.target.value === "all" ? null : e.target.value })}
            >
              {FILTERS.map(([f, label]) => (
                <option key={f} value={f}>
                  {label} {counts[f] ?? ""}
                </option>
              ))}
            </select>
            <SearchBox className="w-52" value={q} onChange={(v) => setParam({ q: v })} placeholder="Template, file or #id" label="Find jobs" />
          </div>
        }
      >
        {list.error ? (
          <div className="p-4">
            <ErrorState error={list.error} retry={() => list.refetch()} />
          </div>
        ) : null}
        <div ref={bodyRef} className="min-h-0 flex-1 overflow-hidden">
          <table className="w-full table-fixed border-collapse text-[13px]" data-testid="all-jobs">
            <thead>
              <tr className="bg-slate-50 text-left text-[12px] text-slate-500">
                <th className="w-[7%] px-4 py-1.5 font-semibold">Job</th>
                <th className="px-3 py-1.5 font-semibold">Template</th>
                <th className="w-[18%] px-3 py-1.5 font-semibold">Source file</th>
                <th className="w-[6%] px-3 py-1.5 font-semibold">Priority</th>
                <th className="w-[10%] px-3 py-1.5 text-right font-semibold">Records</th>
                <th className="w-[12%] px-3 py-1.5 font-semibold">Status</th>
                <th className="w-[8%] px-3 py-1.5 text-right font-semibold">Failed</th>
                <th className="w-[12%] px-3 py-1.5 font-semibold">Started</th>
                <th className="w-[11%] px-4 py-1.5 font-semibold">Duration</th>
              </tr>
            </thead>
            <tbody>
              {(list.data?.items ?? []).map((j) => {
                const t = j.totals_json ?? {};
                const bad = (t.failed ?? 0) + (t.unresolved ?? 0);
                const records = t.expected ?? j.expected_rows ?? t.total ?? null;
                return (
                  <tr key={j.id} className="h-[37px] border-t border-slate-100 hover:bg-slate-50" data-testid={`job-row-${j.id}`}>
                    <td className="px-4 font-mono text-[12px]">
                      <Link href={`/jobs/${j.id}`} className="text-brand-700 hover:underline">#{j.id}</Link>
                    </td>
                    <td className="truncate px-3 font-semibold text-slate-900">
                      <Link href={`/jobs/${j.id}`} className="hover:underline">{j.template_name ?? `Template #${j.rule_template_id}`}</Link>
                      {j.execution_mode === "test" ? <span className="ml-1.5 text-[11px] font-normal uppercase text-brand-700">test</span> : null}
                    </td>
                    <td className="truncate px-3 text-slate-600" title={sourceListLabel(j)}>{sourceListLabel(j)}</td>
                    <td className="px-3"><PriorityBadge band={j.priority} title={j.priority_reason ?? undefined} /></td>
                    <td className="tnum px-3 text-right">{fmt(records)}</td>
                    <td className="px-3"><JobStatusChip status={displayStatus(j)} /></td>
                    <td className={clsx("tnum px-3 text-right", bad > 0 ? "text-rose-700" : "text-slate-500")}>{fmt(bad)}</td>
                    <td className="truncate px-3 text-slate-700" title={j.started_at ?? undefined}>{relativeTime(j.started_at ?? j.created_at)}</td>
                    <td className="truncate px-4 text-slate-700">{duration(j)}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          {list.data && list.data.items.length === 0 ? (
            <div className="px-4 py-8 text-center text-[13px] text-slate-500">
              {q || status !== "all" || template ? "No job matches these filters." : "No jobs yet. Upload a file to start one."}
            </div>
          ) : null}
        </div>
        <Pager page={page} pageSize={pageSize} total={list.data?.total ?? 0} onPage={setPage} />
      </Panel>

      {uploadOpen ? (
        <UploadDialog
          initialTemplateId={Number(search.get("preselect") ?? template) || null}
          onClose={() => setParam({ upload: null, preselect: null })}
        />
      ) : null}
    </FitPage>
  );
}

export default function JobsPage() {
  return (
    <Suspense fallback={null}>
      <JobsPageInner />
    </Suspense>
  );
}
