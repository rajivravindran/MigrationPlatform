"use client";

import { clsx } from "clsx";

import { stepKind, type PipelineStep } from "./model";

export type StepTone = "builtin" | "python" | "library" | "crypto";

/** FX for a built-in, PY for anything that runs Python, KEY for a Protect (data key) step. */
export function StepTag({ step, kind }: { step?: PipelineStep; kind?: StepTone }) {
  const k = kind ?? (step ? stepKind(step) : "builtin");
  return (
    <span
      className={clsx(
        "rounded px-1.5 py-px font-mono text-[10px] font-bold tracking-wider",
        k === "builtin" ? "bg-brand-100 text-brand-800" : k === "crypto" ? "bg-amber-200 text-amber-900" : "bg-violet-200 text-violet-900"
      )}
    >
      {k === "builtin" ? "FX" : k === "crypto" ? "KEY" : "PY"}
    </span>
  );
}

/** Chip surface for a step or a library item. */
export function stepSurface(kind: StepTone, selected = false) {
  return clsx(
    "rounded-lg border text-left",
    kind === "builtin" ? "border-brand-200 bg-brand-50" : kind === "crypto" ? "border-amber-300 bg-amber-50" : "border-violet-300 bg-violet-50",
    selected && "outline outline-2 outline-offset-1 outline-brand-500"
  );
}

export function Tabs({
  tabs,
  value,
  onChange,
  className,
  trailing
}: {
  tabs: { id: string; label: string; disabled?: boolean }[];
  value: string;
  onChange: (id: string) => void;
  className?: string;
  trailing?: React.ReactNode;
}) {
  return (
    <div role="tablist" className={clsx("flex shrink-0 items-center gap-0.5 border-b border-slate-200 px-2", className)}>
      {tabs.map((t) => (
        <button
          key={t.id}
          type="button"
          role="tab"
          aria-selected={value === t.id}
          disabled={t.disabled}
          onClick={() => onChange(t.id)}
          className={clsx(
            "-mb-px whitespace-nowrap border-b-2 px-2.5 py-2 text-[13px] disabled:opacity-40",
            value === t.id ? "border-brand-600 font-semibold text-slate-900" : "border-transparent text-slate-500 hover:text-slate-800"
          )}
        >
          {t.label}
        </button>
      ))}
      {trailing ? <div className="ml-auto flex items-center gap-2 pr-1">{trailing}</div> : null}
    </div>
  );
}

export function SectionTitle({ children, right }: { children: React.ReactNode; right?: React.ReactNode }) {
  return (
    <div className="flex items-baseline justify-between text-xs font-semibold text-slate-700">
      <span>{children}</span>
      {right ? <span className="font-normal text-slate-500">{right}</span> : null}
    </div>
  );
}

/** Label + control row used by the settings forms. */
export function Setting({ label, children, hint }: { label: string; children: React.ReactNode; hint?: string }) {
  return (
    <label className="grid grid-cols-[120px_minmax(0,1fr)] items-center gap-2 text-xs text-slate-600">
      <span className="truncate" title={label}>{label}</span>
      <span className="min-w-0">
        {children}
        {hint ? <span className="mt-0.5 block text-[11px] text-slate-500">{hint}</span> : null}
      </span>
    </label>
  );
}

export const compactInput =
  "min-h-8 w-full rounded-md border border-slate-300 bg-white px-2 py-1 font-mono text-xs text-slate-900 shadow-sm focus:border-brand-500 focus:outline-none focus:ring-2 focus:ring-brand-500/20 disabled:bg-slate-100";
