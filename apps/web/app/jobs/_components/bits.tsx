"use client";

import { clsx } from "clsx";
import { Search, X } from "lucide-react";
import * as React from "react";

import { Chip, type ChipTone } from "@/components/ops";

/** Filter chip with a count ("Failed 37"). */
export function FilterChip({ active, label, count, onClick, tone }: { active: boolean; label: string; count?: number | null; onClick: () => void; tone?: "fail" | "warn" }) {
  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={onClick}
      className={clsx(
        "inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[13px]",
        active ? "border-brand-500 bg-brand-50 font-semibold text-brand-700" : "border-slate-200 bg-white text-slate-600 hover:border-slate-300 hover:text-slate-900"
      )}
    >
      {label}
      {count !== undefined && count !== null ? (
        <span className={clsx("tnum", !active && tone === "fail" && count > 0 && "text-rose-700", !active && tone === "warn" && count > 0 && "text-amber-700")}>{count.toLocaleString()}</span>
      ) : null}
    </button>
  );
}

/** Debounced search box; calls onChange 300 ms after typing stops. */
export function SearchBox({ value, onChange, placeholder, label, className }: { value: string; onChange: (v: string) => void; placeholder: string; label: string; className?: string }) {
  const [draft, setDraft] = React.useState(value);
  React.useEffect(() => setDraft(value), [value]);
  React.useEffect(() => {
    if (draft === value) return;
    const t = window.setTimeout(() => onChange(draft), 300);
    return () => window.clearTimeout(t);
  }, [draft, value, onChange]);
  return (
    <label className={clsx("flex items-center gap-1.5 rounded-md border border-slate-300 bg-white px-2 py-1 text-[13px] focus-within:border-brand-500", className)}>
      <Search className="h-3.5 w-3.5 shrink-0 text-slate-500" aria-hidden />
      <input
        type="search"
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        placeholder={placeholder}
        aria-label={label}
        className="w-full min-w-0 bg-transparent text-slate-900 placeholder:text-slate-500 focus:outline-none"
      />
    </label>
  );
}

/** A progress bar: succeeded share in brand, failed share in rose. */
export function ProgressBar({ pct, failedPct = 0, className, size = "sm" }: { pct: number | null; failedPct?: number; className?: string; size?: "sm" | "lg" }) {
  return (
    <div
      className={clsx("flex overflow-hidden rounded-full bg-slate-200", size === "lg" ? "h-2.5" : "h-2", className)}
      role="progressbar"
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={pct === null ? undefined : Math.round(pct)}
    >
      {pct === null ? (
        <div className="h-full w-1/3 animate-pulse bg-brand-300" />
      ) : (
        <>
          <div className="h-full bg-brand-600" style={{ width: `${Math.max(0, pct - failedPct)}%` }} />
          {failedPct > 0 ? <div className="h-full bg-rose-500" style={{ width: `${Math.max(0.3, failedPct)}%` }} /> : null}
        </>
      )}
    </div>
  );
}

const JOB_STATUS: Record<string, { label: string; tone: ChipTone }> = {
  pending: { label: "Starting", tone: "neutral" },
  running: { label: "Running", tone: "info" },
  paused: { label: "Paused", tone: "warn" },
  succeeded: { label: "Succeeded", tone: "ok" },
  failed: { label: "Failed", tone: "fail" },
  cancelled: { label: "Cancelled", tone: "neutral" },
  queued: { label: "Queued", tone: "neutral" }
};

/** The status to show: a job waiting in the admission queue shows "Queued". */
export function displayStatus(job: { status: string; queue_state?: string | null; queued?: boolean }): string {
  const active = job.status === "pending" || job.status === "running" || job.status === "paused";
  return active && (job.queued || job.queue_state === "queued") ? "queued" : job.status;
}

const BAND_STYLE: Record<string, string> = {
  P0: "border-brand-300 bg-brand-50 text-brand-700",
  P1: "border-slate-300 bg-slate-50 text-slate-700",
  P2: "border-slate-200 bg-white text-slate-500"
};

/** Intake priority band (BL-007). The label carries the meaning; colour only supports it. */
export function PriorityBadge({ band, title }: { band?: string | null; title?: string }) {
  const b = band ?? "P1";
  return (
    <span className={clsx("inline-flex shrink-0 items-center rounded border px-1.5 text-[11px] font-semibold leading-[18px]", BAND_STYLE[b] ?? BAND_STYLE.P1)} title={title} data-testid="priority-badge">
      {b}
    </span>
  );
}

export function JobStatusChip({ status, suffix }: { status: string; suffix?: string }) {
  const s = JOB_STATUS[status] ?? { label: status, tone: "neutral" as const };
  return (
    <Chip tone={s.tone}>
      {s.label}
      {suffix ? <span className="font-normal"> · {suffix}</span> : null}
    </Chip>
  );
}

/** Modal dialog shell: fixed overlay, the dialog itself scrolls if it must. */
export function Dialog({ title, onClose, children, footer, width = "max-w-2xl", labelledBy }: { title: React.ReactNode; onClose: () => void; children: React.ReactNode; footer?: React.ReactNode; width?: string; labelledBy?: string }) {
  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  const id = React.useId();
  return (
    <div className="fixed inset-0 z-50 grid place-items-center bg-black/40 p-4" onMouseDown={onClose}>
      <div
        role="dialog"
        aria-modal
        aria-labelledby={labelledBy ?? id}
        className={clsx("flex max-h-[calc(100dvh-2rem)] w-full flex-col overflow-hidden rounded-xl border border-slate-200 bg-white shadow-xl", width)}
        onMouseDown={(e) => e.stopPropagation()}
      >
        <div className="flex shrink-0 items-center gap-3 border-b border-slate-200 px-5 py-3">
          <h2 id={labelledBy ?? id} className="text-[17px] font-semibold text-slate-950">{title}</h2>
          <button type="button" onClick={onClose} aria-label="Close" className="ml-auto rounded p-1 text-slate-500 hover:bg-slate-100 hover:text-slate-900">
            <X className="h-4 w-4" />
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">{children}</div>
        {footer ? <div className="flex shrink-0 flex-wrap items-center gap-3 border-t border-slate-200 bg-slate-50 px-5 py-3">{footer}</div> : null}
      </div>
    </div>
  );
}

/** A side panel over the right of the page (row inspector). */
export function Drawer({ title, onClose, children, actions }: { title: React.ReactNode; onClose: () => void; children: React.ReactNode; actions?: React.ReactNode }) {
  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="fixed inset-0 z-40 flex justify-end bg-black/30" onMouseDown={onClose}>
      <aside
        role="dialog"
        aria-modal
        aria-label={typeof title === "string" ? title : "Details"}
        className="flex h-full w-full max-w-3xl flex-col border-l border-slate-200 bg-white shadow-xl"
        onMouseDown={(e) => e.stopPropagation()}
      >
        <div className="flex shrink-0 items-center gap-3 border-b border-slate-200 px-5 py-3">
          <h2 className="min-w-0 truncate text-[16px] font-semibold text-slate-950">{title}</h2>
          <div className="ml-auto flex items-center gap-2">
            {actions}
            <button type="button" onClick={onClose} aria-label="Close" className="rounded p-1 text-slate-500 hover:bg-slate-100 hover:text-slate-900">
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto">{children}</div>
      </aside>
    </div>
  );
}

/** Colour of the n-th job sharing a destination (palette tokens only). */
export const SHARE_COLORS = ["bg-brand-600", "bg-sky-500", "bg-indigo-400", "bg-violet-400", "bg-emerald-500", "bg-amber-500"];

export function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
