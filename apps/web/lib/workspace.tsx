"use client";

import { createContext, useContext, useEffect, useMemo, useState } from "react";

import { useMe, type Me } from "./auth";

/**
 * Role-specific workspaces (product plan "User experiences").
 *
 * A workspace is a view of the product for one kind of user: what the home
 * page leads with and which areas the sidebar offers. It changes what is shown,
 * never what is permitted — every action is still authorized by the API with
 * the account's role. A person whose role grants several workspaces can
 * switch between them; the choice is remembered in this browser only.
 */
export type Workspace = "operator" | "designer" | "coordinator" | "executive" | "admin";

export const WORKSPACES: Record<
  Workspace,
  { label: string; who: string; lead: string }
> = {
  operator: {
    label: "Migration operator",
    who: "Operator",
    lead: "Run packages, investigate failures, recover and reconcile."
  },
  designer: {
    label: "Mapping designer",
    who: "Designer",
    lead: "Map source fields, preview and test, publish releases."
  },
  coordinator: {
    label: "Migration coordinator",
    who: "Coordinator",
    lead: "Order packages, watch dependencies, unblock the next wave."
  },
  executive: {
    label: "Executive",
    who: "Executive",
    lead: "What is being migrated, migrated and reconciled totals, what is blocked and the forecast. Read-only."
  },
  admin: {
    label: "Administrator",
    who: "Administrator",
    lead: "Connections, credentials, access, limits and installation health."
  }
};

/** Workspaces each account role may open. Server roles stay the authority. */
export function workspacesFor(role: Me["role"] | undefined): Workspace[] {
  switch (role) {
    case "admin":
      return ["operator", "designer", "coordinator", "executive", "admin"];
    case "editor":
      return ["designer", "executive"];
    case "operator":
      return ["operator", "coordinator", "executive"];
    case "viewer":
      return ["executive"];
    default:
      return ["executive"];
  }
}

export type NavItem = {
  href: string;
  label: string;
  icon:
    | "overview"
    | "jobs"
    | "packages"
    | "campaigns"
    | "plans"
    | "dependencies"
    | "templates"
    | "python"
    | "connectors"
    | "credentials"
    | "schedules"
    | "releases"
    | "activity"
    | "settings"
    | "exceptions";
};

/**
 * Sidebar areas per workspace, most-used first (DEF-001, approved designs
 * 2026-10-30). Runs are called "Jobs" everywhere, and every workspace that
 * shows Templates also shows Jobs, so a template can be run in one click.
 * The Executive workspace offers only read-only status views (DEF-002).
 */
export function navFor(ws: Workspace): NavItem[] {
  switch (ws) {
    case "coordinator":
      return [
        { href: "/", label: "Overview", icon: "overview" },
        { href: "/dependencies", label: "Dependencies", icon: "dependencies" },
        { href: "/plans", label: "Plans", icon: "plans" },
        { href: "/batches", label: "Packages", icon: "packages" },
        { href: "/jobs", label: "Jobs", icon: "jobs" },
        { href: "/exceptions", label: "Exceptions", icon: "exceptions" }
      ];
    case "operator":
      return [
        { href: "/", label: "Overview", icon: "overview" },
        { href: "/plans", label: "Plans", icon: "plans" },
        { href: "/jobs", label: "Jobs", icon: "jobs" },
        { href: "/exceptions", label: "Exceptions", icon: "exceptions" },
        { href: "/batches", label: "Packages", icon: "packages" },
        { href: "/schedules", label: "Schedules", icon: "schedules" }
      ];
    case "designer":
      return [
        { href: "/", label: "Overview", icon: "overview" },
        { href: "/templates", label: "Templates", icon: "templates" },
        { href: "/python-library", label: "Python library", icon: "python" },
        { href: "/jobs", label: "Jobs", icon: "jobs" },
        { href: "/connectors", label: "Sources", icon: "connectors" },
        { href: "/releases", label: "Releases", icon: "releases" }
      ];
    case "executive":
      return [
        { href: "/", label: "Overview", icon: "overview" },
        { href: "/campaigns", label: "Campaigns", icon: "campaigns" }
      ];
    case "admin":
      return [
        { href: "/", label: "Overview", icon: "overview" },
        { href: "/connectors", label: "Connections", icon: "connectors" },
        { href: "/settings/credentials", label: "Credentials", icon: "credentials" },
        { href: "/templates", label: "Templates", icon: "templates" },
        { href: "/python-library", label: "Python library", icon: "python" },
        { href: "/jobs", label: "Jobs", icon: "jobs" },
        { href: "/releases", label: "Releases", icon: "releases" },
        { href: "/activity", label: "Activity", icon: "activity" },
        { href: "/settings", label: "Settings", icon: "settings" }
      ];
  }
}

/** The nav item a path belongs to: the longest matching href wins, so
 * /settings/credentials highlights Credentials, not Settings. */
export function activeNavHref(items: NavItem[], pathname: string | null): string | undefined {
  const path = pathname ?? "/";
  let best: string | undefined;
  for (const item of items) {
    const hit = item.href === "/" ? path === "/" : path === item.href || path.startsWith(item.href + "/");
    if (hit && (!best || item.href.length > best.length)) best = item.href;
  }
  return best;
}

const KEY = "migration.workspace";

type Ctx = {
  workspace: Workspace;
  available: Workspace[];
  setWorkspace: (ws: Workspace) => void;
  role?: Me["role"];
};

const WorkspaceContext = createContext<Ctx>({
  workspace: "operator",
  available: ["operator"],
  setWorkspace: () => {}
});

export function WorkspaceProvider({ children }: { children: React.ReactNode }) {
  const me = useMe();
  const role = me.data?.role;
  const available = useMemo(() => workspacesFor(role), [role]);
  const [chosen, setChosen] = useState<Workspace | null>(null);

  useEffect(() => {
    try {
      const saved = window.localStorage.getItem(KEY) as Workspace | null;
      if (saved && saved in WORKSPACES) setChosen(saved);
    } catch {}
  }, []);

  const workspace: Workspace = chosen && available.includes(chosen) ? chosen : available[0];

  const value = useMemo<Ctx>(
    () => ({
      workspace,
      available,
      role,
      setWorkspace: (ws) => {
        if (!available.includes(ws)) return;
        setChosen(ws);
        try {
          window.localStorage.setItem(KEY, ws);
        } catch {}
      }
    }),
    [workspace, available, role]
  );

  return <WorkspaceContext.Provider value={value}>{children}</WorkspaceContext.Provider>;
}

export function useWorkspace() {
  return useContext(WorkspaceContext);
}
