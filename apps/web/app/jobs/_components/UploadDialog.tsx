"use client";

import { useMutation, useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import { FileUp, Package } from "lucide-react";
import { useRouter } from "next/navigation";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";

import { PreflightResult, type Preflight } from "@/components/preflight/PreflightPanel";
import { Button } from "@/components/ui";
import { apiFetch, getToken } from "@/lib/api";
import { SubmissionScope, useCampaign } from "@/lib/campaign";
import { formatBytes } from "@/lib/job-source";

import { Dialog, errorMessage } from "./bits";

export type Candidate = {
  template_id: number;
  template_key: string;
  name: string;
  version: number;
  matched: number;
  total: number;
  compatible: boolean;
  score: number;
  reason: string;
  missing: string[];
  unused: string[];
  rows_per_sec: number;
  rate_basis: "history" | "settings";
};

type PackageFile = {
  path: string;
  size?: number | null;
  missing: boolean;
  format: string;
  error?: string | null;
  in_manifest: boolean;
  stage_id?: string | null;
  depends_on: string[];
  manifest_template_key?: string | null;
  manifest_template_id?: number | null;
  suggested_template_id?: number | null;
  candidates: Candidate[];
};

export type MatchResult = {
  kind: "file" | "package";
  file: { name: string; size?: number | null; format: string; fields?: string[]; record_tag?: string | null; error?: string | null };
  candidates: Candidate[];
  best_template_id: number | null;
  package?: {
    manifest: boolean;
    manifest_version?: number | null;
    manifest_error?: string | null;
    package_key?: string | null;
    on_stage_failure: string;
    files: PackageFile[];
    ignored: string[];
  };
};

type Template = { id: number; name: string; version: number; template_key: string };

const ACCEPT = ".csv,.tsv,.json,.ndjson,.jsonl,.xml,.tar.gz,.tgz,.zip";
const TEST_RECORDS = 100;

function estimate(records: number | null, rate: number | null): string {
  if (!records || !rate || rate <= 0) return "—";
  const secs = records / rate;
  if (secs < 10) return "under 10 seconds";
  if (secs < 90) return `about ${Math.round(secs / 5) * 5} seconds`;
  const mins = secs / 60;
  if (mins < 60) return `about ${Math.round(mins)} minutes`;
  const hours = mins / 60;
  if (hours < 48) return `about ${Math.round(hours * 10) / 10} hours`;
  return `about ${Math.round(hours / 24)} days`;
}

function candidateLabel(c: Candidate): string {
  return `${c.name} (v${c.version}) · ${c.reason}`;
}

/** Template choice: ranked matches first, every other published template after. */
function TemplateSelect({ value, onChange, candidates, templates, allowSkip, label }: { value: number | ""; onChange: (v: number | "") => void; candidates: Candidate[]; templates: Template[]; allowSkip?: boolean; label: string }) {
  const listed = new Set(candidates.map((c) => c.template_id));
  const others = templates.filter((t) => !listed.has(t.id));
  return (
    <select
      aria-label={label}
      value={value}
      onChange={(e) => onChange(e.target.value ? Number(e.target.value) : "")}
      className="w-full rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-[13px] text-slate-900 focus:border-brand-500 focus:outline-none"
    >
      <option value="">{allowSkip ? "Don't run this file" : "Choose a template…"}</option>
      {candidates.length ? (
        <optgroup label="Matched to this file">
          {candidates.map((c) => (
            <option key={c.template_id} value={c.template_id} disabled={!c.compatible}>
              {candidateLabel(c)}
            </option>
          ))}
        </optgroup>
      ) : null}
      {others.length ? (
        <optgroup label="Other published templates">
          {others.map((t) => (
            <option key={t.id} value={t.id}>
              {t.name} (v{t.version})
            </option>
          ))}
        </optgroup>
      ) : null}
    </select>
  );
}

async function upload(file: File): Promise<Record<string, unknown>> {
  const form = new FormData();
  form.append("file", file);
  const res = await fetch("/api/files", { method: "POST", headers: { authorization: `Bearer ${getToken() ?? ""}` }, body: form });
  if (!res.ok) {
    let msg = res.statusText;
    try {
      msg = (await res.json())?.error?.message ?? msg;
    } catch {}
    throw new Error(`Upload failed: ${msg}`);
  }
  return (await res.json()).source_ref;
}

/** Notes for a package file: when it runs relative to the others. */
function runNote(files: PackageFile[], i: number): string {
  const f = files[i];
  const anyDeps = files.some((x) => x.depends_on.length);
  if (f.depends_on.length) return `after ${f.depends_on.join(", ")}`;
  if (anyDeps) return "starts at once";
  if (i === 0) return "runs first";
  return `after ${files[i - 1].stage_id ?? files[i - 1].path.split("/").pop()}`;
}

export function UploadDialog({ onClose, initialTemplateId }: { onClose: () => void; initialTemplateId?: number | null }) {
  const router = useRouter();
  const { submitTo } = useCampaign();
  const inputRef = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [sourceRef, setSourceRef] = useState<Record<string, unknown> | null>(null);
  const [match, setMatch] = useState<MatchResult | null>(null);
  const [templateId, setTemplateId] = useState<number | "">("");
  const [choices, setChoices] = useState<Record<string, number | "">>({});
  const [mode, setMode] = useState<"test" | "full">("full");
  const [preflightId, setPreflightId] = useState<number | null>(null);
  const [showIssues, setShowIssues] = useState(false);
  const [kindFilter, setKindFilter] = useState("");

  const templates = useQuery({
    queryKey: ["templates", "published"],
    queryFn: () => apiFetch<{ items: Template[] }>("/rule-templates?published=true"),
    staleTime: 30_000
  });

  const prepare = useMutation({
    mutationFn: async (f: File) => {
      const ref = await upload(f);
      const m = await apiFetch<MatchResult>("/templates/match", { method: "POST", body: JSON.stringify({ source_ref: ref }) });
      return { ref, m };
    },
    onMutate: () => {
      setSourceRef(null);
      setMatch(null);
      setTemplateId("");
      setPreflightId(null);
      setShowIssues(false);
    },
    onSuccess: ({ ref, m }) => {
      setSourceRef(ref);
      setMatch(m);
      if (m.kind === "file") {
        const wanted = initialTemplateId && (m.candidates.some((c) => c.template_id === initialTemplateId && c.compatible) || !m.candidates.length) ? initialTemplateId : null;
        setTemplateId(wanted ?? m.best_template_id ?? "");
      } else {
        const next: Record<string, number | ""> = {};
        for (const f of m.package?.files ?? []) next[f.path] = f.missing ? "" : f.suggested_template_id ?? "";
        setChoices(next);
      }
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  const pick = (f: File | undefined | null) => {
    if (!f) return;
    setFile(f);
    prepare.mutate(f);
  };

  // Full-file preflight of the chosen template, restarted when it changes.
  const startPreflight = useMutation({
    mutationFn: (tid: number) =>
      apiFetch<Preflight>("/preflight", { method: "POST", body: JSON.stringify({ rule_template_id: tid, source_ref: sourceRef }) }),
    onSuccess: (p) => setPreflightId(p.id),
    onError: (err) => toast.error(`Preflight: ${errorMessage(err)}`)
  });
  const { mutate: runPreflight } = startPreflight;
  useEffect(() => {
    setPreflightId(null);
    setShowIssues(false);
    if (match?.kind === "file" && sourceRef && templateId) runPreflight(templateId);
  }, [templateId, sourceRef, match?.kind, runPreflight]);
  const preflight = useQuery({
    queryKey: ["preflight", preflightId],
    queryFn: () => apiFetch<Preflight>(`/preflight/${preflightId}`),
    enabled: preflightId !== null,
    refetchInterval: (q) => (q.state.data?.status === "completed" || q.state.data?.status === "failed" ? false : 1200)
  });

  const selected = match?.candidates.find((c) => c.template_id === templateId) ?? null;
  const summary = preflight.data?.status === "completed" ? preflight.data.summary : null;
  const records = summary?.records ?? null;
  const pkgFiles = match?.package?.files ?? [];
  const chosenFiles = pkgFiles.filter((f) => choices[f.path]);
  const pkgBytes = pkgFiles.reduce((a, f) => a + (f.size ?? 0), 0);
  const pkgRate = useMemo(() => {
    // Files run in sequence by default: the slowest chosen template bounds the estimate.
    const rates = chosenFiles
      .map((f) => f.candidates.find((c) => c.template_id === choices[f.path])?.rows_per_sec)
      .filter((r): r is number => !!r);
    return rates.length ? Math.min(...rates) : null;
  }, [chosenFiles, choices]);

  const start = useMutation({
    mutationFn: async () => {
      if (!match || !sourceRef) throw new Error("Choose a file first.");
      if (match.kind === "package") {
        const stages = chosenFiles.map((f) => ({ path: f.path, template_id: choices[f.path] }));
        if (!stages.length) throw new Error("Choose a template for at least one file.");
        const b = await apiFetch<{ id: number }>("/batches", {
          method: "POST",
          body: JSON.stringify({ source_ref: sourceRef, campaign_id: submitTo?.id, stages })
        });
        return { kind: "package" as const, id: b.id };
      }
      if (!templateId) throw new Error("Choose the template for this file.");
      if (summary?.verdict === "failed" && !window.confirm(`Preflight found ${summary.errors.toLocaleString()} error(s) in this file. Start the job anyway?`)) {
        throw new Error("Job not started.");
      }
      const job = await apiFetch<{ id: number }>("/jobs", {
        method: "POST",
        body: JSON.stringify({
          rule_template_id: templateId,
          source_ref: sourceRef,
          campaign_id: submitTo?.id,
          execution_mode: mode === "test" ? "test" : "standard",
          limit_records: mode === "test" ? TEST_RECORDS : undefined
        })
      });
      return { kind: "file" as const, id: job.id };
    },
    onSuccess: (r) => {
      if (r.kind === "package") {
        toast.success(`Package #${r.id} started`);
        router.push(`/batches/${r.id}`);
      } else {
        toast.success(`Job #${r.id} started`);
        router.push(`/jobs/${r.id}`);
      }
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  const busy = prepare.isPending || start.isPending;
  const est =
    match?.kind === "package"
      ? "—"
      : estimate(mode === "test" ? Math.min(records ?? TEST_RECORDS, TEST_RECORDS) : records, selected?.rows_per_sec ?? null);
  const canStart = !!match && !!sourceRef && !busy && (match.kind === "package" ? chosenFiles.length > 0 : !!templateId);

  const footer = (
    <>
      <span className="text-[13px] text-slate-600">
        Estimated time: <strong className="text-slate-900">{est}</strong>
        {selected && match?.kind === "file" ? (
          <span className="text-slate-500"> · {selected.rows_per_sec}/s {selected.rate_basis === "history" ? "from recent runs" : "from the template settings"}</span>
        ) : null}
      </span>
      <div className="ml-auto flex items-center gap-2">
        <Button variant="secondary" onClick={onClose}>Cancel</Button>
        <Button onClick={() => start.mutate()} disabled={!canStart} data-testid="start-job">
          {start.isPending ? "Starting…" : match?.kind === "package" ? "Start package" : mode === "test" ? "Start test run" : "Start job"}
        </Button>
      </div>
      <div className="w-full">
        <SubmissionScope />
      </div>
    </>
  );

  return (
    <Dialog title="Upload a file to process" onClose={onClose} footer={footer}>
      <div className="space-y-4">
        <div
          className="flex items-center gap-3 rounded-lg border border-dashed border-slate-300 bg-slate-50 px-4 py-3"
          onDragOver={(e) => e.preventDefault()}
          onDrop={(e) => {
            e.preventDefault();
            pick(e.dataTransfer.files?.[0]);
          }}
        >
          {match?.kind === "package" ? <Package className="h-7 w-7 shrink-0 text-slate-500" aria-hidden /> : <FileUp className="h-7 w-7 shrink-0 text-slate-500" aria-hidden />}
          <div className="min-w-0 flex-1">
            <div className="truncate text-[15px] font-semibold text-slate-900">{file?.name ?? "Choose or drop a file"}</div>
            <div className="truncate text-[12.5px] text-slate-600">
              {prepare.isPending
                ? "Uploading and reading the file…"
                : match
                  ? match.kind === "package"
                    ? `Package · ${pkgFiles.length} files · ${match.package?.manifest ? `manifest.json v${match.package.manifest_version}` : "no manifest.json"} · ${formatBytes(file?.size) ?? ""}`
                    : `${match.file.format.toUpperCase()} · ${formatBytes(file?.size) ?? ""}${match.file.record_tag ? ` · record tag <${match.file.record_tag}>` : ""}${match.file.fields?.length ? ` · ${match.file.fields.length} ${match.file.format === "csv" ? "columns" : "fields"}` : ""}`
                  : "Accepts CSV, TSV, JSON, NDJSON, XML, or a .tar.gz / .zip package with manifest.json"}
            </div>
          </div>
          <input
            ref={inputRef}
            type="file"
            accept={ACCEPT}
            className="hidden"
            data-testid="upload-input"
            onChange={(e) => {
              pick(e.target.files?.[0]);
              e.target.value = "";
            }}
          />
          <Button variant="secondary" size="sm" onClick={() => inputRef.current?.click()} disabled={busy}>
            {file ? "Choose another" : "Choose a file"}
          </Button>
        </div>
        {match?.file.error ? <p className="text-[13px] text-rose-700">This file could not be read: {match.file.error}</p> : null}

        {match?.kind === "file" ? (
          <label className="block text-[13px] font-medium text-slate-700">
            What is this file?
            <div className="mt-1">
              <TemplateSelect label="Template for this file" value={templateId} onChange={setTemplateId} candidates={match.candidates} templates={templates.data?.items ?? []} />
            </div>
            <span className="mt-1 block text-[12.5px] font-normal text-slate-600">
              {selected
                ? `${selected.template_id === match.best_template_id ? "Matched automatically" : "Chosen"}: ${selected.reason}. Change it if this file is something else.`
                : match.best_template_id
                  ? ""
                  : "No published template matches this file's columns. Choose one, or publish a template for it first."}
              {selected && selected.missing.length ? <span className="text-amber-700"> Missing in the file: {selected.missing.slice(0, 5).join(", ")}{selected.missing.length > 5 ? "…" : ""}.</span> : null}
            </span>
          </label>
        ) : null}

        {match?.kind === "package" ? (
          <div className="overflow-hidden rounded-lg border border-slate-200">
            <div className="bg-slate-50 px-3 py-2 text-[12.5px] font-semibold text-slate-700">
              Package contents · each file is matched to its template
              {match.package?.manifest_error ? <span className="ml-2 font-normal text-rose-700">{match.package.manifest_error}</span> : null}
            </div>
            <table className="w-full table-fixed text-[13px]">
              <tbody>
                {pkgFiles.map((f, i) => (
                  <tr key={f.path} className="border-t border-slate-100 align-middle">
                    <td className="w-[34%] truncate px-3 py-1.5 font-mono text-[12px]" title={f.path}>
                      {f.path}
                      <div className="font-sans text-[11.5px] text-slate-500">
                        {f.missing ? <span className="text-rose-700">named in the manifest but not in the package</span> : `${formatBytes(f.size) ?? ""}${f.in_manifest ? "" : " · not in the manifest"}`}
                      </div>
                    </td>
                    <td className="px-2 py-1.5">
                      <TemplateSelect
                        label={`Template for ${f.path}`}
                        allowSkip
                        value={choices[f.path] ?? ""}
                        onChange={(v) => setChoices((c) => ({ ...c, [f.path]: v }))}
                        candidates={f.candidates}
                        templates={f.missing ? [] : templates.data?.items ?? []}
                      />
                    </td>
                    <td className="w-[18%] truncate px-3 py-1.5 text-[12px] text-slate-500">{choices[f.path] ? runNote(pkgFiles.filter((x) => choices[x.path]), chosenFiles.indexOf(f)) : "skipped"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            {match.package?.ignored.length ? (
              <div className="border-t border-slate-100 px-3 py-1.5 text-[12px] text-slate-500">Not data files, ignored: {match.package.ignored.slice(0, 5).join(", ")}{match.package.ignored.length > 5 ? "…" : ""}</div>
            ) : null}
          </div>
        ) : null}

        {match?.kind === "file" ? (
          <div className="grid grid-cols-3 gap-2" data-testid="preflight-summary">
            {(
              [
                ["records", summary ? summary.records.toLocaleString() : null, "text-slate-950"],
                ["errors", summary ? summary.errors.toLocaleString() : null, summary?.errors ? "text-rose-700" : "text-slate-950"],
                ["warnings", summary ? summary.warnings.toLocaleString() : null, summary?.warnings ? "text-amber-700" : "text-slate-950"]
              ] as const
            ).map(([label, value, tone]) => (
              <div key={label} className="rounded-lg border border-slate-200 px-3 py-2">
                <div className={clsx("tnum text-xl font-semibold", tone)}>{value ?? (templateId ? "…" : "—")}</div>
                <div className="text-[12px] text-slate-500">
                  {label}
                  {label !== "records" && summary && (summary.errors || summary.warnings) ? (
                    <>
                      {" · "}
                      <button type="button" className="text-brand-700 hover:underline" onClick={() => setShowIssues((v) => !v)}>
                        {showIssues ? "hide" : "view"}
                      </button>
                    </>
                  ) : null}
                </div>
              </div>
            ))}
            <div className="col-span-3 text-[12px] text-slate-500">
              {!templateId
                ? "Choose a template to check the whole file against it."
                : preflight.data?.status === "failed"
                  ? `Preflight could not finish: ${preflight.data.last_error ?? "unknown error"}`
                  : summary
                    ? `Checked every record against ${selected?.name ?? "the template"} without calling the destination.`
                    : "Checking every record against the template (nothing is sent)…"}
            </div>
            {showIssues && preflight.data ? (
              <div className="col-span-3">
                <PreflightResult preflight={preflight.data} kindFilter={kindFilter} onKindFilter={setKindFilter} />
              </div>
            ) : null}
          </div>
        ) : null}

        {match?.kind === "package" ? (
          <p className="text-[12.5px] text-slate-600">
            {chosenFiles.length} of {pkgFiles.length} files will run ({formatBytes(pkgBytes) ?? "0 B"}). Each file is checked as its stage starts; the package page shows every stage.
            {pkgRate ? ` Slowest chosen template runs about ${pkgRate}/s.` : ""}
          </p>
        ) : null}

        {match?.kind === "file" ? (
          <div role="radiogroup" aria-label="Run type" className="grid grid-cols-2 gap-2">
            {(
              [
                ["test", "Test run", `First ${TEST_RECORDS} records, marked as a test`],
                ["full", "Full run", records ? `All ${records.toLocaleString()} records` : "Every record in the file"]
              ] as const
            ).map(([id, title, detail]) => (
              <button
                key={id}
                type="button"
                role="radio"
                aria-checked={mode === id}
                onClick={() => setMode(id)}
                className={clsx("rounded-lg px-3 py-2 text-left", mode === id ? "border-2 border-brand-500 bg-brand-50" : "border border-slate-200 bg-white hover:border-slate-300")}
              >
                <span className="block text-[14px] font-semibold text-slate-900">{title}</span>
                <span className="block text-[12.5px] text-slate-600">{detail}</span>
              </button>
            ))}
          </div>
        ) : null}
      </div>
    </Dialog>
  );
}
