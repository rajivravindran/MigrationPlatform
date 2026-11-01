"use client";

import { useQuery } from "@tanstack/react-query";
import { Play, Search } from "lucide-react";
import Link from "next/link";
import { useState } from "react";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Button, EmptyState, ErrorState, LoadingState, PageHeader, StatusBadge, formatDateTime, pageOf } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

type TemplateRow = {
  id: number;
  template_key: string;
  name: string;
  version: number;
  published: boolean;
  created_at: string;
};

export default function TemplatesPage() {
  const canEdit = useCan("edit_template");
  const canRun = useCan("start_job");
  const { data, isLoading, error, refetch } = useQuery({
    queryKey: ["templates"],
    queryFn: () => apiFetch<{ items: TemplateRow[] }>("/rule-templates")
  });
  const [q, setQ] = useState("");
  const [page, setPage] = useState(1);
  const { ref, size: fit } = usePageSize(49, 10);
  const size = Math.max(3, fit - 1);
  const needle = q.trim().toLowerCase();
  const items = (data?.items ?? []).filter((t) => !needle || `${t.name} ${t.template_key}`.toLowerCase().includes(needle));
  const pages = Math.max(1, Math.ceil(items.length / size));
  const current = Math.min(page, pages);
  const newButton = canEdit ? <Link href="/templates/new"><Button>New template</Button></Link> : null;

  return (
    <FitPage header={<PageHeader title="Templates" description="Design, validate and publish versioned mappings from source rows to destination API calls." actions={newButton} />}>
      {error ? <ErrorState error={error} retry={() => refetch()} /> : null}
      {data && data.items.length === 0 ? (
        <EmptyState title="No templates yet" hint="Create your first template to define how incoming rows map to an API payload." action={newButton} />
      ) : (
        <Panel
          className="flex-1"
          bodyClassName="flex flex-col"
          title={`${items.length} template${items.length === 1 ? "" : "s"}`}
          actions={
            <label className="flex w-[260px] items-center gap-2 rounded-md bg-slate-50 px-2.5 py-1.5 text-sm ring-1 ring-slate-300 focus-within:ring-brand-400">
              <Search className="h-4 w-4 text-slate-500" aria-hidden />
              <input value={q} onChange={(e) => { setQ(e.target.value); setPage(1); }} placeholder="Name or key" className="w-full bg-transparent text-slate-900 placeholder:text-slate-500 focus:outline-none" aria-label="Search templates" />
            </label>
          }
        >
          <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
            {isLoading ? <LoadingState label="Loading templates" /> : (
              <table className="w-full table-fixed text-sm">
                <caption className="sr-only">Migration templates</caption>
                <thead className="bg-slate-50 text-left text-slate-600">
                  <tr className="h-[37px]">
                    <th className="px-4">Name</th>
                    <th className="w-[22%] px-4">Key</th>
                    <th className="w-[9%] px-4">Version</th>
                    <th className="w-[12%] px-4">Status</th>
                    <th className="w-[18%] px-4">Created</th>
                    {canRun ? <th className="w-[11%] px-4 text-right"><span className="sr-only">Run</span></th> : null}
                  </tr>
                </thead>
                <tbody>
                  {pageOf(items, current, size).map((t) => (
                    <tr key={t.id} className="h-[49px] border-t border-slate-100 hover:bg-slate-50">
                      <td className="truncate px-4 font-medium"><Link className="text-brand-700 hover:underline" href={`/templates/${t.id}`}>{t.name}</Link></td>
                      <td className="truncate px-4 font-mono text-xs text-slate-600">{t.template_key}</td>
                      <td className="px-4">v{t.version}</td>
                      <td className="px-4"><StatusBadge status={t.published ? "published" : "draft"} /></td>
                      <td className="truncate px-4 text-slate-500">{formatDateTime(t.created_at)}</td>
                      {canRun ? (
                        <td className="px-4 text-right">
                          {t.published ? (
                            <Link href={`/jobs?upload=1&template=${t.id}`} title="Upload a file to run with this template">
                              <Button size="sm" variant="secondary"><Play className="h-3.5 w-3.5" aria-hidden /> Run</Button>
                            </Link>
                          ) : null}
                        </td>
                      ) : null}
                    </tr>
                  ))}
                  {items.length === 0 && data ? (
                    <tr><td colSpan={6} className="px-4 py-8 text-center text-slate-500">No template matches that search.</td></tr>
                  ) : null}
                </tbody>
              </table>
            )}
          </div>
          {items.length > size ? <Pager page={current} pageSize={size} total={items.length} onPage={setPage} /> : null}
        </Panel>
      )}
    </FitPage>
  );
}
