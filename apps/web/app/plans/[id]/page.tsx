"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import Link from "next/link";
import { useParams, useRouter } from "next/navigation";
import { useState } from "react";
import { toast } from "sonner";

import { ClaimChip, OutcomeChip } from "@/components/dependency/NodePanel";
import { StageGraph, StageLegend, type GraphNode } from "@/components/dependency/StageGraph";
import { FitPage, Pager, Panel } from "@/components/layout";
import { Chip, Tabs, type ChipTone } from "@/components/ops";
import { Breadcrumbs, Button, ErrorState, FormField, Input, LoadingState, PageHeader, Select, formatDateTime, pageOf, useFitRows } from "@/components/ui";
import { apiFetch, getToken } from "@/lib/api";
import { type StageState } from "@/lib/package-graph";
import { useCan } from "@/lib/can";
import {
  fileKind,
  matchStep,
  readArchiveManifest,
  ruleText,
  stepState,
  type ManifestStage,
  type PlanDetail,
  type PlanRun
} from "@/lib/plans";
import { environmentLabel } from "@/lib/campaign";
import { nodeHref, providerLabel } from "@/lib/dependencies";
import { POLICY_TEXT } from "@/lib/plans";

type Template = { id: number; template_key: string; name: string; version: number; schema_json?: { source?: { type?: string } } };

type PlanTab = "progress" | "files" | "prerequisites" | "run" | "archives";

const LIVE_STATES: StageState[] = ["pending", "waiting", "blocked", "running", "completed", "failed", "cancelled"];

export default function PlanPage() {
  const { id } = useParams<{ id: string }>();
  const router = useRouter();
  const qc = useQueryClient();
  const { data, isLoading, error } = useQuery({
    queryKey: ["plans", id],
    queryFn: () => apiFetch<PlanDetail>(`/plans/${id}`),
    refetchInterval: 4000
  });
  const templates = useQuery({
    queryKey: ["templates", "published"],
    queryFn: () => apiFetch<{ items: Template[] }>("/rule-templates?published=true")
  });

  const revise = useMutation({
    mutationFn: () => apiFetch<PlanDetail>(`/plans/${id}/revise`, { method: "POST" }),
    onSuccess: (d) => router.push(`/plans/${d.plan.id}/edit`),
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e))
  });
  const cancel = useMutation({
    mutationFn: (runId: number) => apiFetch(`/plan-runs/${runId}/cancel`, { method: "POST" }),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["plans", id] }),
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e))
  });
  const canPlan = useCan("manage_plans");
  const canRun = useCan("start_job");
  const [tab, setTab] = useState<PlanTab>("progress");
  const { ref: graphRef, size: graphHeight } = useFitRows(1, 360);

  if (isLoading) return <LoadingState label="Loading plan" />;
  if (error || !data) return <ErrorState title="Plan not found" error={error} />;
  const { plan, steps } = data;
  const published = templates.data?.items ?? [];
  const templateName = (key?: string | null) => (key ? published.find((t) => t.template_key === key)?.name ?? key : null);

  const statusByStep = new Map(data.step_status.map((s) => [s.step_key, s]));
  const latestRun = (step: string) => data.runs.find((r) => r.step_key === step && r.job_totals);
  const nodes: GraphNode[] = steps.map((s) => {
    const st = statusByStep.get(s.step_key);
    const run = latestRun(s.step_key);
    const t = run?.job_totals;
    return {
      key: s.step_key,
      dependsOn: s.depends_on,
      state: stepState(st),
      detail: [templateName(s.default_template_key) ?? "Template chosen per file", ruleText(s)].join(" · "),
      progress: t?.total ? { processed: t.processed ?? 0, total: t.total, failed: (t.failed ?? 0) + (t.unresolved ?? 0) } : null,
      note: st?.latest_reason ?? (st ? null : s.file_pattern ? `No file yet · routes ${s.file_pattern}` : "No file yet"),
      href: st?.latest_job_id ? `/jobs/${st.latest_job_id}` : null
    };
  });
  const counts: Partial<Record<StageState, number>> = {};
  nodes.forEach((n) => (counts[n.state] = (counts[n.state] ?? 0) + 1));
  const done = counts.completed ?? 0;
  const pct = steps.length ? Math.round((done / steps.length) * 100) : 0;
  const positions = Object.fromEntries(steps.filter((s) => s.position).map((s) => [s.step_key, s.position!]));
  const tabs: { id: PlanTab; label: string; count?: number }[] = [
    { id: "progress", label: "Progress" },
    { id: "files", label: "Files", count: data.runs.length },
    ...((data.requirements?.length || data.claims?.length)
      ? [{ id: "prerequisites" as const, label: "Prerequisites", count: data.requirements?.length ?? 0 }]
      : []),
    ...(canRun ? [{ id: "run" as const, label: "Run a file" }] : []),
    ...(data.intakes.length ? [{ id: "archives" as const, label: "Archives received", count: data.intakes.length }] : [])
  ];
  const view: PlanTab = tabs.some((t) => t.id === tab) ? tab : "progress";

  return (
    <FitPage
      header={
        <PageHeader
          title={plan.name}
          eyebrow={<Breadcrumbs items={[{ label: "Plans", href: "/plans" }, { label: plan.name }]} />}
          description={
            <>
              {plan.description ? <span className="block truncate">{plan.description}</span> : null}
              <span className="block text-sm" data-testid="plan-scope">
                Campaign <span className="text-slate-800">{plan.campaign_name ?? "not recorded"}</span> · {environmentLabel(plan.environment)} · plan key{" "}
                <code className="font-mono text-xs">{plan.plan_key}</code> (for manifest v2 <code className="font-mono text-xs">plan</code> references) · a prerequisite counts with{" "}
                <span className="text-slate-800">{POLICY_TEXT[plan.completion_policy ?? "execution"].toLowerCase()}</span>
              </span>
            </>
          }
          actions={
            <>
              {data.versions.length > 1 ? (
                <Select aria-label="Version" value={plan.id} onChange={(e) => router.push(`/plans/${e.target.value}`)} className="min-h-9 w-auto py-1">
                  {data.versions.map((v) => (
                    <option key={v.id} value={v.id}>Version {v.version}{v.status === "draft" ? " (draft)" : ""}</option>
                  ))}
                </Select>
              ) : (
                <Chip tone="neutral" icon={false}>Version {plan.version}</Chip>
              )}
              <Chip tone={plan.status === "published" ? "ok" : "warn"}>{plan.status}</Chip>
              {canPlan ? (
                plan.status === "draft" ? (
                  <Link href={`/plans/${plan.id}/edit`}><Button>Edit draft</Button></Link>
                ) : (
                  <Button variant="secondary" onClick={() => revise.mutate()} disabled={revise.isPending}>Revise plan</Button>
                )
              ) : null}
            </>
          }
        />
      }
    >
      <Panel className="flex-1" bodyClassName="flex flex-col">
        <div className="shrink-0 px-4 pt-2">
          <Tabs idBase="plan" value={view} onChange={setTab} tabs={tabs} />
        </div>
        {view === "progress" ? (
          <div className="flex min-h-0 flex-1 flex-col gap-2 p-3">
            <div className="flex shrink-0 flex-wrap items-center gap-x-4 gap-y-1">
              <span className="text-sm text-slate-600">{done} of {steps.length} steps completed ({pct}%) · across every version of this plan, in its campaign and environment</span>
              <div className="h-1.5 min-w-[160px] flex-1 overflow-hidden rounded bg-slate-200" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100} aria-label="Steps completed">
                <div className="h-full bg-emerald-500 transition-all" style={{ width: `${pct}%` }} />
              </div>
            </div>
            <div className="shrink-0">
              <StageLegend counts={counts} states={LIVE_STATES} />
            </div>
            <div ref={graphRef} className="min-h-[260px] flex-1 md:min-h-0">
              <StageGraph nodes={nodes} layoutKey={`plan-${plan.plan_key}`} initialPositions={positions} height={Math.max(220, graphHeight - 4)} />
            </div>
            <p className="shrink-0 text-xs text-slate-500">
              Waiting: a file arrived and is held for the steps it depends on. Blocked: one of those steps failed its completion rule; it starts automatically once that step is re-run successfully. Select a step to open its latest job.
            </p>
          </div>
        ) : null}
        {view === "prerequisites" ? <PrerequisitesView detail={data} /> : null}
        {view === "files" ? <RunsTable runs={data.runs} onCancel={canRun ? (runId) => cancel.mutate(runId) : undefined} cancelling={cancel.isPending} /> : null}
        {view === "run" ? (
          plan.status === "published" ? (
            <RunPanel detail={data} templates={published} onStarted={() => { qc.invalidateQueries({ queryKey: ["plans", id] }); setTab("files"); }} />
          ) : (
            <p className="p-4 text-sm text-slate-600">Publish this plan to run files against it.</p>
          )
        ) : null}
        {view === "archives" ? <IntakeList intakes={data.intakes} /> : null}
      </Panel>
    </FitPage>
  );
}

/**
 * External prerequisites of this plan version's steps (resolved now, under
 * the plan's completion policy) and the evidence each run started on (P4).
 */
function PrerequisitesView({ detail }: { detail: PlanDetail }) {
  const requirements = detail.requirements ?? [];
  const claims = detail.claims ?? [];
  const { ref, size } = useFitRows(45, 6);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(claims.length / size));
  const current = Math.min(page, pages);
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 p-3">
      <div className="shrink-0">
        <h3 className="text-sm font-semibold text-slate-900">Required from other packages or plans (version {detail.plan.version})</h3>
        {requirements.length === 0 ? (
          <p className="text-sm text-slate-500">This version&rsquo;s steps require nothing outside the plan.</p>
        ) : (
          <ul className="mt-1 max-h-48 divide-y divide-slate-100 overflow-y-auto rounded border border-slate-200">
            {requirements.map((r) => (
              <li key={`${r.step_key}-${r.key}-${r.version}`} className="flex items-center gap-3 px-3 py-2 text-sm">
                <span className="w-32 shrink-0 truncate font-medium">{r.step_key}</span>
                <Link className="w-36 shrink-0 truncate font-mono text-[13px] text-brand-700 hover:underline" href={nodeHref(r.key, r.version)}>{r.key}@{r.version}</Link>
                <OutcomeChip outcome={r.outcome} />
                {r.job_id ? <Link className="shrink-0 text-[13px] text-brand-700 hover:underline" href={`/jobs/${r.job_id}`}>Job #{r.job_id}</Link> : null}
                <span className="min-w-0 truncate text-[12.5px] text-slate-500" title={r.reason}>{r.reason}</span>
              </li>
            ))}
          </ul>
        )}
      </div>
      <h3 className="shrink-0 text-sm font-semibold text-slate-900">Evidence runs started on</h3>
      <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
        {claims.length === 0 ? (
          <p className="text-sm text-slate-500">No run of this plan has started on a prerequisite yet.</p>
        ) : (
          <ul className="divide-y divide-slate-100">
            {pageOf(claims, current, size).map((c) => (
              <li key={c.id} className="flex h-[44px] items-center gap-3 text-sm">
                <span className="w-20 shrink-0 text-slate-600">Run #{c.plan_run_id}</span>
                <Link className="w-36 shrink-0 truncate font-mono text-[13px] text-brand-700 hover:underline" href={nodeHref(c.dependency_key, c.dependency_version)}>{c.dependency_key}@{c.dependency_version}</Link>
                <ClaimChip state={c.state} />
                <span className="min-w-0 truncate text-[12.5px] text-slate-600">
                  {providerLabel(c.provider_key)}
                  {c.provider_job_id ? <> · <Link className="text-brand-700 hover:underline" href={`/jobs/${c.provider_job_id}`}>Job #{c.provider_job_id}</Link></> : null}
                  {" "}· revision {c.evidence_revision}{c.current_evidence_revision !== c.evidence_revision ? ` (now ${c.current_evidence_revision})` : ""}
                </span>
              </li>
            ))}
          </ul>
        )}
      </div>
      {claims.length > size ? <Pager page={current} pageSize={size} total={claims.length} onPage={setPage} className="-mx-3" /> : null}
    </div>
  );
}

function IntakeList({ intakes }: { intakes: PlanDetail["intakes"] }) {
  const { ref, size } = useFitRows(49, 8);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(intakes.length / size));
  const current = Math.min(page, pages);
  return (
    <>
      <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
        <ul className="divide-y divide-slate-200">
          {pageOf(intakes, current, size).map((i) => (
            <li key={i.id} className="flex h-[48px] items-center gap-3 px-4 text-sm">
              <span className="truncate font-mono text-[13px] text-slate-950">{i.filename ?? `intake #${i.id}`}</span>
              <Chip tone={i.status === "failed" ? "fail" : i.status === "dispatched" ? "ok" : "info"}>{i.status === "dispatched" ? `${i.runs} files routed` : i.status}</Chip>
              {i.error_message ? <span className="truncate text-rose-700" title={i.error_message}>{i.error_message}</span> : null}
              <span className="ml-auto shrink-0 text-xs text-slate-500">{formatDateTime(i.created_at)}</span>
            </li>
          ))}
        </ul>
      </div>
      {intakes.length > size ? <Pager page={current} pageSize={size} total={intakes.length} onPage={setPage} /> : null}
    </>
  );
}

/* ------------------------------------------------------------- run a file */

type Mapping = { stage: ManifestStage; stepKey: string; templateKey: string };

function RunPanel({ detail, templates, onStarted }: { detail: PlanDetail; templates: Template[]; onStarted: () => void }) {
  const { plan, steps } = detail;
  const [file, setFile] = useState<File | null>(null);
  const [stepKey, setStepKey] = useState("");
  const [templateId, setTemplateId] = useState("");
  const [mapping, setMapping] = useState<Mapping[] | null>(null);
  const [archiveError, setArchiveError] = useState<string | null>(null);
  const [inputKey, setInputKey] = useState(0);

  const kind = file ? fileKind(file.name) : null;
  const typeOf = (t?: Template) => t?.schema_json?.source?.type ?? "";
  const defaultTemplateFor = (key: string) => {
    const k = steps.find((s) => s.step_key === key)?.default_template_key;
    return k ? templates.find((t) => t.template_key === k) : undefined;
  };

  const choose = async (f: File | null) => {
    setFile(f);
    setMapping(null);
    setArchiveError(null);
    if (!f) return;
    if (fileKind(f.name) === "archive") {
      try {
        const stages = await readArchiveManifest(f);
        setMapping(
          stages.map((stage) => {
            const step = steps.find((s) => s.step_key === stage.id) ?? matchStep(steps, stage.file);
            return { stage, stepKey: step?.step_key ?? "", templateKey: stage.templateKey ?? step?.default_template_key ?? "" };
          })
        );
      } catch (e) {
        setArchiveError(e instanceof Error ? e.message : String(e));
      }
      return;
    }
    const step = matchStep(steps, f.name);
    const key = step?.step_key ?? "";
    setStepKey(key);
    setTemplateId(String(defaultTemplateFor(key)?.id ?? ""));
  };

  const selectedTemplate = templates.find((t) => String(t.id) === templateId);
  const mismatch =
    kind && kind !== "archive" && selectedTemplate && ["csv", "json", "xml"].includes(typeOf(selectedTemplate)) && typeOf(selectedTemplate) !== kind
      ? `${file!.name} is ${kind.toUpperCase()} but this template reads ${typeOf(selectedTemplate).toUpperCase()}.`
      : null;

  const start = useMutation({
    mutationFn: async () => {
      if (!file) throw new Error("Choose a file.");
      if (kind === "other") throw new Error("Use a CSV, JSON, XML, .tar.gz or .zip file.");
      if (kind !== "archive" && !stepKey) throw new Error("Choose the step this file feeds.");
      if (kind !== "archive" && !templateId) throw new Error("Choose a template.");
      if (mismatch) throw new Error(mismatch);
      if (kind === "archive" && !mapping) throw new Error(archiveError ?? "Reading the archive…");
      const form = new FormData();
      form.append("file", file);
      const res = await fetch("/api/files", { method: "POST", headers: { authorization: `Bearer ${getToken() ?? ""}` }, body: form });
      if (!res.ok) throw new Error(await res.text());
      const { source_ref } = await res.json();
      const body =
        kind === "archive"
          ? { source_ref, overrides: Object.fromEntries(mapping!.map((m) => [m.stage.id, { step_key: m.stepKey || undefined, template_key: m.templateKey || undefined }])) }
          : { source_ref, step_key: stepKey, rule_template_id: Number(templateId) };
      return apiFetch<{ run?: PlanRun; intake_id?: number }>(`/plans/${plan.id}/runs`, { method: "POST", body: JSON.stringify(body) });
    },
    onSuccess: (r) => {
      toast.success(r.intake_id ? "Archive received; its files are being routed to steps" : `Queued for ${r.run?.step_key}`);
      setFile(null);
      setMapping(null);
      setInputKey((k) => k + 1);
      onStarted();
    },
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e))
  });

  return (
    <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4">
      <div>
        <p className="text-sm text-slate-500">
          A single CSV, JSON or XML file feeds one step. A .tar.gz or .zip feeds several: its manifest.json names the template for each file, and you can adjust the step and template below. Each file waits until the steps it depends on have completed.
        </p>
      </div>
      <FormField label="File" hint={file ? `${file.name} · ${(file.size / 1024).toFixed(1)} KB` : "CSV, JSON / JSON Lines, XML, .tar.gz or .zip"}>
        <Input key={inputKey} type="file" accept=".csv,.tsv,.json,.jsonl,.ndjson,.xml,.zip,.gz,.tgz" onChange={(e) => choose(e.target.files?.[0] ?? null)} />
      </FormField>

      {kind && kind !== "archive" ? (
        <div className="grid gap-4 sm:grid-cols-2">
          <FormField label="Step" required>
            <Select
              value={stepKey}
              onChange={(e) => {
                setStepKey(e.target.value);
                setTemplateId(String(defaultTemplateFor(e.target.value)?.id ?? templateId));
              }}
            >
              <option value="">Choose a step</option>
              {steps.map((s) => (
                <option key={s.step_key} value={s.step_key}>{s.step_key}{s.depends_on.length ? ` (waits for ${s.depends_on.join(", ")})` : ""}</option>
              ))}
            </Select>
          </FormField>
          <FormField label="Template" required error={mismatch ?? undefined} hint="Pre-selected from the step’s default.">
            <Select value={templateId} onChange={(e) => setTemplateId(e.target.value)}>
              <option value="">Choose a template</option>
              {templates.map((t) => (
                <option key={t.id} value={t.id}>{t.name}{typeOf(t) ? ` · ${typeOf(t).toUpperCase()}` : ""}</option>
              ))}
            </Select>
          </FormField>
        </div>
      ) : null}

      {archiveError ? <p role="alert" className="text-sm text-rose-700">{archiveError}</p> : null}
      {mapping ? (
        <div className="overflow-x-auto rounded-lg border border-slate-200">
          <table className="w-full min-w-[640px] text-sm">
            <caption className="sr-only">Files in the archive and where they will run</caption>
            <thead className="bg-slate-50 text-slate-600">
              <tr>
                <th className="px-3 py-2 text-left">File in archive</th>
                <th className="px-3 py-2 text-left">Step</th>
                <th className="px-3 py-2 text-left">Template</th>
              </tr>
            </thead>
            <tbody>
              {mapping.map((m, i) => {
                const set = (patch: Partial<Mapping>) => setMapping((all) => all!.map((x, j) => (j === i ? { ...x, ...patch } : x)));
                return (
                  <tr key={m.stage.id} className="border-t border-slate-100">
                    <td className="px-3 py-2 font-mono text-xs">{m.stage.file}</td>
                    <td className="px-3 py-2">
                      <Select aria-label={`Step for ${m.stage.file}`} value={m.stepKey} onChange={(e) => set({ stepKey: e.target.value })} className={m.stepKey ? undefined : "border-amber-400"}>
                        <option value="">Not matched — will be skipped</option>
                        {steps.map((s) => <option key={s.step_key} value={s.step_key}>{s.step_key}</option>)}
                      </Select>
                    </td>
                    <td className="px-3 py-2">
                      <Select aria-label={`Template for ${m.stage.file}`} value={m.templateKey} onChange={(e) => set({ templateKey: e.target.value })}>
                        <option value="">Step default</option>
                        {templates.map((t) => <option key={t.template_key} value={t.template_key}>{t.name}{typeOf(t) ? ` · ${typeOf(t).toUpperCase()}` : ""}</option>)}
                      </Select>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      ) : null}

      <div>
        <Button onClick={() => start.mutate()} disabled={!file || start.isPending}>{start.isPending ? "Starting…" : "Run"}</Button>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------- runs */

const RUN_TONE: Record<string, ChipTone> = { waiting: "neutral", running: "info", completed: "ok", failed: "fail", cancelled: "warn" };

function RunsTable({ runs, onCancel, cancelling }: { runs: PlanRun[]; onCancel?: (id: number) => void; cancelling: boolean }) {
  const { ref, size: fit } = useFitRows(53, 8);
  const size = Math.max(3, fit - 1);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(runs.length / size));
  const current = Math.min(page, pages);
  if (runs.length === 0) return <p className="p-4 text-sm text-slate-500">No files have run against this plan yet.</p>;
  return (
    <>
      <div ref={ref} className="min-h-0 flex-1 overflow-auto">
        <table className="w-full min-w-[900px] table-fixed text-sm">
          <caption className="sr-only">Files run against this plan, newest first</caption>
          <thead className="bg-slate-50 text-left text-slate-600">
            <tr className="h-[37px]">
              <th className="px-3">File</th>
              <th className="w-[12%] px-3">Step</th>
              <th className="w-[14%] px-3">Template</th>
              <th className="w-[10%] px-3">Status</th>
              <th className="w-[9%] px-3">Records</th>
              <th className="w-[20%] px-3">Why</th>
              <th className="w-[12%] px-3">Received</th>
              <th className="w-[150px] px-3" />
            </tr>
          </thead>
          <tbody>
            {pageOf(runs, current, size).map((r) => {
              const t = r.job_totals;
              const label = r.status === "waiting" && r.blocked ? "blocked" : r.status;
              return (
                <tr key={r.id} className="h-[53px] border-t border-slate-100">
                  <td className="px-3 font-mono text-xs">
                    <span className="block truncate" title={r.filename ?? undefined}>{r.filename ?? "—"}</span>
                    {r.intake_id ? <span className="block text-[11px] text-slate-500">from archive</span> : null}
                  </td>
                  <td className="px-3">
                    <span className="block truncate">{r.step_key ?? "—"}</span>
                    {r.plan_version ? <span className="block text-[11px] text-slate-500">v{r.plan_version}</span> : null}
                  </td>
                  <td className="truncate px-3">{r.template_name ?? "—"}</td>
                  <td className="px-3"><Chip tone={label === "blocked" ? "warn" : RUN_TONE[r.status] ?? "neutral"}>{label}</Chip></td>
                  <td className="px-3 text-slate-600">
                    {t?.total ? `${t.processed ?? 0}/${t.total}` : "—"}
                    {r.failed_pct != null && r.failed_pct > 0 ? <span className="block text-[11px] text-rose-700">{Number(r.failed_pct.toFixed(2))}% failed</span> : null}
                  </td>
                  <td className="px-3 text-xs text-slate-600"><span className="line-clamp-2" title={r.reason ?? undefined}>{r.reason ?? "—"}</span></td>
                  <td className="truncate px-3 text-xs text-slate-500">{formatDateTime(r.created_at)}</td>
                  <td className="px-3 text-right">
                    {r.job_id ? <Link className="text-brand-700 hover:underline" href={`/jobs/${r.job_id}`}>Job #{r.job_id}</Link> : null}
                    {onCancel && (r.status === "waiting" || r.status === "running") ? (
                      <Button size="sm" variant="ghost" className="ml-2" onClick={() => onCancel(r.id)} disabled={cancelling}>Cancel</Button>
                    ) : null}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {runs.length > size ? <Pager page={current} pageSize={size} total={runs.length} onPage={setPage} /> : null}
    </>
  );
}
