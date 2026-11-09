"use client";

import { useQuery } from "@tanstack/react-query";
import Link from "next/link";
import { useState } from "react";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Chip } from "@/components/ops";
import { Button, EmptyState, ErrorState, LoadingState, PageHeader, formatDateTime, pageOf } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";
import type { PlanSummary } from "@/lib/plans";
import { useCampaign, withFilter } from "@/lib/campaign";

export default function PlansPage() {
  const { listFilter } = useCampaign();
  const { data, isLoading, error, refetch } = useQuery({
    queryKey: ["plans", "list", listFilter],
    queryFn: () => apiFetch<{ items: PlanSummary[] }>(withFilter("/plans", listFilter)),
    refetchInterval: 5000
  });
  const canPlan = useCan("manage_plans");
  const [page, setPage] = useState(1);
  const { ref, size } = usePageSize(65, 8);
  const items = data?.items ?? [];
  const pages = Math.max(1, Math.ceil(items.length / size));
  const current = Math.min(page, pages);
  const newButton = canPlan ? <Link href="/plans/new"><Button>Design a plan</Button></Link> : null;
  return (
    <FitPage
      header={
        <PageHeader
          title="Plans"
          description="A plan is the dependency tree for a migration, designed up front. Files run against its steps as they arrive, each held until what it depends on has completed."
          actions={newButton}
        />
      }
    >
      {error ? <ErrorState error={error} retry={() => refetch()} /> : null}
      {data && items.length === 0 ? (
        <EmptyState title="No plans yet" hint="Design the steps of a migration and what each waits for. Files can be run against it later." action={newButton} />
      ) : (
        <Panel className="flex-1" bodyClassName="flex flex-col">
          <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
            {isLoading ? <LoadingState label="Loading plans" /> : (
              <ul className="divide-y divide-slate-200">
                {pageOf(items, current, size).map((p) => {
                  const pct = p.steps ? Math.round((p.steps_completed / p.steps) * 100) : 0;
                  // A draft opens in the editor only for those who may change it.
                  const href = p.status === "draft" && canPlan ? `/plans/${p.id}/edit` : `/plans/${p.id}`;
                  return (
                    <li key={p.id}>
                      <Link href={href} className="grid h-[64px] grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 px-4 hover:bg-slate-50 md:grid-cols-[minmax(0,1fr)_220px_260px_90px]">
                        <div className="min-w-0">
                          <div className="truncate text-[15px] text-slate-950">{p.name}</div>
                          <div className="truncate text-xs text-slate-500">Version {p.version} · {p.campaign_name ?? "Campaign not recorded"} · updated {formatDateTime(p.updated_at)}</div>
                        </div>
                        <div className="hidden md:block">
                          <div className="flex items-baseline justify-between text-xs">
                            <span className="text-slate-600">{p.steps_completed} of {p.steps} steps completed</span>
                            <span className="text-slate-500">{pct}%</span>
                          </div>
                          <div className="mt-1 h-1.5 overflow-hidden rounded bg-slate-200" aria-hidden>
                            <div className="h-full bg-emerald-500" style={{ width: `${pct}%` }} />
                          </div>
                        </div>
                        <div className="hidden flex-wrap gap-1.5 text-xs md:flex">
                          {p.runs_running ? <Chip tone="info">{p.runs_running} running</Chip> : null}
                          {p.runs_waiting ? <Chip tone="neutral">{p.runs_waiting} waiting {p.runs_waiting === 1 ? "file" : "files"}</Chip> : null}
                          {p.runs_failed ? <Chip tone="fail">{p.runs_failed} failed {p.runs_failed === 1 ? "run" : "runs"}</Chip> : null}
                        </div>
                        <div className="justify-self-end">
                          <Chip tone={p.status === "published" ? "ok" : "warn"}>{p.status}</Chip>
                        </div>
                      </Link>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
          {items.length > size ? <Pager page={current} pageSize={size} total={items.length} onPage={setPage} /> : null}
        </Panel>
      )}
    </FitPage>
  );
}
