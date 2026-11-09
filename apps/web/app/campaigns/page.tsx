"use client";

import { useQueries } from "@tanstack/react-query";
import { clsx } from "clsx";
import { useRouter } from "next/navigation";
import { useState } from "react";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Chip } from "@/components/ops";
import { LoadingState, PageHeader, pageOf } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCampaign, type Campaign } from "@/lib/campaign";

/** The slice of GET /reports/executive this view reads. */
type Summary = {
  jobs: { total: number; running: number };
  rows: { planned: number; migrated: number; reconciled: number; needs_attention: number; migrated_pct: number | null; reconciled_pct: number | null };
  forecast: { status: "complete" | "available" | "uncertain" | "unavailable"; completes_at?: string | null };
  objects: { total: number };
};

function when(iso?: string | null) {
  if (!iso) return "—";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
}

function forecastText(s: Summary): { text: string; tone: "ok" | "info" | "warn" | "neutral" } {
  if (s.jobs.total === 0) return { text: "Not started", tone: "neutral" };
  if (s.forecast.status === "complete") return { text: `Complete ${when(s.forecast.completes_at)}`, tone: s.rows.needs_attention ? "warn" : "ok" };
  if (s.forecast.status === "available") return { text: `Forecast ${when(s.forecast.completes_at)}`, tone: s.rows.needs_attention ? "warn" : "info" };
  return { text: "Forecast uncertain", tone: s.rows.needs_attention ? "warn" : "neutral" };
}

/**
 * Campaigns progress (Executive workspace, read-only): one row per
 * campaign with planned, migrated and reconciled records and its forecast.
 * Opening a row only changes which campaign the overview shows.
 */
export default function CampaignsPage() {
  const { campaigns, select } = useCampaign();
  const router = useRouter();
  const { ref, size: fit } = usePageSize(57, 8);
  const size = Math.max(3, fit - 1);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(campaigns.length / size));
  const current = Math.min(page, pages);
  const shown = pageOf(campaigns, current, size);
  const summaries = useQueries({
    queries: shown.map((c) => ({
      queryKey: ["executive-report", "campaign-summary", c.id],
      queryFn: () => apiFetch<Summary>(`/reports/executive?campaign_id=${c.id}&objects_page_size=1`),
      staleTime: 60_000,
      refetchInterval: 60_000
    }))
  });
  const open = (c: Campaign) => {
    select(c.id);
    router.push("/");
  };

  return (
    <FitPage header={<PageHeader title="Campaigns" description="Progress of each campaign in this installation. Open one to see its overview." />}>
      <Panel className="flex-1" bodyClassName="flex flex-col">
        <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
          {campaigns.length === 0 ? (
            <LoadingState label="Loading campaigns" />
          ) : (
            <table className="w-full table-fixed text-[13px]">
              <caption className="sr-only">Campaign progress</caption>
              <thead className="bg-slate-50 text-left text-xs text-slate-500">
                <tr className="h-[33px]">
                  <th className="px-4 font-semibold">Campaign</th>
                  <th className="w-[14%] px-3 text-right font-semibold">Planned</th>
                  <th className="w-[26%] px-3 font-semibold">Progress</th>
                  <th className="w-[13%] px-3 text-right font-semibold">Needs attention</th>
                  <th className="w-[18%] px-4 font-semibold">Status</th>
                </tr>
              </thead>
              <tbody>
                {shown.map((c, i) => {
                  const s = summaries[i]?.data;
                  const f = s ? forecastText(s) : null;
                  const rec = Math.min(100, s?.rows.reconciled_pct ?? 0);
                  const mig = Math.max(0, Math.min(100, s?.rows.migrated_pct ?? 0) - rec);
                  return (
                    <tr
                      key={c.id}
                      className="h-[57px] cursor-pointer border-t border-slate-100 hover:bg-slate-50"
                      onClick={() => open(c)}
                    >
                      <td className="px-4">
                        <button type="button" className="block w-full min-w-0 text-left" onClick={(e) => { e.stopPropagation(); open(c); }}>
                          <div className="truncate font-semibold text-slate-950">
                            {c.name}
                            {c.is_default ? <span className="ml-2 text-xs font-normal text-slate-500">default</span> : null}
                          </div>
                          <div className="truncate text-xs text-slate-500">
                            {s ? `${s.objects.total} business object${s.objects.total === 1 ? "" : "s"} · ${s.jobs.total} job${s.jobs.total === 1 ? "" : "s"}` : `${c.jobs ?? 0} jobs`}
                          </div>
                        </button>
                      </td>
                      <td className="tnum px-3 text-right text-slate-900">{s ? s.rows.planned.toLocaleString() : "…"}</td>
                      <td className="px-3">
                        <div className="flex h-2 overflow-hidden rounded-full bg-slate-200" aria-hidden>
                          <div className="bg-emerald-600" style={{ width: `${rec}%` }} />
                          <div className="bg-brand-300" style={{ width: `${mig}%` }} />
                        </div>
                        <div className="mt-1 truncate text-xs text-slate-600">
                          {s
                            ? s.rows.migrated_pct === null
                              ? `${s.rows.migrated.toLocaleString()} migrated · ${s.rows.reconciled.toLocaleString()} reconciled`
                              : `${s.rows.migrated_pct}% migrated · ${s.rows.reconciled_pct}% reconciled`
                            : "…"}
                        </div>
                      </td>
                      <td className={clsx("tnum px-3 text-right", s?.rows.needs_attention ? "text-amber-700" : "text-slate-700")}>
                        {s ? s.rows.needs_attention.toLocaleString() : "…"}
                      </td>
                      <td className="px-4">{f ? <Chip tone={f.tone}>{f.text}</Chip> : null}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
        {campaigns.length > size ? <Pager page={current} pageSize={size} total={campaigns.length} onPage={setPage} /> : null}
      </Panel>
    </FitPage>
  );
}
