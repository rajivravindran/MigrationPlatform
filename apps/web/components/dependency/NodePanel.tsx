"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import { AlertTriangle, Ban, CheckCircle2, CircleDashed, Clock, Hourglass, Loader2, Lock, X } from "lucide-react";
import Link from "next/link";
import { useState } from "react";
import { toast } from "sonner";

import { Pager } from "@/components/layout";
import { Chip, Tabs, type ChipTone } from "@/components/ops";
import { Button, ErrorState, Input, LoadingState, formatDateTime, pageOf } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";
import {
  CLAIM_LABEL,
  outcomeText,
  providerLabel,
  type Attempt,
  type ClaimState,
  type Completion,
  type Dependent,
  type NodeDetail
} from "@/lib/dependencies";

type PanelTab = "summary" | "attempts" | "dependents" | "evidence";

const PAGE = 4;

/** Text + icon + tone for a resolution outcome (never colour alone). */
export function OutcomeChip({ outcome }: { outcome: string }) {
  const tone: ChipTone =
    outcome === "selected" ? "ok" : outcome === "ambiguous" || outcome === "invalidated" ? "fail" : outcome === "awaiting_reconciliation" ? "info" : "warn";
  const Icon =
    outcome === "selected"
      ? CheckCircle2
      : outcome === "ambiguous" || outcome === "invalidated"
        ? Lock
        : outcome === "awaiting_reconciliation"
          ? Clock
          : Hourglass;
  return (
    <Chip tone={tone} icon={false}>
      <Icon aria-hidden className="h-3.5 w-3.5" />
      {outcomeText(outcome)}
    </Chip>
  );
}

export function ClaimChip({ state }: { state: ClaimState }) {
  const tone: ChipTone = state === "affected" ? "fail" : state === "satisfied" ? "ok" : "neutral";
  const Icon = state === "affected" ? AlertTriangle : state === "satisfied" ? CheckCircle2 : state === "released" ? Ban : CircleDashed;
  return (
    <Chip tone={tone} icon={false}>
      <Icon aria-hidden className="h-3.5 w-3.5" />
      {CLAIM_LABEL[state]}
    </Chip>
  );
}

function statusTone(status?: string | null): ChipTone {
  switch (status) {
    case "succeeded":
    case "completed":
      return "ok";
    case "running":
    case "waiting":
    case "pending":
      return "info";
    case "failed":
    case "partial":
    case "quarantined":
      return "fail";
    default:
      return "neutral";
  }
}

/** Links to the exact execution: job, package and plan run. */
function ExecutionLinks({ job, batch, batchKey, plan, planVersion, planRun }: {
  job?: number | null;
  batch?: number | null;
  batchKey?: string | null;
  plan?: number | null;
  planVersion?: number | null;
  planRun?: number | null;
}) {
  return (
    <span className="inline-flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[12.5px]">
      {job ? <Link className="font-medium text-brand-700 hover:underline" href={`/jobs/${job}`}>Job #{job}</Link> : <span className="text-slate-500">no job</span>}
      {batch ? <Link className="text-brand-700 hover:underline" href={`/batches/${batch}`}>Package #{batch}{batchKey ? ` (${batchKey})` : ""}</Link> : null}
      {plan ? (
        <Link className="text-brand-700 hover:underline" href={`/plans/${plan}`}>
          Plan v{planVersion ?? "?"}{planRun ? ` · run #${planRun}` : ""}
        </Link>
      ) : null}
    </span>
  );
}

/**
 * Side panel for one dependency node (product plan "User experiences"): its
 * required version, the qualifying completion, the contributing package and
 * file executions, errors, reconciliation evidence and every historical
 * attempt, each linking to the exact execution.
 */
export function NodePanel({ campaignId, nodeId, onClose }: { campaignId?: number; nodeId: string; onClose: () => void }) {
  const at = nodeId.lastIndexOf("@");
  const key = nodeId.slice(0, at);
  const version = nodeId.slice(at + 1);
  const [tab, setTab] = useState<PanelTab>("summary");
  const qs = new URLSearchParams({ key, version, ...(campaignId ? { campaign_id: String(campaignId) } : {}) });
  const detail = useQuery({
    queryKey: ["dependencies", "node", campaignId ?? null, nodeId],
    queryFn: () => apiFetch<NodeDetail>(`/dependencies/node?${qs.toString()}`),
    refetchInterval: 10_000
  });

  const d = detail.data;
  const affected = d?.dependents.filter((x) => x.claim_state === "affected").length ?? 0;
  const tabs: { id: PanelTab; label: string; count?: number }[] = [
    { id: "summary", label: "Summary" },
    { id: "attempts", label: "Attempts", count: d?.attempts.length },
    { id: "dependents", label: "Dependents", count: d ? d.dependents.length + d.planned_dependents.length : undefined },
    { id: "evidence", label: "Evidence", count: d?.completions.length }
  ];

  return (
    <section aria-label={`Dependency ${nodeId}`} className="flex min-h-0 flex-col overflow-hidden rounded-lg border border-slate-200 bg-white">
      <div className="flex shrink-0 items-start gap-2 border-b border-slate-200 px-4 py-2.5">
        <div className="min-w-0 flex-1">
          <h2 className="truncate font-mono text-[15px] font-semibold text-slate-950">{key}</h2>
          <p className="text-[12.5px] text-slate-500">Required version <strong className="font-semibold text-slate-700">{version}</strong></p>
        </div>
        <button type="button" onClick={onClose} aria-label="Close details" className="rounded p-1 text-slate-500 hover:bg-slate-100 hover:text-slate-900 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-500">
          <X className="h-4 w-4" aria-hidden />
        </button>
      </div>
      {detail.isLoading ? (
        <div className="p-3"><LoadingState label="Loading dependency" /></div>
      ) : detail.error || !d ? (
        <div className="p-3"><ErrorState error={detail.error} retry={() => detail.refetch()} /></div>
      ) : (
        <>
          <div className="shrink-0 px-4 pt-1.5">
            <Tabs idBase="dep-node" value={tab} onChange={setTab} tabs={tabs} />
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3" role="tabpanel" aria-labelledby={`dep-node-tab-${tab}`}>
            {tab === "summary" ? <Summary d={d} affected={affected} onTab={setTab} /> : null}
            {tab === "attempts" ? <Attempts d={d} /> : null}
            {tab === "dependents" ? <Dependents d={d} /> : null}
            {tab === "evidence" ? <Evidence d={d} /> : null}
          </div>
        </>
      )}
    </section>
  );
}

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="grid grid-cols-[8.5rem_1fr] gap-2 py-1 text-[13px]">
      <dt className="text-slate-500">{label}</dt>
      <dd className="min-w-0 text-slate-800">{children}</dd>
    </div>
  );
}

function Summary({ d, affected, onTab }: { d: NodeDetail; affected: number; onTab: (t: PanelTab) => void }) {
  const s = d.selected;
  return (
    <div className="space-y-3">
      <div className="space-y-1.5">
        <OutcomeChip outcome={d.resolution.outcome} />
        <p className="text-[13px] leading-5 text-slate-700">{d.resolution.reason}</p>
      </div>
      <dl className="divide-y divide-slate-100">
        <Field label="Qualifying completion">
          {s ? (
            <span className="space-y-0.5">
              <span className="block">{providerLabel(s.provider_key)} · completed {formatDateTime(s.completed_at)}</span>
              <ExecutionLinks job={s.job_id} batch={s.batch_id} batchKey={s.batch_key} plan={s.provider_kind === "plan_run" ? s.plan_id : null} planVersion={s.plan_version} planRun={s.plan_run_id} />
              <span className="block text-[12px] text-slate-500">Evidence revision {s.evidence_revision}</span>
            </span>
          ) : (
            <span className="text-slate-500">None</span>
          )}
        </Field>
        <Field label="Reconciliation">
          {s ? (
            <span>
              {s.reconciliation_status === "clean" ? "Clean" : s.reconciliation_status === "discrepancies" ? "Discrepancies found" : "Not reconciled"}
              {s.reconciliation_run_id ? <> · run #{s.reconciliation_run_id} (<Link className="text-brand-700 hover:underline" href={`/jobs/${s.job_id}`}>open job</Link>)</> : null}
            </span>
          ) : (
            "—"
          )}
          <span className="mt-0.5 block text-[12px] text-slate-500">Under a “reconciled” plan policy: {outcomeText(d.reconciled_resolution.outcome).toLowerCase()}</span>
        </Field>
        <Field label="Providers">{d.completions.length ? [...new Set(d.completions.map((c) => providerLabel(c.provider_key)))].join(", ") : "None yet"}</Field>
        <Field label="Other versions">{d.other_versions.length ? d.other_versions.map((v) => `${d.key}@${v}`).join(", ") : "None"}</Field>
        <Field label="Dependents">
          {d.dependents.length} started or waiting{d.planned_dependents.length ? `, ${d.planned_dependents.length} planned` : ""}
          {affected ? (
            <button type="button" onClick={() => onTab("dependents")} className="ml-2 inline-flex items-center gap-1 font-semibold text-amber-800 hover:underline">
              <AlertTriangle aria-hidden className="h-3.5 w-3.5" /> {affected} affected
            </button>
          ) : null}
        </Field>
      </dl>
      <div>
        <h3 className="text-[13px] font-semibold text-slate-900">Errors {d.errors.length ? `(${d.errors.length})` : ""}</h3>
        {d.errors.length === 0 ? (
          <p className="text-[13px] text-slate-500">No errors recorded.</p>
        ) : (
          <ul className="mt-1 space-y-1.5">
            {d.errors.slice(0, 4).map((e, i) => (
              <li key={i} className="rounded border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-[12.5px] text-rose-800">
                <span className="font-semibold">{e.kind === "attempt" ? "Attempt failed" : e.kind === "affected" ? "Dependent affected" : "Evidence"}</span>
                {e.job_id ? <> · <Link className="underline" href={`/jobs/${e.job_id}`}>Job #{e.job_id}</Link></> : null}
                <span className="block line-clamp-2">{e.message}</span>
              </li>
            ))}
            {d.errors.length > 4 ? <li className="text-[12.5px] text-slate-500">{d.errors.length - 4} more in the Attempts, Dependents and Evidence tabs.</li> : null}
          </ul>
        )}
      </div>
    </div>
  );
}

function usePaged<T>(items: T[]) {
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(items.length / PAGE));
  const current = Math.min(page, pages);
  return { shown: pageOf(items, current, PAGE), page: current, setPage, pager: items.length > PAGE };
}

function Attempts({ d }: { d: NodeDetail }) {
  const { shown, page, setPage, pager } = usePaged<Attempt>(d.attempts);
  if (!d.attempts.length) return <p className="text-[13px] text-slate-500">Nothing has tried to provide {d.key}@{d.version} in this campaign and environment.</p>;
  return (
    <div className="space-y-2">
      <p className="text-[12.5px] text-slate-500">Every execution that provides {d.key}@{d.version}, newest first. Each link opens that exact execution.</p>
      <ul className="space-y-2">
        {shown.map((a, i) => {
          const selected = a.completion_id && a.completion_id === d.selected?.id;
          return (
            <li key={`${a.kind}-${a.batch_stage_id ?? a.plan_run_id}-${i}`} className={clsx("rounded border px-2.5 py-2", selected ? "border-emerald-300 bg-emerald-50" : "border-slate-200")}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-[13px] font-medium text-slate-900">{a.kind === "batch_stage" ? `package ${a.batch_key ?? `#${a.batch_id}`}/${a.stage_key}` : `plan ${a.plan_name ?? a.plan_key}/${a.stage_key}`}</span>
                <Chip tone={statusTone(a.status)}>{a.status}</Chip>
                {selected ? <Chip tone="ok" icon={false}><CheckCircle2 aria-hidden className="h-3.5 w-3.5" />Selected evidence</Chip> : a.completion_id ? <Chip tone="neutral" icon={false}>Completion #{a.completion_id}</Chip> : null}
              </div>
              <ExecutionLinks job={a.job_id} batch={a.batch_id} batchKey={a.batch_key} plan={a.kind === "plan_run" ? a.plan_id : null} planVersion={a.plan_version} planRun={a.plan_run_id} />
              <div className="text-[12px] text-slate-500">
                {formatDateTime(a.created_at)}
                {a.job_totals?.total ? ` · ${a.job_totals.processed ?? 0}/${a.job_totals.total} rows${a.job_totals.failed ? `, ${a.job_totals.failed} failed` : ""}` : ""}
              </div>
              {a.reason && a.status !== "succeeded" && a.status !== "completed" ? <p className="mt-0.5 line-clamp-2 text-[12.5px] text-rose-700">{a.reason}</p> : null}
            </li>
          );
        })}
      </ul>
      {pager ? <Pager page={page} pageSize={PAGE} total={d.attempts.length} onPage={setPage} className="-mx-4 border-t" /> : null}
    </div>
  );
}

function Dependents({ d }: { d: NodeDetail }) {
  const { shown, page, setPage, pager } = usePaged<Dependent>(d.dependents);
  return (
    <div className="space-y-2">
      {d.dependents.length === 0 ? <p className="text-[13px] text-slate-500">No package file or plan run has required it yet.</p> : null}
      <ul className="space-y-2">
        {shown.map((x, i) => (
          <DependentItem key={`${x.kind}-${x.batch_stage_id ?? x.plan_run_id}-${i}`} x={x} selectedJob={d.selected?.job_id} />
        ))}
      </ul>
      {pager ? <Pager page={page} pageSize={PAGE} total={d.dependents.length} onPage={setPage} className="-mx-4 border-t" /> : null}
      {d.planned_dependents.length ? (
        <div>
          <h3 className="text-[13px] font-semibold text-slate-900">Planned</h3>
          <ul className="mt-1 space-y-1 text-[12.5px]">
            {d.planned_dependents.map((p) => (
              <li key={`${p.plan_id}-${p.step_key}`}>
                <Link className="text-brand-700 hover:underline" href={`/plans/${p.plan_id}`}>{p.plan_name} v{p.plan_version}</Link> · step <span className="font-mono">{p.step_key}</span>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
    </div>
  );
}

function DependentItem({ x, selectedJob }: { x: Dependent; selectedJob?: number | null }) {
  const qc = useQueryClient();
  const canAct = useCan("act_on_dependencies");
  const [note, setNote] = useState("");
  const [open, setOpen] = useState(false);
  const ack = useMutation({
    mutationFn: () => apiFetch(`/dependencies/claims/${x.claim_id}/acknowledge`, { method: "POST", body: JSON.stringify({ note }) }),
    onSuccess: () => {
      toast.success("Investigation recorded");
      setOpen(false);
      qc.invalidateQueries({ queryKey: ["dependencies"] });
    },
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e))
  });
  return (
    <li className={clsx("rounded border px-2.5 py-2", x.claim_state === "affected" ? "border-amber-300 bg-amber-50" : "border-slate-200")}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-[13px] font-medium text-slate-900">{x.kind === "batch_stage" ? `package ${x.batch_key ?? `#${x.batch_id}`}/${x.stage_key}` : `plan ${x.plan_name ?? x.plan_key}/${x.stage_key}`}</span>
        {x.claim_state ? <ClaimChip state={x.claim_state} /> : <Chip tone="info" icon={false}><Hourglass aria-hidden className="h-3.5 w-3.5" />Waiting · {x.status}</Chip>}
      </div>
      <ExecutionLinks job={x.job_id} batch={x.batch_id} batchKey={x.batch_key} plan={x.kind === "plan_run" ? x.plan_id : null} planVersion={x.plan_version} planRun={x.plan_run_id} />
      {x.claim_id ? (
        <p className="text-[12px] text-slate-500">
          Started on {x.claim_source === "package" ? "a provider in its own package/plan" : "an earlier execution"}: {x.provider_job_id ? <Link className="text-brand-700 hover:underline" href={`/jobs/${x.provider_job_id}`}>Job #{x.provider_job_id}</Link> : "no job"}, evidence revision {x.evidence_revision}
          {x.provider_job_id && selectedJob && x.provider_job_id !== selectedJob ? " (a newer completion is selected now)" : ""}
        </p>
      ) : x.reason ? (
        <p className="line-clamp-2 text-[12px] text-slate-500">{x.reason}</p>
      ) : null}
      {x.affected_reason ? <p className="mt-0.5 line-clamp-3 text-[12.5px] text-amber-900">{x.affected_reason}</p> : null}
      {x.acknowledgement ? <p className="mt-0.5 text-[12.5px] text-slate-600">Investigated by {x.acknowledged_by}: {x.acknowledgement}</p> : null}
      {x.claim_state === "affected" && canAct ? (
        open ? (
          <form className="mt-1.5 flex gap-1.5" onSubmit={(e) => { e.preventDefault(); ack.mutate(); }}>
            <label className="sr-only" htmlFor={`ack-${x.claim_id}`}>What the investigation found</label>
            <Input id={`ack-${x.claim_id}`} value={note} onChange={(e) => setNote(e.target.value)} placeholder="What you found and did" className="h-8 text-[13px]" />
            <Button size="sm" type="submit" disabled={!note.trim() || ack.isPending}>Record</Button>
          </form>
        ) : (
          <Button size="sm" variant="secondary" className="mt-1.5" onClick={() => setOpen(true)}>Record investigation</Button>
        )
      ) : null}
    </li>
  );
}

function Evidence({ d }: { d: NodeDetail }) {
  const { shown, page, setPage, pager } = usePaged<Completion>(d.completions);
  if (!d.completions.length) return <p className="text-[13px] text-slate-500">No completion of {d.key}@{d.version} yet.</p>;
  return (
    <div className="space-y-2">
      <p className="text-[12.5px] text-slate-500">
        A completion qualifies while its execution succeeded, every record succeeded (for another package) and no reconciliation found discrepancies. When several providers qualify the requirement is ambiguous: reopen the ones that must not count.
      </p>
      <ul className="space-y-2">
        {shown.map((c) => <CompletionItem key={c.id} c={c} selected={c.id === d.selected?.id} />)}
      </ul>
      {pager ? <Pager page={page} pageSize={PAGE} total={d.completions.length} onPage={setPage} className="-mx-4 border-t" /> : null}
    </div>
  );
}

function CompletionItem({ c, selected }: { c: Completion; selected: boolean }) {
  const qc = useQueryClient();
  const canAct = useCan("act_on_dependencies");
  const [reason, setReason] = useState("");
  const [open, setOpen] = useState(false);
  const reopen = useMutation({
    mutationFn: () => apiFetch(`/dependencies/completions/${c.id}/reopen`, { method: "POST", body: JSON.stringify({ reason }) }),
    onSuccess: () => {
      toast.success("Completion reopened; dependents that started on it are marked affected");
      setOpen(false);
      qc.invalidateQueries({ queryKey: ["dependencies"] });
    },
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e))
  });
  return (
    <li className={clsx("rounded border px-2.5 py-2", selected ? "border-emerald-300 bg-emerald-50" : "border-slate-200")}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-[13px] font-medium text-slate-900">{providerLabel(c.provider_key)}</span>
        {c.qualifies ? (
          <Chip tone="ok" icon={false}><CheckCircle2 aria-hidden className="h-3.5 w-3.5" />{selected ? "Selected" : "Qualifies"}</Chip>
        ) : (
          <Chip tone="fail" icon={false}><Lock aria-hidden className="h-3.5 w-3.5" />Does not qualify</Chip>
        )}
        {c.affected ? <Chip tone="warn">{c.affected} affected</Chip> : null}
      </div>
      <ExecutionLinks job={c.job_id} batch={c.batch_id} batchKey={c.batch_key} plan={c.provider_kind === "plan_run" ? c.plan_id : null} planVersion={c.plan_version} planRun={c.plan_run_id} />
      <p className="text-[12px] text-slate-500">
        Completed {formatDateTime(c.completed_at)} · evidence revision {c.evidence_revision} · reconciliation {c.reconciliation_status === "none" ? "not run" : c.reconciliation_status}
        {c.reconciliation_run_id ? ` (run #${c.reconciliation_run_id})` : ""} · {c.claims} dependent{c.claims === 1 ? "" : "s"} started on it
      </p>
      {c.disqualification ? <p className="mt-0.5 line-clamp-3 text-[12.5px] text-rose-700">{c.disqualification}</p> : null}
      {c.execution_status !== "reopened" && canAct ? (
        open ? (
          <form className="mt-1.5 flex gap-1.5" onSubmit={(e) => { e.preventDefault(); reopen.mutate(); }}>
            <label className="sr-only" htmlFor={`reopen-${c.id}`}>Why this completion must no longer count</label>
            <Input id={`reopen-${c.id}`} value={reason} onChange={(e) => setReason(e.target.value)} placeholder="Why it must no longer count" className="h-8 text-[13px]" />
            <Button size="sm" variant="secondary" type="submit" disabled={!reason.trim() || reopen.isPending}>Reopen</Button>
          </form>
        ) : (
          <Button size="sm" variant="secondary" className="mt-1.5" onClick={() => setOpen(true)} title="Stops this completion satisfying requirements. Destination data is not changed.">
            Reopen…
          </Button>
        )
      ) : null}
    </li>
  );
}

/** Icon per graph status for the legend and table. */
export const DEP_ICON = { satisfied: CheckCircle2, in_progress: Loader2, waiting: Hourglass, blocked: Lock, not_started: CircleDashed } as const;
