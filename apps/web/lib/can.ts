"use client";

import { useMe, type Me } from "./auth";
import { useWorkspace } from "./workspace";

/**
 * Actions a page may offer. A button for an action is shown only when the
 * account's role allows it (the API enforces the same rule) and the current
 * workspace is not read-only (DEF-002: the Executive workspace never offers
 * actions).
 */
export type Action =
  | "start_job"
  | "control_job"
  | "resolve_exception"
  | "edit_template"
  | "publish_template"
  | "manage_python_library"
  | "manage_credentials"
  | "manage_campaigns"
  | "manage_plans"
  | "manage_releases"
  | "approve_release"
  | "view_activity";

const ROLES: Record<Action, Me["role"][]> = {
  start_job: ["admin", "editor", "operator"],
  control_job: ["admin", "editor", "operator"],
  resolve_exception: ["admin", "editor", "operator"],
  edit_template: ["admin", "editor"],
  publish_template: ["admin", "editor"],
  manage_python_library: ["admin", "editor"],
  manage_credentials: ["admin"],
  manage_campaigns: ["admin", "editor", "operator"],
  manage_plans: ["admin", "editor", "operator"],
  manage_releases: ["admin", "editor"],
  approve_release: ["admin"],
  view_activity: ["admin"]
};

export function roleCan(role: Me["role"] | undefined, action: Action): boolean {
  return !!role && ROLES[action].includes(role);
}

/** Whether the signed-in user may take `action` here. */
export function useCan(action: Action): boolean {
  const me = useMe();
  const { workspace } = useWorkspace();
  if (workspace === "executive" && action !== "view_activity") return false;
  return roleCan(me.data?.role, action);
}
