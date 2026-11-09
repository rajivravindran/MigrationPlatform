"use client";

import { useQuery } from "@tanstack/react-query";
import Link from "next/link";
import { useState } from "react";

import { FitPage, Pager, Panel } from "@/components/layout";
import { Breadcrumbs, Card, EmptyState, ErrorState, LoadingState, PageHeader, StatusBadge, formatDateTime, pageOf, useFitRows } from "@/components/ui";
import { apiFetch } from "@/lib/api";

type Schedule = {
  id: number;
  name: string;
  rule_template_id: number;
  connector_id: number;
  spec_json: { cron: string };
  timezone: string;
  overlap_policy: string;
  enabled: boolean;
  next_run_at?: string;
  last_run_at?: string;
};

type Run = {
  id: number;
  schedule_id: number;
  job_id?: number;
  scheduled_time: string;
  actual_start_time?: string;
  finished_at?: string;
  status: string;
};

export default function ScheduleDetail({ params }: { params: { id: string } }) {
  const sched = useQuery({
    queryKey: ["schedule", params.id],
    queryFn: () => apiFetch<Schedule>(`/schedules/${params.id}`)
  });
  const runs = useQuery({
    queryKey: ["schedule-runs", params.id],
    queryFn: () => apiFetch<{ items: Run[] }>(`/schedules/${params.id}/runs`),
    refetchInterval: 10000
  });
  const { ref, size: fit } = useFitRows(45, 8);
  const size = Math.max(3, fit - 1);
  const [page, setPage] = useState(1);

  if (sched.isLoading) return <LoadingState label="Loading schedule" />;
  if (sched.error) return <ErrorState error={sched.error} retry={() => sched.refetch()} />;
  if (!sched.data) return null;
  const s = sched.data;
  const items = runs.data?.items ?? [];
  const pages = Math.max(1, Math.ceil(items.length / size));
  const current = Math.min(page, pages);

  return (
    <FitPage
      header={
        <PageHeader title={s.name} eyebrow={<Breadcrumbs items={[{ label: "Schedules", href: "/schedules" }, { label: s.name }]} />} description={`Recurring job using template #${s.rule_template_id} and connector #${s.connector_id}.`} actions={<StatusBadge status={s.enabled ? "enabled" : "paused"} />} />
      }
    >
      <Card className="shrink-0 !py-4">
        <dl className="grid gap-4 text-sm sm:grid-cols-2 lg:grid-cols-4">
          <div><dt className="text-xs text-slate-500">Cron</dt><dd className="mt-1 font-mono">{s.spec_json?.cron}</dd></div>
          <div><dt className="text-xs text-slate-500">Timezone</dt><dd className="mt-1">{s.timezone}</dd></div>
          <div><dt className="text-xs text-slate-500">Overlap policy</dt><dd className="mt-1 capitalize">{s.overlap_policy.replaceAll("_", " ")}</dd></div>
          <div><dt className="text-xs text-slate-500">Next run</dt><dd className="mt-1">{formatDateTime(s.next_run_at)}</dd></div>
        </dl>
      </Card>
      <Panel title="Recent runs" className="flex-1" bodyClassName="flex flex-col">
        {runs.error ? <ErrorState title="Couldn’t load recent runs" error={runs.error} retry={() => runs.refetch()} /> : null}
        {runs.data?.items.length === 0 ? <div className="p-4"><EmptyState title="No runs yet" hint="The first run will appear here after the schedule fires or is triggered manually." /></div> : null}
        <div ref={ref} className="min-h-0 flex-1 overflow-auto">
          {items.length ? (
            <table className="w-full min-w-[760px] table-fixed text-sm">
              <caption className="sr-only">Recent schedule runs</caption>
              <thead className="bg-slate-50 text-left text-slate-600">
                <tr className="h-[37px]">
                  <th className="w-[10%] px-3">Run</th>
                  <th className="w-[12%] px-3">Job</th>
                  <th className="px-3">Scheduled</th>
                  <th className="px-3">Started</th>
                  <th className="px-3">Finished</th>
                  <th className="w-[14%] px-3">Status</th>
                </tr>
              </thead>
              <tbody>
                {pageOf(items, current, size).map((r) => (
                  <tr key={r.id} className="h-[45px] border-t border-slate-100">
                    <td className="px-3">#{r.id}</td>
                    <td className="px-3">{r.job_id ? <Link className="text-brand-700 hover:underline" href={`/jobs/${r.job_id}`}>Job #{r.job_id}</Link> : "—"}</td>
                    <td className="truncate px-3 text-slate-500">{formatDateTime(r.scheduled_time)}</td>
                    <td className="truncate px-3 text-slate-500">{formatDateTime(r.actual_start_time)}</td>
                    <td className="truncate px-3 text-slate-500">{formatDateTime(r.finished_at)}</td>
                    <td className="px-3"><StatusBadge status={r.status} /></td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : null}
        </div>
        {items.length > size ? <Pager page={current} pageSize={size} total={items.length} onPage={setPage} /> : null}
      </Panel>
    </FitPage>
  );
}
