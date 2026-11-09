"use client";

import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import { Download, X } from "lucide-react";
import Link from "next/link";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { Suspense, useCallback, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Chip, relativeTime, type ChipTone } from "@/components/ops";
import { Button, ErrorState, Textarea } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

import { Dialog, FilterChip, errorMessage } from "../jobs/_components/bits";

/**
 * Exceptions grouped by cause (DEF-010, WS2). A cause is the exception kind
 * plus its normalised error; fixing it once (retry, assign or resolve the
 * whole group) replaces handling records one by one. Each record still opens
 * in the job's row inspector.
 */

type Kind = "failed" | "unresolved" | "blocked" | "mismatched" | "missing" | "unverifiable";
type Scope = "open" | "mine" | "resolved";

type Group = {
  key: string;
  kind: Kind;
  cause: string;
  title: string;
  http_status?: number | null;
  count: number;
  job_count: number;
  jobs: { id: number; name?: string | null; template_id: number }[];
  latest_at: string;
  suggested_fix: string;
  primary_action: "retry" | "open_template" | "open_job" | "resolve";
  retryable: boolean;
};

type Groups = { items: Group[]; counts: Record<Scope, number> };

type Exception = {
  job_id: number;
  row_index: number;
  kind: Kind;
  row_status: string;
  attempts: number;
  last_error?: string | null;
  row_json?: Record<string, unknown> | null;
  updated_at: string;
  reconciliation_reason?: string | null;
  template_name?: string | null;
  state: "open" | "resolved";
  assignee_id?: number | null;
  assignee_email?: string | null;
  resolution_reason?: string | null;
  resolved_by_email?: string | null;
  resolved_at?: string | null;
  version: number;
};

type RecordsPage = { items: Exception[]; total: number; page: number; page_size: number };
type Assignee = { id: number; email?: string | null; role: string };
type BulkResult = {
  applied: number;
  requested: number;
  queued: number;
  started_jobs: { job_id: number; rows: number }[];
  skipped_total: number;
  skipped: { job_id: number; row_index: number; reason: string }[];
  conflicts: unknown[];
};

const SCOPES: [Scope, string][] = [
  ["open", "Open"],
  ["mine", "Assigned to me"],
  ["resolved", "Resolved"]
];
const ROW_PX = 37;
const GROUP_PX = 58;
/** Most records one CSV download collects (25 pages of 200). */
const CSV_MAX = 5000;

const fmt = (n: number | null | undefined) => (n === null || n === undefined ? "—" : n.toLocaleString());

function kindTone(k: Kind): ChipTone {
  return k === "failed" ? "fail" : "warn";
}

function whereText(g: Group): string {
  const names = g.jobs.slice(0, 2).map((j) => `#${j.id}${j.name ? ` ${j.name}` : ""}`);
  const more = g.job_count - names.length;
  return `${g.job_count === 1 ? "1 job" : `${fmt(g.job_count)} jobs`}: ${names.join(", ")}${more > 0 ? ` and ${more} more` : ""}`;
}

function recordLabel(e: Exception): string {
  const data = e.row_json;
  if (!data || typeof data !== "object") return `Row ${fmt(e.row_index)}`;
  const entries = Object.entries(data);
  const pick =
    entries.find(([k]) => /^(name|full_?name|title|email|id|external_?id|key)$/i.test(k)) ??
    entries.find(([, v]) => typeof v === "string" && v.length > 0 && v.length <= 60);
  if (!pick) return `Row ${fmt(e.row_index)}`;
  return typeof pick[1] === "string" ? pick[1] : JSON.stringify(pick[1]);
}

function detail(e: Exception): string {
  if (e.kind === "failed" || e.kind === "unresolved" || e.kind === "blocked") return e.last_error ?? "No error recorded";
  return e.reconciliation_reason ?? "";
}

function summarize(r: BulkResult, action: string): string {
  const verb = action === "retry" ? "queued for retry" : action === "assign" ? "assigned" : "resolved";
  const parts = [`${fmt(r.applied)} ${verb}`];
  if (r.started_jobs?.length) parts.push(`${r.started_jobs.length} job${r.started_jobs.length === 1 ? "" : "s"} retrying every failed row`);
  if (r.skipped_total) parts.push(`${fmt(r.skipped_total)} skipped${r.skipped?.[0] ? ` (${r.skipped[0].reason})` : ""}`);
  if (r.conflicts?.length) parts.push(`${r.conflicts.length} changed by someone else`);
  return parts.join(" · ");
}

function csvOf(rows: Exception[]): string {
  const esc = (v: unknown) => `"${String(v ?? "").replaceAll('"', '""')}"`;
  const lines = [["job_id", "row_index", "kind", "record", "detail", "attempts", "assignee", "state", "updated_at"].join(",")];
  for (const e of rows) lines.push([e.job_id, e.row_index, e.kind, recordLabel(e), detail(e), e.attempts, e.assignee_email ?? "", e.state, e.updated_at].map(esc).join(","));
  return lines.join("\n");
}

function saveFile(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "text/csv;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}

const linkButton = "inline-flex min-h-8 items-center justify-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium shadow-sm";

function ExceptionsInner() {
  const client = useQueryClient();
  const router = useRouter();
  const pathname = usePathname();
  const search = useSearchParams();
  const canAct = useCan("resolve_exception");

  const scope = (SCOPES.some(([s]) => s === search.get("scope")) ? search.get("scope") : "open") as Scope;
  const jobId = /^\d+$/.test(search.get("job_id") ?? "") ? search.get("job_id") : null;
  const [groupKey, setGroupKey] = useState<string | null>(search.get("group"));
  const [page, setPage] = useState(1);
  const [groupPage, setGroupPage] = useState(1);
  const [selected, setSelected] = useState<Map<string, Exception>>(new Map());
  const [resolveOpen, setResolveOpen] = useState(false);
  const [assignOpen, setAssignOpen] = useState(false);
  const [reason, setReason] = useState("");
  const [assignee, setAssignee] = useState<string>("");
  const { ref: groupsRef, size: groupsPerPage } = usePageSize(GROUP_PX, 8);
  const { ref: rowsRef, size: rowsPerPage } = usePageSize(ROW_PX, 10);

  const setParam = useCallback(
    (patch: Record<string, string | null>) => {
      const next = new URLSearchParams(search.toString());
      for (const [k, v] of Object.entries(patch)) {
        if (v === null || v === "") next.delete(k);
        else next.set(k, v);
      }
      const qs = next.toString();
      router.replace(qs ? `${pathname}?${qs}` : pathname, { scroll: false });
    },
    [router, pathname, search]
  );

  const groupsPath = `/exceptions/groups?scope=${scope}${jobId ? `&job_id=${jobId}` : ""}`;
  const groupsQ = useQuery({
    queryKey: ["exception-groups", groupsPath],
    queryFn: () => apiFetch<Groups>(groupsPath),
    refetchInterval: 15_000,
    placeholderData: keepPreviousData
  });
  const groups = useMemo(() => groupsQ.data?.items ?? [], [groupsQ.data]);
  const group = groups.find((g) => g.key === groupKey) ?? null;

  // Keep a cause selected: the linked one, else the largest.
  useEffect(() => {
    if (!groupsQ.data) return;
    if (!group) {
      setGroupKey(groups[0]?.key ?? null);
      setPage(1);
    }
  }, [groupsQ.data, group, groups]);

  const pick = (key: string) => {
    setGroupKey(key);
    setPage(1);
    setSelected(new Map());
    setParam({ group: key });
  };
  useEffect(() => {
    setSelected(new Map());
    setPage(1);
  }, [scope, jobId]);

  const recordsPath = group ? `/exceptions?group=${group.key}&scope=${scope}&page=${page}&page_size=${rowsPerPage}${jobId ? `&job_id=${jobId}` : ""}` : null;
  const rowsQ = useQuery({
    queryKey: ["exception-records", recordsPath],
    queryFn: () => apiFetch<RecordsPage>(recordsPath ?? ""),
    enabled: !!recordsPath,
    refetchInterval: 15_000,
    placeholderData: keepPreviousData
  });
  const assigneesQ = useQuery({
    queryKey: ["exception-assignees"],
    queryFn: () => apiFetch<{ items: Assignee[] }>("/exceptions/assignees"),
    staleTime: 60_000,
    enabled: canAct
  });

  const refresh = () => {
    client.invalidateQueries({ queryKey: ["exception-groups"] });
    client.invalidateQueries({ queryKey: ["exception-records"] });
  };
  const bulk = useMutation({
    mutationFn: (body: Record<string, unknown>) => apiFetch<BulkResult>("/exceptions/bulk", { method: "POST", body: JSON.stringify(body) }),
    onSuccess: (r, body) => {
      const text = summarize(r, String(body.action));
      if (r.applied > 0) toast.success(text);
      else toast.warning(text);
      setSelected(new Map());
      setResolveOpen(false);
      setAssignOpen(false);
      setReason("");
      refresh();
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  const reopen = useMutation({
    mutationFn: ({ e, reason }: { e: Exception; reason: string }) =>
      apiFetch(`/exceptions/${e.job_id}/${e.row_index}/reopen`, { method: "POST", body: JSON.stringify({ reason, version: e.version }) }),
    onSuccess: () => {
      toast.success("Reopened");
      refresh();
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  const nSel = selected.size;
  const target = () =>
    nSel ? { items: [...selected.values()].map((e) => ({ job_id: e.job_id, row_index: e.row_index, version: e.version })) } : { group: group?.key, scope };
  const act = (action: "retry" | "assign" | "resolve", extra: Record<string, unknown> = {}) => bulk.mutate({ ...target(), action, ...extra });
  const scopeText = nSel ? `${fmt(nSel)} selected` : `all ${fmt(group?.count)}`;

  const downloadCsv = async () => {
    if (!group) return;
    try {
      const rows: Exception[] = [];
      for (let p = 1; p <= CSV_MAX / 200; p++) {
        const r = await apiFetch<RecordsPage>(`/exceptions?group=${group.key}&scope=${scope}&page=${p}&page_size=200${jobId ? `&job_id=${jobId}` : ""}`);
        rows.push(...r.items);
        if (rows.length >= r.total || r.items.length === 0) break;
      }
      saveFile(`exceptions-${group.key}.csv`, csvOf(rows));
      if (group.count > rows.length) toast.warning(`Downloaded the first ${fmt(rows.length)} of ${fmt(group.count)} records.`);
    } catch (err) {
      toast.error(errorMessage(err));
    }
  };

  const counts = groupsQ.data?.counts;
  const items = rowsQ.data?.items ?? [];
  const keyOf = (e: Exception) => `${e.job_id}:${e.row_index}`;
  const allOnPage = items.length > 0 && items.every((e) => selected.has(keyOf(e)));
  const toggleAll = () =>
    setSelected((cur) => {
      const next = new Map(cur);
      if (allOnPage) items.forEach((e) => next.delete(keyOf(e)));
      else items.forEach((e) => next.set(keyOf(e), e));
      return next;
    });
  const toggle = (e: Exception) =>
    setSelected((cur) => {
      const next = new Map(cur);
      if (next.has(keyOf(e))) next.delete(keyOf(e));
      else next.set(keyOf(e), e);
      return next;
    });

  const groupPages = Math.max(1, Math.ceil(groups.length / groupsPerPage));
  const gp = Math.min(groupPage, groupPages);
  const groupsShown = groups.slice((gp - 1) * groupsPerPage, gp * groupsPerPage);

  const header = (
    <div className="flex items-start gap-4">
      <div className="min-w-0">
        <h1 className="text-2xl font-semibold text-slate-950">Exceptions</h1>
        <p className="text-[13px] text-slate-600">
          {counts ? `${fmt(counts[scope])} records ${scope === "resolved" ? "resolved" : "need attention"}, grouped by cause.` : "Records that need a decision, grouped by cause."} Fix a cause once instead of record by record.
          {jobId ? (
            <span className="ml-2 inline-flex items-center gap-1 rounded-full bg-slate-100 px-2 py-0.5 text-[12px] text-slate-700">
              Job #{jobId}
              <button type="button" aria-label="Show every job" onClick={() => setParam({ job_id: null })} className="rounded-full p-0.5 hover:bg-slate-200">
                <X className="h-3 w-3" />
              </button>
            </span>
          ) : null}
        </p>
      </div>
      <div className="ml-auto flex shrink-0 items-center gap-1.5" role="group" aria-label="Scope">
        {SCOPES.map(([s, label]) => (
          <FilterChip key={s} active={scope === s} label={label} count={counts ? counts[s] : null} tone={s === "open" ? "fail" : undefined} onClick={() => setParam({ scope: s === "open" ? null : s })} />
        ))}
      </div>
    </div>
  );

  return (
    <FitPage header={header}>
      <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-[320px_minmax(0,1fr)]">
        <Panel title="Causes" className="min-h-0" bodyClassName="flex flex-col">
          {groupsQ.error ? (
            <div className="p-3">
              <ErrorState error={groupsQ.error} retry={() => groupsQ.refetch()} />
            </div>
          ) : null}
          <div ref={groupsRef} className="min-h-0 flex-1 space-y-1.5 overflow-hidden p-2" data-testid="exception-causes">
            {groupsShown.map((g) => {
              const active = g.key === groupKey;
              return (
                <button
                  key={g.key}
                  type="button"
                  aria-pressed={active}
                  onClick={() => pick(g.key)}
                  className={clsx(
                    "block w-full rounded-lg border px-3 py-2 text-left",
                    active ? "border-brand-500 bg-brand-50 ring-1 ring-brand-500" : "border-slate-200 bg-white hover:border-slate-300"
                  )}
                  data-testid={`cause-${g.key}`}
                >
                  <span className="flex items-baseline gap-2">
                    <span className="min-w-0 flex-1 truncate text-[13.5px] font-semibold text-slate-900" title={g.title}>{g.title}</span>
                    <span className={clsx("tnum shrink-0 text-[13px] font-semibold", g.kind === "failed" ? "text-rose-700" : "text-amber-700")}>{fmt(g.count)}</span>
                  </span>
                  <span className="block truncate text-[12px] text-slate-500">{whereText(g)}</span>
                </button>
              );
            })}
            {groupsQ.data && groups.length === 0 ? (
              <div className="px-2 py-6 text-center text-[13px] text-slate-500">
                {scope === "resolved" ? "Nothing has been resolved yet." : scope === "mine" ? "Nothing is assigned to you." : "No open exceptions. Finished jobs with failed, unresolved or reconciliation discrepancies appear here."}
              </div>
            ) : null}
          </div>
          {groupPages > 1 ? <Pager page={gp} pageSize={groupsPerPage} total={groups.length} onPage={setGroupPage} /> : null}
        </Panel>

        <Panel className="min-h-0" bodyClassName="flex flex-col">
          {group ? (
            <>
              <div className="shrink-0 border-b border-slate-200 px-4 py-3" data-testid="cause-detail">
                <div className="flex items-start gap-3">
                  <div className="min-w-0 flex-1">
                    <h2 className="flex items-center gap-2 text-[16px] font-semibold text-slate-950">
                      <Chip tone={kindTone(group.kind)} icon={false}>{group.kind}</Chip>
                      <span className="truncate">{group.title}</span>
                    </h2>
                    <div className="text-[13px] text-slate-600">
                      {fmt(group.count)} records · {whereText(group)} · latest {relativeTime(group.latest_at)}
                    </div>
                  </div>
                </div>
                <div className="mt-2 rounded-lg border border-slate-200 bg-slate-50 px-3 py-2 text-[13px] text-slate-700">
                  <span className="font-semibold text-slate-900">Suggested fix:</span> {group.suggested_fix}
                </div>
                <div className="mt-2 flex flex-wrap items-center gap-2">
                  {scope !== "resolved" && canAct && group.primary_action === "retry" ? (
                    <Button size="sm" onClick={() => act("retry")} disabled={bulk.isPending} data-testid="bulk-retry">
                      Retry {scopeText}
                    </Button>
                  ) : null}
                  {group.primary_action === "open_template" && group.jobs[0] ? (
                    <Link href={`/templates/${group.jobs[0].template_id}`} className={clsx(linkButton, "bg-brand-600 text-white hover:bg-brand-700")}>
                      Open template
                    </Link>
                  ) : null}
                  {group.primary_action === "open_job" && group.jobs[0] ? (
                    <Link href={`/jobs/${group.jobs[0].id}`} className={clsx(linkButton, "bg-brand-600 text-white hover:bg-brand-700")}>
                      Open job #{group.jobs[0].id}
                    </Link>
                  ) : null}
                  {scope !== "resolved" && canAct && group.primary_action === "resolve" ? (
                    <Button size="sm" onClick={() => setResolveOpen(true)}>Resolve {scopeText} with a reason…</Button>
                  ) : null}
                  {scope !== "resolved" && canAct && group.retryable && group.primary_action !== "retry" ? (
                    <Button size="sm" variant="secondary" onClick={() => act("retry")} disabled={bulk.isPending}>
                      Retry {scopeText}
                    </Button>
                  ) : null}
                  {scope !== "resolved" && canAct ? (
                    <Button size="sm" variant="secondary" onClick={() => setAssignOpen(true)}>Assign to…</Button>
                  ) : null}
                  {scope !== "resolved" && canAct && group.primary_action !== "resolve" ? (
                    <Button size="sm" variant="secondary" onClick={() => setResolveOpen(true)} data-testid="bulk-resolve">
                      Resolve with a reason…
                    </Button>
                  ) : null}
                  <Button size="sm" variant="secondary" onClick={downloadCsv}>
                    <Download className="h-3.5 w-3.5" aria-hidden /> Download CSV
                  </Button>
                  {scope !== "resolved" && canAct ? (
                    <span className="text-[12px] text-slate-500">Actions apply to selected records, or all {fmt(group.count)} when none are selected.</span>
                  ) : null}
                </div>
              </div>
              <div ref={rowsRef} className="min-h-0 flex-1 overflow-hidden">
                <table className="w-full table-fixed border-collapse text-[13px]" data-testid="cause-records">
                  <thead>
                    <tr className="bg-slate-50 text-left text-[12px] text-slate-500">
                      <th className="w-9 px-3 py-1.5">
                        {canAct && scope !== "resolved" ? <input type="checkbox" aria-label="Select all on this page" checked={allOnPage} onChange={toggleAll} /> : null}
                      </th>
                      <th className="w-[9%] px-2 py-1.5 font-semibold">Job</th>
                      <th className="w-[22%] px-2 py-1.5 font-semibold">Record</th>
                      <th className="px-2 py-1.5 font-semibold">Detail</th>
                      <th className="w-[6%] px-2 py-1.5 text-right font-semibold">Tries</th>
                      <th className="w-[14%] px-2 py-1.5 font-semibold">{scope === "resolved" ? "Resolved by" : "Assigned"}</th>
                      <th className="w-[11%] px-3 py-1.5 font-semibold">Since</th>
                    </tr>
                  </thead>
                  <tbody>
                    {items.map((e) => {
                      const k = keyOf(e);
                      return (
                        <tr key={k} className={clsx("h-[37px] border-t border-slate-100", selected.has(k) ? "bg-brand-50" : "hover:bg-slate-50")} data-testid={`exception-${e.job_id}-${e.row_index}`}>
                          <td className="px-3">
                            {canAct && scope !== "resolved" ? <input type="checkbox" aria-label={`Select row ${e.row_index} of job ${e.job_id}`} checked={selected.has(k)} onChange={() => toggle(e)} /> : null}
                          </td>
                          <td className="truncate px-2 font-mono text-[12px]">
                            <Link href={`/jobs/${e.job_id}`} className="text-brand-700 hover:underline" title={e.template_name ?? undefined}>#{e.job_id}</Link>
                          </td>
                          <td className="truncate px-2 text-slate-900">
                            <Link href={`/jobs/${e.job_id}?row=${e.row_index}`} className="hover:underline" title={`Open row ${e.row_index} in the row inspector`}>
                              {recordLabel(e)}
                            </Link>
                            <span className="ml-1.5 text-[11.5px] text-slate-500">row {fmt(e.row_index)}</span>
                          </td>
                          <td className={clsx("truncate px-2 text-[12.5px]", e.kind === "failed" ? "text-rose-700" : "text-amber-700")} title={e.state === "resolved" ? `${detail(e)} — resolved: ${e.resolution_reason ?? ""}` : detail(e)}>
                            {e.state === "resolved" && e.resolution_reason ? <span className="text-slate-600">{e.resolution_reason}</span> : detail(e)}
                          </td>
                          <td className="tnum px-2 text-right text-slate-600">{e.attempts}</td>
                          <td className="truncate px-2 text-slate-600">
                            {scope === "resolved" ? (
                              <span className="flex items-center gap-2">
                                <span className="truncate">{e.resolved_by_email ?? "—"}</span>
                                {canAct ? (
                                  <button
                                    type="button"
                                    className="shrink-0 text-[12px] text-brand-700 hover:underline"
                                    onClick={() => {
                                      const r = window.prompt("Why reopen this exception?");
                                      if (r && r.trim()) reopen.mutate({ e, reason: r });
                                    }}
                                  >
                                    Reopen
                                  </button>
                                ) : null}
                              </span>
                            ) : (
                              e.assignee_email ?? "—"
                            )}
                          </td>
                          <td className="truncate px-3 text-[12px] text-slate-500" title={e.updated_at}>{relativeTime(scope === "resolved" ? e.resolved_at ?? e.updated_at : e.updated_at)}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
                {rowsQ.data && items.length === 0 ? <div className="px-4 py-8 text-center text-[13px] text-slate-500">No records in this cause any more.</div> : null}
                {rowsQ.error ? (
                  <div className="p-3">
                    <ErrorState error={rowsQ.error} retry={() => rowsQ.refetch()} />
                  </div>
                ) : null}
              </div>
              <Pager page={page} pageSize={rowsPerPage} total={rowsQ.data?.total ?? 0} onPage={setPage} />
            </>
          ) : (
            <div className="m-auto px-6 py-10 text-center text-[13px] text-slate-500">{groupsQ.isLoading ? "Loading…" : "Choose a cause on the left to see its records."}</div>
          )}
        </Panel>
      </div>

      {resolveOpen && group ? (
        <Dialog
          title={`Resolve ${scopeText} · ${group.title}`}
          onClose={() => setResolveOpen(false)}
          width="max-w-lg"
          footer={
            <>
              <Button variant="secondary" onClick={() => setResolveOpen(false)}>Cancel</Button>
              <Button className="ml-auto" disabled={!reason.trim() || bulk.isPending} onClick={() => act("resolve", { reason })} data-testid="confirm-resolve">
                Mark resolved
              </Button>
            </>
          }
        >
          <label className="block text-[13px] text-slate-700">
            Reason (recorded in the audit log and the evidence bundle)
            <Textarea autoFocus required maxLength={2000} rows={3} className="mt-1" value={reason} onChange={(ev) => setReason(ev.target.value)} />
          </label>
          <p className="mt-2 text-[12.5px] text-slate-600">Resolving records your decision. It does not retry the records and does not change the destination.</p>
          {group.kind === "unresolved" ? (
            <p className="mt-1 text-[12.5px] text-amber-700">This does not confirm the calls were not applied. To send a record again, check the destination and use “Not applied — retry” in its row inspector.</p>
          ) : null}
          {group.kind === "blocked" ? (
            <p className="mt-1 text-[12.5px] text-amber-700">These records were never sent. Resolving leaves them unsent; to migrate them, fix or migrate the parent record and use Retry.</p>
          ) : null}
        </Dialog>
      ) : null}

      {assignOpen && group ? (
        <Dialog
          title={`Assign ${scopeText} · ${group.title}`}
          onClose={() => setAssignOpen(false)}
          width="max-w-md"
          footer={
            <>
              <Button variant="secondary" onClick={() => setAssignOpen(false)}>Cancel</Button>
              <Button className="ml-auto" disabled={bulk.isPending} onClick={() => act("assign", { assignee_id: assignee ? Number(assignee) : null })}>
                {assignee ? "Assign" : "Unassign"}
              </Button>
            </>
          }
        >
          <label className="block text-[13px] text-slate-700">
            Assignee
            <select className="mt-1 w-full rounded-md border border-slate-300 bg-white px-2 py-1.5 text-[13px] text-slate-900" value={assignee} onChange={(ev) => setAssignee(ev.target.value)}>
              <option value="">Unassigned</option>
              {(assigneesQ.data?.items ?? []).map((u) => (
                <option key={u.id} value={u.id}>
                  {u.email ?? `User ${u.id}`} · {u.role}
                </option>
              ))}
            </select>
          </label>
        </Dialog>
      ) : null}
    </FitPage>
  );
}

export default function ExceptionsPage() {
  return (
    <Suspense fallback={null}>
      <ExceptionsInner />
    </Suspense>
  );
}
