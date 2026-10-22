"use client";

import { useMutation, useQuery } from "@tanstack/react-query";
import { useRouter } from "next/navigation";
import { useRef, useState } from "react";
import { toast } from "sonner";

import { PreflightPanel, type Preflight } from "@/components/preflight/PreflightPanel";
import { Breadcrumbs, Button, Card, FormField, Input, PageHeader, Select, Textarea } from "@/components/ui";
import { apiFetch, getToken } from "@/lib/api";
import { SubmissionScope, useCampaign } from "@/lib/campaign";

type Template = { id: number; name: string; published: boolean; version: number };

export default function NewJobPage() {
  const router = useRouter();
  const fileRef = useRef<HTMLInputElement>(null);
  const [templateId, setTemplateId] = useState<number | null>(null);
  const [connectorOverride, setConnectorOverride] = useState("");
  const [advanced, setAdvanced] = useState(false);
  const [submitted, setSubmitted] = useState(false);
  const { submitTo } = useCampaign();
  const [testRun, setTestRun] = useState(false);
  const [fileKey, setFileKey] = useState("");
  const uploaded = useRef<{ key: string; sourceRef: Record<string, unknown> } | null>(null);
  const [preflight, setPreflight] = useState<Preflight | null>(null);

  const templates = useQuery({
    queryKey: ["templates", "published"],
    queryFn: () => apiFetch<{ items: Template[] }>("/rule-templates?published=true"),
    refetchOnMount: "always"
  });

  // Upload once per chosen file so preflight and the job read the same
  // registered source.
  const getSourceRef = async (): Promise<Record<string, unknown>> => {
    const file = fileRef.current?.files?.[0];
    if (file) {
      if (uploaded.current?.key === fileKey) return uploaded.current.sourceRef;
      const form = new FormData();
      form.append("file", file);
      const res = await fetch("/api/files", {
        method: "POST",
        headers: { authorization: `Bearer ${getToken() ?? ""}` },
        body: form
      });
      if (!res.ok) throw new Error(await res.text());
      const body = await res.json();
      uploaded.current = { key: fileKey, sourceRef: body.source_ref };
      return body.source_ref;
    }
    if (connectorOverride) return JSON.parse(connectorOverride);
    throw new Error("Upload a source file or provide an advanced source reference.");
  };

  const start = useMutation({
    mutationFn: async () => {
      setSubmitted(true);
      if (!templateId) throw new Error("Select a published template.");
      if (
        preflight?.summary?.verdict === "failed" &&
        !window.confirm(`Preflight found ${preflight.summary.errors.toLocaleString()} error(s) in this file. Start the job anyway?`)
      ) {
        throw new Error("Job not started.");
      }
      const sourceRef = await getSourceRef();
      return apiFetch<{ id: number }>("/jobs", {
        method: "POST",
        body: JSON.stringify({ rule_template_id: templateId, source_ref: sourceRef, campaign_id: submitTo?.id, execution_mode: testRun ? "test" : "standard" })
      });
    },
    onSuccess: (job) => {
      toast.success(`Job #${job.id} started`);
      router.push(`/jobs/${job.id}`);
    },
    onError: (err) => toast.error(err instanceof Error ? err.message : String(err))
  });

  const published = templates.data?.items ?? [];

  return (
    <div className="mx-auto max-w-3xl space-y-6">
      <PageHeader title="Start a job" description="Run a published migration template against an uploaded source file." eyebrow={<Breadcrumbs items={[{ label: "Jobs", href: "/jobs" }, { label: "Start" }]} />} />

      <Card>
        <h2 className="mb-1 text-lg font-semibold">1. Choose a migration template</h2>
        <p className="mb-4 text-sm text-slate-500">Jobs use the selected published version.</p>
        {published.length === 0 ? (
          <p className="text-sm text-slate-500">No published templates. Publish one from the Templates page first.</p>
        ) : (
          <FormField label="Published template" required error={submitted && !templateId ? "Select a template." : undefined}>
          <Select
            value={templateId ?? ""}
            onChange={(e) => setTemplateId(e.target.value ? Number(e.target.value) : null)}
          >
            <option value="">Select a template…</option>
            {published.map((t) => (
              <option key={t.id} value={t.id}>{t.name} (v{t.version})</option>
            ))}
          </Select>
          </FormField>
        )}
      </Card>

      <Card>
        <h2 className="mb-1 text-lg font-semibold">2. Add source data</h2>
        <p className="mb-4 text-sm text-slate-500">CSV, JSON, NDJSON, and XML files are supported.</p>
        <div className="space-y-3">
          <FormField label="Source file" required={!advanced} hint="The file is uploaded securely before the job starts.">
            <Input
              type="file"
              ref={fileRef}
              accept=".csv,.json,.ndjson,.jsonl,.xml"
              onChange={(e) => {
                const f = e.target.files?.[0];
                setFileKey(f ? `${f.name}:${f.size}:${f.lastModified}` : "");
              }}
            />
          </FormField>
          <details onToggle={(event) => setAdvanced(event.currentTarget.open)} className="rounded border border-slate-200">
            <summary className="cursor-pointer px-3 py-2 text-sm font-medium text-slate-700">Advanced source reference</summary>
            <div className="border-t border-slate-100 p-3">
            <FormField label="Source reference JSON" hint="For connector-driven sources. This object is passed to the jobs API unchanged.">
            <Textarea
              className="font-mono text-xs"
              rows={6}
              placeholder='{"type":"connector","connector_id":3,"extra":{"soql":"SELECT Id FROM Account"}}'
              value={connectorOverride}
              onChange={(e) => setConnectorOverride(e.target.value)}
            />
            </FormField>
            </div>
          </details>
        </div>
      </Card>

      <PreflightPanel
        templateId={templateId}
        getSourceRef={getSourceRef}
        inputKey={`${templateId ?? ""}|${fileKey}|${connectorOverride}`}
        onResult={setPreflight}
      />

      <Card>
        <h2 className="mb-1 text-lg font-semibold">3. Execution type</h2>
        <label className="flex items-start gap-2 text-sm text-slate-700">
          <input type="checkbox" className="mt-1" checked={testRun} onChange={(e) => setTestRun(e.target.checked)} data-testid="test-execution" />
          <span>
            Test execution
            <span className="block text-slate-500">
              Failed rows can have their source values corrected and be retried one at a time, with every correction audited. Use it against a test destination; it cannot be changed after the job starts.
            </span>
          </span>
        </label>
      </Card>

      <div className="flex items-center justify-end gap-4 border-t border-slate-200 pt-5"><SubmissionScope /><Button onClick={() => start.mutate()} disabled={start.isPending || !templateId}>
        {start.isPending ? "Uploading and starting…" : "Start job"}
      </Button></div>
    </div>
  );
}
