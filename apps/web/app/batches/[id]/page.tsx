"use client";

import { useQueries, useQuery } from "@tanstack/react-query";
import Link from "next/link";
import { useParams } from "next/navigation";
import { useState } from "react";

import { ClaimChip } from "@/components/dependency/NodePanel";
import { StageGraph, StageLegend, type GraphNode } from "@/components/dependency/StageGraph";
import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Tabs } from "@/components/ops";
import { Breadcrumbs, ErrorState, LoadingState, PageHeader, StatusBadge, formatDateTime, pageOf } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { stageState, type StageState } from "@/lib/package-graph";
import { environmentLabel } from "@/lib/campaign";
import { nodeHref, providerLabel, type Prerequisite } from "@/lib/dependencies";

type Stage = {
  id: number;
  stage_index: number;
  stage_key: string;
  file_path: string;
  template_key: string;
  rule_template_id?: number | null;
  job_id?: number | null;
  status: string;
  on_stage_failure?: string | null;
  depends_on?: string[];
  error_message?: string | null;
  sha256?: string | null;
  template_digest?: string | null;
  rule_template_version?: number | null;
  /** Declared dependency keys (manifest v2). */
  requires?: { key: string; version: string }[];
  provides?: { key: string; version: string }[];
};

type BatchDetail = {
  id: number;
  batch_key?: string | null;
  status: string;
  on_stage_failure: string;
  source_ref?: { bucket?: string; key?: string };
  manifest_json?: unknown;
  quarantine_ref?: { key?: string; reason?: string } | null;
  error_message?: string | null;
  started_at?: string;
  finished_at?: string;
  temporal_workflow_id?: string | null;
  campaign_name?: string | null;
  environment?: string | null;
  manifest_version?: number | null;
  plan_id?: number | null;
  stages: Stage[];
  /** The evidence each stage was dispatched on (P4). */
  prerequisites?: Prerequisite[];
};

type StageJob = {
  id: number;
  status: string;
  totals_json?: { processed?: number; failed?: number; total?: number } | null;
};

const TERMINAL = new Set(["succeeded", "failed", "cancelled"]);

export default function BatchDetailPage() {
  const params = useParams<{ id: string }>();
  const id = params.id;
  const { data, isLoading, error } = useQuery({
    queryKey: ["batches", id],
    queryFn: () => apiFetch<BatchDetail>(`/batches/${id}`),
    refetchInterval: 4000
  });

  const stageJobs = useQueries({
    queries: (data?.stages ?? []).map((s) => ({
      queryKey: ["jobs", s.job_id],
      queryFn: () => apiFetch<StageJob>(`/jobs/${s.job_id}`),
      enabled: Boolean(s.job_id),
      refetchInterval: (q: { state: { data?: StageJob } }) => (q.state.data && TERMINAL.has(q.state.data.status) ? false : 4000)
    }))
  });
  const [tab, setTab] = useState<"graph" | "stages" | "prerequisites">("graph");

  if (isLoading) return <LoadingState label="Loading package" />;
  if (error || !data) return <ErrorState title="Package not found" error={error} />;
  const hasStages = (data.stages ?? []).length > 0;
  const requiring = (data.stages ?? []).filter((s) => (s.requires ?? []).length > 0);
  const view = hasStages ? (tab === "prerequisites" && !requiring.length ? "graph" : tab) : "stages";

  return (
    <FitPage
      header={
        <div className="space-y-1.5">
          <PageHeader
            title={`Package #${data.id}`}
            eyebrow={<Breadcrumbs items={[{ label: "Packages", href: "/batches" }, { label: `Package #${data.id}` }]} />}
            description={
              [
                data.batch_key ? `Key ${data.batch_key}` : null,
                data.source_ref?.bucket && data.source_ref?.key ? `${data.source_ref.bucket}/${data.source_ref.key}` : null
              ].filter(Boolean).join(" · ")
            }
            actions={<StatusBadge status={data.status} />}
          />
          <div className="flex flex-wrap gap-x-4 gap-y-1 text-[13px] text-slate-500" data-testid="batch-scope">
            <span>Campaign: <strong className="font-medium text-slate-700">{data.campaign_name ?? "not recorded"}</strong></span>
            <span>Environment: <strong className="font-medium text-slate-700">{environmentLabel(data.environment)}</strong></span>
            <span>
              Manifest: <strong className="font-medium text-slate-700">{data.manifest_version ? `version ${data.manifest_version}` : "not yet admitted (or admitted before versions were recorded)"}</strong>
            </span>
            {data.plan_id ? (
              <span>
                Plan: <Link className="text-brand-700 hover:underline" href={`/plans/${data.plan_id}`}>#{data.plan_id}</Link>
              </span>
            ) : null}
            <span>Stage failure policy: <strong className="font-medium text-slate-700">{data.on_stage_failure.replaceAll("_", " ")}</strong></span>
            {data.started_at ? <span>Started {formatDateTime(data.started_at)}</span> : null}
            {data.finished_at ? <span>Finished {formatDateTime(data.finished_at)}</span> : null}
          </div>
          {data.error_message ? (
            <div role="alert" className="truncate rounded-md border border-rose-200 bg-rose-50 px-3 py-1.5 text-sm text-rose-800" title={data.error_message}>{data.error_message}</div>
          ) : null}
          {data.quarantine_ref?.key ? (
            <div className="truncate rounded-md border border-slate-200 bg-white px-3 py-1.5 text-sm">
              Quarantined to <code className="font-mono">{data.quarantine_ref.key}</code>
            </div>
          ) : null}
        </div>
      }
    >
      <Panel className="flex-1" bodyClassName="flex flex-col" title={hasStages ? undefined : "Stages"}>
        {hasStages ? (
          <div className="shrink-0 px-4 pt-2">
            <Tabs
              idBase="package"
              value={view}
              onChange={setTab}
              tabs={[
                { id: "graph", label: "Dependency graph" },
                { id: "stages", label: "Stages", count: data.stages.length },
                ...(requiring.length ? [{ id: "prerequisites" as const, label: "Prerequisites", count: requiring.reduce((n, s) => n + (s.requires ?? []).length, 0) }] : [])
              ]}
            />
          </div>
        ) : null}
        {view === "graph" ? (
          <DependencyPanel batchId={data.id} stages={data.stages} jobs={stageJobs.map((q) => q.data)} />
        ) : view === "prerequisites" ? (
          <PrerequisitesTable stages={requiring} claims={data.prerequisites ?? []} />
        ) : (
          <StagesTable data={data} />
        )}
      </Panel>
    </FitPage>
  );
}

/**
 * What each stage requires and the evidence it was dispatched on: which
 * completion (provider execution and evidence revision) satisfied it, and
 * whether that evidence was withdrawn since (P4, ADR 0008).
 */
function PrerequisitesTable({ stages, claims }: { stages: Stage[]; claims: Prerequisite[] }) {
  const rows = stages.flatMap((s) =>
    (s.requires ?? []).map((r) => ({
      stage: s,
      ref: r,
      claim: claims.find((c) => c.batch_stage_id === s.id && c.dependency_key === r.key && c.dependency_version === r.version)
    }))
  );
  const { ref, size: fit } = usePageSize(57, 8);
  const size = Math.max(3, fit - 1);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(rows.length / size));
  const current = Math.min(page, pages);
  return (
    <>
      <div ref={ref} className="min-h-0 flex-1 overflow-auto">
        <table className="w-full min-w-[900px] table-fixed text-sm">
          <caption className="sr-only">Prerequisites of each stage and the evidence it started on</caption>
          <thead className="bg-slate-50 text-left text-slate-600">
            <tr className="h-[37px]">
              <th scope="col" className="w-[13%] px-3">Stage</th>
              <th scope="col" className="w-[14%] px-3">Requires</th>
              <th scope="col" className="w-[20%] px-3">State</th>
              <th scope="col" className="w-[24%] px-3">Evidence</th>
              <th scope="col" className="px-3">Note</th>
            </tr>
          </thead>
          <tbody>
            {pageOf(rows, current, size).map(({ stage, ref: r, claim }) => (
              <tr key={`${stage.id}-${r.key}-${r.version}`} className="h-[57px] border-t border-slate-100">
                <td className="truncate px-3 font-medium">{stage.stage_key}</td>
                <td className="truncate px-3">
                  <Link className="font-mono text-[13px] text-brand-700 hover:underline" href={nodeHref(r.key, r.version)}>{r.key}@{r.version}</Link>
                </td>
                <td className="px-3">
                  {claim ? <ClaimChip state={claim.state} /> : <span className="text-[13px] text-slate-600">{stage.status === "pending" ? "Waiting to be satisfied" : "Not claimed (did not start)"}</span>}
                </td>
                <td className="px-3 text-[12.5px]">
                  {claim ? (
                    <>
                      <span className="block truncate">{claim.source === "package" ? "this package: " : ""}{providerLabel(claim.provider_key)}</span>
                      {claim.provider_job_id ? <Link className="text-brand-700 hover:underline" href={`/jobs/${claim.provider_job_id}`}>Job #{claim.provider_job_id}</Link> : null}
                      {claim.provider_batch_id ? <> · <Link className="text-brand-700 hover:underline" href={`/batches/${claim.provider_batch_id}`}>Package #{claim.provider_batch_id}</Link></> : null}
                      <span className="text-slate-500"> · revision {claim.evidence_revision}{claim.current_evidence_revision !== claim.evidence_revision ? ` (now ${claim.current_evidence_revision})` : ""}</span>
                    </>
                  ) : (
                    "—"
                  )}
                </td>
                <td className="px-3 text-[12.5px] text-slate-600">
                  <span className="line-clamp-2" title={claim?.affected_reason ?? stage.error_message ?? undefined}>
                    {claim?.acknowledgement ? `Investigated: ${claim.acknowledgement}` : claim?.affected_reason ?? (claim ? "—" : stage.error_message ?? "—")}
                  </span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {rows.length > size ? <Pager page={current} pageSize={size} total={rows.length} onPage={setPage} /> : null}
    </>
  );
}

function StagesTable({ data }: { data: BatchDetail }) {
  const stages = data.stages ?? [];
  const { ref, size: fit } = usePageSize(49, 8);
  const size = Math.max(3, fit - 1);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(stages.length / size));
  const current = Math.min(page, pages);
  return (
    <>
      <div ref={ref} className="min-h-0 flex-1 overflow-auto">
        <table className="w-full min-w-[950px] table-fixed text-sm">
          <caption className="sr-only">Package stages in execution order</caption>
          <thead className="bg-slate-50 text-left text-slate-600">
            <tr className="h-[37px]">
              <th className="w-[5%] px-3">#</th>
              <th className="w-[14%] px-3">Stage</th>
              <th className="w-[12%] px-3">Depends on</th>
              <th className="px-3">File</th>
              <th className="w-[14%] px-3">Template</th>
              <th className="w-[9%] px-3">Job</th>
              <th className="w-[11%] px-3">Status</th>
              <th className="w-[18%] px-3">Error</th>
            </tr>
          </thead>
          <tbody>
            {pageOf(stages, current, size).map((s) => (
              <tr key={s.id} className="h-[49px] border-t border-slate-100">
                <td className="px-3"><span className="inline-flex h-6 w-6 items-center justify-center rounded-full bg-slate-100 text-xs font-medium">{s.stage_index + 1}</span></td>
                <td className="truncate px-3 font-medium">{s.stage_key}</td>
                <td className="truncate px-3 font-mono text-xs text-slate-600">
                  {(s.depends_on ?? []).length > 0 ? (s.depends_on ?? []).join(", ") : "—"}
                </td>
                <td className="truncate px-3 font-mono text-xs" title={s.file_path}>{s.file_path}</td>
                <td className="truncate px-3">{s.template_key}</td>
                <td className="px-3">
                  {s.job_id ? (
                    <Link className="text-brand-700 hover:underline" href={`/jobs/${s.job_id}`}>Job #{s.job_id}</Link>
                  ) : "—"}
                </td>
                <td className="px-3"><StatusBadge status={s.status} /></td>
                <td className="px-3 text-xs text-slate-500"><span className="line-clamp-2" title={s.error_message ?? undefined}>{s.error_message ?? "—"}</span></td>
              </tr>
            ))}
            {stages.length === 0 ? (
              <tr>
                <td colSpan={8} className="px-3 py-4 text-slate-500">
                  {data.status === "running"
                    ? "No stages yet: the archive is still being unpacked (this page updates every few seconds). Each file appears under Jobs once its stage starts."
                    : "No stages recorded (unpack never completed, or the package was quarantined)."}
                  {data.temporal_workflow_id ? (
                    <> Workflow <code className="font-mono text-xs">{data.temporal_workflow_id}</code>.</>
                  ) : null}
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      {stages.length > size ? <Pager page={current} pageSize={size} total={stages.length} onPage={setPage} /> : null}
    </>
  );
}

function DependencyPanel({ batchId, stages, jobs }: { batchId: number; stages: Stage[]; jobs: (StageJob | undefined)[] }) {
  // Measure the space left for the canvas (1 px "rows").
  const { ref, size: graphHeight } = usePageSize(1, 360);
  const nodes: GraphNode[] = stages.map((s, i) => {
    const job = jobs[i];
    const t = job?.totals_json;
    return {
      key: s.stage_key,
      dependsOn: s.depends_on ?? [],
      state: stageState(s.status, s.error_message, job?.status),
      detail: s.template_key,
      progress: t?.total ? { processed: t.processed ?? 0, total: t.total, failed: t.failed ?? 0 } : null,
      note: s.error_message,
      href: s.job_id ? `/jobs/${s.job_id}` : null
    };
  });
  const counts: Partial<Record<StageState, number>> = {};
  nodes.forEach((n) => (counts[n.state] = (counts[n.state] ?? 0) + 1));
  const done = counts.completed ?? 0;
  const pct = Math.round((done / nodes.length) * 100);
  const sequential = !stages.some((s) => (s.depends_on ?? []).length > 0);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 p-3">
      <div className="flex shrink-0 flex-wrap items-center gap-x-4 gap-y-1">
        <span className="text-sm text-slate-600">
          {done} of {nodes.length} stages completed ({pct}%)
          {sequential ? " · no dependencies declared, so stages run one after another (dashed)" : ""}
        </span>
        <div className="h-1.5 min-w-[160px] flex-1 overflow-hidden rounded bg-slate-200" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100} aria-label="Stages completed">
          <div className="h-full bg-emerald-500 transition-all" style={{ width: `${pct}%` }} />
        </div>
      </div>
      <div className="shrink-0">
        <StageLegend counts={counts} states={["pending", "running", "completed", "failed", "cancelled"]} />
      </div>
      <div ref={ref} className="min-h-[240px] flex-1 md:min-h-0">
        <StageGraph nodes={nodes} layoutKey={`batch-${batchId}`} height={Math.max(220, graphHeight - 4)} />
      </div>
      <p className="shrink-0 text-xs text-slate-500">Drag stages to arrange them (remembered in this browser); select a stage to open its job. The Stages tab lists the same stages for keyboard and screen-reader use.</p>
    </div>
  );
}
