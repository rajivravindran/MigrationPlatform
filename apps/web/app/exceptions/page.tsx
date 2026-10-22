"use client";

import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import Link from "next/link";
import { useState } from "react";
import { toast } from "sonner";

import { Chip, Panel, PanelHeader, relativeTime } from "@/components/ops";
import { verdictTone } from "@/components/reconciliation";
import { Button, EmptyState, ErrorState, LoadingState, PageHeader } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useMe } from "@/lib/auth";

/** Exception queue across migrations (R12, ADR 0006). */

type Kind = "failed" | "unresolved" | "mismatched" | "missing" | "unverifiable";

type Exception = {
  job_id: number;
  row_index: number;
  kind: Kind;
  row_status: string;
  attempts: number;
  last_error?: string | null;
  row_json?: Record<string, unknown> | null;
  updated_at: string;
  reconciliation_revision?: number | null;
  verdict?: string | null;
  basis?: string | null;
  reconciliation_reason?: string | null;
  destination_id?: string | null;
  job_status: string;
  template_name?: string | null;
  rule_template_version: number;
  state: "open" | "resolved";
  assignee_id?: number | null;
  assignee_email?: string | null;
  resolution_reason?: string | null;
  resolved_by_email?: string | null;
  resolved_at?: string | null;
  version: number;
};

type Page = {
  items: Exception[];
  next_cursor?: string | null;
  counts: Record<"open" | "resolved", Record<Kind, number>>;
};

type Assignee = { id: number; email?: string | null; role: string };

const KINDS: { id: Kind; label: string; hint: string }[] = [
  { id: "failed", label: "Failed", hint: "The destination rejected the record" },
  { id: "unresolved", label: "Unresolved", hint: "The destination's outcome is unknown" },
  { id: "mismatched", label: "Mismatched", hint: "The destination record differs, or its id is shared" },
  { id: "missing", label: "Missing", hint: "Expected but not found at the destination" },
  { id: "unverifiable", label: "Unverifiable", hint: "Reconciliation could not establish the outcome" }
];

function recordLabel(e: Exception): string {
  const data = e.row_json;
  if (!data || typeof data !== "object") return `Row ${e.row_index}`;
  const entries = Object.entries(data);
  const pick =
    entries.find(([k]) => /^(name|full_?name|title|email|id|external_?id|key)$/i.test(k)) ??
    entries.find(([, v]) => typeof v === "string" && v.length > 0 && v.length <= 60);
  if (!pick) return `Row ${e.row_index}`;
  return typeof pick[1] === "string" ? pick[1] : JSON.stringify(pick[1]);
}

function why(e: Exception): string {
  if (e.kind === "failed" || e.kind === "unresolved") return e.last_error ?? "No error recorded";
  return e.reconciliation_reason ?? "";
}

export default function ExceptionsPage() {
  const client = useQueryClient();
  const me = useMe();
  const canAct = ["admin", "editor", "operator"].includes(me.data?.role ?? "");
  const [kind, setKind] = useState<Kind | "all">("all");
  const [state, setState] = useState<"open" | "resolved" | "all">("open");
  const [assignee, setAssignee] = useState<string>("all");
  const [jobFilter, setJobFilter] = useState("");
  const [resolving, setResolving] = useState<Exception | null>(null);
  const [reason, setReason] = useState("");

  const params = new URLSearchParams({ state, limit: "100" });
  if (kind !== "all") params.set("kind", kind);
  if (assignee !== "all") params.set("assignee", assignee);
  if (/^\d+$/.test(jobFilter.trim())) params.set("job_id", jobFilter.trim());
  const key = params.toString();

  const listQ = useInfiniteQuery({
    queryKey: ["exceptions", key],
    initialPageParam: "",
    queryFn: ({ pageParam }) => apiFetch<Page>(`/exceptions?${key}${pageParam ? `&cursor=${encodeURIComponent(pageParam)}` : ""}`),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    refetchInterval: 30_000
  });
  const assigneesQ = useQuery({ queryKey: ["exception-assignees"], queryFn: () => apiFetch<{ items: Assignee[] }>("/exceptions/assignees"), staleTime: 60_000 });

  const refresh = () => client.invalidateQueries({ queryKey: ["exceptions"] });
  const onError = (err: unknown) => {
    toast.error(err instanceof Error ? err.message : String(err));
    refresh();
  };
  const resolve = useMutation({
    mutationFn: ({ e, reason }: { e: Exception; reason: string }) =>
      apiFetch(`/exceptions/${e.job_id}/${e.row_index}/resolve`, { method: "POST", body: JSON.stringify({ reason, version: e.version }) }),
    onSuccess: () => {
      toast.success("Marked resolved");
      setResolving(null);
      setReason("");
      refresh();
    },
    onError
  });
  const reopen = useMutation({
    mutationFn: ({ e, reason }: { e: Exception; reason: string }) =>
      apiFetch(`/exceptions/${e.job_id}/${e.row_index}/reopen`, { method: "POST", body: JSON.stringify({ reason, version: e.version }) }),
    onSuccess: () => {
      toast.success("Reopened");
      refresh();
    },
    onError
  });
  const assign = useMutation({
    mutationFn: ({ e, assigneeId }: { e: Exception; assigneeId: number | null }) =>
      apiFetch(`/exceptions/${e.job_id}/${e.row_index}/assign`, { method: "POST", body: JSON.stringify({ assignee_id: assigneeId, version: e.version }) }),
    onSuccess: () => {
      toast.success("Assignment saved");
      refresh();
    },
    onError
  });

  const pages = listQ.data?.pages ?? [];
  const items = pages.flatMap((p) => p.items);
  const counts = pages[0]?.counts;
  const openTotal = counts ? Object.values(counts.open).reduce((a, b) => a + b, 0) : 0;

  return (
    <div className="space-y-5">
      <PageHeader
        title="Exceptions"
        description="Failed, unresolved and reconciliation discrepancies across migrations. Each record appears once, however many attempts it took. Marking an exception resolved records your decision and reason; it does not retry the record or change the destination."
      />

      <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
        {KINDS.map((k) => (
          <button
            key={k.id}
            type="button"
            title={k.hint}
            aria-pressed={kind === k.id}
            onClick={() => setKind(kind === k.id ? "all" : k.id)}
            className={clsx(
              "rounded-lg border bg-white px-4 py-3 text-left",
              kind === k.id ? "border-brand-400 ring-1 ring-brand-300" : "border-slate-200 hover:border-slate-300"
            )}
          >
            <div className="text-[13px] text-slate-500">{k.label}</div>
            <div className="tnum mt-1 text-2xl text-slate-950">{counts ? counts.open[k.id].toLocaleString() : "—"}</div>
            <div className="text-xs text-slate-500">open{counts && counts.resolved[k.id] ? ` · ${counts.resolved[k.id]} resolved` : ""}</div>
          </button>
        ))}
      </div>

      <Panel>
        <PanelHeader>
          <div className="flex items-center gap-1" role="group" aria-label="Filter by state">
            {(["open", "resolved", "all"] as const).map((s) => (
              <button
                key={s}
                type="button"
                aria-pressed={state === s}
                onClick={() => setState(s)}
                className={clsx("rounded-md px-2.5 py-1 text-[13px] capitalize", state === s ? "bg-slate-100 text-slate-950 ring-1 ring-slate-300" : "text-slate-500 hover:text-slate-800")}
              >
                {s}
              </button>
            ))}
          </div>
          <label className="flex items-center gap-1.5 text-[13px] text-slate-500">
            Assignee
            <select className="rounded-md border border-slate-300 bg-white px-2 py-1 text-[13px] text-slate-800" value={assignee} onChange={(e) => setAssignee(e.target.value)}>
              <option value="all">Anyone</option>
              <option value="me">Me</option>
              <option value="unassigned">Unassigned</option>
              {(assigneesQ.data?.items ?? []).map((u) => (
                <option key={u.id} value={String(u.id)}>
                  {u.email ?? `User ${u.id}`}
                </option>
              ))}
            </select>
          </label>
          <label className="flex items-center gap-1.5 text-[13px] text-slate-500">
            Migration #
            <input
              className="w-24 rounded-md border border-slate-300 bg-white px-2 py-1 text-[13px] text-slate-800"
              inputMode="numeric"
              placeholder="any"
              value={jobFilter}
              onChange={(e) => setJobFilter(e.target.value)}
            />
          </label>
          <span className="ml-auto text-[13px] text-slate-500">{counts ? `${openTotal.toLocaleString()} open` : null}</span>
        </PanelHeader>

        {listQ.isLoading ? <LoadingState label="Loading exceptions" /> : null}
        {listQ.error ? <ErrorState error={listQ.error} retry={() => listQ.refetch()} /> : null}
        {!listQ.isLoading && !listQ.error && items.length === 0 ? (
          <div className="p-5">
            <EmptyState title="No exceptions match" hint="Reconcile a finished migration to surface missing or mismatched records here." />
          </div>
        ) : null}

        {items.length ? (
          <ul>
            {items.map((e) => (
              <li key={`${e.job_id}:${e.row_index}`} className="border-t border-slate-200 px-5 py-3" data-testid={`exception-${e.job_id}-${e.row_index}`}>
                <div className="flex flex-wrap items-start gap-3">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <Chip tone={verdictTone(e.kind)}>{e.kind}</Chip>
                      {e.state === "resolved" ? <Chip tone="ok">Resolved</Chip> : null}
                      <span className="truncate text-[15px] text-slate-950">{recordLabel(e)}</span>
                    </div>
                    <div className="mt-0.5 text-[13px] text-slate-500">
                      <Link href={`/jobs/${e.job_id}`} className="hover:underline">
                        {e.template_name ?? "Migration"} v{e.rule_template_version} · #{e.job_id}
                      </Link>{" "}
                      · Row {e.row_index} · {e.attempts} attempt{e.attempts === 1 ? "" : "s"} · {relativeTime(e.updated_at)}
                      {e.reconciliation_revision ? ` · reconciliation r${e.reconciliation_revision}` : ""}
                    </div>
                    <div className="mt-1 break-words text-[13px] text-slate-700">{why(e)}</div>
                    {(e.kind === "failed" || e.kind === "unresolved") && e.verdict ? (
                      <div className="mt-0.5 text-xs text-slate-500">
                        Reconciliation: {e.verdict}
                        {e.basis ? ` (${e.basis})` : ""} — {e.reconciliation_reason}
                      </div>
                    ) : null}
                    {e.state === "resolved" ? (
                      <div className="mt-1 text-xs text-emerald-800">
                        Resolved by {e.resolved_by_email ?? "unknown"} {relativeTime(e.resolved_at)}: {e.resolution_reason}
                      </div>
                    ) : null}
                  </div>
                  <div className="flex shrink-0 flex-wrap items-center gap-2">
                    <Link
                      href={`/jobs/${e.job_id}?row=${e.row_index}`}
                      className="rounded-md border border-slate-300 bg-white px-2.5 py-1 text-xs text-slate-700 shadow-sm hover:bg-slate-50"
                      title="Open the row inspector: request, response, source and attempts. Source correction and retry happen there."
                    >
                      Open in row inspector
                    </Link>
                    {canAct ? (
                      <>
                        <select
                          aria-label={`Assign row ${e.row_index} of migration ${e.job_id}`}
                          className="rounded-md border border-slate-300 bg-white px-2 py-1 text-xs"
                          value={e.assignee_id ?? ""}
                          onChange={(ev) => assign.mutate({ e, assigneeId: ev.target.value ? Number(ev.target.value) : null })}
                        >
                          <option value="">Unassigned</option>
                          {(assigneesQ.data?.items ?? []).map((u) => (
                            <option key={u.id} value={u.id}>
                              {u.email ?? `User ${u.id}`}
                            </option>
                          ))}
                        </select>
                        {e.state === "open" ? (
                          <Button size="sm" variant="secondary" onClick={() => { setResolving(e); setReason(""); }}>
                            Mark resolved
                          </Button>
                        ) : (
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() => {
                              const r = window.prompt("Why reopen this exception?");
                              if (r && r.trim()) reopen.mutate({ e, reason: r });
                            }}
                          >
                            Reopen
                          </Button>
                        )}
                      </>
                    ) : e.assignee_email ? (
                      <span className="text-xs text-slate-500">Assigned to {e.assignee_email}</span>
                    ) : null}
                  </div>
                </div>
                {resolving && resolving.job_id === e.job_id && resolving.row_index === e.row_index ? (
                  <form
                    className="mt-3 rounded-md border border-slate-300 bg-slate-50 p-3"
                    onSubmit={(ev) => {
                      ev.preventDefault();
                      if (reason.trim()) resolve.mutate({ e, reason });
                    }}
                  >
                    <label className="block text-[13px] text-slate-700">
                      Reason (recorded in the audit log and the evidence bundle)
                      <textarea
                        autoFocus
                        required
                        maxLength={2000}
                        className="mt-1 block w-full rounded-md border border-slate-300 bg-white px-2 py-1.5 text-sm"
                        rows={2}
                        value={reason}
                        onChange={(ev) => setReason(ev.target.value)}
                      />
                    </label>
                    {e.kind === "unresolved" ? (
                      <p className="mt-1 text-xs text-amber-700">
                        This does not confirm the call was not applied and does not retry it. To send it again, check the destination and use “Not applied — retry” in the row inspector.
                      </p>
                    ) : null}
                    <div className="mt-2 flex gap-2">
                      <Button size="sm" type="submit" disabled={!reason.trim() || resolve.isPending}>
                        Mark resolved
                      </Button>
                      <Button size="sm" type="button" variant="ghost" onClick={() => setResolving(null)}>
                        Cancel
                      </Button>
                    </div>
                  </form>
                ) : null}
              </li>
            ))}
          </ul>
        ) : null}
        {listQ.hasNextPage ? (
          <div className="border-t border-slate-200 px-5 py-3">
            <Button size="sm" variant="ghost" disabled={listQ.isFetchingNextPage} onClick={() => listQ.fetchNextPage()}>
              Load more
            </Button>
          </div>
        ) : null}
      </Panel>
    </div>
  );
}
