"use client";

import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import { ArrowRight, Search, Upload } from "lucide-react";
import Link from "next/link";
import { useEffect, useMemo, useState } from "react";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Chip, Stat, StatRow, relativeTime, type ChipTone } from "@/components/ops";
import { Button, ErrorState, LoadingState, pageOf, useFitRows } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCampaign, withFilter } from "@/lib/campaign";
import { useCan } from "@/lib/can";
import { migrationIdentity, outcomeLabel, searchText, templateNameIndex, type MigrationIdentity } from "@/lib/identity";
import type { JobSource } from "@/lib/job-source";
import { WORKSPACES, useWorkspace, type Workspace } from "@/lib/workspace";

type Template = { id: number; name: string; published: boolean; version?: number; updated_at?: string };
type Connector = { id: number; name: string; kind?: string };
type Schedule = { id: number; name: string; enabled: boolean; next_run_at?: string; last_run_at?: string };
type Job = {
  id: number;
  rule_template_id: number;
  rule_template_version?: number | null;
  status: "pending" | "running" | "paused" | "succeeded" | "failed" | "cancelled";
  totals_json: { processed?: number; failed?: number; unresolved?: number; total?: number };
  started_at?: string;
  finished_at?: string;
  updated_at?: string;
  batch_id?: number | null;
  source?: JobSource;
  source_ref?: JobSource;
  last_error?: string | null;
};
type Batch = {
  id: number;
  batch_key?: string | null;
  status: string;
  source_ref?: { key?: string; bucket?: string };
  started_at?: string;
  finished_at?: string;
  error_message?: string | null;
};

const ACTIVE = new Set(["pending", "running", "paused"]);
/** Upload entry point on the Jobs page (DEF-001); /jobs opens the dialog. */
const UPLOAD_HREF = "/jobs?upload=1";

function useTemplates() {
  return useQuery({ queryKey: ["templates"], queryFn: () => apiFetch<{ items: Template[] }>("/rule-templates") });
}
/** The most recent jobs (up to 200) in the selected campaign; the Jobs page pages the full history. */
function useRecentJobs() {
  const { listFilter } = useCampaign();
  return useQuery({ queryKey: ["jobs", listFilter], queryFn: () => apiFetch<{ items: Job[] }>(withFilter("/jobs?limit=200", listFilter)), refetchInterval: 10_000 });
}
function useBatches() {
  const { listFilter } = useCampaign();
  return useQuery({ queryKey: ["batches", listFilter], queryFn: () => apiFetch<{ items: Batch[] }>(withFilter("/batches?limit=200", listFilter)), refetchInterval: 15_000 });
}
function useSchedules() {
  return useQuery({ queryKey: ["schedules"], queryFn: () => apiFetch<{ items: Schedule[] }>("/schedules") });
}
function useConnectors() {
  return useQuery({ queryKey: ["connectors"], queryFn: () => apiFetch<{ items: Connector[] }>("/connectors") });
}

type Row = { job: Job; id: MigrationIdentity; outcome: ReturnType<typeof outcomeLabel>; progress: number; done: number; total: number };

function rowsFor(jobs: Job[], names: Map<number, string>): Row[] {
  return jobs.map((job) => {
    const id = migrationIdentity(job, names);
    const t = job.totals_json ?? {};
    const done = (t.processed ?? 0) + (t.failed ?? 0) + (t.unresolved ?? 0);
    const total = t.total ?? done;
    return { job, id, outcome: outcomeLabel(job.status, t), progress: total ? Math.min(100, Math.round((done / total) * 100)) : 0, done, total };
  });
}

function useJobRows() {
  const templates = useTemplates();
  const jobs = useRecentJobs();
  const names = useMemo(() => templateNameIndex(templates.data?.items), [templates.data]);
  const rows = useMemo(() => rowsFor(jobs.data?.items ?? [], names), [jobs.data, names]);
  return { templates, jobs, rows };
}

function nextAction(r: Row): string | null {
  const t = r.job.totals_json ?? {};
  if (r.job.last_error) return "Stopped before every record was read: fix the cause, then run it again";
  if ((t.unresolved ?? 0) > 0) return `${t.unresolved} record${t.unresolved === 1 ? "" : "s"} with an unknown destination effect: check the destination before retrying`;
  if ((t.failed ?? 0) > 0 && r.job.status !== "running") return `${t.failed} failed record${t.failed === 1 ? "" : "s"}: inspect, correct, retry`;
  if (r.job.status === "paused") return "Paused: resume when the destination is ready";
  return null;
}

function metaLine(r: Row) {
  return [r.id.packageName, r.id.fileName ?? "source not recorded"].filter(Boolean).join(" › ");
}

function ProgressBar({ r }: { r: Row }) {
  const color = r.outcome.tone === "fail" ? "bg-rose-500" : r.outcome.tone === "warn" ? "bg-amber-500" : r.outcome.tone === "info" ? "bg-blue-500" : "bg-emerald-500";
  return (
    <div className="h-1 w-full rounded bg-slate-200" aria-hidden>
      <div className={clsx("h-1 rounded", color)} style={{ width: `${r.progress}%` }} />
    </div>
  );
}

/** One job, one fixed-height row (so a panel can page by height). */
function JobRow({ r, compact }: { r: Row; compact?: boolean }) {
  const action = nextAction(r);
  const when = relativeTime(r.job.updated_at ?? r.job.finished_at ?? r.job.started_at);
  const meta = `${metaLine(r)} · Job #${r.job.id}`;
  if (compact) {
    return (
      <li>
        <Link href={`/jobs/${r.job.id}`} className="block h-[60px] px-4 py-2.5 hover:bg-slate-50" title={action ? `${meta}\n${action}` : meta}>
          <div className="flex items-center gap-3">
            <span className="min-w-0 flex-1 truncate text-[14px] text-slate-950">{r.id.purpose}</span>
            <Chip tone={r.outcome.tone}>{r.outcome.label}</Chip>
          </div>
          <div className="mt-0.5 flex items-center gap-2 text-[12.5px]">
            <span className={clsx("min-w-0 flex-1 truncate", action ? "text-amber-700" : "text-slate-500")}>{action ?? meta}</span>
            <span className="tnum shrink-0 text-slate-500">
              {r.total ? `${r.done.toLocaleString()} / ${r.total.toLocaleString()}` : "no rows"} · {when}
            </span>
          </div>
        </Link>
      </li>
    );
  }
  return (
    <li>
      <Link
        href={`/jobs/${r.job.id}`}
        title={action ? `${meta}\n${action}` : meta}
        className="grid h-[60px] grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 px-4 hover:bg-slate-50 sm:grid-cols-[minmax(0,1fr)_150px_130px_110px]"
      >
        <div className="min-w-0">
          <div className="truncate text-[14px] text-slate-950">{r.id.purpose}</div>
          <div className={clsx("truncate text-[12.5px]", action ? "text-amber-700" : "text-slate-500")}>{action ?? meta}</div>
        </div>
        <div>
          <Chip tone={r.outcome.tone}>{r.outcome.label}</Chip>
        </div>
        <div className="tnum hidden text-[13px] text-slate-600 sm:block">
          {r.total ? (
            <>
              <span className="text-slate-950">{r.done.toLocaleString()}</span> / {r.total.toLocaleString()}
              <div className="mt-1"><ProgressBar r={r} /></div>
            </>
          ) : (
            <span className="text-slate-500">no rows yet</span>
          )}
        </div>
        <div className="hidden text-[13px] text-slate-500 sm:block">{when}</div>
      </Link>
    </li>
  );
}

/** A list paged to the height of its panel. */
function PagedList<T>({ items, rowHeight, empty, render, resetKey }: {
  items: T[];
  rowHeight: number;
  empty: React.ReactNode;
  render: (item: T) => React.ReactNode;
  resetKey?: string;
}) {
  const { ref, size } = usePageSize(rowHeight, 6);
  const [page, setPage] = useState(1);
  useEffect(() => setPage(1), [resetKey]);
  const pages = Math.max(1, Math.ceil(items.length / size));
  const current = Math.min(page, pages);
  return (
    <>
      <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
        {items.length === 0 ? (
          <div className="px-5 py-8 text-center text-sm text-slate-500">{empty}</div>
        ) : (
          <ul className="divide-y divide-slate-200">{pageOf(items, current, size).map(render)}</ul>
        )}
      </div>
      {items.length > size ? <Pager page={current} pageSize={size} total={items.length} onPage={setPage} /> : null}
    </>
  );
}

function JobList({ rows, empty, compact, resetKey }: { rows: Row[]; empty: string; compact?: boolean; resetKey?: string }) {
  return <PagedList items={rows} rowHeight={61} empty={empty} resetKey={resetKey} render={(r) => <JobRow key={r.job.id} r={r} compact={compact} />} />;
}

type Filter = "all" | "running" | "attention" | "completed";

function filterRows(rows: Row[], f: Filter, q: string): Row[] {
  const needle = q.trim().toLowerCase();
  return rows.filter((r) => {
    if (needle && !(searchText(r.id).includes(needle) || `job #${r.job.id}`.includes(needle))) return false;
    switch (f) {
      case "running":
        return ACTIVE.has(r.job.status);
      case "attention":
        return r.job.status === "failed" || r.job.status === "paused" || (r.job.totals_json?.unresolved ?? 0) > 0;
      case "completed":
        return r.job.status === "succeeded";
      default:
        return true;
    }
  });
}

function Lead({ ws, title = "Overview", children }: { ws: Workspace; title?: string; children?: React.ReactNode }) {
  return (
    <div className="flex flex-col justify-between gap-3 sm:flex-row sm:items-end">
      <div className="min-w-0">
        <h1 className="truncate text-[24px] font-semibold leading-tight text-slate-950">{title}</h1>
        <p className="mt-0.5 truncate text-[14px] text-slate-500">{WORKSPACES[ws].lead}</p>
      </div>
      {children ? <div className="flex shrink-0 gap-2">{children}</div> : null}
    </div>
  );
}

function UploadButton({ variant }: { variant?: "secondary" }) {
  const can = useCan("start_job");
  if (!can) return null;
  return (
    <Link href={UPLOAD_HREF}>
      <Button variant={variant}>
        <Upload className="h-4 w-4" aria-hidden /> Upload a file
      </Button>
    </Link>
  );
}

function AllLink({ href, children }: { href: string; children: React.ReactNode }) {
  return (
    <Link href={href} className="inline-flex items-center gap-1 text-sm text-brand-700 hover:underline">
      {children} <ArrowRight className="h-3.5 w-3.5" aria-hidden />
    </Link>
  );
}

function Loading({ queries }: { queries: { isLoading: boolean; error: unknown; refetch: () => unknown }[] }) {
  if (queries.some((q) => q.isLoading)) return <LoadingState label="Loading overview" />;
  const failed = queries.find((q) => q.error);
  if (failed) return <ErrorState error={failed.error} retry={() => queries.forEach((q) => q.refetch())} />;
  return null;
}

/* ----- Operator ----- */

function OperatorHome() {
  const { templates, jobs, rows } = useJobRows();
  const batchesQ = useBatches();
  const canStart = useCan("start_job");
  const [filter, setFilter] = useState<Filter>("all");
  const [q, setQ] = useState("");
  const wait = Loading({ queries: [templates, jobs, batchesQ] });
  if (wait) return wait;
  const batches = batchesQ.data?.items ?? [];
  const counts = {
    all: rows.length,
    running: filterRows(rows, "running", "").length,
    attention: filterRows(rows, "attention", "").length,
    completed: filterRows(rows, "completed", "").length
  };
  const shown = filterRows(rows, filter, q);
  const packagesPending = batches.filter((b) => ["pending", "running"].includes(b.status)).length;
  const quarantined = batches.filter((b) => b.status === "quarantined").length;
  const unresolved = rows.reduce((n, r) => n + (r.job.totals_json?.unresolved ?? 0), 0);
  const firstRun = rows.length === 0 && batches.length === 0;

  return (
    <FitPage header={<Lead ws="operator"><UploadButton /></Lead>}>
      <div className="shrink-0">
        <StatRow>
          <Stat label="Running" value={counts.running} note={packagesPending ? `${packagesPending} package${packagesPending === 1 ? "" : "s"} in progress` : "No packages in progress"} />
          <Stat label="Needs attention" value={counts.attention} tone={counts.attention ? "fail" : "neutral"} note={unresolved ? `${unresolved} unresolved record${unresolved === 1 ? "" : "s"}` : "No unresolved records"} />
          <Stat label="Completed" value={counts.completed} tone="ok" note="Finished with every record accepted" />
          <Stat label="Quarantined packages" value={quarantined} tone={quarantined ? "warn" : "neutral"} note={quarantined ? <Link href="/batches" className="underline">Review packages</Link> : "Archives unpacked cleanly"} />
        </StatRow>
      </div>

      {firstRun ? (
        <Panel className="shrink-0" bodyClassName="p-5">
          <h2 className="text-lg text-slate-950">Nothing has run yet</h2>
          <p className="mt-1 max-w-xl text-sm text-slate-500">Upload a CSV, XML, JSON file or a .tar.gz package; the template is matched automatically. Schedules can watch a folder for new arrivals.</p>
          {canStart ? (
            <div className="mt-4 flex gap-2">
              <UploadButton />
              <Link href="/schedules/new"><Button variant="secondary">Create a schedule</Button></Link>
            </div>
          ) : null}
        </Panel>
      ) : null}

      <Panel className="flex-1" bodyClassName="flex flex-col">
        <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-slate-200 px-3 py-2">
          <div role="tablist" aria-label="Filter jobs" className="flex gap-1 text-sm">
            {(
              [
                ["all", "All"],
                ["running", "Running"],
                ["attention", "Needs attention"],
                ["completed", "Completed"]
              ] as [Filter, string][]
            ).map(([f, label]) => (
              <button
                key={f}
                role="tab"
                aria-selected={filter === f}
                type="button"
                onClick={() => setFilter(f)}
                className={clsx("rounded-md px-2.5 py-1", filter === f ? "bg-slate-100 text-slate-950 ring-1 ring-slate-300" : "text-slate-500 hover:text-slate-800")}
              >
                {label} <span className="tnum ml-1 text-xs text-slate-500">{counts[f]}</span>
              </button>
            ))}
          </div>
          <label className="ml-auto flex w-[260px] items-center gap-2 rounded-md bg-slate-50 px-2.5 py-1.5 text-sm ring-1 ring-slate-300 focus-within:ring-brand-400">
            <Search className="h-4 w-4 text-slate-500" aria-hidden />
            <input value={q} onChange={(e) => setQ(e.target.value)} placeholder="Name, package, file or Job #" className="w-full bg-transparent text-slate-900 placeholder:text-slate-500 focus:outline-none" aria-label="Search jobs" />
          </label>
          <AllLink href="/jobs">All jobs</AllLink>
        </div>
        <JobList rows={shown} resetKey={`${filter}:${q}`} empty={q ? "No job matches that search." : "No jobs in this view."} />
      </Panel>
    </FitPage>
  );
}

/* ----- Executive (DEF-002/003/004/005) ----- */

type ObjectStatus = "complete" | "running" | "waiting" | "scheduled" | "failed" | "cancelled";

type BusinessObject = {
  template_key: string;
  template_id: number | null;
  name: string;
  source_pattern: string | null;
  last_file: string | null;
  destination_host: string | null;
  jobs: number;
  planned: number;
  planned_known: boolean;
  migrated: number;
  reconciled: number;
  failed: number;
  unresolved: number;
  migrated_pct: number | null;
  reconciled_pct: number | null;
  status: ObjectStatus;
  finished_at: string | null;
  eta: { status: "available" | "uncertain" | "unavailable"; completes_at: string | null };
  waiting_runs: number;
  waiting_reason: string | null;
  next_run_at: string | null;
};

type AttentionItem = { kind: string; tone: "fail" | "warn" | "info" | "ok"; title: string; detail: string; href?: string };

type ExecutiveReport = {
  generated_at: string;
  jobs: { total: number; active: number; running: number; failed: number; reconciled: number };
  rows: {
    planned: number;
    jobs_without_known_size: number;
    migrated: number;
    migrated_pct: number | null;
    failed: number;
    unresolved: number;
    needs_attention: number;
    reconciled: number;
    reconciled_pct: number | null;
    not_yet_reconciled: number;
    completed_clean: number;
  };
  forecast: { status: "complete" | "available" | "uncertain" | "unavailable"; completes_at?: string | null; reason?: string };
  throughput: { hourly_committed_rows: { hour: string; rows: number }[]; daily_committed_rows: { day: string; rows: number; today: boolean }[] };
  objects: { items: BusinessObject[]; total: number; page: number; page_size: number };
  attention: { failed_rows: number; unresolved_rows: number; total: number; items: AttentionItem[] };
  packages: { blocked: number; active: number };
  plan_runs: { blocked: number; failed: number; waiting: number };
};

const fmt = (n: number) => n.toLocaleString();

function compact(n: number) {
  return new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 }).format(n);
}

function shortDate(iso?: string | null) {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay
    ? `Today ${d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}`
    : d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
}

function shortDateTime(iso?: string | null) {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return `${d.toLocaleDateString(undefined, { weekday: "short" })} ${d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}`;
}

const pctText = (p: number | null | undefined) => (p === null || p === undefined ? "—" : `${p}%`);

const OBJECT_STATUS: Record<ObjectStatus, { label: string; tone: ChipTone }> = {
  complete: { label: "Complete", tone: "ok" },
  running: { label: "Running", tone: "info" },
  waiting: { label: "Waiting", tone: "warn" },
  scheduled: { label: "Scheduled", tone: "neutral" },
  failed: { label: "Failed", tone: "fail" },
  cancelled: { label: "Cancelled", tone: "neutral" }
};

function objectWhen(o: BusinessObject): string {
  switch (o.status) {
    case "running":
      return o.eta.completes_at ? `ETA ${shortDateTime(o.eta.completes_at)}${o.eta.status === "uncertain" ? " (uncertain)" : ""}` : "ETA uncertain";
    case "waiting":
      return o.waiting_reason ?? (o.waiting_runs ? `${o.waiting_runs} waiting to start` : "Queued");
    case "scheduled":
      return o.next_run_at ? `Starts ${shortDateTime(o.next_run_at)}` : "Watching for files";
    default:
      return o.finished_at ? shortDate(o.finished_at) : "—";
  }
}

/** Reconciled (emerald) then migrated-not-yet-checked (brand) on a grey track. */
function SplitBar({ migrated, reconciled, className }: { migrated: number | null; reconciled: number | null; className?: string }) {
  const rec = Math.min(100, reconciled ?? 0);
  const mig = Math.max(0, Math.min(100, migrated ?? 0) - rec);
  return (
    <div className={clsx("flex overflow-hidden rounded-full bg-slate-200", className)} aria-hidden>
      <div className="bg-emerald-600" style={{ width: `${rec}%` }} />
      <div className="bg-brand-300" style={{ width: `${mig}%` }} />
    </div>
  );
}

function headline(r: ExecutiveReport): { tone: "ok" | "warn" | "neutral"; text: string } {
  const f = r.forecast;
  if (r.jobs.total === 0 && r.objects.total === 0) return { tone: "neutral", text: "Nothing migrated yet" };
  if (f.status === "complete") return { tone: r.rows.needs_attention ? "warn" : "ok", text: `Complete · finished ${shortDate(f.completes_at)}` };
  const finish = f.completes_at ? `forecast finish ${shortDateTime(f.completes_at)}` : "forecast uncertain";
  if (r.rows.needs_attention || r.packages.blocked || r.plan_runs.blocked || r.plan_runs.failed) return { tone: "warn", text: `Needs attention · ${finish}` };
  return { tone: f.status === "available" ? "ok" : "neutral", text: f.status === "available" ? `On track · ${finish}` : `In progress · ${finish}` };
}

function ExecutiveHome() {
  const { listFilter, selected } = useCampaign();
  const [page, setPage] = useState(1);
  const { ref, size: fit } = useFitRows(57, 7);
  const size = Math.max(3, fit - 1);
  const tz = useMemo(() => {
    try {
      return Intl.DateTimeFormat().resolvedOptions().timeZone ?? "UTC";
    } catch {
      return "UTC";
    }
  }, []);
  useEffect(() => setPage(1), [listFilter]);
  const path = withFilter(`/reports/executive?objects_page=${page}&objects_page_size=${size}&tz=${encodeURIComponent(tz)}`, listFilter);
  const reportQ = useQuery({ queryKey: ["executive-report", path], queryFn: () => apiFetch<ExecutiveReport>(path), refetchInterval: 15_000, placeholderData: keepPreviousData });
  const r = reportQ.data;
  const [trend, setTrend] = useState<"day" | "hour">("day");

  if (reportQ.isLoading) return <LoadingState label="Loading overview" />;
  if (!r) return <ErrorState title="Couldn’t load the executive summary" error={reportQ.error} retry={() => reportQ.refetch()} />;

  const head = headline(r);
  const rows = r.rows;
  const unknownSize = rows.jobs_without_known_size;
  const title = selected?.name ?? "All campaigns";
  const kpis: { label: string; value: string; hint: string; tone: string }[] = [
    {
      label: "Records planned",
      value: fmt(rows.planned),
      hint: unknownSize ? `${unknownSize} job${unknownSize === 1 ? "" : "s"} of unknown size not included` : `across ${r.objects.total} business object${r.objects.total === 1 ? "" : "s"}`,
      tone: "text-slate-950"
    },
    { label: "Migrated", value: fmt(rows.migrated), hint: rows.migrated_pct === null ? "accepted by the destination" : `${rows.migrated_pct}% accepted by the destination`, tone: "text-brand-700" },
    {
      label: "Reconciled",
      value: fmt(rows.reconciled),
      hint: r.jobs.reconciled === 0 ? (rows.migrated ? "not yet reconciled" : "nothing to check yet") : rows.reconciled_pct === null ? "confirmed by reconciliation" : `${rows.reconciled_pct}% confirmed by reconciliation`,
      tone: "text-emerald-700"
    },
    {
      label: "Needs attention",
      value: fmt(rows.needs_attention),
      hint: rows.needs_attention ? `${rows.failed ? `${fmt(rows.failed)} failed` : ""}${rows.failed && rows.unresolved ? " · " : ""}${rows.unresolved ? `${fmt(rows.unresolved)} unresolved` : ""}` : "no failed or unresolved records",
      tone: rows.needs_attention ? "text-amber-700" : "text-slate-950"
    },
    {
      label: "Forecast finish",
      value: r.forecast.status === "complete" ? "Done" : r.forecast.completes_at ? shortDate(r.forecast.completes_at) : "—",
      hint: r.forecast.status === "complete" ? `finished ${shortDate(r.forecast.completes_at)}` : r.forecast.status === "available" ? "from measured rates" : r.forecast.reason ?? "no reliable estimate yet",
      tone: "text-slate-950"
    }
  ];

  return (
    <FitPage
      header={
        <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
          <div className="min-w-0">
            <h1 className="truncate text-[24px] font-semibold leading-tight text-slate-950">{title}</h1>
            <p className="truncate text-[13px] text-slate-500">
              {r.jobs.total} job{r.jobs.total === 1 ? "" : "s"} · {r.jobs.running} running · updated {new Date(r.generated_at).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}
            </p>
          </div>
          <span
            className={clsx(
              "inline-flex shrink-0 items-center gap-2 self-start rounded-full px-3.5 py-1.5 text-sm font-semibold ring-1 sm:ml-auto sm:self-auto",
              head.tone === "ok" ? "bg-emerald-50 text-emerald-700 ring-emerald-200" : head.tone === "warn" ? "bg-amber-50 text-amber-700 ring-amber-200" : "bg-slate-50 text-slate-700 ring-slate-200"
            )}
            data-testid="executive-headline"
          >
            {head.text}
          </span>
        </div>
      }
    >
      <section aria-label="Totals" className="shrink-0 rounded-lg border border-slate-200 bg-white px-5 py-3.5">
        <div className="grid grid-cols-2 gap-4 sm:grid-cols-5">
          {kpis.map((k) => (
            <div key={k.label} className="min-w-0">
              <div className="text-xs text-slate-500">{k.label}</div>
              <div className={clsx("tnum truncate text-[26px] font-semibold leading-tight", k.tone)}>{k.value}</div>
              <div className="truncate text-xs text-slate-500" title={k.hint}>{k.hint}</div>
            </div>
          ))}
        </div>
        <div className="mt-3">
          <SplitBar className="h-3.5" migrated={rows.planned ? (rows.migrated / rows.planned) * 100 : 0} reconciled={rows.planned ? (rows.reconciled / rows.planned) * 100 : 0} />
          <div className="mt-1.5 flex flex-wrap gap-x-4 gap-y-1 text-xs text-slate-600">
            <span className="inline-flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm bg-emerald-600" />Reconciled (confirmed at the destination)</span>
            <span className="inline-flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm bg-brand-300" />Migrated, not yet checked</span>
            <span className="inline-flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm bg-slate-200 ring-1 ring-slate-300" />Not started</span>
          </div>
        </div>
      </section>

      <div className="grid min-h-0 flex-1 gap-3 lg:grid-cols-[minmax(0,1fr)_360px]">
        <Panel
          title="What is being migrated"
          actions={<span className="text-xs text-slate-500">{r.objects.total} business object{r.objects.total === 1 ? "" : "s"} · open a row for its jobs</span>}
          bodyClassName="flex flex-col"
          className="min-h-[320px] lg:min-h-0"
        >
          <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
            {r.objects.items.length === 0 ? (
              <div className="px-5 py-8 text-center text-sm text-slate-500">Nothing has been migrated in this campaign yet.</div>
            ) : (
              <table className="w-full table-fixed text-[13px]">
                <caption className="sr-only">Business objects being migrated</caption>
                <thead className="bg-slate-50 text-left text-xs text-slate-500">
                  <tr className="h-[33px]">
                    <th className="px-4 font-semibold">Business object</th>
                    <th className="w-[17%] px-3 font-semibold">Destination</th>
                    <th className="w-[10%] px-3 text-right font-semibold">Planned</th>
                    <th className="w-[22%] px-3 font-semibold">Progress</th>
                    <th className="w-[11%] px-3 font-semibold">Status</th>
                    <th className="w-[15%] px-4 font-semibold">Finished / ETA</th>
                  </tr>
                </thead>
                <tbody>
                  {r.objects.items.map((o) => {
                    const st = OBJECT_STATUS[o.status] ?? OBJECT_STATUS.waiting;
                    const href = o.template_id ? `/jobs?template=${o.template_id}` : "/jobs";
                    return (
                      <tr key={o.template_key} className="h-[57px] border-t border-slate-100 hover:bg-slate-50">
                        <td className="px-4">
                          <Link href={href} className="block min-w-0">
                            <div className="truncate font-semibold text-slate-950">{o.name}</div>
                            <div className="truncate text-xs text-slate-500">{o.source_pattern ?? o.last_file ?? "source not recorded"}</div>
                          </Link>
                        </td>
                        <td className="truncate px-3 text-slate-700" title={o.destination_host ?? undefined}>{o.destination_host ?? "—"}</td>
                        <td className="tnum px-3 text-right text-slate-900">{o.planned_known ? fmt(o.planned) : o.planned ? `${fmt(o.planned)}+` : "—"}</td>
                        <td className="px-3">
                          <SplitBar className="h-2" migrated={o.migrated_pct} reconciled={o.reconciled_pct} />
                          <div className="mt-1 truncate text-xs text-slate-600">
                            {o.migrated_pct === null ? `${fmt(o.migrated)} migrated · ${fmt(o.reconciled)} reconciled` : `${o.migrated_pct}% migrated · ${o.reconciled_pct}% reconciled`}
                          </div>
                        </td>
                        <td className="px-3"><Chip tone={st.tone}>{st.label}</Chip></td>
                        <td className="truncate px-4 text-slate-700" title={objectWhen(o)}>{objectWhen(o)}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>
          {r.objects.total > r.objects.page_size ? <Pager page={r.objects.page} pageSize={r.objects.page_size} total={r.objects.total} onPage={setPage} /> : null}
        </Panel>

        <div className="flex min-h-0 flex-col gap-3">
          <Panel title="Needs attention" className="shrink-0" bodyClassName="px-4 pb-2">
            {r.attention.items.length === 0 ? (
              <div className="flex gap-2.5 py-2 text-[13px]">
                <span className="mt-1 h-2.5 w-2.5 shrink-0 rounded-full bg-emerald-600" aria-hidden />
                <div>
                  <div className="font-semibold text-slate-900">Nothing is blocked</div>
                  <div className="text-xs text-slate-600">No failed records, blocked packages or plan steps.</div>
                </div>
              </div>
            ) : (
              <ul>
                {r.attention.items.slice(0, 3).map((a, i) => (
                  <li key={i} className="flex gap-2.5 border-t border-slate-100 py-2 text-[13px] first:border-t-0">
                    <span className={clsx("mt-1 h-2.5 w-2.5 shrink-0 rounded-full", a.tone === "fail" ? "bg-rose-600" : a.tone === "ok" ? "bg-emerald-600" : "bg-amber-600")} aria-hidden />
                    <div className="min-w-0">
                      <div className="truncate font-semibold text-slate-900" title={a.title}>{a.title}</div>
                      <div className="line-clamp-2 text-xs text-slate-600" title={a.detail}>{a.detail}</div>
                    </div>
                  </li>
                ))}
                {r.attention.total > 3 ? <li className="pt-1 text-xs text-slate-500">and {r.attention.total - 3} more</li> : null}
              </ul>
            )}
          </Panel>

          <Panel
            title={trend === "day" ? "Records migrated per day" : "Records migrated per hour"}
            className="min-h-[200px] flex-1"
            bodyClassName="flex flex-col px-4 pb-3 pt-2"
            actions={
              <span role="tablist" aria-label="Trend period" className="flex gap-0.5 text-xs">
                {(["day", "hour"] as const).map((t) => (
                  <button
                    key={t}
                    type="button"
                    role="tab"
                    aria-selected={trend === t}
                    onClick={() => setTrend(t)}
                    className={clsx("rounded px-2 py-0.5", trend === t ? "bg-slate-100 text-slate-950 ring-1 ring-slate-300" : "text-slate-500 hover:text-slate-800")}
                  >
                    {t === "day" ? "7 days" : "24 hours"}
                  </button>
                ))}
              </span>
            }
          >
            {trend === "day" ? (
              <TrendBars
                label="Records migrated per day, last 7 days"
                points={r.throughput.daily_committed_rows.map((d) => ({
                  key: d.day,
                  value: d.rows,
                  axis: d.today ? "Today" : new Date(`${d.day}T12:00:00`).toLocaleDateString(undefined, { weekday: "short" }),
                  highlight: d.today
                }))}
              />
            ) : (
              <TrendBars
                label="Records migrated per hour, last 24 hours"
                points={r.throughput.hourly_committed_rows.map((h) => ({
                  key: h.hour,
                  value: h.rows,
                  axis: new Date(h.hour).toLocaleTimeString(undefined, { hour: "2-digit" }),
                  highlight: false
                }))}
                empty="No records committed in the last 24 hours."
              />
            )}
          </Panel>
        </div>
      </div>
    </FitPage>
  );
}

function TrendBars({ points, label, empty }: { points: { key: string; value: number; axis: string; highlight: boolean }[]; label: string; empty?: string }) {
  if (points.length === 0 || points.every((p) => p.value === 0)) {
    return <div className="flex flex-1 items-center justify-center text-center text-sm text-slate-500">{empty ?? "No records committed in the last 7 days."}</div>;
  }
  const max = Math.max(...points.map((p) => p.value), 1);
  const showValues = points.length <= 12;
  return (
    <>
      <div className="flex min-h-0 flex-1 items-end gap-1.5 border-b border-slate-200" role="img" aria-label={label}>
        {points.map((p) => (
          <div key={p.key} className="flex h-full min-w-0 flex-1 flex-col items-center justify-end gap-1" title={`${p.axis}: ${fmt(p.value)} records`}>
            {showValues ? <span className="text-[11px] text-slate-600">{p.value ? compact(p.value) : ""}</span> : null}
            <div className={clsx("w-full rounded-t-sm", p.highlight ? "bg-brand-600" : "bg-brand-300")} style={{ height: `${p.value ? Math.max(2, (p.value / max) * 85) : 0}%` }} />
          </div>
        ))}
      </div>
      <div className="mt-1 flex gap-1.5">
        {points.map((p, i) => (
          <span key={p.key} className="min-w-0 flex-1 truncate text-center text-[11px] text-slate-500">
            {showValues || i % 4 === 0 ? p.axis : ""}
          </span>
        ))}
      </div>
      {/* The screen-reader table sits in an sr-only div: on a <table> itself
          Chromium does not clip the rows, which ended 4 px below the window
          and made the Executive overview scroll at 1280x800 (DEF-027). */}
      <div className="sr-only">
        <table>
          <caption>{label}</caption>
          <tbody>
            {points.map((p) => (
              <tr key={p.key}>
                <td>{p.axis}</td>
                <td>{p.value}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  );
}

/* ----- Coordinator ----- */

function packageName(b: Batch) {
  return b.batch_key || b.source_ref?.key?.split("/").pop() || `Package #${b.id}`;
}

function packageTone(status: string): ChipTone {
  return status === "succeeded" ? "ok" : ["failed", "quarantined"].includes(status) ? "fail" : status === "partial" ? "warn" : status === "running" ? "info" : "neutral";
}

function CoordinatorHome() {
  const { templates, jobs, rows } = useJobRows();
  const batchesQ = useBatches();
  const schedulesQ = useSchedules();
  const canPlan = useCan("manage_plans");
  const wait = Loading({ queries: [templates, jobs, batchesQ, schedulesQ] });
  if (wait) return wait;
  const batches = batchesQ.data?.items ?? [];
  const schedules = schedulesQ.data?.items ?? [];
  const ready = batches.filter((b) => b.status === "pending");
  const inFlight = batches.filter((b) => b.status === "running");
  const blockedPkgs = batches.filter((b) => ["failed", "partial", "quarantined"].includes(b.status));
  const upcoming = schedules.filter((s) => s.enabled).sort((a, b) => (a.next_run_at ?? "").localeCompare(b.next_run_at ?? ""));
  const blocked = rows.filter((r) => r.job.status === "failed" || (r.job.totals_json?.unresolved ?? 0) > 0);
  // Blocked packages first, then the rest by recency.
  const ordered = [...blockedPkgs, ...batches.filter((b) => !blockedPkgs.includes(b))];
  return (
    <FitPage
      header={
        <Lead ws="coordinator">
          <Link href="/dependencies"><Button variant="secondary">Dependency graph</Button></Link>
          <Link href="/plans"><Button variant="secondary">Plans</Button></Link>
          {canPlan ? <Link href="/plans/new"><Button>Design a plan</Button></Link> : null}
        </Lead>
      }
    >
      <div className="shrink-0">
        <StatRow>
          <Stat label="Ready to run" value={ready.length} note="Packages admitted, not started" />
          <Stat label="In flight" value={inFlight.length} note="Packages running stages" />
          <Stat label="Blocked packages" value={blockedPkgs.length} tone={blockedPkgs.length ? "fail" : "neutral"} note="Failed, partial or quarantined" />
          <Stat label="Scheduled" value={upcoming.length} note={upcoming[0]?.next_run_at ? `Next: ${relativeTime(upcoming[0].next_run_at)}` : "No upcoming runs"} />
        </StatRow>
      </div>
      <div className="grid min-h-0 flex-1 gap-3 lg:grid-cols-2">
        <Panel title="Packages and their blockers" actions={<AllLink href="/batches">All packages</AllLink>} bodyClassName="flex flex-col" className="min-h-[300px] lg:min-h-0">
          <PagedList
            items={ordered}
            rowHeight={57}
            empty="No packages yet."
            render={(b) => (
              <li key={b.id}>
                <Link href={`/batches/${b.id}`} className="block h-[56px] px-4 py-2.5 hover:bg-slate-50">
                  <div className="flex items-center gap-3">
                    <span className="min-w-0 flex-1 truncate text-sm text-slate-950">{packageName(b)}</span>
                    <Chip tone={packageTone(b.status)}>{b.status}</Chip>
                  </div>
                  <div className={clsx("truncate text-[12.5px]", b.error_message ? "text-amber-700" : "text-slate-500")}>
                    {b.error_message ?? relativeTime(b.finished_at ?? b.started_at)}
                  </div>
                </Link>
              </li>
            )}
          />
        </Panel>
        <Panel title="Jobs blocking dependents" actions={<AllLink href="/jobs">All jobs</AllLink>} bodyClassName="flex flex-col" className="min-h-[300px] lg:min-h-0">
          <JobList rows={blocked} empty="No job is blocking dependent work." compact />
        </Panel>
      </div>
    </FitPage>
  );
}

/* ----- Designer ----- */

function DesignerHome() {
  const { templates, jobs, rows } = useJobRows();
  const canEdit = useCan("edit_template");
  const wait = Loading({ queries: [templates, jobs] });
  if (wait) return wait;
  const all = templates.data?.items ?? [];
  const drafts = all.filter((t) => !t.published);
  const published = all.filter((t) => t.published);
  return (
    <FitPage
      header={
        <Lead ws="designer">
          <UploadButton variant="secondary" />
          {canEdit ? <Link href="/templates/new"><Button>New template</Button></Link> : null}
        </Lead>
      }
    >
      <div className="shrink-0">
        <StatRow>
          <Stat label="Published templates" value={published.length} note="Available to jobs and schedules" />
          <Stat label="Drafts" value={drafts.length} tone={drafts.length ? "warn" : "neutral"} note="Unpublished changes" />
          <Stat label="Recent jobs" value={rows.length} note="Across all templates" />
          <Stat label="Failing jobs" value={rows.filter((r) => r.job.status === "failed").length} tone="fail" note="Check mappings against failures" />
        </StatRow>
      </div>
      <div className="grid min-h-0 flex-1 gap-3 lg:grid-cols-2">
        <Panel title="Templates needing attention" actions={<AllLink href="/templates">All templates</AllLink>} bodyClassName="flex flex-col" className="min-h-[300px] lg:min-h-0">
          <PagedList
            items={[...drafts, ...published]}
            rowHeight={45}
            empty="No templates yet. Sample a file to start mapping."
            render={(t) => (
              <li key={t.id}>
                <Link href={`/templates/${t.id}`} className="flex h-[44px] items-center gap-3 px-4 hover:bg-slate-50">
                  <span className="min-w-0 flex-1 truncate text-sm text-slate-950">{t.name}</span>
                  <span className="text-xs text-slate-500">v{t.version ?? "?"}</span>
                  <Chip tone={t.published ? "ok" : "warn"}>{t.published ? "published" : "draft"}</Chip>
                </Link>
              </li>
            )}
          />
        </Panel>
        <Panel title="Recent jobs" actions={<AllLink href="/jobs">All jobs</AllLink>} bodyClassName="flex flex-col" className="min-h-[300px] lg:min-h-0">
          <JobList rows={rows} empty="No jobs yet." compact />
        </Panel>
      </div>
    </FitPage>
  );
}

/* ----- Admin ----- */

function AdminHome() {
  const { templates, jobs, rows } = useJobRows();
  const connectorsQ = useConnectors();
  const schedulesQ = useSchedules();
  const wait = Loading({ queries: [templates, jobs, connectorsQ, schedulesQ] });
  if (wait) return wait;
  return (
    <FitPage
      header={
        <Lead ws="admin">
          <Link href="/settings"><Button variant="secondary">Settings</Button></Link>
        </Lead>
      }
    >
      <div className="shrink-0">
        <StatRow>
          <Stat label="Connections" value={connectorsQ.data?.items.length ?? 0} note={<Link href="/connectors" className="underline">Manage connections</Link>} />
          <Stat label="Published templates" value={(templates.data?.items ?? []).filter((t) => t.published).length} />
          <Stat label="Enabled schedules" value={(schedulesQ.data?.items ?? []).filter((s) => s.enabled).length} />
          <Stat label="Active jobs" value={rows.filter((r) => ACTIVE.has(r.job.status)).length} />
        </StatRow>
      </div>
      <Panel title="Recent jobs" actions={<AllLink href="/jobs">All jobs</AllLink>} bodyClassName="flex flex-col" className="min-h-[300px] flex-1 md:min-h-0">
        <JobList rows={rows} empty="No jobs yet." />
      </Panel>
    </FitPage>
  );
}

export default function HomePage() {
  const { workspace } = useWorkspace();
  switch (workspace) {
    case "executive":
      return <ExecutiveHome />;
    case "coordinator":
      return <CoordinatorHome />;
    case "designer":
      return <DesignerHome />;
    case "admin":
      return <AdminHome />;
    default:
      return <OperatorHome />;
  }
}
