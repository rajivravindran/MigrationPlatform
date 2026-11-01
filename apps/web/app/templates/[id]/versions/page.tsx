"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import Link from "next/link";
import { useParams } from "next/navigation";
import { useEffect, useState, type ReactNode } from "react";
import { toast } from "sonner";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { RunAgainForm } from "@/components/run-again";
import { TemplateTabs } from "@/components/template-tabs";
import { Breadcrumbs, Button, ErrorState, Input, LoadingState, StatusBadge } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

/** Template versions: active version, changes, jobs, Run again (DEF-016). */

type Change = { what: string; before?: string | null; after?: string | null };

type Version = {
  id: number;
  version: number;
  name: string;
  published: boolean;
  active: boolean;
  created_by?: string | null;
  created_at: string;
  published_at?: string | null;
  summary: string;
  changes: Change[];
  jobs_count: number;
};

type VersionList = {
  template_key: string;
  name: string;
  active?: { rule_template_id: number; version: number; activated_at: string; activated_by_name?: string | null; reason?: string | null } | null;
  items: Version[];
};

type VersionJob = {
  id: number;
  rule_template_id: number;
  rule_template_version: number;
  status: string;
  execution_mode: string;
  filename?: string | null;
  records?: number | null;
  created_at: string;
};

type JobsPage = { items: VersionJob[]; total: number };

function shortWhen(ts?: string | null) {
  if (!ts) return "—";
  const d = new Date(ts);
  const now = new Date();
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  if (d.toDateString() === now.toDateString()) return `today ${time}`;
  return `${d.toLocaleDateString(undefined, { day: "numeric", month: "short" })} ${time}`;
}

function author(name?: string | null) {
  return name ? name.split("@")[0] : "unknown";
}

function Badge({ tone, children }: { tone: "draft" | "published" | "active"; children: ReactNode }) {
  const tones = {
    draft: "bg-amber-50 text-amber-700 ring-amber-200",
    published: "bg-slate-100 text-slate-600 ring-slate-200",
    active: "bg-emerald-50 text-emerald-700 ring-emerald-200"
  };
  return <span className={clsx("rounded-full px-2 py-px text-[11.5px] font-semibold ring-1", tones[tone])}>{children}</span>;
}

const JOB_ROWS = 4;

export default function TemplateVersionsPage() {
  const { id } = useParams<{ id: string }>();
  const client = useQueryClient();
  const canActivate = useCan("publish_template");
  const canStart = useCan("start_job");
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [panel, setPanel] = useState<"activate" | "rerun" | null>(null);
  const [reason, setReason] = useState("");
  const [banner, setBanner] = useState("");
  const [listPage, setListPage] = useState(1);
  const [jobsPage, setJobsPage] = useState(1);
  const { ref: listRef, size: listSize } = usePageSize(86, 5);

  const versionsQ = useQuery({
    queryKey: ["template-versions-page", id],
    queryFn: () => apiFetch<VersionList>(`/rule-templates/${id}/versions`)
  });
  const versions = versionsQ.data?.items ?? [];
  const selected = versions.find((v) => v.id === selectedId) ?? versions.find((v) => String(v.id) === id) ?? versions[0];
  const active = versions.find((v) => v.active);
  const previous = selected ? versions.find((v) => v.version < selected.version) : undefined;

  useEffect(() => {
    setPanel(null);
    setJobsPage(1);
  }, [selected?.id]);
  useEffect(() => {
    // Keep the selected version on the visible page.
    if (!selected) return;
    const index = versions.findIndex((v) => v.id === selected.id);
    if (index >= 0) setListPage(Math.floor(index / listSize) + 1);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected?.id, listSize]);

  const jobsQ = useQuery({
    queryKey: ["template-version-jobs", selected?.id, jobsPage],
    queryFn: () => apiFetch<JobsPage>(`/rule-templates/${selected!.id}/jobs?scope=version&page=${jobsPage}&page_size=${JOB_ROWS}`),
    enabled: !!selected
  });
  const filesQ = useQuery({
    queryKey: ["template-files", versionsQ.data?.template_key],
    queryFn: () => apiFetch<JobsPage>(`/rule-templates/${selected!.id}/jobs?scope=template&page=1&page_size=25`),
    enabled: !!selected && panel === "rerun"
  });

  const activate = useMutation({
    mutationFn: () =>
      apiFetch(`/rule-templates/${selected!.id}/activate`, { method: "POST", body: JSON.stringify({ reason }) }),
    onSuccess: () => {
      setBanner(`v${selected!.version} is now the active version${active ? ` (was v${active.version})` : ""}. Recorded in Activity.`);
      setPanel(null);
      setReason("");
      client.invalidateQueries({ queryKey: ["template-versions-page", id] });
      client.invalidateQueries({ queryKey: ["templates"] });
    },
    onError: (err) => toast.error(err instanceof Error ? err.message : String(err))
  });

  const name = versionsQ.data?.name ?? "Template";
  const pageVersions = versions.slice((listPage - 1) * listSize, listPage * listSize);
  const canMakeActive = !!selected && selected.published && !selected.active;
  const files = (filesQ.data?.items ?? []).map((j) => ({
    jobId: j.id,
    label: `${j.filename ?? "source"} · from job #${j.id} (v${j.rule_template_version})${j.records ? ` · ${j.records.toLocaleString()} records` : ""}`
  }));

  return (
    <FitPage
      header={
        <div className="flex flex-wrap items-center gap-3">
          <div className="min-w-0">
            <Breadcrumbs items={[{ label: "Templates", href: "/templates" }, { label: name, href: `/templates/${id}` }, { label: "Versions" }]} />
            <div className="flex flex-wrap items-baseline gap-2.5">
              <h1 className="text-2xl font-semibold tracking-tight text-slate-950">{name} · versions</h1>
              {active ? <Badge tone="active">Active: v{active.version}</Badge> : <Badge tone="draft">No published version</Badge>}
            </div>
          </div>
          <div className="ml-auto">
            <TemplateTabs templateId={id} current="versions" />
          </div>
        </div>
      }
    >
      {banner ? (
        <div role="status" className="flex shrink-0 items-center rounded-lg border border-emerald-200 bg-emerald-50 px-3 py-2 text-[13px] text-emerald-800">
          {banner}
          <button type="button" className="ml-auto text-emerald-700 hover:underline" onClick={() => setBanner("")}>Dismiss</button>
        </div>
      ) : null}

      {versionsQ.isError ? (
        <ErrorState error={versionsQ.error} retry={() => versionsQ.refetch()} />
      ) : versionsQ.isLoading ? (
        <LoadingState label="Loading versions" />
      ) : (
        <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-[360px_minmax(0,1fr)]">
          <Panel bodyClassName="flex min-h-0 flex-col gap-2 p-2.5">
            <div ref={listRef} className="flex min-h-0 flex-1 flex-col gap-2 overflow-hidden">
              {pageVersions.map((v) => (
                <button
                  key={v.id}
                  type="button"
                  onClick={() => setSelectedId(v.id)}
                  aria-pressed={selected?.id === v.id}
                  className={clsx(
                    "h-[78px] shrink-0 rounded-lg px-3 py-2 text-left",
                    selected?.id === v.id ? "border-2 border-brand-500 bg-brand-50" : "border border-slate-200 bg-white hover:bg-slate-50"
                  )}
                >
                  <span className="flex items-center gap-2">
                    <span className="text-[17px] font-semibold text-slate-900">v{v.version}</span>
                    {!v.published ? <Badge tone="draft">Draft</Badge> : v.active ? <Badge tone="active">Active</Badge> : <Badge tone="published">Published</Badge>}
                    <span className="ml-auto text-xs text-slate-500">{v.jobs_count ? `${v.jobs_count} job${v.jobs_count === 1 ? "" : "s"}` : "no jobs"}</span>
                  </span>
                  <span className="mt-1 block truncate text-[12.5px] text-slate-700">{v.summary}</span>
                  <span className="block truncate text-xs text-slate-500">{author(v.created_by)} · {shortWhen(v.published_at ?? v.created_at)}</span>
                </button>
              ))}
            </div>
            {versions.length > listSize ? (
              <Pager className="-mx-2.5 -mb-2.5" page={listPage} pageSize={listSize} total={versions.length} onPage={setListPage} />
            ) : null}
            <div className="shrink-0 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-2 text-xs leading-5 text-slate-600">
              <strong className="text-slate-800">Active version</strong> = the one new uploads, schedules and plan steps use. Running jobs always keep the
              version they started with; a schedule set to pin its version keeps it. Old versions are never changed or deleted once published.
            </div>
          </Panel>

          {selected ? (
            <Panel bodyClassName="flex min-h-0 flex-col gap-3 px-4 py-3.5">
              <div className="flex shrink-0 flex-wrap items-center gap-2">
                <h2 className="text-lg font-semibold text-slate-900">
                  v{selected.version} · {selected.published ? `published ${shortWhen(selected.published_at)} by ${author(selected.created_by)}` : "draft, not published"}
                </h2>
                <div className="ml-auto flex gap-2">
                  {canStart && selected.published ? (
                    <Button variant="secondary" size="sm" onClick={() => setPanel(panel === "rerun" ? null : "rerun")}>Run again with v{selected.version}…</Button>
                  ) : null}
                  {canActivate ? (
                    <Button size="sm" disabled={!canMakeActive} onClick={() => setPanel(panel === "activate" ? null : "activate")}>
                      {!selected.published ? "Publish first" : selected.active ? "Active version" : `Make v${selected.version} active`}
                    </Button>
                  ) : null}
                </div>
              </div>

              {panel === "activate" && canMakeActive ? (
                <div className="flex shrink-0 flex-col gap-2 rounded-lg border-2 border-brand-500 bg-brand-50 px-3.5 py-3 text-[13px]">
                  <div className="font-semibold text-slate-900">Make v{selected.version} the active version{active ? ` instead of v${active.version}` : ""}?</div>
                  <div className="text-slate-600">
                    From now on, uploads matched to this template, schedules that follow the active version and plan steps use v{selected.version}. Jobs already
                    running keep their version. You can switch back at any time.
                  </div>
                  <label className="flex flex-col gap-1 text-slate-700">
                    Reason (shown in Activity)
                    <Input className="min-h-9 py-1.5" value={reason} onChange={(e) => setReason(e.target.value)} placeholder="e.g. v3 normalizes phones differently; rolling back" />
                  </label>
                  <div className="flex justify-end gap-2">
                    <Button variant="secondary" size="sm" onClick={() => setPanel(null)}>Cancel</Button>
                    <Button size="sm" disabled={!reason.trim() || activate.isPending} onClick={() => activate.mutate()}>
                      {activate.isPending ? "Saving…" : `Make v${selected.version} active`}
                    </Button>
                  </div>
                </div>
              ) : null}

              {panel === "rerun" ? (
                <div className="shrink-0 rounded-lg border-2 border-brand-500 bg-brand-50 px-3.5 py-3">
                  <div className="mb-2 text-[13px] font-semibold text-slate-900">Run a file again with v{selected.version} (the active version is not changed)</div>
                  {filesQ.isLoading ? (
                    <p className="text-sm text-slate-500">Loading earlier files…</p>
                  ) : files.length ? (
                    <RunAgainForm
                      files={files}
                      versions={[{ id: selected.id, version: selected.version, active: selected.active }]}
                      initialJobId={files[0].jobId}
                      initialVersionId={selected.id}
                      lockVersion
                      onCancel={() => setPanel(null)}
                    />
                  ) : (
                    <p className="text-[13px] text-slate-600">
                      No earlier job of this template has a file to reuse. <Link className="text-brand-700 hover:underline" href="/jobs">Upload a file</Link> instead.
                    </p>
                  )}
                </div>
              ) : null}

              <div className="flex min-h-0 flex-1 flex-col">
                <div className="mb-1.5 shrink-0 text-[13px] font-semibold text-slate-700">
                  {previous ? `Changes from v${previous.version}` : "What this version contains"}
                  <span className="ml-2 font-normal text-slate-500">{selected.summary}</span>
                </div>
                <div className="min-h-0 flex-1 overflow-y-auto">
                  {selected.changes.length ? (
                    selected.changes.map((c, i) => (
                      <div key={`${c.what}-${i}`} className="grid grid-cols-[minmax(0,240px)_minmax(0,1fr)_minmax(0,1fr)] gap-2.5 border-t border-slate-100 py-1.5 text-[12.5px]">
                        <span className="break-words font-mono text-slate-800">{c.what}</span>
                        <span className="break-words text-rose-700">− {c.before ?? "—"}</span>
                        <span className="break-words text-emerald-700">+ {c.after ?? "—"}</span>
                      </div>
                    ))
                  ) : (
                    <p className="text-[12.5px] text-slate-500">No changes to the definition.</p>
                  )}
                </div>
              </div>

              <div className="shrink-0">
                <div className="mb-1 text-[13px] font-semibold text-slate-700">Jobs that used v{selected.version}</div>
                {jobsQ.data?.items.length ? (
                  <table className="w-full text-[12.5px]">
                    <tbody>
                      {jobsQ.data.items.map((j) => (
                        <tr key={j.id} className="h-8 border-t border-slate-100">
                          <td className="pr-2"><Link className="text-brand-700 hover:underline" href={`/jobs/${j.id}`}>Job #{j.id}</Link></td>
                          <td className="max-w-[240px] truncate px-2 text-slate-800">{j.filename ?? "—"}</td>
                          <td className="px-2 text-slate-600">{j.records != null ? `${j.records.toLocaleString()} records` : ""}</td>
                          <td className="px-2"><StatusBadge status={j.status} /></td>
                          <td className="px-2 text-slate-600">{shortWhen(j.created_at)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                ) : (
                  <p className="text-[12.5px] text-slate-500">{jobsQ.isLoading ? "Loading…" : "No job has run this version yet."}</p>
                )}
                {(jobsQ.data?.total ?? 0) > JOB_ROWS ? (
                  <Pager className="-mx-4 mt-1" page={jobsPage} pageSize={JOB_ROWS} total={jobsQ.data?.total ?? 0} onPage={setJobsPage} />
                ) : null}
              </div>
            </Panel>
          ) : (
            <Panel><p className="p-4 text-sm text-slate-500">This template has no versions.</p></Panel>
          )}
        </div>
      )}
    </FitPage>
  );
}
