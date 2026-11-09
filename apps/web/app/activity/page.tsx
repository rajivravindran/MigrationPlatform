"use client";

import { useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import { Download, ShieldCheck } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { toast } from "sonner";

import { ActivityDetail, ActivityTag, whenShort, type ActivityPage } from "@/components/activity";
import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Button, EmptyState, ErrorState, Input, PageHeader, Select } from "@/components/ui";
import { apiDownload, apiFetch } from "@/lib/api";
import { useCampaign } from "@/lib/campaign";
import { useCan } from "@/lib/can";

/** Activity: who did what, and what changed (DEF-015). Administrators. */

type Group = "all" | "jobs" | "templates" | "credentials" | "releases" | "signins" | "users" | "access";

const GROUPS: Record<Group, { label: string; entities: string[] }> = {
  all: { label: "All items", entities: [] },
  jobs: { label: "Jobs", entities: ["job", "job_row", "job_row_exception", "source", "batch", "plan_run", "plan_intake"] },
  templates: { label: "Templates", entities: ["rule_template", "template_fixture", "template_sla_target", "openapi_spec"] },
  credentials: { label: "Credentials", entities: ["destination_secret", "connector"] },
  releases: { label: "Releases", entities: ["release", "release_binding"] },
  signins: { label: "Sign-ins", entities: ["auth"] },
  users: { label: "Users", entities: ["user"] },
  access: { label: "Access", entities: ["auth", "user", "destination_secret", "license", "llm_config"] }
};

const CHIPS: Group[] = ["all", "jobs", "templates", "access"];

type When = "today" | "7d" | "30d" | "all" | "custom";

type Actor = { actor: string; name: string; email?: string | null; entries: number };

type ChainReport = { ok: boolean; checked: number; problems: string[] };

function isoDay(d: Date) {
  return d.toISOString().slice(0, 10);
}

function range(when: When, from: string, to: string): { from?: string; to?: string } {
  const now = new Date();
  const start = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  switch (when) {
    case "today":
      return { from: start.toISOString() };
    case "7d":
      return { from: new Date(start.getTime() - 6 * 86_400_000).toISOString() };
    case "30d":
      return { from: new Date(start.getTime() - 29 * 86_400_000).toISOString() };
    case "custom":
      return { from: from || undefined, to: to || undefined };
    default:
      return {};
  }
}

export default function ActivityPageView() {
  const canView = useCan("view_activity");
  const [group, setGroup] = useState<Group>("all");
  const [actor, setActor] = useState("");
  const { campaigns, selected: topBarCampaign } = useCampaign();
  const [campaign, setCampaign] = useState<string>("");
  useEffect(() => setCampaign(topBarCampaign ? String(topBarCampaign.id) : ""), [topBarCampaign]);
  const [when, setWhen] = useState<When>("7d");
  const [from, setFrom] = useState(isoDay(new Date(Date.now() - 29 * 86_400_000)));
  const [to, setTo] = useState(isoDay(new Date()));
  const [search, setSearch] = useState("");
  const [q, setQ] = useState("");
  const [page, setPage] = useState(1);
  const [selected, setSelected] = useState<number | null>(null);
  const { ref, size } = usePageSize(50, 10);

  useEffect(() => {
    const t = setTimeout(() => setQ(search.trim()), 300);
    return () => clearTimeout(t);
  }, [search]);
  useEffect(() => setPage(1), [group, actor, campaign, when, from, to, q, size]);

  const params = useMemo(() => {
    const p = new URLSearchParams();
    const entities = GROUPS[group].entities;
    if (entities.length) p.set("entity", entities.join(","));
    if (actor) p.set("actor", actor);
    if (campaign) p.set("campaign_id", campaign);
    const r = range(when, from, to);
    if (r.from) p.set("from", r.from);
    if (r.to) p.set("to", r.to);
    if (q) p.set("q", q);
    return p;
  }, [group, actor, campaign, when, from, to, q]);
  const filterKey = params.toString();

  const listQ = useQuery({
    queryKey: ["activity", filterKey, page, size],
    queryFn: () => apiFetch<ActivityPage>(`/activity?${filterKey}&page=${page}&page_size=${size}`),
    enabled: canView,
    refetchInterval: 30_000,
    placeholderData: (prev) => prev
  });
  const actorsQ = useQuery({
    queryKey: ["activity-actors"],
    queryFn: () => apiFetch<{ items: Actor[] }>("/activity/actors"),
    enabled: canView,
    staleTime: 60_000
  });

  const items = listQ.data?.items ?? [];
  const current = items.find((i) => i.id === selected) ?? items[0];
  const years = listQ.data ? Math.round(listQ.data.retention_days / 365) : null;
  const whenLabel: Record<When, string> = { today: "today", "7d": "in the last 7 days", "30d": "in the last 30 days", all: "in total", custom: "in this period" };

  const exportCsv = async () => {
    try {
      await apiDownload(`/activity/export.csv?${filterKey}`, `activity-${isoDay(new Date())}.csv`);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    }
  };
  const verify = async () => {
    try {
      const r = await apiFetch<ChainReport>("/activity/verify");
      if (r.ok) toast.success(`All ${r.checked.toLocaleString()} entries are intact and correctly chained.`);
      else toast.error(`Integrity check failed: ${r.problems[0] ?? "see the API response"}`);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    }
  };

  if (!canView) {
    return <EmptyState title="Activity is for administrators" hint="Every job, template and release also has its own Activity tab that anyone who can see it can open." />;
  }

  return (
    <FitPage
      header={
        <PageHeader
          title="Activity"
          description={`Who did what, and what changed. Append-only${years ? ` · kept ${years} year${years === 1 ? "" : "s"}` : ""} · every job, template and release has its own Activity tab too.`}
          actions={
            <>
              <Button variant="secondary" size="sm" onClick={verify}>
                <ShieldCheck className="h-3.5 w-3.5" aria-hidden /> Check integrity
              </Button>
              <Button variant="secondary" size="sm" onClick={exportCsv}>
                <Download className="h-3.5 w-3.5" aria-hidden /> Export CSV
              </Button>
            </>
          }
        />
      }
    >
      <div className="flex shrink-0 flex-wrap items-center gap-2.5 rounded-lg border border-slate-200 bg-white px-3.5 py-2.5 text-[13px] text-slate-600">
        <label className="flex items-center gap-1.5">
          Who
          <Select aria-label="Who" className="min-h-8 w-40 py-1 text-[13px]" value={actor} onChange={(e) => setActor(e.target.value)}>
            <option value="">Everyone</option>
            {(actorsQ.data?.items ?? []).map((a) => (
              <option key={a.actor} value={a.actor}>{a.name}{a.email && a.email !== a.name ? ` (${a.email})` : ""}</option>
            ))}
          </Select>
        </label>
        <label className="flex items-center gap-1.5">
          Item
          <Select aria-label="Item" className="min-h-8 w-36 py-1 text-[13px]" value={group} onChange={(e) => setGroup(e.target.value as Group)}>
            {(Object.keys(GROUPS) as Group[]).map((g) => (
              <option key={g} value={g}>{GROUPS[g].label}</option>
            ))}
          </Select>
        </label>
        {campaigns.length > 1 ? (
          <label className="flex items-center gap-1.5">
            Campaign
            <Select aria-label="Campaign" className="min-h-8 w-40 py-1 text-[13px]" value={campaign} onChange={(e) => setCampaign(e.target.value)}>
              <option value="">All campaigns</option>
              {campaigns.map((c) => (
                <option key={c.id} value={c.id}>{c.name}</option>
              ))}
            </Select>
          </label>
        ) : null}
        <label className="flex items-center gap-1.5">
          When
          <Select aria-label="When" className="min-h-8 w-36 py-1 text-[13px]" value={when} onChange={(e) => setWhen(e.target.value as When)}>
            <option value="today">Today</option>
            <option value="7d">Last 7 days</option>
            <option value="30d">Last 30 days</option>
            <option value="all">All time</option>
            <option value="custom">Custom…</option>
          </Select>
        </label>
        {when === "custom" ? (
          <span className="flex items-center gap-1.5">
            <Input type="date" aria-label="From" className="min-h-8 w-36 py-1 text-[13px]" value={from} onChange={(e) => setFrom(e.target.value)} />
            to
            <Input type="date" aria-label="To" className="min-h-8 w-36 py-1 text-[13px]" value={to} onChange={(e) => setTo(e.target.value)} />
          </span>
        ) : null}
        <div className="flex gap-1.5" role="group" aria-label="Quick filters">
          {CHIPS.map((g) => (
            <button
              key={g}
              type="button"
              aria-pressed={group === g}
              onClick={() => setGroup(g)}
              className={clsx(
                "rounded-full border px-2.5 py-0.5 text-[12.5px]",
                group === g ? "border-brand-500 bg-brand-50 font-semibold text-brand-700" : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
              )}
            >
              {g === "all" ? "All" : GROUPS[g].label}
            </button>
          ))}
        </div>
        <Input
          type="search"
          aria-label="Search activity"
          placeholder="Search: job #48, crs_token…"
          className="ml-auto min-h-8 w-56 py-1 text-[13px]"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
      </div>

      <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-[minmax(0,1fr)_400px]">
        <Panel bodyClassName="flex min-h-0 flex-col">
          <div className="grid shrink-0 grid-cols-[110px_170px_minmax(0,1fr)] gap-3 border-b border-slate-200 bg-slate-50 px-4 py-2 text-xs font-semibold text-slate-500">
            <span>When</span>
            <span>Who</span>
            <span>What happened</span>
          </div>
          <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
            {listQ.isError ? (
              <div className="p-3"><ErrorState error={listQ.error} retry={() => listQ.refetch()} /></div>
            ) : !items.length ? (
              <p className="p-4 text-sm text-slate-500">{listQ.isLoading ? "Loading activity…" : "No activity matches these filters."}</p>
            ) : (
              <ul>
                {items.map((item) => (
                  <li key={item.id}>
                    <button
                      type="button"
                      onClick={() => setSelected(item.id)}
                      aria-pressed={current?.id === item.id}
                      className={clsx(
                        "grid h-[50px] w-full grid-cols-[110px_170px_minmax(0,1fr)] items-center gap-3 border-t border-slate-100 px-4 text-left text-[13px] first:border-t-0",
                        current?.id === item.id ? "bg-brand-50" : "bg-white hover:bg-slate-50"
                      )}
                    >
                      <span className="tabular-nums text-slate-600">{whenShort(item.ts)}</span>
                      <span className="min-w-0">
                        <span className="block truncate text-slate-900">{item.actor.kind === "anonymous" ? "unknown" : item.actor.name}</span>
                        <span className="block truncate text-[11.5px] text-slate-500">{item.actor.role ?? (item.actor.kind === "cli" ? "CLI" : item.actor.kind === "system" ? "Platform" : "—")}</span>
                      </span>
                      <span className="min-w-0 truncate text-slate-800">
                        <ActivityTag entity={item.entity} />
                        {item.summary}
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
          <div className="flex shrink-0 items-center border-t border-slate-200">
            <span className="hidden pl-3 text-[12px] text-slate-500 xl:inline">
              {listQ.data ? `${listQ.data.total.toLocaleString()} ${whenLabel[when]}` : ""}
            </span>
            <Pager className="flex-1 border-t-0" page={page} pageSize={size} total={listQ.data?.total ?? 0} onPage={setPage} />
          </div>
        </Panel>
        <Panel className="hidden lg:flex" bodyClassName="min-h-0">
          <ActivityDetail item={current} />
        </Panel>
      </div>
    </FitPage>
  );
}
