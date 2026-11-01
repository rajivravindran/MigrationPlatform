"use client";

import { keepPreviousData, useQueries, useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import Link from "next/link";
import { useEffect, useState } from "react";

import { FitPage, Panel, usePageSize } from "@/components/layout";
import { Button, CursorPager, EmptyState, ErrorState, LoadingState, PageHeader, StatusBadge, formatDateTime } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";
import { STAGE_STATES, stageState } from "@/lib/package-graph";
import { useCampaign, withFilter } from "@/lib/campaign";

type Batch = {
  id: number;
  batch_key?: string | null;
  status: string;
  on_stage_failure: string;
  source_ref?: { key?: string; bucket?: string };
  started_at?: string;
  finished_at?: string;
  error_message?: string | null;
  campaign_name?: string | null;
  manifest_version?: number | null;
};

type StageSummary = { stage_key: string; status: string; error_message?: string | null };

/**
 * Packages (archives with a manifest), paged by the API's id cursor so the
 * list never loads every package at once (DEF-001 naming, DEF-010 paging).
 */
export default function BatchesPage() {
  const { listFilter } = useCampaign();
  const canBuild = useCan("start_job");
  const { ref, size: fit } = usePageSize(49, 10);
  const size = Math.max(3, fit - 1);
  // Cursors of the pages visited so far; page N starts after cursors[N-1].
  const [cursors, setCursors] = useState<(number | null)[]>([null]);
  const page = cursors.length;
  const cursor = cursors[cursors.length - 1];
  useEffect(() => setCursors([null]), [listFilter, size]);
  const { data, isLoading, error, refetch } = useQuery({
    queryKey: ["batches", listFilter, "page", cursor, size],
    queryFn: () =>
      apiFetch<{ items: Batch[] }>(withFilter(`/batches?limit=${size + 1}${cursor ? `&cursor=${cursor}` : ""}`, listFilter)),
    refetchInterval: 5000,
    placeholderData: keepPreviousData
  });
  const items = (data?.items ?? []).slice(0, size);
  const hasNext = (data?.items.length ?? 0) > size;
  const details = useQueries({
    queries: items.map((b) => ({
      queryKey: ["batches", String(b.id)],
      queryFn: () => apiFetch<{ stages: StageSummary[] }>(`/batches/${b.id}`),
      refetchInterval: b.status === "running" || b.status === "pending" ? 4000 : false
    }))
  });
  const buildButton = canBuild ? <Link href="/batches/new"><Button>Build package</Button></Link> : null;

  return (
    <FitPage
      header={
        <PageHeader
          title="Packages"
          description="Archive packages (.tar.gz / .zip with a manifest) appear here until each of their files starts its own job."
          actions={buildButton}
        />
      }
    >
      {error ? <ErrorState error={error} retry={() => refetch()} /> : null}
      {data && page === 1 && items.length === 0 ? (
        <EmptyState
          title="No packages yet"
          hint={canBuild ? "Build one here (add a stage per file and draw the dependencies) or upload a .tar.gz / .zip with a root manifest.json to a watched folder." : "Packages appear here once someone uploads or builds one."}
          action={buildButton}
        />
      ) : (
        <Panel className="flex-1" bodyClassName="flex flex-col">
          <div ref={ref} className="min-h-0 flex-1 overflow-auto">
            {isLoading ? <LoadingState label="Loading packages" /> : (
              <table className="w-full min-w-[760px] table-fixed text-sm">
                <caption className="sr-only">Packages</caption>
                <thead className="bg-slate-50 text-left text-slate-600">
                  <tr className="h-[37px]">
                    <th className="w-[9%] px-3">Package</th>
                    <th className="w-[16%] px-3">Key</th>
                    <th className="w-[14%] px-3">Campaign</th>
                    <th className="px-3">Source</th>
                    <th className="w-[11%] px-3">Status</th>
                    <th className="w-[19%] px-3">Stages</th>
                    <th className="w-[15%] px-3">Started</th>
                  </tr>
                </thead>
                <tbody>
                  {items.map((b, i) => (
                    <tr key={b.id} className="h-[49px] border-t border-slate-100 hover:bg-slate-50">
                      <td className="px-3">
                        <Link className="text-brand-700 hover:underline" href={`/batches/${b.id}`}>#{b.id}</Link>
                      </td>
                      <td className="truncate px-3">{b.batch_key ?? "—"}</td>
                      <td className="truncate px-3 text-slate-600">{b.campaign_name ?? "—"}</td>
                      <td className="truncate px-3 font-mono text-xs text-slate-600" title={b.source_ref?.key}>{b.source_ref?.key ?? "—"}</td>
                      <td className="px-3"><StatusBadge status={b.status} /></td>
                      <td className="truncate px-3"><StageStrip stages={details[i]?.data?.stages} /></td>
                      <td className="truncate px-3 text-slate-500">{formatDateTime(b.started_at)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
          {items.length || page > 1 ? (
            <CursorPager
              page={page}
              shown={items.length}
              hasNext={hasNext}
              onPrevious={() => setCursors((c) => (c.length > 1 ? c.slice(0, -1) : c))}
              onNext={() => items.length && setCursors((c) => [...c, items[items.length - 1].id])}
            />
          ) : null}
        </Panel>
      )}
    </FitPage>
  );
}

/** One glowing dot per stage plus a "2 of 3 completed" count. */
function StageStrip({ stages }: { stages?: StageSummary[] }) {
  if (!stages) return <span className="text-slate-400">…</span>;
  if (!stages.length) return <span className="text-slate-500">—</span>;
  const states = stages.map((s) => stageState(s.status, s.error_message));
  const label = Object.fromEntries(STAGE_STATES.map((s) => [s.state, s.label]));
  return (
    <span className="inline-flex items-center gap-1.5">
      {stages.map((s, i) => (
        <span key={s.stage_key} title={`${s.stage_key}: ${label[states[i]]}`} className={clsx("inline-flex", `stage-legend-${states[i]}`)}>
          <span className="stage-dot" aria-hidden />
        </span>
      ))}
      <span className="ml-1 text-xs text-slate-500">{states.filter((s) => s === "completed").length} of {stages.length} completed</span>
    </span>
  );
}
