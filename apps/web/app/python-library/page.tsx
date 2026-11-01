"use client";

import { clsx } from "clsx";
import { FileUp } from "lucide-react";
import Link from "next/link";
import { useMemo, useState } from "react";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { ImportModuleDialog } from "@/components/mapper/ImportModuleDialog";
import { formatDefault, useModule, useModuleSource, useModules, type ModuleSummary } from "@/components/mapper/library";
import { SectionTitle, Tabs } from "@/components/mapper/ui";
import { Button, EmptyState, ErrorState, LoadingState, PageHeader, formatDateTime } from "@/components/ui";
import { useCan } from "@/lib/can";

const ROW_H = 44;

type DetailTab = "functions" | "versions" | "used" | "source";

/**
 * Python library (DEF-006): the organization's imported .py modules, their
 * immutable versions, the step functions each offers and the templates that
 * use them.
 */
export default function PythonLibraryPage() {
  const canManage = useCan("manage_python_library");
  const [q, setQ] = useState("");
  const [page, setPage] = useState(1);
  const [selected, setSelected] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);
  const modules = useModules({ q: q.trim() || undefined, limit: 200 });
  const { ref, size } = usePageSize(ROW_H, 10);

  const items = modules.data?.items ?? [];
  const pages = Math.max(1, Math.ceil(items.length / size));
  const current = Math.min(page, pages);
  const visible = items.slice((current - 1) * size, current * size);
  const chosen = items.find((m) => m.name === selected) ?? items[0];

  return (
    <FitPage
      header={
        <PageHeader
          title="Python library"
          description="Plug-and-play transformations: import a .py file and each function f(value, row, …) becomes a step for any field in any template. Versions never change once stored."
          actions={
            canManage ? (
              <Button onClick={() => setImporting(true)}>
                <FileUp className="h-3.5 w-3.5" aria-hidden /> Import .py file
              </Button>
            ) : null
          }
        />
      }
    >
      {modules.isLoading ? <LoadingState label="Loading the library" /> : null}
      {modules.error ? <ErrorState error={modules.error} retry={() => modules.refetch()} /> : null}
      {modules.data && items.length === 0 && !q ? (
        <EmptyState
          title="No Python modules yet"
          hint="Import a .py file. Allowed imports: re, datetime, math, decimal, json, string. Functions take value and row; their other parameters become settings in the designer."
          action={canManage ? <Button onClick={() => setImporting(true)}>Import .py file</Button> : undefined}
        />
      ) : null}
      {modules.data && (items.length > 0 || q) ? (
        <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-[minmax(0,1fr)_440px]">
          <Panel
            title="Modules"
            bodyClassName="flex flex-col"
            actions={
              <input
                type="search"
                aria-label="Search modules and functions"
                placeholder="Search name or function"
                value={q}
                onChange={(e) => {
                  setQ(e.target.value);
                  setPage(1);
                }}
                className="min-h-8 w-56 rounded-md border border-slate-300 bg-white px-2.5 text-xs shadow-sm focus:border-brand-500 focus:outline-none"
              />
            }
          >
            <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
              <table className="w-full text-sm">
                <thead className="bg-slate-50 text-xs text-slate-500">
                  <tr>
                    <th className="px-3 py-2 text-left font-medium">Module</th>
                    <th className="px-3 py-2 text-left font-medium">Latest</th>
                    <th className="px-3 py-2 text-left font-medium">Steps</th>
                    <th className="px-3 py-2 text-left font-medium">Used by</th>
                    <th className="px-3 py-2 text-left font-medium">Updated</th>
                  </tr>
                </thead>
                <tbody>
                  {visible.map((m) => (
                    <tr
                      key={m.name}
                      style={{ height: ROW_H }}
                      onClick={() => setSelected(m.name)}
                      className={clsx("cursor-pointer border-t border-slate-100", chosen?.name === m.name ? "bg-brand-50" : "hover:bg-slate-50")}
                    >
                      <td className="px-3 font-mono text-xs font-semibold text-slate-900">{m.name}</td>
                      <td className="px-3 text-xs text-slate-700">v{m.latest_version ?? "—"} <span className="text-slate-400">· {m.version_count}</span></td>
                      <td className="max-w-[260px] truncate px-3 font-mono text-xs text-slate-600" title={m.functions.map((f) => f.name).join(", ")}>{m.functions.map((f) => f.name).join(", ") || "—"}</td>
                      <td className="px-3 text-xs text-slate-700">{m.used_by_count} template{m.used_by_count === 1 ? "" : "s"}</td>
                      <td className="px-3 text-xs text-slate-500">{formatDateTime(m.latest_created_at ?? m.updated_at)}</td>
                    </tr>
                  ))}
                  {visible.length === 0 ? (
                    <tr>
                      <td colSpan={5} className="px-3 py-6 text-center text-sm text-slate-500">Nothing matches “{q}”.</td>
                    </tr>
                  ) : null}
                </tbody>
              </table>
            </div>
            {items.length > size ? <Pager page={current} pageSize={size} total={items.length} onPage={setPage} /> : null}
          </Panel>
          <Panel bodyClassName="flex flex-col">{chosen ? <ModuleDetail key={chosen.name} summary={chosen} /> : <div className="p-4 text-sm text-slate-500">Select a module.</div>}</Panel>
        </div>
      ) : null}
      <ImportModuleDialog open={importing} onClose={() => setImporting(false)} onImported={(m) => setSelected(m.name)} />
    </FitPage>
  );
}

function ModuleDetail({ summary }: { summary: ModuleSummary }) {
  const detail = useModule(summary.name);
  const [tab, setTab] = useState<DetailTab>("functions");
  const [version, setVersion] = useState<string | null>(null);
  const versions = detail.data?.versions ?? [];
  const chosenVersion = version ?? detail.data?.latest_version ?? summary.latest_version ?? null;
  const v = versions.find((x) => x.version === chosenVersion);
  const source = useModuleSource(summary.name, chosenVersion);
  const usedBy = useMemo(() => detail.data?.used_by ?? summary.used_by, [detail.data, summary.used_by]);

  return (
    <>
      <div className="flex shrink-0 items-center gap-2 border-b border-slate-200 px-4 py-2.5">
        <span className="font-mono text-[15px] font-semibold text-slate-900">{summary.name}</span>
        <label className="ml-auto flex items-center gap-1.5 text-xs text-slate-600">
          Version
          <select className="min-h-7 rounded-md border border-slate-300 bg-white px-1.5 text-xs" value={chosenVersion ?? ""} onChange={(e) => setVersion(e.target.value)}>
            {versions.map((x) => (
              <option key={x.version} value={x.version}>{x.version}</option>
            ))}
          </select>
        </label>
      </div>
      <Tabs
        tabs={[
          { id: "functions", label: "Steps" },
          { id: "versions", label: `Versions (${versions.length})` },
          { id: "used", label: `Used by (${usedBy.length})` },
          { id: "source", label: "Source" }
        ]}
        value={tab}
        onChange={(id) => setTab(id as DetailTab)}
      />
      <div className="min-h-0 flex-1 overflow-y-auto p-4 text-sm">
        {detail.isLoading ? <LoadingState label="Loading module" /> : null}
        {tab === "functions" ? (
          <div className="flex flex-col gap-3">
            {(v?.functions ?? summary.functions).map((f) => (
              <div key={f.name} className="rounded-lg border border-violet-300 bg-violet-50 px-3 py-2">
                <div className="font-mono text-[13px] font-semibold text-slate-900">
                  {f.name}(value, row{f.params.map((p) => `, ${p.name}${p.default !== null && p.default !== undefined ? `=${formatDefault(p.default)}` : ""}`).join("")})
                </div>
                {f.doc ? <p className="mt-1 whitespace-pre-line text-xs text-slate-700">{f.doc}</p> : <p className="mt-1 text-xs text-slate-500">No docstring.</p>}
                {f.params.length ? (
                  <p className="mt-1 text-xs text-slate-600">
                    Settings: {f.params.map((p) => p.name).join(", ")}
                  </p>
                ) : null}
              </div>
            ))}
            {v && v.functions.length === 0 ? <p className="text-xs text-slate-500">This version has no step functions.</p> : null}
            {v?.imports.length ? <p className="text-xs text-slate-500">Imports: {v.imports.join(", ")}</p> : null}
          </div>
        ) : null}
        {tab === "versions" ? (
          <table className="w-full text-xs">
            <thead className="text-slate-500">
              <tr>
                <th className="py-1 text-left font-medium">Version</th>
                <th className="py-1 text-left font-medium">Steps</th>
                <th className="py-1 text-left font-medium">Imported</th>
                <th className="py-1 text-left font-medium">By</th>
              </tr>
            </thead>
            <tbody>
              {versions.map((x) => (
                <tr key={x.version} className={clsx("cursor-pointer border-t border-slate-100", x.version === chosenVersion && "bg-brand-50")} onClick={() => setVersion(x.version)}>
                  <td className="py-1.5 font-mono font-semibold text-slate-900">{x.version}</td>
                  <td className="py-1.5 font-mono text-slate-700">{x.functions.map((f) => f.name).join(", ")}</td>
                  <td className="py-1.5 text-slate-600">{formatDateTime(x.created_at)}{x.release_id ? ` · release #${x.release_id}` : ""}</td>
                  <td className="py-1.5 text-slate-600">{x.created_by_email ?? "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
        {tab === "used" ? (
          <div className="flex flex-col gap-2">
            {usedBy.length === 0 ? <p className="text-xs text-slate-500">No template uses this module yet. Add one of its steps to a field in the designer.</p> : null}
            {usedBy.map((u) => (
              <div key={`${u.template_id}`} className="flex items-center gap-2 rounded-md border border-slate-200 px-3 py-2 text-xs">
                <Link href={`/templates/${u.template_id}`} className="font-medium text-brand-700 hover:underline">{u.template_name}</Link>
                <span className="text-slate-500">v{u.template_version}{u.published ? " · published" : " · draft"}</span>
                <span className="ml-auto font-mono text-slate-600">{u.functions.join(", ")} · v{u.module_versions.join(", v")}</span>
              </div>
            ))}
          </div>
        ) : null}
        {tab === "source" ? (
          <div className="flex flex-col gap-2">
            <SectionTitle right={source.data ? `sha256 ${source.data.sha256.slice(0, 12)}…` : undefined}>{summary.name}@{chosenVersion}</SectionTitle>
            <pre className="overflow-auto rounded-lg bg-slate-900 p-3 font-mono text-[11px] leading-relaxed text-slate-100">{source.data?.source ?? (source.isLoading ? "Loading…" : "Source unavailable.")}</pre>
          </div>
        ) : null}
      </div>
    </>
  );
}
