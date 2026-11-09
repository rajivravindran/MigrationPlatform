"use client";

import { clsx } from "clsx";
import {
  Boxes,
  Cable,
  CalendarClock,
  ChevronDown,
  Eye,
  FileCode2,
  FileStack,
  Flag,
  GitFork,
  History,
  Network,
  KeyRound,
  LayoutGrid,
  ListChecks,
  LogOut,
  Monitor,
  Moon,
  Settings,
  Sun,
  Tag,
  Workflow
} from "lucide-react";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { useEffect, useRef, useState } from "react";

import { logout, useMe } from "@/lib/auth";
import { ENVIRONMENT_LABEL, useCampaign } from "@/lib/campaign";
import { useCan } from "@/lib/can";
import { useTheme, type ThemePreference } from "@/lib/theme";
import { WORKSPACES, activeNavHref, navFor, useWorkspace, type NavItem } from "@/lib/workspace";

const ICONS: Record<NavItem["icon"], React.ComponentType<{ className?: string }>> = {
  overview: LayoutGrid,
  jobs: Workflow,
  packages: Boxes,
  campaigns: Flag,
  plans: GitFork,
  dependencies: Network,
  templates: FileStack,
  python: FileCode2,
  connectors: Cable,
  credentials: KeyRound,
  schedules: CalendarClock,
  releases: Tag,
  activity: History,
  settings: Settings,
  exceptions: ListChecks
};

function Mark() {
  return (
    <span aria-hidden className="grid h-8 w-8 place-items-center rounded-md bg-brand-500/20 text-brand-700 ring-1 ring-brand-300/40">
      <Workflow className="h-4 w-4" />
    </span>
  );
}

/** True after hydration; the account block depends on browser storage. */
function useMounted() {
  const [m, setM] = useState(false);
  useEffect(() => setM(true), []);
  return m;
}

function initials(email?: string) {
  if (!email) return "?";
  const name = email.split("@")[0];
  const parts = name.split(/[._-]/).filter(Boolean);
  return (parts.length > 1 ? parts[0][0] + parts[1][0] : name.slice(0, 2)).toUpperCase();
}

/**
 * Persistent campaign/environment context (product plan P1). The environment
 * is the installation's and is only displayed; the campaign scopes lists and
 * is where new submissions are recorded.
 */
function CampaignContextBar() {
  const me = useMe();
  const mounted = useMounted();
  const { campaigns, selected, environment, select, create } = useCampaign();
  // DEF-002: hidden in the read-only Executive workspace and for viewers.
  const canCreate = useCan("manage_campaigns");
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  if (!mounted || !me.data) return null;
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim()) return;
    setBusy(true);
    try {
      await create(name.trim());
      setName("");
      setAdding(false);
    } catch {
      // the query client reports the error
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex min-w-0 items-center gap-2 text-sm" data-testid="campaign-context">
      {environment ? (
        <span
          title="This installation's environment. Development, UAT and Production are separate installations."
          className={clsx(
            "inline-flex shrink-0 items-center rounded px-2 py-0.5 text-[11.5px] font-semibold uppercase tracking-wide ring-1",
            environment === "production" ? "bg-rose-50 text-rose-800 ring-rose-200" : "bg-brand-50 text-brand-700 ring-brand-200"
          )}
          data-testid="environment-tag"
        >
          {ENVIRONMENT_LABEL[environment]}
        </span>
      ) : null}
      {adding && canCreate ? (
        <form onSubmit={submit} className="flex items-center gap-1">
          <label className="sr-only" htmlFor="new-campaign">New campaign name</label>
          <input
            id="new-campaign"
            autoFocus
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => e.key === "Escape" && setAdding(false)}
            placeholder="Campaign name"
            className="h-8 w-44 rounded-md border border-slate-300 bg-white px-2 text-sm"
          />
          <button type="submit" disabled={busy || !name.trim()} className="h-8 rounded-md bg-brand-500 px-2.5 text-white disabled:opacity-50">
            Create
          </button>
          <button type="button" onClick={() => setAdding(false)} className="h-8 rounded-md px-2 text-slate-500 hover:text-slate-800">
            Cancel
          </button>
        </form>
      ) : (
        <>
          <label className="sr-only" htmlFor="campaign-select">Campaign</label>
          <select
            id="campaign-select"
            value={selected?.id ?? ""}
            onChange={(e) => select(e.target.value ? Number(e.target.value) : null)}
            className="h-8 max-w-[14rem] truncate rounded-md border border-slate-300 bg-white px-2 text-sm text-slate-900"
            title="Scopes migration, package and plan lists; new submissions are recorded in this campaign (the default campaign when All campaigns is selected)."
          >
            <option value="">All campaigns</option>
            {campaigns.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name}
              </option>
            ))}
          </select>
          {canCreate ? (
            <button type="button" onClick={() => setAdding(true)} className="hidden h-8 shrink-0 rounded-md px-2 text-slate-600 hover:bg-slate-50 hover:text-slate-900 md:inline-block">
              New campaign
            </button>
          ) : null}
        </>
      )}
    </div>
  );
}

/** "Read-only view" pill: the Executive workspace never offers actions (DEF-002). */
function ReadOnlyPill() {
  const { workspace } = useWorkspace();
  const mounted = useMounted();
  if (!mounted || workspace !== "executive") return null;
  return (
    <span
      className="hidden shrink-0 items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs text-slate-600 ring-1 ring-slate-200 sm:inline-flex"
      title="The Executive workspace shows status only; switch workspace to act."
      data-testid="read-only-pill"
    >
      <Eye aria-hidden className="h-3.5 w-3.5" />
      Read-only view
    </span>
  );
}

/**
 * Top bar: product mark, campaign/environment context and theme. Navigation
 * lives only in the sidebar (DEF-001: the old "Operations overview /
 * Migration details" tabs competed with it).
 */
export function Topbar() {
  return (
    <header className="sticky top-0 z-30 border-b border-slate-200 bg-white/95 backdrop-blur">
      {/* 3.5rem including the border, which the page frame and layout subtract. */}
      <div className="flex h-[calc(3.5rem-1px)] items-center gap-4 px-4 sm:px-6">
        <Link href="/" className="flex shrink-0 items-center gap-2.5 text-[15px] font-semibold tracking-tight text-slate-950">
          <Mark />
          <span className="hidden sm:inline">Migration Platform</span>
        </Link>
        <CampaignContextBar />
        <ReadOnlyPill />
        <div className="ml-auto flex items-center gap-2">
          <ThemeSwitch />
        </div>
      </div>
    </header>
  );
}

const THEME_OPTIONS: { value: ThemePreference; label: string; Icon: typeof Sun }[] = [
  { value: "light", label: "Light", Icon: Sun },
  { value: "dark", label: "Dark", Icon: Moon },
  { value: "system", label: "Match system", Icon: Monitor }
];

function ThemeSwitch() {
  const { preference, setPreference } = useTheme();
  return (
    <div className="flex items-center gap-0.5 rounded-lg bg-slate-50 p-1 ring-1 ring-slate-200" role="radiogroup" aria-label="Colour theme">
      {THEME_OPTIONS.map(({ value, label, Icon }) => (
        <button
          key={value}
          type="button"
          role="radio"
          aria-checked={preference === value}
          aria-label={label}
          title={label}
          onClick={() => setPreference(value)}
          className={clsx(
            "rounded-md p-1.5",
            preference === value ? "bg-slate-100 text-slate-950 ring-1 ring-slate-300" : "text-slate-500 hover:text-slate-800"
          )}
        >
          <Icon aria-hidden className="h-4 w-4" />
        </button>
      ))}
    </div>
  );
}

function WorkspaceSwitcher() {
  const { workspace, available, setWorkspace } = useWorkspace();
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const onDoc = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", onDoc);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDoc);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  if (available.length <= 1) {
    return <div className="text-xs text-slate-500">{WORKSPACES[workspace].who}</div>;
  }
  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center justify-between gap-2 rounded-md px-1 py-0.5 text-left text-xs text-slate-500 hover:text-slate-800"
        data-testid="workspace-switcher"
      >
        <span>{WORKSPACES[workspace].who}</span>
        <ChevronDown className="h-3.5 w-3.5" />
      </button>
      {open ? (
        <ul
          role="listbox"
          aria-label="Switch workspace"
          className="absolute bottom-full left-0 z-40 mb-2 w-64 overflow-hidden rounded-lg border border-slate-300 bg-slate-50 py-1 shadow-lg"
        >
          {available.map((ws) => (
            <li key={ws}>
              <button
                type="button"
                role="option"
                aria-selected={ws === workspace}
                onClick={() => {
                  setWorkspace(ws);
                  setOpen(false);
                }}
                className={clsx(
                  "block w-full px-3 py-2 text-left hover:bg-slate-100",
                  ws === workspace ? "text-slate-950" : "text-slate-700"
                )}
              >
                <div className="text-sm">{WORKSPACES[ws].label}</div>
                <div className="text-xs text-slate-500">{WORKSPACES[ws].lead}</div>
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

export function Sidebar() {
  const pathname = usePathname();
  const me = useMe();
  const mounted = useMounted();
  const { workspace } = useWorkspace();
  const items = navFor(workspace);
  const current = activeNavHref(items, pathname);
  return (
    <aside className="sticky top-14 hidden h-[calc(100dvh-3.5rem)] w-[188px] shrink-0 flex-col border-r border-slate-200 bg-white md:flex" aria-label="Workspace">
      <nav aria-label="Primary navigation" className="flex flex-col gap-0.5 overflow-y-auto p-2.5 pt-4">
        {items.map((item) => {
          const Icon = ICONS[item.icon];
          const active = item.href === current;
          return (
            <Link
              key={item.href}
              href={item.href}
              aria-current={active ? "page" : undefined}
              className={clsx(
                "flex items-center gap-2.5 rounded-md px-2.5 py-2 text-sm",
                active ? "bg-brand-50 text-brand-800 ring-1 ring-brand-200" : "text-slate-600 hover:bg-slate-50 hover:text-slate-900"
              )}
            >
              <Icon className="h-4 w-4 shrink-0" aria-hidden />
              {item.label}
            </Link>
          );
        })}
      </nav>
      <div className="mt-auto border-t border-slate-200 p-3">
        {!mounted ? null : me.data ? (
          <div className="flex items-start gap-2.5">
            <span className="grid h-8 w-8 shrink-0 place-items-center rounded-full bg-brand-50 text-xs font-semibold text-brand-700 ring-1 ring-brand-200">
              {initials(me.data.email)}
            </span>
            <div className="min-w-0 flex-1">
              <div className="truncate text-sm text-slate-900" title={me.data.email}>
                {me.data.email.split("@")[0]}
              </div>
              <WorkspaceSwitcher />
            </div>
            <button aria-label="Sign out" className="rounded p-1 text-slate-500 hover:text-slate-900" onClick={logout}>
              <LogOut className="h-4 w-4" />
            </button>
          </div>
        ) : me.isLoading ? null : (
          <Link href="/login" className="block rounded-md bg-brand-500 px-3 py-1.5 text-center text-sm text-white hover:bg-brand-600">
            Sign in
          </Link>
        )}
      </div>
    </aside>
  );
}

/** Small-screen nav: the sidebar areas as a scrolling strip. */
export function MobileNav() {
  const pathname = usePathname();
  const { workspace } = useWorkspace();
  const items = navFor(workspace);
  const current = activeNavHref(items, pathname);
  return (
    <nav aria-label="Primary navigation" className="flex gap-1 overflow-x-auto border-b border-slate-200 bg-white px-3 py-2 md:hidden">
      {items.map((item) => {
        const active = item.href === current;
        return (
          <Link
            key={item.href}
            href={item.href}
            className={clsx("shrink-0 rounded-md px-2.5 py-1.5 text-sm", active ? "bg-brand-50 text-brand-800" : "text-slate-600")}
          >
            {item.label}
          </Link>
        );
      })}
    </nav>
  );
}
