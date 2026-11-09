"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { RotateCcw, X } from "lucide-react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import * as React from "react";
import { toast } from "sonner";

import { Button, Select } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

/** Run again (DEF-016): a new job on an earlier job's file, no re-upload. */

export type RerunFileChoice = { jobId: number; label: string };
export type RerunVersionChoice = { id: number; version: number; active?: boolean };

type RerunResponse = { job: { id: number }; rerun_of: number; warning: string };

export type TemplateVersionSummary = {
  id: number;
  version: number;
  name: string;
  published: boolean;
  active: boolean;
};

type JobSummary = {
  id: number;
  status: string;
  rule_template_id: number;
  rule_template_version: number;
  execution_mode?: string;
  source?: { filename?: string | null; key?: string | null } | null;
  source_ref?: { filename?: string | null; key?: string | null } | null;
};

function fileName(job: JobSummary): string {
  const s = job.source ?? job.source_ref;
  return s?.filename ?? s?.key?.split("/").pop() ?? "the same source";
}

/**
 * Pick the earlier job's file, the template version and test or full run,
 * see the duplicate warning, and start the new job. Navigates to it.
 */
export function RunAgainForm({
  files,
  versions,
  initialJobId,
  initialVersionId,
  lockVersion = false,
  uploadHref = "/jobs",
  onCancel
}: {
  files: RerunFileChoice[];
  versions: RerunVersionChoice[];
  initialJobId: number;
  initialVersionId: number;
  lockVersion?: boolean;
  uploadHref?: string;
  onCancel: () => void;
}) {
  const router = useRouter();
  const client = useQueryClient();
  const [jobId, setJobId] = React.useState(initialJobId);
  const [versionId, setVersionId] = React.useState(initialVersionId);
  const [mode, setMode] = React.useState<"test" | "standard">("test");
  const version = versions.find((v) => v.id === versionId);
  React.useEffect(() => setJobId(initialJobId), [initialJobId]);
  React.useEffect(() => setVersionId(initialVersionId), [initialVersionId]);

  const start = useMutation({
    mutationFn: () =>
      apiFetch<RerunResponse>(`/jobs/${jobId}/rerun`, {
        method: "POST",
        body: JSON.stringify({ rule_template_id: versionId, execution_mode: mode })
      }),
    onSuccess: (res) => {
      toast.success(`Job #${res.job.id} started from job #${res.rerun_of}'s file`);
      client.invalidateQueries({ queryKey: ["jobs"] });
      router.push(`/jobs/${res.job.id}`);
    },
    onError: (err) => toast.error(err instanceof Error ? err.message : String(err))
  });

  return (
    <div className="flex flex-col gap-2.5 text-[13px]">
      <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-[minmax(0,2fr)_minmax(0,1fr)]">
        <label className="flex flex-col gap-1 text-slate-700">
          File
          <Select className="min-h-9 py-1.5" value={jobId} onChange={(e) => setJobId(Number(e.target.value))}>
            {files.map((f) => (
              <option key={f.jobId} value={f.jobId}>{f.label}</option>
            ))}
          </Select>
        </label>
        <label className="flex flex-col gap-1 text-slate-700">
          Run type
          <Select className="min-h-9 py-1.5" value={mode} onChange={(e) => setMode(e.target.value as "test" | "standard")}>
            <option value="test">Test run</option>
            <option value="standard">Full run</option>
          </Select>
        </label>
        {!lockVersion ? (
          <label className="flex flex-col gap-1 text-slate-700 sm:col-span-2">
            Template version
            <Select className="min-h-9 py-1.5" value={versionId} onChange={(e) => setVersionId(Number(e.target.value))}>
              {versions.map((v) => (
                <option key={v.id} value={v.id}>v{v.version}{v.active ? " (active)" : ""}</option>
              ))}
            </Select>
          </label>
        ) : null}
      </div>
      <p className="text-[12.5px] text-amber-700">
        Records already sent by job #{jobId} will be sent again. Each job has its own idempotency keys, so the destination ignores the
        duplicates only if it de-duplicates them itself; a test run first is recommended.
      </p>
      <div className="flex flex-wrap items-center justify-end gap-2">
        <Link href={uploadHref} className="mr-auto text-[12.5px] text-brand-700 hover:underline">Upload a new file instead</Link>
        <Button variant="secondary" size="sm" onClick={onCancel}>Cancel</Button>
        <Button size="sm" disabled={start.isPending || !version} onClick={() => start.mutate()}>
          {start.isPending ? "Starting…" : `Start job with v${version?.version ?? "?"}`}
        </Button>
      </div>
    </div>
  );
}

/**
 * "Run again…" for a job page: same file, the job's own or another
 * published version of its template, test or full run. Hidden for roles
 * that cannot start jobs.
 */
export function RunAgainDialog({ jobId, className }: { jobId: number; className?: string }) {
  const canStart = useCan("start_job");
  const [open, setOpen] = React.useState(false);
  const titleId = React.useId();
  const jobQ = useQuery({
    queryKey: ["job", String(jobId), "rerun"],
    queryFn: () => apiFetch<JobSummary>(`/jobs/${jobId}`),
    enabled: open && canStart
  });
  const job = jobQ.data;
  const versionsQ = useQuery({
    queryKey: ["template-versions", job?.rule_template_id],
    queryFn: () => apiFetch<{ items: TemplateVersionSummary[] }>(`/rule-templates/${job!.rule_template_id}/versions`),
    enabled: open && !!job
  });
  React.useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open]);
  if (!canStart) return null;
  const versions = (versionsQ.data?.items ?? []).filter((v) => v.published).map((v) => ({ id: v.id, version: v.version, active: v.active }));
  return (
    <>
      <Button variant="secondary" size="sm" className={className} onClick={() => setOpen(true)}>
        <RotateCcw className="h-3.5 w-3.5" aria-hidden /> Run again…
      </Button>
      {open ? (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4" onClick={() => setOpen(false)}>
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby={titleId}
            className="w-full max-w-lg rounded-lg border border-slate-200 bg-white p-4 shadow-lg"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="mb-3 flex items-center gap-2">
              <h2 id={titleId} className="text-[15px] font-semibold text-slate-900">Run job #{jobId} again</h2>
              <button type="button" aria-label="Close" className="ml-auto rounded p-1 text-slate-500 hover:bg-slate-100" onClick={() => setOpen(false)}>
                <X className="h-4 w-4" />
              </button>
            </div>
            {jobQ.isError || versionsQ.isError ? (
              <p className="text-sm text-rose-700">Could not load the job or its template versions.</p>
            ) : !job || !versionsQ.data ? (
              <p className="text-sm text-slate-500">Loading…</p>
            ) : (
              <RunAgainForm
                files={[{ jobId: job.id, label: `${fileName(job)} · from job #${job.id} (v${job.rule_template_version})` }]}
                versions={versions}
                initialJobId={job.id}
                initialVersionId={versions.some((v) => v.id === job.rule_template_id) ? job.rule_template_id : versions[0]?.id ?? job.rule_template_id}
                onCancel={() => setOpen(false)}
              />
            )}
          </div>
        </div>
      ) : null}
    </>
  );
}
