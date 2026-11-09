"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight, FileUp } from "lucide-react";
import { useRouter } from "next/navigation";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";

import { FitPage, Panel } from "@/components/layout";
import { AddFieldDialog, ConfirmDialog } from "@/components/mapper/Dialog";
import { FieldPanel } from "@/components/mapper/FieldPanel";
import { ImportModuleDialog } from "@/components/mapper/ImportModuleDialog";
import { LibraryPanel } from "@/components/mapper/LibraryPanel";
import { MapFieldDialog } from "@/components/mapper/MapFieldDialog";
import {
  STEP_NAME_RE,
  addCall,
  appendStep,
  applySampleColumns,
  callName,
  calls,
  callsReading,
  clone,
  fieldRows,
  moveStep,
  passingRecords,
  removeCall,
  removedDestinationKeys,
  renameCall,
  setRowNode,
  sourceFieldNames,
  sourceFields,
  templateProblems,
  updateRowSteps,
  type FieldRow,
  type PipelineStep,
  type PreviewRow,
  type TemplateJson
} from "@/components/mapper/model";
import { PipelineRows, type Selection } from "@/components/mapper/PipelineRows";
import { SettingsPanel } from "@/components/mapper/SettingsPanel";
import { StepPanel } from "@/components/mapper/StepPanel";
import { Tabs } from "@/components/mapper/ui";
import { PreviewPanel } from "@/components/preview/PreviewPanel";
import { TemplateTabs } from "@/components/template-tabs";
import type { PreviewResponse } from "@/components/preview/types";
import { Badge, Breadcrumbs, Button, ErrorState, LoadingState } from "@/components/ui";
import { apiFetch, getToken } from "@/lib/api";
import { useCan } from "@/lib/can";

type Template = {
  id: number;
  template_key?: string;
  name: string;
  version: number;
  published: boolean;
  schema_json: TemplateJson;
};

type SampleColumn = { name: string; type: string; nullable: boolean };
type SampleResponse = {
  format: string;
  columns: SampleColumn[];
  rows: Record<string, unknown>[];
  row_count: number;
  truncated: boolean;
};
type SampleSummary = { filename: string; format: string; rowCount: number; truncated: boolean };

function sniffFormat(filename: string): string | null {
  const lower = filename.toLowerCase();
  if (lower.endsWith(".csv") || lower.endsWith(".tsv")) return "csv";
  if (lower.endsWith(".ndjson") || lower.endsWith(".jsonl")) return "ndjson";
  if (lower.endsWith(".json")) return "json";
  if (lower.endsWith(".xml")) return "xml";
  return null;
}

function errorMessage(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

function parseRows(text: string): Record<string, unknown>[] {
  try {
    const v = JSON.parse(text);
    return Array.isArray(v) ? v.filter((r) => typeof r === "object" && r !== null) : [];
  } catch {
    return [];
  }
}

type PanelId = "step" | "add" | "field" | "settings" | "preview";

type DialogState =
  | { kind: "none" }
  | { kind: "map-field" }
  | { kind: "add-call" }
  | { kind: "rename-call"; index: number }
  | { kind: "confirm-remove-call"; index: number }
  | { kind: "confirm-sample"; sample: SampleResponse; filename: string }
  | { kind: "import-module" }
  | { kind: "confirm-save"; removed: string[] };

/** Rows previewed automatically; the API caps a preview at 20. */
const PREVIEW_ROWS = 20;

/**
 * Template designer (DEF-006, DEF-007, DEF-010, DEF-014). The template JSON
 * is the state; every destination value is a pipeline of transformation
 * steps and the preview shows the value after each step for the sample
 * record on screen.
 */
function Designer({ template }: { template: Template }) {
  const client = useQueryClient();
  const router = useRouter();
  const canEdit = useCan("edit_template");
  const canPublish = useCan("publish_template");
  const canManageLibrary = useCan("manage_python_library");

  const loaded = useMemo<TemplateJson>(() => {
    const t = clone(template.schema_json);
    t.name = template.name;
    return t;
  }, [template]);
  const [tpl, setTpl] = useState<TemplateJson>(loaded);
  const [active, setActive] = useState(0);
  const [selection, setSelection] = useState<Selection>(null);
  const [panel, setPanel] = useState<PanelId>("add");
  const [dialog, setDialog] = useState<DialogState>({ kind: "none" });
  const [dryRunRows, setDryRunRows] = useState("[]");
  const [responses, setResponses] = useState<Record<string, string>>({});
  const [recordIdx, setRecordIdx] = useState(0);
  const [sampleSummary, setSampleSummary] = useState<SampleSummary | null>(null);
  const [preview, setPreview] = useState<PreviewResponse | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const previewSeq = useRef(0);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const allCalls = calls(tpl);
  const activeIndex = Math.min(active, allCalls.length - 1);
  const call = allCalls[activeIndex];
  const name = callName(call);
  const rows = useMemo(() => fieldRows(call), [call]);
  const sampleRows = useMemo(() => parseRows(dryRunRows), [dryRunRows]);
  const record = sampleRows[Math.min(recordIdx, Math.max(0, sampleRows.length - 1))];
  const previewRows = useMemo(() => (preview?.rows ?? []) as PreviewRow[], [preview]);
  const previewRow = previewRows[Math.min(recordIdx, Math.max(0, previewRows.length - 1))];
  const problems = useMemo(() => templateProblems(tpl), [tpl]);
  const dirty = JSON.stringify(tpl) !== JSON.stringify(loaded);

  const selRow = rows.find((r) => r.id === selection?.rowId);
  const selStep = selection?.step !== null && selection?.step !== undefined ? selRow?.steps[selection.step] : undefined;
  const shownPanel: PanelId = panel === "step" && !selStep ? (selRow ? "field" : "add") : panel === "field" && !selRow ? "add" : panel;

  // Live preview: the value after each step for the sample rows, re-run
  // shortly after every change. Nothing is sent to the destination.
  const previewInput = useMemo(() => {
    const fixtures: Record<string, unknown> = {};
    for (const [step, text] of Object.entries(responses)) {
      if (!text.trim()) continue;
      try {
        fixtures[step] = JSON.parse(text);
      } catch {
        /* an unfinished fixture is ignored until it parses */
      }
    }
    return JSON.stringify({ template: tpl, rows: sampleRows.slice(0, PREVIEW_ROWS), responses: fixtures });
  }, [tpl, sampleRows, responses]);
  useEffect(() => {
    if (!canEdit || problems.length || sampleRows.length === 0) {
      setPreview(null);
      setPreviewError(null);
      return;
    }
    const id = ++previewSeq.current;
    const timer = setTimeout(async () => {
      setPreviewing(true);
      try {
        const res = await apiFetch<PreviewResponse>("/dry-run", { method: "POST", body: previewInput });
        if (id === previewSeq.current) {
          setPreview(res);
          setPreviewError(null);
        }
      } catch (err) {
        if (id === previewSeq.current) setPreviewError(errorMessage(err));
      } finally {
        if (id === previewSeq.current) setPreviewing(false);
      }
    }, 500);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [previewInput, canEdit, problems.length, sampleRows.length]);

  /* ----------------------------------------------------------- editing */

  const selectRow = (row: FieldRow) => {
    setSelection({ rowId: row.id, step: null });
    setPanel("field");
  };
  const selectStep = (row: FieldRow, index: number) => {
    setSelection({ rowId: row.id, step: index });
    setPanel("step");
  };
  const startAddStep = (row: FieldRow) => {
    setSelection({ rowId: row.id, step: null });
    setPanel("add");
  };
  const addStep = (step: PipelineStep) => {
    if (!selRow || !selRow.canHaveSteps) return void toast.error("Choose + Step on a field first.");
    // A Protect (data key) step always stays last.
    const steps = appendStep(selRow.steps, step);
    const next = updateRowSteps(tpl, activeIndex, selRow, steps);
    setTpl(next);
    setSelection({ rowId: selRow.id, step: steps.indexOf(step) });
    setPanel("step");
  };
  const changeStep = (step: PipelineStep) => {
    if (!selRow || selection?.step === null || selection?.step === undefined) return;
    const steps = selRow.steps.map((s, i) => (i === selection.step ? step : s));
    setTpl(updateRowSteps(tpl, activeIndex, selRow, steps));
  };
  const moveSelectedStep = (to: number) => {
    if (!selRow || selection?.step === null || selection?.step === undefined) return;
    setTpl(updateRowSteps(tpl, activeIndex, selRow, moveStep(selRow.steps, selection.step, to)));
    setSelection({ rowId: selRow.id, step: to });
  };
  const removeSelectedStep = () => {
    if (!selRow || selection?.step === null || selection?.step === undefined) return;
    const steps = selRow.steps.filter((_, i) => i !== selection.step);
    setTpl(updateRowSteps(tpl, activeIndex, selRow, steps));
    setSelection({ rowId: selRow.id, step: null });
    setPanel(steps.length ? "add" : "field");
  };
  const removeSelectedRow = () => {
    if (!selRow) return;
    setTpl(setRowNode(tpl, activeIndex, selRow.kind, selRow.path, undefined));
    setSelection(null);
    setPanel("add");
  };
  const writePython = () => addStep({ fn: "python", code: "result = value" });

  const doAddCall = (callNameNew: string) => {
    if (!STEP_NAME_RE.test(callNameNew)) return void toast.error("Call names use letters, numbers and _ and start with a letter or _.");
    if (allCalls.some((c) => callName(c) === callNameNew)) return void toast.error("That call name is already used.");
    setTpl(addCall(tpl, callNameNew));
    setActive(allCalls.length);
    setSelection(null);
    setPanel("settings");
  };
  const doRenameCall = (index: number, newName: string) => {
    const old = callName(allCalls[index]);
    if (newName === old) return;
    if (!STEP_NAME_RE.test(newName)) return void toast.error("Call names use letters, numbers and _ and start with a letter or _.");
    if (allCalls.some((c, i) => i !== index && callName(c) === newName)) return void toast.error("That call name is already used.");
    const readers = callsReading(tpl, old);
    if (readers.length) return void toast.error(`${readers.join(", ")} read the response of "${old}"; change those fields first.`);
    setTpl(renameCall(tpl, index, newName));
  };
  const doRemoveCall = (index: number) => {
    const old = callName(allCalls[index]);
    const readers = callsReading(tpl, old);
    if (readers.length) return void toast.error(`${readers.join(", ")} read the response of "${old}"; change those fields first.`);
    try {
      setTpl(removeCall(tpl, index));
      setActive((a) => Math.max(0, a > index ? a - 1 : Math.min(a, allCalls.length - 2)));
      setSelection(null);
    } catch (err) {
      toast.error(errorMessage(err));
    }
  };

  /* ---------------------------------------------------------- sampling */

  const applySample = (sample: SampleResponse, filename: string) => {
    const type = sample.format === "ndjson" ? "json" : sample.format;
    setTpl(applySampleColumns(tpl, sample.columns, ["csv", "json", "xml"].includes(type) ? type : undefined));
    setDryRunRows(JSON.stringify(sample.rows.slice(0, PREVIEW_ROWS), null, 2));
    setRecordIdx(0);
    setSampleSummary({ filename, format: sample.format, rowCount: sample.row_count, truncated: sample.truncated });
    toast.success(`Loaded ${sample.columns.length} columns from ${filename}${sample.truncated ? " (sample truncated)" : ""}`);
  };
  const sample = useMutation({
    mutationFn: async (file: File) => {
      const format = sniffFormat(file.name);
      if (!format) throw new Error("Unsupported file type. Use .csv, .json, .ndjson, or .xml");
      const form = new FormData();
      form.append("file", file);
      const uploadRes = await fetch("/api/files", { method: "POST", headers: { authorization: `Bearer ${getToken() ?? ""}` }, body: form });
      if (!uploadRes.ok) throw new Error(`upload failed: ${await uploadRes.text()}`);
      const { source_ref } = (await uploadRes.json()) as { source_ref: { bucket: string; key: string } };
      const res = await apiFetch<SampleResponse>("/files/sample", {
        method: "POST",
        body: JSON.stringify({ bucket: source_ref.bucket, key: source_ref.key, format, rows: 25 })
      });
      return { res, filename: file.name };
    },
    onSuccess: ({ res, filename }) => {
      if (sourceFields(tpl).length > 0) setDialog({ kind: "confirm-sample", sample: res, filename });
      else applySample(res, filename);
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  /* ------------------------------------------------------ save/publish */

  const save = useMutation({
    mutationFn: async () =>
      apiFetch<{ id: number; version: number }>(`/rule-templates/${template.id}/versions`, {
        method: "POST",
        body: JSON.stringify({ name: template.name, schema_json: tpl })
      }),
    onSuccess: (row) => {
      toast.success(`Saved as v${row.version} (draft). Publish it to use it in jobs.`);
      client.invalidateQueries({ queryKey: ["templates"] });
      client.invalidateQueries({ queryKey: ["python-modules"] });
      router.replace(`/templates/${row.id}`);
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  const requestSave = () => {
    const removed = removedDestinationKeys(loaded, tpl);
    if (removed.length) setDialog({ kind: "confirm-save", removed });
    else save.mutate();
  };
  const publish = useMutation({
    mutationFn: async () => apiFetch(`/rule-templates/${template.id}/publish`, { method: "POST" }),
    onSuccess: () => {
      toast.success("Template published");
      client.invalidateQueries({ queryKey: ["template", String(template.id)] });
      client.invalidateQueries({ queryKey: ["templates"] });
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  /* ------------------------------------------------------------ status */

  const passing = passingRecords(previewRows);
  const status = previewing ? (
    <span className="text-slate-500">Previewing…</span>
  ) : problems.length ? (
    <span className="text-amber-800">{problems.length} thing{problems.length === 1 ? "" : "s"} to fix · {problems[0]}</span>
  ) : previewError ? (
    <span className="text-rose-700" title={previewError}>Preview failed: {previewError}</span>
  ) : !canEdit ? (
    <span className="text-slate-500">Read-only</span>
  ) : sampleRows.length === 0 ? (
    <span className="text-slate-500">Sample a file to see values after each step</span>
  ) : preview ? (
    <span className={passing.pass === passing.total ? "font-semibold text-emerald-700" : "font-semibold text-rose-700"}>
      {passing.pass === passing.total ? `All ${passing.total} sample records pass` : `${passing.pass} of ${passing.total} sample records pass`}
    </span>
  ) : null;

  const tabs: { id: PanelId; label: string; disabled?: boolean }[] = [
    { id: "step", label: "Step", disabled: !selStep },
    { id: "add", label: "Add a transformation" },
    { id: "field", label: "Field", disabled: !selRow },
    { id: "settings", label: "Settings" },
    { id: "preview", label: "Preview" }
  ];

  return (
    <FitPage
      header={
        <div className="flex items-center gap-3">
          <div className="min-w-0">
            <Breadcrumbs items={[{ label: "Templates", href: "/templates" }, { label: template.name }]} />
            <div className="flex items-baseline gap-2.5">
              <h1 className="truncate text-2xl font-semibold tracking-tight text-slate-950">{template.name}</h1>
              <Badge tone={template.published ? "ok" : "warn"}>
                {template.published ? "published" : "draft"} v{template.version}
                {dirty ? " · unsaved" : ""}
              </Badge>
            </div>
          </div>
          <div className="ml-auto flex shrink-0 items-center gap-2">
            <TemplateTabs templateId={template.id} current="design" />
            <span className="rounded-md border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-600" title={sampleSummary ? `${sampleSummary.rowCount} rows in ${sampleSummary.filename}` : undefined}>
              {sampleSummary ? `Sample: ${sampleSummary.filename}` : "Sample rows"} · record <strong className="text-slate-900">{sampleRows.length ? Math.min(recordIdx, sampleRows.length - 1) + 1 : 0}</strong> of {sampleRows.length}
            </span>
            <Button variant="secondary" size="sm" aria-label="Previous sample record" disabled={recordIdx <= 0} onClick={() => setRecordIdx((i) => Math.max(0, i - 1))}>
              <ChevronLeft className="h-4 w-4" aria-hidden />
            </Button>
            <Button variant="secondary" size="sm" aria-label="Next sample record" disabled={recordIdx >= sampleRows.length - 1} onClick={() => setRecordIdx((i) => Math.min(sampleRows.length - 1, i + 1))}>
              <ChevronRight className="h-4 w-4" aria-hidden />
            </Button>
            <input ref={fileInputRef} type="file" accept=".csv,.tsv,.json,.ndjson,.jsonl,.xml" className="hidden" onChange={(e) => { const f = e.target.files?.[0]; if (f) sample.mutate(f); e.target.value = ""; }} />
            <Button variant="secondary" onClick={() => fileInputRef.current?.click()} disabled={sample.isPending}>
              <FileUp className="h-3.5 w-3.5" aria-hidden />
              {sample.isPending ? "Sampling…" : "Sample file"}
            </Button>
            {canEdit ? (
              <Button variant="secondary" onClick={requestSave} disabled={save.isPending || !dirty || problems.length > 0} title={problems[0]}>
                {save.isPending ? "Saving…" : "Save version"}
              </Button>
            ) : null}
            {canPublish ? (
              <Button
                onClick={() => window.confirm(`Publish ${template.name} v${template.version}? Jobs and schedules can use it immediately.`) && publish.mutate()}
                disabled={publish.isPending || template.published || dirty || problems.length > 0}
                title={dirty ? "Save the version first" : undefined}
              >
                {publish.isPending ? "Publishing…" : "Publish"}
              </Button>
            ) : null}
          </div>
        </div>
      }
    >
      <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-[minmax(0,1fr)_380px] min-[1400px]:grid-cols-[minmax(0,1fr)_420px]">
        <Panel bodyClassName="flex flex-col" className="min-h-[320px]">
          <Tabs
            tabs={allCalls.map((c, i) => ({ id: String(i), label: `${i + 1} · ${callName(c)}` }))}
            value={String(activeIndex)}
            onChange={(id) => {
              setActive(Number(id));
              setSelection(null);
              setPanel("add");
            }}
            trailing={
              <>
                {canEdit ? <button type="button" className="text-[13px] text-brand-700 hover:underline" onClick={() => setDialog({ kind: "add-call" })}>+ Call</button> : null}
                <span className="truncate text-xs text-slate-500" title={String(call.destination && (call.destination as Record<string, unknown>).url)}>
                  {String((call.destination as Record<string, unknown> | undefined)?.method ?? "POST")} {String((call.destination as Record<string, unknown> | undefined)?.url ?? "") || "no URL yet"}
                </span>
              </>
            }
          />
          <PipelineRows
            tpl={tpl}
            call={name}
            rows={rows}
            record={record}
            previewRow={previewRow}
            selection={selection}
            canEdit={canEdit}
            onSelectRow={selectRow}
            onSelectStep={selectStep}
            onAddStep={startAddStep}
            onMapField={() => setDialog({ kind: "map-field" })}
            status={status}
          />
        </Panel>

        <Panel bodyClassName="flex flex-col" className="min-h-[320px]">
          <Tabs tabs={tabs} value={shownPanel} onChange={(id) => setPanel(id as PanelId)} />
          {shownPanel === "step" && selRow && selStep && selection?.step !== null && selection?.step !== undefined ? (
            <StepPanel
              key={`${selRow.id}:${selection.step}`}
              row={selRow}
              index={selection.step}
              step={selStep}
              stepCount={selRow.steps.length}
              call={name}
              previewRows={previewRows}
              canEdit={canEdit}
              onChange={changeStep}
              onMove={moveSelectedStep}
              onRemove={removeSelectedStep}
            />
          ) : null}
          {shownPanel === "add" ? (
            <LibraryPanel
              row={selRow && selRow.canHaveSteps ? selRow : null}
              canEdit={canEdit}
              canManage={canManageLibrary}
              onAdd={addStep}
              onImport={() => setDialog({ kind: "import-module" })}
              onWritePython={writePython}
            />
          ) : null}
          {shownPanel === "field" && selRow ? (
            <FieldPanel key={selRow.id} tpl={tpl} callIndex={activeIndex} row={selRow} record={record} canEdit={canEdit} onChange={setTpl} onRemove={removeSelectedRow} />
          ) : null}
          {shownPanel === "settings" ? (
            <SettingsPanel
              tpl={tpl}
              active={activeIndex}
              canEdit={canEdit}
              problems={problems}
              sampleRowsText={dryRunRows}
              onChange={setTpl}
              onAddCall={() => setDialog({ kind: "add-call" })}
              onRenameCall={(index) => setDialog({ kind: "rename-call", index })}
              onRemoveCall={(index) => setDialog({ kind: "confirm-remove-call", index })}
            />
          ) : null}
          {shownPanel === "preview" ? (
            <div className="min-h-0 flex-1 overflow-y-auto">
              <PreviewPanel
                bare
                templateId={template.id}
                template={tpl}
                stepNames={allCalls.map(callName)}
                rows={dryRunRows}
                onRowsChange={(text) => {
                  setDryRunRows(text);
                  setRecordIdx(0);
                }}
                responses={responses}
                onResponsesChange={setResponses}
                onResult={setPreview}
              />
            </div>
          ) : null}
        </Panel>
      </div>

      <MapFieldDialog
        open={dialog.kind === "map-field"}
        call={call}
        fields={sourceFieldNames(tpl)}
        onClose={() => setDialog({ kind: "none" })}
        onSubmit={(kind, path, node) => {
          setTpl(setRowNode(tpl, activeIndex, kind, path, node));
          setSelection({ rowId: `${kind}:${kind === "body" ? JSON.stringify(path) : path[0]}`, step: null });
          setPanel(kind === "body" ? "add" : "field");
        }}
      />
      <AddFieldDialog
        open={dialog.kind === "add-call"}
        title="Add a call"
        description="A further request per record; it can read the responses of earlier calls."
        label="Call name"
        placeholder={`call${allCalls.length + 1}`}
        defaultValue={`call${allCalls.length + 1}`}
        hint="Letters, numbers, underscore. Must start with a letter or _."
        validate={(v) => (STEP_NAME_RE.test(v) ? null : "Invalid call name")}
        onClose={() => setDialog({ kind: "none" })}
        onSubmit={doAddCall}
      />
      {dialog.kind === "rename-call" ? (
        <AddFieldDialog
          open
          title="Rename call"
          label="Call name"
          defaultValue={callName(allCalls[dialog.index])}
          hint="Letters, numbers, underscore. Must start with a letter or _."
          validate={(v) => (STEP_NAME_RE.test(v) ? null : "Invalid call name")}
          submitLabel="Rename"
          onClose={() => setDialog({ kind: "none" })}
          onSubmit={(v) => doRenameCall(dialog.index, v)}
        />
      ) : null}
      {dialog.kind === "confirm-remove-call" ? (
        <ConfirmDialog
          open
          title={`Remove call “${callName(allCalls[dialog.index])}”?`}
          description="Its mapped fields and transformations are deleted from this draft."
          confirmLabel="Remove"
          danger
          onClose={() => setDialog({ kind: "none" })}
          onConfirm={() => doRemoveCall(dialog.index)}
        />
      ) : null}
      {dialog.kind === "confirm-sample" ? (
        <ConfirmDialog
          open
          title="Replace the source fields?"
          description={`Replace ${sourceFields(tpl).length} source field${sourceFields(tpl).length === 1 ? "" : "s"} with the ${dialog.sample.columns.length} columns of ${dialog.filename}? Mapped fields are kept; any that read a column the file does not have are flagged.`}
          confirmLabel="Replace"
          onClose={() => setDialog({ kind: "none" })}
          onConfirm={() => applySample(dialog.sample, dialog.filename)}
        />
      ) : null}
      {dialog.kind === "confirm-save" ? (
        <ConfirmDialog
          open
          title="Save without these destination settings?"
          description={`This version drops settings the loaded version had: ${dialog.removed.join(", ")}.${dialog.removed.some((r) => r.endsWith(": auth")) ? " Calls without auth are sent without a credential." : ""} Save anyway?`}
          confirmLabel="Save anyway"
          danger
          onClose={() => setDialog({ kind: "none" })}
          onConfirm={() => save.mutate()}
        />
      ) : null}
      <ImportModuleDialog open={dialog.kind === "import-module"} onClose={() => setDialog({ kind: "none" })} />
    </FitPage>
  );
}

export default function TemplatePage({ params }: { params: { id: string } }) {
  const { data, isLoading, error } = useQuery({
    queryKey: ["template", params.id],
    queryFn: () => apiFetch<Template>(`/rule-templates/${params.id}`)
  });
  if (isLoading) return <LoadingState label="Loading template designer" />;
  if (error) return <ErrorState error={error} />;
  if (!data) return null;
  return <Designer key={data.id} template={data} />;
}
