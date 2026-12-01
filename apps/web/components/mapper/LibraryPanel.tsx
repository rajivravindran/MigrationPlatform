"use client";

import { clsx } from "clsx";
import { useMemo, useState } from "react";

import { BUILTINS, defaultArgs } from "./builtins";
import { useDataKeys } from "./keys";
import { useModules, type LibFunction, type ModuleSummary } from "./library";
import { CRYPTO_OPS, type CryptoOp, type FieldRow, type PipelineStep } from "./model";
import { SectionTitle, stepSurface } from "./ui";

type Props = {
  /** The field a step is being added to; null until a row's + Step is chosen. */
  row: FieldRow | null;
  /** Where the step goes when added on a link (Links view), e.g. "between Trim and Lowercase". */
  where?: string;
  canEdit: boolean;
  canManage: boolean;
  onAdd: (step: PipelineStep) => void;
  onImport: () => void;
  onWritePython: () => void;
};

function libraryStep(m: ModuleSummary, f: LibFunction): PipelineStep {
  const step: PipelineStep = { lib: { module: m.name, version: m.latest_version ?? "1", function: f.name } };
  const args = Object.fromEntries(f.params.filter((p) => p.default !== null && p.default !== undefined).map((p) => [p.name, p.default]));
  if (Object.keys(args).length) step.args = args;
  return step;
}

function firstLine(doc: string): string {
  return doc.split("\n")[0]?.trim() ?? "";
}

/** Add a transformation: the organization's Python library and the built-ins. */
export function LibraryPanel({ row, where, canEdit, canManage, onAdd, onImport, onWritePython }: Props) {
  const [q, setQ] = useState("");
  const modules = useModules({ limit: 200 });
  const keys = useDataKeys();
  const firstKey = keys.data?.items[0]?.name ?? "";
  const needle = q.trim().toLowerCase();
  const matches = (...texts: (string | undefined)[]) => !needle || texts.some((t) => t?.toLowerCase().includes(needle));
  const ready = !!row && canEdit;

  const groups = useMemo(() => {
    const out: { key: string; title: string; meta: string; items: { name: string; hint: string; kind: "builtin" | "library" | "crypto"; step: PipelineStep }[] }[] = [];
    // Protect (data keys, BL-005): always the last step of a field.
    const protect = CRYPTO_OPS.filter((o) => matches(o.name, o.hint, "protect encrypt decrypt token key pii")).map((o) => {
      const spec: { op: CryptoOp; keyRef: string; alg?: "aes-gcm"; format?: "token" } = { op: o.op, keyRef: firstKey };
      if (o.op === "encrypt" || o.op === "decrypt") spec.alg = "aes-gcm";
      if (o.op === "tokenize") spec.format = "token";
      return { name: o.name, hint: o.hint, kind: "crypto" as const, step: { $crypto: spec } };
    });
    if (protect.length) {
      out.push({ key: "protect", title: "Protect · data keys", meta: keys.data?.items.length ? "runs only when sent" : "create a key in Settings → Data keys", items: protect });
    }
    for (const m of modules.data?.items ?? []) {
      const items = m.functions
        .filter((f) => matches(f.name, f.doc, m.name))
        .map((f) => ({ name: f.name, hint: firstLine(f.doc) || f.params.map((p) => p.name).join(", ") || "no settings", kind: "library" as const, step: libraryStep(m, f) }));
      if (items.length) {
        out.push({
          key: m.name,
          title: `Python · ${m.name}`,
          meta: `v${m.latest_version ?? "?"} · ${m.used_by_count ? `used in ${m.used_by_count} template${m.used_by_count === 1 ? "" : "s"}` : "not used yet"}`,
          items
        });
      }
    }
    const builtins = BUILTINS.filter((b) => matches(b.name, b.hint, b.about, b.keywords, b.fn)).map((b) => {
      const step: PipelineStep = { fn: b.fn };
      const args = defaultArgs(b);
      if (args) step.args = args;
      return { name: b.name, hint: b.hint, kind: "builtin" as const, step };
    });
    if (builtins.length) out.push({ key: "builtin", title: "Built-in", meta: "no code needed", items: builtins });
    return out;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [modules.data, needle, firstKey, keys.data]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto p-4">
      <p className="text-[12.5px] text-slate-600">
        {row ? (
          <>
            Adding a step to <strong className="font-mono text-slate-900">{row.label}</strong>
            {where ? <> {where}</> : null}. Click one to add it.
          </>
        ) : (
          "Choose + Step on a field first, then click a transformation."
        )}
      </p>
      <input
        type="search"
        aria-label="Search transformations"
        placeholder="Search: phone, date, upper…"
        value={q}
        onChange={(e) => setQ(e.target.value)}
        className="min-h-9 rounded-md border border-slate-300 bg-white px-2.5 text-[13px] shadow-sm focus:border-brand-500 focus:outline-none focus:ring-2 focus:ring-brand-500/20"
      />
      {canEdit ? (
        <div className="flex gap-2">
          <button
            type="button"
            disabled={!canManage}
            title={canManage ? "Each function of the file becomes a reusable step" : "Only editors and administrators import modules"}
            onClick={onImport}
            className="flex-1 rounded-md border border-violet-500 bg-violet-50 px-2.5 py-2 text-[13px] font-semibold text-violet-900 hover:bg-violet-100 disabled:opacity-50"
          >
            Import .py file
          </button>
          <button
            type="button"
            disabled={!ready}
            onClick={onWritePython}
            className="flex-1 rounded-md border border-slate-300 bg-white px-2.5 py-2 text-[13px] text-slate-800 hover:bg-slate-50 disabled:opacity-50"
          >
            Write Python here
          </button>
        </div>
      ) : null}
      {modules.isError ? <p className="text-xs text-rose-700">The Python library could not be loaded.</p> : null}
      {groups.map((g) => (
        <div key={g.key}>
          <SectionTitle right={g.meta}>{g.title}</SectionTitle>
          <div className="mt-1 grid grid-cols-2 gap-1.5">
            {g.items.map((it) => (
              <button
                key={it.name}
                type="button"
                disabled={!ready}
                onClick={() => onAdd(it.step)}
                className={clsx(stepSurface(it.kind), "min-w-0 px-2 py-1.5 hover:brightness-95 disabled:cursor-not-allowed disabled:opacity-60")}
              >
                <span className="block truncate text-[12.5px] font-semibold text-slate-900">{it.name}</span>
                <span className="block truncate text-[11.5px] text-slate-500">{it.hint}</span>
              </button>
            ))}
          </div>
        </div>
      ))}
      {groups.length === 0 && !modules.isLoading ? <p className="text-xs text-slate-500">Nothing matches “{q}”.</p> : null}
      {modules.data && modules.data.items.length === 0 && !needle ? (
        <p className="text-xs text-slate-500">No Python modules yet. Import a .py file: each function <code>f(value, row, …)</code> becomes a step, and its other parameters become settings.</p>
      ) : null}
    </div>
  );
}
