"use client";

import { useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import { AlertTriangle, Search } from "lucide-react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { Suspense, useEffect, useMemo, useState } from "react";

import { DEP_ICON, NodePanel } from "@/components/dependency/NodePanel";
import { StageGraph, type GraphNode } from "@/components/dependency/StageGraph";
import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Tabs } from "@/components/ops";
import { Button, EmptyState, ErrorState, Input, LoadingState, PageHeader, pageOf } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { environmentLabel, useCampaign } from "@/lib/campaign";
import {
  DEP_LABEL,
  DEP_STATUSES,
  depStageState,
  matchesSearch,
  pathOf,
  providerLabel,
  type DepGraph,
  type DepNode,
  type DepStatus
} from "@/lib/dependencies";

type Filter = DepStatus | "all" | "affected";
type View = "graph" | "table";

/** Supplementary colour for the status text (the icon and words carry the meaning). */
const STATUS_TEXT: Record<DepStatus, string> = {
  satisfied: "text-emerald-700",
  in_progress: "text-blue-700",
  waiting: "text-slate-700",
  blocked: "text-rose-700",
  not_started: "text-slate-500"
};

export default function DependenciesPage() {
  return (
    <Suspense fallback={<LoadingState label="Loading dependencies" />}>
      <Dependencies />
    </Suspense>
  );
}

/**
 * Coordinator view (product plan P4): the campaign's dependency graph — what
 * each package and plan step requires and provides — with blocked reasons,
 * a keyboard-accessible table of the same nodes, search, status filters, a
 * focused dependency path, and a side panel with the history behind a node.
 */
function Dependencies() {
  const params = useSearchParams();
  const router = useRouter();
  const { selected: campaign, environment } = useCampaign();
  const campaignId = campaign?.id;
  const graph = useQuery({
    queryKey: ["dependencies", "graph", campaignId ?? null],
    queryFn: () => apiFetch<DepGraph>(`/dependencies${campaignId ? `?campaign_id=${campaignId}` : ""}`),
    refetchInterval: 10_000
  });
  const [view, setView] = useState<View>("graph");
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [focusPath, setFocusPath] = useState(false);
  const nodeId = params.get("node");
  const open = (id: string | null) =>
    router.replace(id ? `/dependencies?node=${encodeURIComponent(id)}` : "/dependencies", { scroll: false });

  const data = graph.data;
  const nodes = useMemo(() => data?.nodes ?? [], [data]);
  const edges = useMemo(() => data?.edges ?? [], [data]);
  const counts = useMemo(() => {
    const c: Record<Filter, number> = { all: nodes.length, affected: 0, satisfied: 0, in_progress: 0, waiting: 0, blocked: 0, not_started: 0 };
    nodes.forEach((n) => {
      c[n.status] += 1;
      if (n.affected) c.affected += 1;
    });
    return c;
  }, [nodes]);
  const path = useMemo(() => (focusPath && nodeId ? pathOf(nodeId, edges) : null), [focusPath, nodeId, edges]);
  const shown = useMemo(
    () =>
      nodes.filter(
        (n) =>
          matchesSearch(n, search) &&
          (filter === "all" || (filter === "affected" ? n.affected > 0 : n.status === filter)) &&
          (!path || path.has(n.id))
      ),
    [nodes, search, filter, path]
  );

  if (graph.isLoading) return <LoadingState label="Loading dependencies" />;
  if (graph.error || !data) return <ErrorState error={graph.error} retry={() => graph.refetch()} />;

  const env = environmentLabel(data.environment ?? environment);
  const scopeNote = campaign ? null : " (All campaigns is selected: this is the default campaign; choose a campaign in the top bar)";

  return (
    <FitPage
      header={
        <PageHeader
          title="Dependencies"
          description={
            <>
              Campaign <strong className="font-medium text-slate-800">{data.campaign.name}</strong> · {env}
              {scopeNote}. A dependency is a key at a version; work that requires it starts only on a qualified completion in this campaign and environment.
            </>
          }
          actions={<Link href="/plans"><Button variant="secondary">Plans</Button></Link>}
        />
      }
    >
      <div className={clsx("grid min-h-0 flex-1 gap-3", nodeId ? "lg:grid-cols-[minmax(0,1fr)_400px]" : "grid-cols-1")}>
        <Panel bodyClassName="flex flex-col" className="min-h-[420px] lg:min-h-0">
          <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-2 border-b border-slate-200 px-3 py-2">
            <div className="relative w-56">
              <label htmlFor="dep-search" className="sr-only">Search dependencies</label>
              <Search aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-slate-400" />
              <Input id="dep-search" value={search} onChange={(e) => setSearch(e.target.value)} placeholder="Key, package or plan" className="h-8 pl-8 text-[13px]" />
            </div>
            <div role="group" aria-label="Filter by status" className="flex flex-wrap gap-1">
              <FilterButton active={filter === "all"} onClick={() => setFilter("all")}>All {counts.all}</FilterButton>
              {DEP_STATUSES.map(({ status, label, hint }) => {
                const Icon = DEP_ICON[status];
                return (
                  <FilterButton key={status} active={filter === status} onClick={() => setFilter(status)} title={hint}>
                    <Icon aria-hidden className="h-3.5 w-3.5" /> {label} {counts[status]}
                  </FilterButton>
                );
              })}
              <FilterButton active={filter === "affected"} onClick={() => setFilter("affected")} title="Dependents started on evidence that was withdrawn">
                <AlertTriangle aria-hidden className="h-3.5 w-3.5" /> Affected {counts.affected}
              </FilterButton>
            </div>
            {nodeId ? (
              <label className="inline-flex items-center gap-1.5 text-[13px] text-slate-700">
                <input type="checkbox" checked={focusPath} onChange={(e) => setFocusPath(e.target.checked)} />
                Only the path of {nodeId}
              </label>
            ) : null}
            <div className="ml-auto">
              <Tabs idBase="dep-view" value={view} onChange={setView} tabs={[{ id: "graph", label: "Graph" }, { id: "table", label: "Table", count: shown.length }]} />
            </div>
          </div>
          {nodes.length === 0 ? (
            <div className="p-4">
              <EmptyState
                title="No dependencies in this campaign yet"
                hint="They appear when a version 2 package manifest declares requires/provides, or a plan step requires a key another package provides."
              />
            </div>
          ) : shown.length === 0 ? (
            <p className="p-4 text-sm text-slate-600">Nothing matches the search and filter.</p>
          ) : view === "graph" ? (
            <GraphView nodes={shown} all={nodes} edges={edges} selected={nodeId} onSelect={open} campaignKey={data.campaign.id} />
          ) : (
            <TableView nodes={shown} selected={nodeId} onSelect={open} />
          )}
        </Panel>
        {nodeId ? <NodePanel key={nodeId} campaignId={campaignId} nodeId={nodeId} onClose={() => open(null)} /> : null}
      </div>
    </FitPage>
  );
}

function FilterButton({ active, onClick, title, children }: { active: boolean; onClick: () => void; title?: string; children: React.ReactNode }) {
  return (
    <button
      type="button"
      aria-pressed={active}
      title={title}
      onClick={onClick}
      className={clsx(
        "inline-flex items-center gap-1 rounded-md px-2 py-1 text-[12.5px] ring-1 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-500",
        active ? "bg-brand-50 font-semibold text-brand-800 ring-brand-300" : "bg-white text-slate-700 ring-slate-200 hover:bg-slate-50"
      )}
    >
      {children}
    </button>
  );
}

function GraphView({ nodes, all, edges, selected, onSelect, campaignKey }: {
  nodes: DepNode[];
  all: DepNode[];
  edges: DepGraph["edges"];
  selected: string | null;
  onSelect: (id: string) => void;
  campaignKey: number;
}) {
  const { ref, size: height } = usePageSize(1, 360);
  const visible = new Set(nodes.map((n) => n.id));
  const graphNodes: GraphNode[] = nodes.map((n) => ({
    key: n.id,
    label: n.id,
    dependsOn: edges.filter((e) => e.to === n.id && visible.has(e.from)).map((e) => e.from),
    state: depStageState(n.status),
    stateLabel: DEP_LABEL[n.status],
    detail: n.providers.length ? n.providers.map(providerLabel).join(", ") : n.provided_by.length ? `planned: ${n.provided_by.join(", ")}` : "no provider yet",
    note: n.status === "satisfied" ? null : n.reason,
    badge: n.affected ? `${n.affected} dependent${n.affected === 1 ? "" : "s"} affected` : null,
    focused: n.id === selected
  }));
  const hidden = all.length - nodes.length;
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1.5 p-3">
      <div ref={ref} className="min-h-[300px] flex-1 md:min-h-0">
        <StageGraph nodes={graphNodes} layoutKey={`deps-${campaignKey}`} showImplicit={false} onSelect={onSelect} height={Math.max(260, height - 4)} />
      </div>
      <p className="shrink-0 text-xs text-slate-500">
        An arrow runs from what a package file or plan step requires to what it provides. Select a dependency for its history; the Table tab lists the same dependencies for keyboard and screen-reader use.
        {hidden ? ` ${hidden} hidden by the search or filter.` : ""}
      </p>
    </div>
  );
}

function TableView({ nodes, selected, onSelect }: { nodes: DepNode[]; selected: string | null; onSelect: (id: string) => void }) {
  const { ref, size: fit } = usePageSize(53, 8);
  const size = Math.max(3, fit - 1);
  const [page, setPage] = useState(1);
  const pages = Math.max(1, Math.ceil(nodes.length / size));
  const current = Math.min(page, pages);
  useEffect(() => setPage(1), [nodes.length]);
  return (
    <>
      <div ref={ref} className="min-h-0 flex-1 overflow-auto">
        <table className="w-full min-w-[760px] table-fixed text-sm">
          <caption className="sr-only">Dependencies of the campaign, with status and the evidence that satisfies each</caption>
          <thead className="bg-slate-50 text-left text-slate-600">
            <tr className="h-[37px]">
              <th scope="col" className="w-[18%] px-3">Dependency</th>
              <th scope="col" className="w-[15%] px-3">Status</th>
              <th scope="col" className="w-[15%] px-3">Selected evidence</th>
              <th scope="col" className="w-[20%] px-3">Required by</th>
              <th scope="col" className="px-3">Reason</th>
            </tr>
          </thead>
          <tbody>
            {pageOf(nodes, current, size).map((n) => {
              const Icon = DEP_ICON[n.status];
              return (
                <tr key={n.id} className={clsx("h-[53px] border-t border-slate-100", n.id === selected && "bg-brand-50")} aria-selected={n.id === selected}>
                  <td className="truncate px-3">
                    <button type="button" onClick={() => onSelect(n.id)} className="truncate font-mono text-[13px] font-medium text-brand-700 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-500">
                      {n.id}
                    </button>
                  </td>
                  <td className="px-3">
                    <span className={clsx("inline-flex items-center gap-1.5 text-[13px] font-medium", STATUS_TEXT[n.status])}>
                      <Icon aria-hidden className="h-4 w-4" /> {DEP_LABEL[n.status]}
                    </span>
                    {n.affected ? (
                      <span className="flex items-center gap-1 text-[12px] font-semibold text-amber-800">
                        <AlertTriangle aria-hidden className="h-3.5 w-3.5" /> {n.affected} affected
                      </span>
                    ) : null}
                  </td>
                  <td className="truncate px-3 text-[13px]">
                    {n.selected_job_id ? <Link className="text-brand-700 hover:underline" href={`/jobs/${n.selected_job_id}`}>Job #{n.selected_job_id}</Link> : "—"}
                    {n.selected_job_id ? <span className="block text-[12px] text-slate-500">{n.reconciled ? "reconciled" : "not reconciled"}</span> : null}
                  </td>
                  <td className="px-3 text-[12.5px] text-slate-600">
                    <span className="line-clamp-2" title={n.required_by.join(", ")}>{n.required_by.length ? n.required_by.join(", ") : "—"}</span>
                  </td>
                  <td className="px-3 text-[12.5px] text-slate-600"><span className="line-clamp-2" title={n.reason}>{n.reason}</span></td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {nodes.length > size ? <Pager page={current} pageSize={size} total={nodes.length} onPage={setPage} /> : null}
    </>
  );
}
