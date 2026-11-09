"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import Link from "next/link";
import { toast } from "sonner";

import { useState } from "react";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Button, EmptyState, ErrorState, LoadingState, PageHeader, StatusBadge, formatDateTime, pageOf } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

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

export default function SchedulesPage() {
  const client = useQueryClient();
  const { data, isLoading, error, refetch } = useQuery({
    queryKey: ["schedules"],
    queryFn: () => apiFetch<{ items: Schedule[] }>("/schedules"),
    refetchInterval: 10000
  });

  const pause = useMutation({
    mutationFn: (id: number) => apiFetch(`/schedules/${id}/pause`, { method: "POST" }),
    onSuccess: () => { toast.success("Schedule paused"); client.invalidateQueries({ queryKey: ["schedules"] }); }
  });
  const resume = useMutation({
    mutationFn: (id: number) => apiFetch(`/schedules/${id}/resume`, { method: "POST" }),
    onSuccess: () => { toast.success("Schedule resumed"); client.invalidateQueries({ queryKey: ["schedules"] }); }
  });
  const triggerNow = useMutation({
    mutationFn: (id: number) => apiFetch(`/schedules/${id}/trigger`, { method: "POST" }),
    onSuccess: () => toast.success("Triggered immediate run")
  });

  const canManage = useCan("manage_schedules");
  const [page, setPage] = useState(1);
  const { ref, size: fit } = usePageSize(49, 10);
  const size = Math.max(3, fit - 1);
  const items = data?.items ?? [];
  const pages = Math.max(1, Math.ceil(items.length / size));
  const current = Math.min(page, pages);
  const newButton = canManage ? <Link href="/schedules/new"><Button>New schedule</Button></Link> : null;

  return (
    <FitPage header={<PageHeader title="Schedules" description="Automate recurring migrations and control how missed or overlapping runs are handled." actions={newButton} />}>
      {error ? <ErrorState error={error} retry={() => refetch()} /> : null}
      {data && items.length === 0 ? (
        <EmptyState title="No schedules yet" hint="Create a schedule to run a template on a cron expression." action={newButton} />
      ) : (
        <Panel className="flex-1" bodyClassName="flex flex-col">
          <div ref={ref} className="min-h-0 flex-1 overflow-auto">
            {isLoading ? <LoadingState label="Loading schedules" /> : (
              <table className="w-full min-w-[900px] table-fixed text-sm">
                <caption className="sr-only">Recurring migration schedules</caption>
                <thead className="bg-slate-50 text-left text-slate-600">
                  <tr className="h-[37px]">
                    <th className="px-3">Name</th>
                    <th className="w-[13%] px-3">Cron</th>
                    <th className="w-[11%] px-3">Timezone</th>
                    <th className="w-[8%] px-3">Overlap</th>
                    <th className="w-[9%] px-3">Enabled</th>
                    <th className="w-[15%] px-3">Next run</th>
                    <th className="w-[15%] px-3">Last run</th>
                    {canManage ? <th className="w-[170px] px-3 text-right">Actions</th> : null}
                  </tr>
                </thead>
                <tbody>
                  {pageOf(items, current, size).map((s) => (
                    <tr key={s.id} className="h-[49px] border-t border-slate-100 hover:bg-slate-50">
                      <td className="truncate px-3">
                        <Link className="text-brand-700 hover:underline" href={`/schedules/${s.id}`}>{s.name}</Link>
                      </td>
                      <td className="truncate px-3 font-mono text-xs">{s.spec_json?.cron}</td>
                      <td className="truncate px-3">{s.timezone}</td>
                      <td className="px-3">{s.overlap_policy}</td>
                      <td className="px-3"><StatusBadge status={s.enabled ? "enabled" : "paused"} /></td>
                      <td className="truncate px-3 text-slate-500">{formatDateTime(s.next_run_at)}</td>
                      <td className="truncate px-3 text-slate-500">{formatDateTime(s.last_run_at)}</td>
                      {canManage ? (
                        <td className="px-3 text-right">
                          <div className="inline-flex gap-2">
                            {s.enabled ? (
                              <Button size="sm" variant="ghost" onClick={() => pause.mutate(s.id)}>Pause</Button>
                            ) : (
                              <Button size="sm" variant="ghost" onClick={() => resume.mutate(s.id)}>Resume</Button>
                            )}
                            <Button size="sm" onClick={() => triggerNow.mutate(s.id)}>Run now</Button>
                          </div>
                        </td>
                      ) : null}
                    </tr>
                  ))}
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
