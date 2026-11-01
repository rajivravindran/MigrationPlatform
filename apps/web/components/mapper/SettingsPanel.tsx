"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, Sparkles, Wand2 } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";

import { Button, Input, Select, Textarea } from "@/components/ui";
import { apiFetch } from "@/lib/api";

import { Dialog } from "./Dialog";
import {
  addCall as _addCall,
  applySuggestion,
  authOf,
  callName,
  calls,
  destinationOf,
  fieldRows,
  patchCall,
  patchDestination,
  setRowNode,
  sourceFieldNames,
  sourceFields,
  type TemplateJson
} from "./model";
import { SectionTitle, Setting, compactInput } from "./ui";

type Props = {
  tpl: TemplateJson;
  active: number;
  canEdit: boolean;
  problems: string[];
  /** Sample rows as JSON text, for the AI suggestion. */
  sampleRowsText: string;
  onChange: (tpl: TemplateJson) => void;
  onAddCall: () => void;
  onRenameCall: (index: number) => void;
  onRemoveCall: (index: number) => void;
};

const SOURCE_TYPES = [
  { value: "csv", label: "CSV" },
  { value: "json", label: "JSON / JSON Lines" },
  { value: "xml", label: "XML" }
];

type SpecSummary = { id: number; name: string };
type Operation = {
  operation_id: string;
  method: string;
  path: string;
  url: string;
  summary: string;
  parameters: { name: string; in: string; required: boolean }[];
  request_schema: { properties?: Record<string, unknown>; required?: string[] } | null;
};

function errorMessage(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

/** Source, destination, calls, OpenAPI and AI helpers, and the template JSON. */
export function SettingsPanel({ tpl, active, canEdit, problems, sampleRowsText, onChange, onAddCall, onRenameCall, onRemoveCall }: Props) {
  const call = calls(tpl)[active];
  const d = destinationOf(call);
  const auth = authOf(call);
  const options = (tpl.source.options ?? {}) as Record<string, unknown>;

  const setSourceType = (type: string) =>
    onChange({ ...tpl, source: { ...tpl.source, type, options: type === "csv" ? { header: true, delimiter: "," } : {} } });

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4 text-sm">
      {problems.length ? (
        <div role="alert" className="rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-900">
          <div className="flex items-center gap-1.5 font-medium"><AlertTriangle className="h-3.5 w-3.5" aria-hidden />Before saving</div>
          <ul className="mt-1 list-disc space-y-0.5 pl-5">{problems.map((p) => <li key={p}>{p}</li>)}</ul>
        </div>
      ) : null}

      <section className="flex flex-col gap-2">
        <SectionTitle>Source file</SectionTitle>
        <Setting label="File type" hint="Jobs only accept files of this type. Sampling a file sets it.">
          <Select className="!min-h-8 !py-1 !text-xs" value={tpl.source.type} disabled={!canEdit} onChange={(e) => setSourceType(e.target.value)}>
            {SOURCE_TYPES.some((t) => t.value === tpl.source.type) ? null : <option value={tpl.source.type}>{tpl.source.type}</option>}
            {SOURCE_TYPES.map((t) => <option key={t.value} value={t.value}>{t.label}</option>)}
          </Select>
        </Setting>
        {tpl.source.type === "xml" ? (
          <Setting label="Record tag" hint="Each element with this tag is one record.">
            <input
              className={compactInput}
              value={typeof options.recordTag === "string" ? options.recordTag : ""}
              placeholder="record"
              disabled={!canEdit}
              onChange={(e) => {
                const next = { ...options };
                delete next.recordTag;
                if (e.target.value.trim()) next.recordTag = e.target.value.trim();
                onChange({ ...tpl, source: { ...tpl.source, options: next } });
              }}
            />
          </Setting>
        ) : null}
        <Setting label="Fields">
          <span className="block truncate font-mono text-xs text-slate-700" title={sourceFieldNames(tpl).join(", ")}>
            {sourceFields(tpl).length ? sourceFieldNames(tpl).join(", ") : "none yet — sample a file"}
          </span>
        </Setting>
      </section>

      <section className="flex flex-col gap-2">
        <SectionTitle right={`call ${active + 1} of ${calls(tpl).length}`}>Destination · {callName(call)}</SectionTitle>
        <Setting label="Method">
          <Select className="!min-h-8 !py-1 !text-xs" value={String(d.method ?? "POST")} disabled={!canEdit} onChange={(e) => onChange(patchDestination(tpl, active, { method: e.target.value }))}>
            {["GET", "POST", "PUT", "PATCH", "DELETE"].map((m) => <option key={m}>{m}</option>)}
          </Select>
        </Setting>
        <Setting label="URL">
          <input className={compactInput} value={String(d.url ?? "")} placeholder="https://api.example.com/v1/resource" disabled={!canEdit} onChange={(e) => onChange(patchDestination(tpl, active, { url: e.target.value, type: d.type ?? "http" }))} />
        </Setting>
        <Setting label="On failure" hint="After this call definitively fails (4xx or retries exhausted).">
          <Select className="!min-h-8 !py-1 !text-xs" value={call.onFailure === "continue" ? "continue" : "stop"} disabled={!canEdit} onChange={(e) => onChange(patchCall(tpl, active, { onFailure: e.target.value === "continue" ? "continue" : undefined }))}>
            <option value="stop">Stop the chain (default)</option>
            <option value="continue">Continue to the next call</option>
          </Select>
        </Setting>
        <Setting label="Authentication" hint="Kept as saved; credentials are managed in Settings.">
          <span className="block truncate text-xs text-slate-700">
            {auth.type === "none" ? "none" : `${auth.type}${auth.secretRef ? ` · secret ${auth.secretRef}` : ""}${auth.clientId ? ` · client ${auth.clientId}` : ""}`}
          </span>
        </Setting>
        {Object.keys(d).filter((k) => !["type", "method", "url", "auth", "pathParams", "queryParams", "headers"].includes(k)).length ? (
          <Setting label="Also saved">
            <span className="block truncate font-mono text-xs text-slate-600">
              {Object.keys(d).filter((k) => !["type", "method", "url", "auth", "pathParams", "queryParams", "headers"].includes(k)).join(", ")}
            </span>
          </Setting>
        ) : null}
      </section>

      <section className="flex flex-col gap-2">
        <SectionTitle>Calls</SectionTitle>
        <ul className="divide-y divide-slate-100 rounded-md border border-slate-200 text-xs">
          {calls(tpl).map((c, i) => (
            <li key={callName(c)} className="flex items-center gap-2 px-2.5 py-1.5">
              <span className="w-4 text-slate-400">{i + 1}</span>
              <span className="min-w-0 flex-1 truncate font-mono text-slate-800">{callName(c)}</span>
              {canEdit ? (
                <>
                  <button type="button" className="text-brand-700 hover:underline" onClick={() => onRenameCall(i)}>Rename</button>
                  {calls(tpl).length > 1 ? <button type="button" className="text-rose-700 hover:underline" onClick={() => onRemoveCall(i)}>Remove</button> : null}
                </>
              ) : null}
            </li>
          ))}
        </ul>
        {canEdit ? <Button variant="secondary" size="sm" className="self-start" onClick={onAddCall}>+ Call</Button> : null}
        <p className="text-[11px] text-slate-500">A later call can read the response of an earlier one (choose a field, then “The response of an earlier call”).</p>
      </section>

      {canEdit ? <OpenApiSection tpl={tpl} active={active} onChange={onChange} /> : null}
      {canEdit ? <SuggestSection tpl={tpl} sampleRowsText={sampleRowsText} onChange={onChange} /> : null}

      <section className="flex min-h-0 flex-col gap-2">
        <SectionTitle right="read-only, what gets saved">Template JSON</SectionTitle>
        <pre className="max-h-64 overflow-auto rounded-lg bg-slate-900 p-2.5 font-mono text-[11px] leading-relaxed text-slate-100">{JSON.stringify(tpl, null, 2)}</pre>
      </section>
    </div>
  );
}

function OpenApiSection({ tpl, active, onChange }: { tpl: TemplateJson; active: number; onChange: (tpl: TemplateJson) => void }) {
  const client = useQueryClient();
  const [specId, setSpecId] = useState<number | null>(null);
  const [operationId, setOperationId] = useState("");
  const [importing, setImporting] = useState<{ url: string; name: string } | null>(null);
  const specs = useQuery({ queryKey: ["openapi-specs"], queryFn: () => apiFetch<{ items: SpecSummary[] }>("/openapi-specs") });
  const ops = useQuery({
    queryKey: ["openapi-operations", specId],
    queryFn: () => apiFetch<{ items: Operation[] }>(`/openapi-specs/${specId}/operations`),
    enabled: specId !== null
  });
  const importSpec = useMutation({
    mutationFn: async (body: { url: string; name: string }) =>
      apiFetch<{ id: number; operation_count: number }>("/openapi-specs", { method: "POST", body: JSON.stringify(body) }),
    onSuccess: (res) => {
      toast.success(`Imported spec with ${res.operation_count} operations`);
      client.invalidateQueries({ queryKey: ["openapi-specs"] });
      setSpecId(res.id);
      setImporting(null);
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  const apply = () => {
    const op = ops.data?.items.find((o) => o.operation_id === operationId);
    if (!op) return void toast.error("Pick an operation first");
    if (!/^https?:\/\//.test(op.url)) return void toast.error(`Operation URL is not absolute: ${op.url}. Set the URL by hand.`);
    let next = patchDestination(tpl, active, { url: op.url, method: op.method, type: "http" });
    const fields = sourceFieldNames(next);
    const byName = (name: string) => fields.find((f) => f.toLowerCase() === name.toLowerCase());
    const existing = new Set(fieldRows(calls(next)[active]).map((r) => r.id));
    let mapped = 0;
    let skipped = 0;
    const add = (kind: "body" | "path" | "query", name: string) => {
      const id = `${kind}:${kind === "body" ? JSON.stringify([name]) : name}`;
      if (existing.has(id)) return;
      const field = byName(name);
      if (!field) {
        skipped += 1;
        return;
      }
      next = setRowNode(next, active, kind, [name], { $from: field });
      mapped += 1;
    };
    op.parameters.forEach((p) => {
      if (p.in === "path") add("path", p.name);
      else if (p.in === "query" && p.required) add("query", p.name);
    });
    Object.keys(op.request_schema?.properties ?? {}).slice(0, 40).forEach((name) => add("body", name));
    onChange(next);
    toast.success(`Applied ${op.method} ${op.path}: ${mapped} field${mapped === 1 ? "" : "s"} matched by name${skipped ? `, ${skipped} to map by hand` : ""}`);
  };

  return (
    <section className="flex flex-col gap-2">
      <SectionTitle><span className="inline-flex items-center gap-1"><Wand2 className="h-3.5 w-3.5 text-brand-600" aria-hidden />OpenAPI operation</span></SectionTitle>
      <div className="flex gap-2">
        <Select className="!min-h-8 !py-1 !text-xs" value={specId ?? ""} onChange={(e) => { setSpecId(e.target.value ? Number(e.target.value) : null); setOperationId(""); }}>
          <option value="">— pick a spec —</option>
          {(specs.data?.items ?? []).map((s) => <option key={s.id} value={s.id}>{s.name}</option>)}
        </Select>
        <Button variant="secondary" size="sm" onClick={() => setImporting({ url: "", name: "" })}>Import…</Button>
      </div>
      {specId !== null ? (
        <Select className="!min-h-8 !py-1 !text-xs" value={operationId} onChange={(e) => setOperationId(e.target.value)}>
          <option value="">— pick an operation —</option>
          {(ops.data?.items ?? []).map((o) => <option key={o.operation_id} value={o.operation_id}>{o.method} {o.path}{o.summary ? ` — ${o.summary}` : ""}</option>)}
        </Select>
      ) : null}
      <Button size="sm" variant="secondary" className="self-start" onClick={apply} disabled={!operationId}>Apply to “{callName(calls(tpl)[active])}”</Button>
      <p className="text-[11px] text-slate-500">Sets URL and method and maps body, path and required query parameters whose names match a source field.</p>
      <Dialog
        open={importing !== null}
        title="Import OpenAPI spec"
        description="A public OpenAPI 3.x JSON URL."
        onClose={() => setImporting(null)}
        footer={
          <>
            <Button variant="ghost" onClick={() => setImporting(null)}>Cancel</Button>
            <Button disabled={importSpec.isPending || !importing?.url.trim()} onClick={() => importing && importSpec.mutate({ url: importing.url.trim(), name: importing.name.trim() || hostOf(importing.url) })}>
              {importSpec.isPending ? "Importing…" : "Import"}
            </Button>
          </>
        }
      >
        <label className="block text-xs font-medium text-slate-600">Spec URL<Input className="mt-1" value={importing?.url ?? ""} placeholder="https://petstore3.swagger.io/api/v3/openapi.json" onChange={(e) => setImporting((s) => ({ url: e.target.value, name: s?.name ?? "" }))} /></label>
        <label className="block text-xs font-medium text-slate-600">Display name<Input className="mt-1" value={importing?.name ?? ""} placeholder={hostOf(importing?.url ?? "")} onChange={(e) => setImporting((s) => ({ url: s?.url ?? "", name: e.target.value }))} /></label>
      </Dialog>
    </section>
  );
}

function hostOf(url: string): string {
  try {
    return new URL(url).hostname;
  } catch {
    return "imported-spec";
  }
}

function SuggestSection({ tpl, sampleRowsText, onChange }: { tpl: TemplateJson; sampleRowsText: string; onChange: (tpl: TemplateJson) => void }) {
  const [instructions, setInstructions] = useState("");
  const suggest = useMutation({
    mutationFn: async () => {
      const columns = sourceFields(tpl);
      if (columns.length === 0) throw new Error("Add source fields (or sample a file) first");
      let rows: unknown[] = [];
      try {
        rows = JSON.parse(sampleRowsText);
      } catch {
        rows = [];
      }
      return apiFetch<{ template: TemplateJson; model: string; redacted: boolean }>("/mapping-suggestions", {
        method: "POST",
        body: JSON.stringify({ columns, sample_rows: rows, instructions: instructions || null, source_type: tpl.source.type })
      });
    },
    onSuccess: (res) => {
      onChange(applySuggestion(tpl, res.template));
      toast.success(`Applied suggestion from ${res.model}${res.redacted ? " (samples were PII-redacted)" : ""}`);
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  return (
    <section className="flex flex-col gap-2">
      <SectionTitle><span className="inline-flex items-center gap-1"><Sparkles className="h-3.5 w-3.5 text-amber-500" aria-hidden />AI mapping</span></SectionTitle>
      <Textarea rows={2} className="!text-xs" placeholder='Optional guidance, e.g. "create the contact first, then attach the address"' value={instructions} onChange={(e) => setInstructions(e.target.value)} />
      <Button size="sm" variant="secondary" className="self-start" onClick={() => suggest.mutate()} disabled={suggest.isPending}>{suggest.isPending ? "Thinking…" : "Suggest mapping"}</Button>
      <p className="text-[11px] text-slate-500">Uses your organization&apos;s LLM and the sample rows (PII-redacted). Destination settings are kept; review the preview before publishing.</p>
    </section>
  );
}

export const addCall = _addCall;
