/**
 * Sidebar areas per workspace. Plain TypeScript (no React) so `npm test` can
 * check every link against the pages that exist (DEF-018).
 */

export type Workspace = "operator" | "designer" | "coordinator" | "executive" | "admin";

export const ALL_WORKSPACES: Workspace[] = ["operator", "designer", "coordinator", "executive", "admin"];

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

/** Settings → Destination credentials (DEF-013); the admin sidebar's Credentials item. */
export const DESTINATION_CREDENTIALS_HREF = "/settings/destination-credentials";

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
        { href: DESTINATION_CREDENTIALS_HREF, label: "Credentials", icon: "credentials" },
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
 * /settings/destination-credentials highlights Credentials, not Settings. */
export function activeNavHref(items: NavItem[], pathname: string | null): string | undefined {
  const path = pathname ?? "/";
  let best: string | undefined;
  for (const item of items) {
    const hit = item.href === "/" ? path === "/" : path === item.href || path.startsWith(item.href + "/");
    if (hit && (!best || item.href.length > best.length)) best = item.href;
  }
  return best;
}
