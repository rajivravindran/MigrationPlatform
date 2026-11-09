"use client";

import { clsx } from "clsx";
import { ArrowRight, Plus } from "lucide-react";
import { Fragment, useEffect, useState } from "react";

import { Pager, usePageSize } from "@/components/layout";

import { builtinFor } from "./builtins";
import {
  cryptoPlaceholder,
  display,
  missingSourceFields,
  sampleInput,
  stepKind,
  stepName,
  stepValues,
  traceFor,
  valueAt,
  type FieldRow,
  type PreviewRow,
  type TemplateJson
} from "./model";
import { StepTag, stepSurface } from "./ui";

export type Selection = { rowId: string; step: number | null } | null;

type Props = {
  tpl: TemplateJson;
  call: string;
  rows: FieldRow[];
  /** The sample record shown in the source and destination cards. */
  record?: Record<string, unknown>;
  /** The preview of that record, when one ran. */
  previewRow?: PreviewRow;
  selection: Selection;
  canEdit: boolean;
  onSelectRow: (row: FieldRow) => void;
  onSelectStep: (row: FieldRow, index: number) => void;
  onAddStep: (row: FieldRow) => void;
  onMapField: () => void;
  status: React.ReactNode;
};

/** Height of one field row; rows are paged to fit the panel (DEF-010). */
const ROW_H = 60;

const builtinName = (fn: string) => builtinFor(fn)?.name;

export function inputLabel(row: FieldRow): string {
  switch (row.input.kind) {
    case "field":
      return row.input.fields.join(", ") || "—";
    case "response":
      return `${row.input.step} → ${row.input.path}`;
    case "literal":
      return "fixed value";
    case "python":
      return "$py expression";
    case "lookup": {
      const key = row.input.key.map((p) => ("field" in p ? p.field : `"${p.literal}"`)).join(" | ");
      const what = row.input.field === "receipt" ? ` ${row.input.path ?? ""}`.trimEnd() : " id";
      return `${row.input.entity || "parent"} by ${key || "—"} →${what}`;
    }
    case "none":
      return "—";
  }
}

/**
 * The field pipelines of one call: for every destination value, where it
 * comes from, each transformation with the value after it, and what is sent.
 */
export function PipelineRows({ tpl, call, rows, record, previewRow, selection, canEdit, onSelectRow, onSelectStep, onAddStep, onMapField, status }: Props) {
  const { ref, size } = usePageSize(ROW_H, 8);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(rows.length / size));
  const current = Math.min(page, pages);

  // Keep the selected row on screen when it moves to another page.
  const selectedIndex = rows.findIndex((r) => r.id === selection?.rowId);
  useEffect(() => {
    if (selectedIndex < 0) return;
    const wanted = Math.floor(selectedIndex / size) + 1;
    setPage((p) => (p === wanted ? p : wanted));
  }, [selectedIndex, size]);
  useEffect(() => setPage(1), [call]);

  const stepPreview = previewRow?.steps.find((s) => s.step === call);
  const visible = rows.slice((current - 1) * size, current * size);

  return (
    <>
      <div className="grid shrink-0 grid-cols-[140px_minmax(0,1fr)_150px] min-[1400px]:grid-cols-[170px_minmax(0,1fr)_190px] gap-3 border-b border-slate-200 bg-slate-50 px-4 py-1.5 text-xs text-slate-500">
        <span>From the file</span>
        <span>Transformations, in order · value after each step</span>
        <span>Sent as</span>
      </div>
      <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
        {rows.length === 0 ? (
          <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center text-sm text-slate-500">
            <span>No fields are mapped for this call yet.</span>
            {canEdit ? (
              <button type="button" onClick={onMapField} className="rounded-md border border-dashed border-slate-400 bg-white px-3 py-1.5 text-sm text-slate-700 hover:bg-slate-50">
                <Plus className="mr-1 inline h-3.5 w-3.5" aria-hidden /> Map a field
              </button>
            ) : null}
          </div>
        ) : null}
        {visible.map((row) => {
          const selected = selection?.rowId === row.id;
          const trace = traceFor(previewRow, call, row.path);
          const sample = sampleInput(row, record);
          const missing = missingSourceFields(tpl, row);
          const rowError = stepPreview?.errors?.find((e) => e.location === row.label)?.error;
          const final =
            row.kind === "body"
              ? stepPreview?.payload
                ? valueAt(stepPreview.payload, row.path)
                : row.steps.length
                  ? undefined
                  : sample
              : sample;
          return (
            <div
              key={row.id}
              style={{ height: ROW_H }}
              className={clsx("grid grid-cols-[140px_minmax(0,1fr)_150px] min-[1400px]:grid-cols-[170px_minmax(0,1fr)_190px] items-center gap-3 border-b border-slate-100 px-4", selected && "bg-brand-50/50")}
            >
              <button
                type="button"
                onClick={() => onSelectRow(row)}
                title={missing.length ? `Not in the source: ${missing.join(", ")}` : inputLabel(row)}
                className={clsx(
                  "min-w-0 rounded-lg border px-2 py-1 text-left",
                  missing.length ? "border-rose-300 bg-rose-50" : "border-slate-200 bg-slate-50 hover:bg-slate-100",
                  selected && selection?.step === null && "outline outline-2 outline-offset-1 outline-brand-500"
                )}
              >
                <span className={clsx("block truncate font-mono text-xs font-semibold", missing.length ? "text-rose-800" : "text-slate-900")}>{inputLabel(row)}</span>
                <span className="block truncate text-xs text-slate-500">{display(sample)}</span>
              </button>
              <div className="flex min-w-0 items-center gap-1 overflow-x-auto overflow-y-hidden py-1 [scrollbar-width:thin] min-[1400px]:gap-1.5">
                {row.steps.map((s, j) => {
                  const v = stepValues(trace, j);
                  const kind = stepKind(s);
                  // Crypto never runs in a preview: show what records will show.
                  const shown = s.$crypto ? cryptoPlaceholder(s.$crypto) : null;
                  return (
                    <Fragment key={j}>
                      <ArrowRight className="h-3.5 w-3.5 shrink-0 text-slate-400" aria-hidden />
                      <button
                        type="button"
                        onClick={() => (row.kind === "body" ? onSelectStep(row, j) : onSelectRow(row))}
                        className={clsx(stepSurface(kind, selected && selection?.step === j), "w-[126px] shrink-0 px-2 py-1 min-[1400px]:w-[150px]")}
                      >
                        <span className="flex items-center gap-1.5 text-xs font-semibold text-slate-900">
                          <StepTag kind={kind} />
                          <span className="truncate">{stepName(s, builtinName)}</span>
                        </span>
                        {shown ? (
                          <span className="block truncate font-mono text-[11px] text-amber-800" title="Runs only when the job sends the call">
                            {shown}
                          </span>
                        ) : (
                          <span
                            className={clsx("block truncate font-mono text-[11px]", v.error ? "text-rose-700" : v.ran ? "text-emerald-700" : "text-slate-400")}
                            title={v.error ? v.error : v.ran ? display(v.after) : undefined}
                          >
                            {v.error ? `error: ${v.error}` : v.ran ? display(v.after) : trace?.error ? "not run" : "…"}
                          </span>
                        )}
                      </button>
                    </Fragment>
                  );
                })}
                {row.canHaveSteps && canEdit ? (
                  <>
                    <ArrowRight className="h-3.5 w-3.5 shrink-0 text-slate-400" aria-hidden />
                    <button
                      type="button"
                      aria-label={`Add a transformation to ${row.label}`}
                      onClick={() => onAddStep(row)}
                      title="Add a transformation"
                      className="shrink-0 whitespace-nowrap rounded-lg border border-dashed border-slate-400 bg-white px-2 py-1.5 text-xs text-slate-600 hover:bg-slate-50 min-[1400px]:px-2.5"
                    >
                      +<span className="hidden min-[1400px]:inline"> Step</span>
                    </button>
                  </>
                ) : null}
              </div>
              <button
                type="button"
                onClick={() => onSelectRow(row)}
                title={rowError ?? row.label}
                className={clsx(
                  "min-w-0 rounded-lg border px-2 py-1 text-left",
                  rowError ? "border-rose-300 bg-rose-50" : "border-brand-200 bg-brand-50",
                  selected && selection?.step === null && "outline outline-2 outline-offset-1 outline-brand-500"
                )}
              >
                <span className="block truncate font-mono text-xs font-semibold text-brand-800">{row.label}</span>
                <span className={clsx("block truncate text-xs", rowError ? "text-rose-700" : "text-slate-900")}>{rowError ? `error: ${rowError}` : display(final)}</span>
              </button>
            </div>
          );
        })}
      </div>
      {rows.length > size ? <Pager page={current} pageSize={size} total={rows.length} onPage={setPage} /> : null}
      <div className="flex shrink-0 items-center gap-3 border-t border-slate-200 px-4 py-2 text-xs text-slate-600">
        {canEdit ? (
          <button type="button" onClick={onMapField} className="rounded-md border border-dashed border-slate-400 bg-white px-2.5 py-1.5 text-[13px] text-slate-700 hover:bg-slate-50">
            + Map a field
          </button>
        ) : null}
        <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm border border-brand-200 bg-brand-50" aria-hidden />Built-in</span>
        <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm border border-violet-300 bg-violet-50" aria-hidden />Python</span>
        <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm border border-amber-300 bg-amber-50" aria-hidden />Protect</span>
        <span className="ml-auto min-w-0 truncate text-right">{status}</span>
      </div>
    </>
  );
}
