"use client";

import { useQuery } from "@tanstack/react-query";
import { clsx } from "clsx";
import Link from "next/link";
import * as React from "react";

import { Pager, usePageSize } from "@/components/layout";
import { ErrorState } from "@/components/ui";
import { apiFetch } from "@/lib/api";

/** Activity (audit trail) types and shared views (DEF-015). */

export type ActivityChange = { what: string; before?: string | null; after?: string | null };

export type ActivityItem = {
  id: number;
  ts: string;
  actor: { id?: number | null; name: string; email?: string | null; role?: string | null; kind: "user" | "system" | "cli" | "anonymous" };
  entity: string;
  entity_id?: string | null;
  action: string;
  summary: string;
  changes: ActivityChange[];
  ip?: string | null;
  seq: number;
  hash: string;
};

export type ActivityPage = { items: ActivityItem[]; total: number; page: number; page_size: number; retention_days: number };

type Tag = { label: string; className: string };

const TAGS: Record<string, Tag> = {
  job: { label: "Job", className: "bg-brand-50 text-brand-700 ring-brand-200" },
  template: { label: "Template", className: "bg-violet-100 text-violet-800 ring-violet-300/50" },
  credential: { label: "Credential", className: "bg-amber-100 text-amber-800 ring-amber-300/50" },
  release: { label: "Release", className: "bg-emerald-100 text-emerald-800 ring-emerald-300/50" },
  signin: { label: "Sign-in", className: "bg-slate-100 text-slate-700 ring-slate-300/60" },
  exception: { label: "Exception", className: "bg-rose-100 text-rose-800 ring-rose-300/50" },
  other: { label: "Other", className: "bg-slate-100 text-slate-700 ring-slate-300/60" }
};

const ENTITY_TAG: Record<string, keyof typeof TAGS> = {
  job: "job",
  job_row: "job",
  source: "job",
  batch: "job",
  plan_run: "job",
  plan_intake: "job",
  rule_template: "template",
  template_fixture: "template",
  template_sla_target: "template",
  openapi_spec: "template",
  destination_secret: "credential",
  connector: "credential",
  release: "release",
  release_binding: "release",
  auth: "signin",
  user: "signin",
  job_row_exception: "exception"
};

/** Readable labels for entities that are not jobs/templates/releases. */
const ENTITY_LABEL: Record<string, string> = {
  schedule: "Schedule",
  plan: "Plan",
  campaign: "Campaign",
  notification_channel: "Notification",
  notification_settings: "Notification",
  notification_delivery: "Notification",
  llm_config: "Setting",
  license: "Licence",
  audit_log: "Activity log"
};

export function activityTag(entity: string): Tag {
  const key = ENTITY_TAG[entity];
  if (key) return TAGS[key];
  return { ...TAGS.other, label: ENTITY_LABEL[entity] ?? entity.replaceAll("_", " ") };
}

export function ActivityTag({ entity }: { entity: string }) {
  const tag = activityTag(entity);
  return <span className={clsx("mr-1.5 inline-flex rounded px-1.5 py-px text-[11px] font-bold ring-1", tag.className)}>{tag.label}</span>;
}

/** Where an entry's item lives in the app, when it has a page. */
export function entityHref(entity: string, entityId?: string | null): string | null {
  if (!entityId) return null;
  const head = entityId.split(":")[0];
  switch (entity) {
    case "job":
    case "job_row":
    case "job_row_exception":
      return /^\d+$/.test(head) ? `/jobs/${head}` : null;
    case "rule_template":
      return `/templates/${entityId}`;
    case "release":
      return /^\d+$/.test(entityId) ? `/releases/${entityId}` : null;
    case "plan":
      return `/plans/${entityId}`;
    case "batch":
      return `/batches/${entityId}`;
    default:
      return null;
  }
}

export function entityLabel(entity: string, entityId?: string | null): string {
  const id = entityId ?? "";
  switch (entity) {
    case "job":
      return `Job #${id}`;
    case "job_row":
    case "job_row_exception": {
      const [job, row] = id.split(":");
      return row ? `Job #${job} · record ${row}` : `Record ${id}`;
    }
    case "rule_template":
      return `Template #${id}`;
    case "source":
      return `File #${id}`;
    case "release":
      return id.startsWith("sha256:") ? `Release ${id.slice(7, 19)}…` : `Release #${id}`;
    case "auth":
      return id;
    default:
      return `${activityTag(entity).label} ${id}`.trim();
  }
}

/** "15:01" today, "Tue 14:31" this week, else "24 Oct 14:51". */
export function whenShort(ts: string): string {
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts;
  const now = new Date();
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  if (d.toDateString() === now.toDateString()) return time;
  const days = (now.getTime() - d.getTime()) / 86_400_000;
  if (days < 6) return `${d.toLocaleDateString(undefined, { weekday: "short" })} ${time}`;
  return `${d.toLocaleDateString(undefined, { day: "numeric", month: "short", ...(d.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }) })} ${time}`;
}

export function whenFull(ts: string): string {
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts;
  return `${d.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "medium" })} (${d.toISOString().replace("T", " ").slice(0, 19)} UTC)`;
}

export function actorLine(item: ActivityItem): string {
  const a = item.actor;
  if (a.kind === "anonymous") return "unknown user";
  if (a.kind === "system") return "the platform (automatic)";
  const role = a.role ? ` (${a.role})` : "";
  const email = a.email && a.email !== a.name ? ` · ${a.email}` : "";
  return `${a.name}${role}${email}`;
}

/** Before/after blocks for each change. */
export function ActivityChanges({ changes, compact = false }: { changes: ActivityChange[]; compact?: boolean }) {
  if (!changes.length) return <p className="text-[12.5px] text-slate-500">No field-level changes were recorded for this entry.</p>;
  return (
    <ul className="flex flex-col gap-2">
      {changes.map((c, i) => (
        <li key={`${c.what}-${i}`} className="rounded-md border border-slate-200 px-2.5 py-2 text-[12.5px]">
          <div className="mb-1 break-words font-semibold text-slate-800">{c.what}</div>
          <div className={clsx("grid gap-x-2 gap-y-0.5 font-mono text-[11.5px]", compact ? "grid-cols-[40px_minmax(0,1fr)]" : "grid-cols-[48px_minmax(0,1fr)]")}>
            <span className="text-rose-700">before</span>
            <span className="break-words rounded bg-rose-50 px-1 text-rose-700">{c.before ?? "—"}</span>
            <span className="text-emerald-700">after</span>
            <span className="break-words rounded bg-emerald-50 px-1 text-emerald-700">{c.after ?? "—"}</span>
          </div>
        </li>
      ))}
    </ul>
  );
}

/** The selected entry: who, when, item, origin, then what changed. */
export function ActivityDetail({ item }: { item: ActivityItem | undefined }) {
  if (!item) return <p className="p-4 text-sm text-slate-500">Select an entry to see what changed.</p>;
  const href = entityHref(item.entity, item.entity_id);
  const origin = item.actor.kind === "cli" ? "migration-admin CLI" : item.actor.kind === "system" ? "Platform" : "Web / API";
  return (
    <div className="flex h-full min-h-0 flex-col gap-2.5 p-4">
      <div className="flex items-start gap-1">
        <ActivityTag entity={item.entity} />
        <span className="text-[15px] font-semibold leading-snug text-slate-900">{item.summary}</span>
      </div>
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-[12.5px]">
        <dt className="text-slate-500">Who</dt>
        <dd className="break-words text-slate-800">{actorLine(item)}</dd>
        <dt className="text-slate-500">When</dt>
        <dd className="text-slate-800">{whenFull(item.ts)}</dd>
        <dt className="text-slate-500">Item</dt>
        <dd className="break-words">
          {href ? <Link className="text-brand-700 hover:underline" href={href}>{entityLabel(item.entity, item.entity_id)}</Link> : <span className="text-slate-800">{entityLabel(item.entity, item.entity_id)}</span>}
        </dd>
        <dt className="text-slate-500">From</dt>
        <dd className="text-slate-800">{item.ip ? `${origin} · ${item.ip}` : origin}</dd>
      </dl>
      <div className="border-t border-slate-100 pt-2.5 text-xs font-semibold text-slate-700">What changed</div>
      <div className="min-h-0 flex-1 overflow-y-auto pr-1">
        <ActivityChanges changes={item.changes} />
      </div>
      <div className="shrink-0 text-[11.5px] text-slate-500" title={`hash ${item.hash}`}>
        Entry #{item.id} · {item.seq.toLocaleString()} in the chain · linked to the entry before it (tamper-evident)
      </div>
    </div>
  );
}

function feedPath(entity: "job" | "template" | "release", entityId: number | string) {
  switch (entity) {
    case "job":
      return `/jobs/${entityId}/activity`;
    case "template":
      return `/rule-templates/${entityId}/activity`;
    case "release":
      return `/releases/${entityId}/activity`;
  }
}

/**
 * One object's activity (job, template or release tab): a paged list that
 * fits its panel, and the selected entry's changes beside it.
 */
export function ActivityFeed({ entity, entityId, className }: { entity: "job" | "template" | "release"; entityId: number | string; className?: string }) {
  const [page, setPage] = React.useState(1);
  const [selected, setSelected] = React.useState<number | null>(null);
  const { ref, size } = usePageSize(46, 8);
  const q = useQuery({
    queryKey: ["activity-feed", entity, String(entityId), page, size],
    queryFn: () => apiFetch<ActivityPage>(`${feedPath(entity, entityId)}?page=${page}&page_size=${size}`),
    refetchInterval: 30_000,
    placeholderData: (prev) => prev
  });
  const items = q.data?.items ?? [];
  const current = items.find((i) => i.id === selected) ?? items[0];
  return (
    <div className={clsx("grid h-full min-h-0 grid-cols-1 gap-3 lg:grid-cols-[minmax(0,1fr)_340px]", className)}>
      <div className="flex min-h-0 flex-col overflow-hidden rounded-lg border border-slate-200 bg-white">
        <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
          {q.isError ? (
            <div className="p-3"><ErrorState error={q.error} retry={() => q.refetch()} /></div>
          ) : !items.length ? (
            <p className="p-4 text-sm text-slate-500">{q.isLoading ? "Loading activity…" : "Nothing has been recorded yet."}</p>
          ) : (
            <ul>
              {items.map((item) => (
                <li key={item.id}>
                  <button
                    type="button"
                    onClick={() => setSelected(item.id)}
                    aria-pressed={current?.id === item.id}
                    className={clsx(
                      "flex h-[46px] w-full items-center gap-3 border-t border-slate-100 px-3 text-left text-[13px] first:border-t-0",
                      current?.id === item.id ? "bg-brand-50" : "hover:bg-slate-50"
                    )}
                  >
                    <span className="w-24 shrink-0 tabular-nums text-slate-600">{whenShort(item.ts)}</span>
                    <span className="w-32 shrink-0 truncate text-slate-800" title={item.actor.email ?? undefined}>{item.actor.name}</span>
                    <span className="min-w-0 flex-1 truncate text-slate-800">{item.summary}</span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
        <Pager page={page} pageSize={size} total={q.data?.total ?? 0} onPage={setPage} />
      </div>
      <div className="hidden min-h-0 overflow-hidden rounded-lg border border-slate-200 bg-white lg:block">
        <ActivityDetail item={current} />
      </div>
    </div>
  );
}
