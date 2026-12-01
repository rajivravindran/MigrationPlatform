"use client";

import { keepPreviousData, useQuery } from "@tanstack/react-query";

import { apiFetch } from "@/lib/api";

/** Python library (DEF-006): `/python-modules` API shapes and queries. */

export type LibParam = { name: string; default: unknown };
export type LibFunction = { name: string; params: LibParam[]; doc: string };

export type UsedBy = {
  template_id: number;
  template_key: string;
  template_name: string;
  template_version: number;
  published: boolean;
  module_versions: string[];
  functions: string[];
};

export type ModuleSummary = {
  name: string;
  description: string | null;
  updated_at: string;
  version_count: number;
  latest_version: string | null;
  latest_created_at: string | null;
  functions: LibFunction[];
  used_by_count: number;
  used_by: UsedBy[];
};

export type ModuleVersion = {
  version: string;
  sha256: string;
  functions: LibFunction[];
  imports: string[];
  filename: string | null;
  created_at: string;
  created_by: number | null;
  created_by_email: string | null;
  release_id: number | null;
};

export type ModuleDetail = {
  name: string;
  description: string | null;
  created_at: string;
  latest_version: string | null;
  versions: ModuleVersion[];
  used_by: UsedBy[];
};

export type ModuleSource = {
  name: string;
  version: string;
  source: string;
  sha256: string;
  functions: LibFunction[];
  imports: string[];
  filename: string | null;
  created_at: string;
  created_by_email: string | null;
  warnings?: string[];
  unchanged?: boolean;
};

export type ModuleList = { items: ModuleSummary[]; total: number; limit: number; offset: number };

export function useModules(opts: { q?: string; limit?: number; offset?: number } = {}) {
  const params = new URLSearchParams();
  if (opts.q) params.set("q", opts.q);
  params.set("limit", String(opts.limit ?? 200));
  params.set("offset", String(opts.offset ?? 0));
  return useQuery({
    queryKey: ["python-modules", opts.q ?? "", opts.limit ?? 200, opts.offset ?? 0],
    queryFn: () => apiFetch<ModuleList>(`/python-modules?${params.toString()}`),
    // Keep the current list while a new search loads: without it the page
    // swaps the list (and its search box) for a loading state on every
    // keystroke, and the box loses focus after the first letter.
    placeholderData: keepPreviousData
  });
}

export function useModule(name: string | null | undefined) {
  return useQuery({
    queryKey: ["python-module", name],
    queryFn: () => apiFetch<ModuleDetail>(`/python-modules/${encodeURIComponent(name!)}`),
    enabled: !!name
  });
}

export function useModuleSource(name: string | null | undefined, version: string | null | undefined) {
  return useQuery({
    queryKey: ["python-module-source", name, version],
    queryFn: () =>
      apiFetch<ModuleSource>(`/python-modules/${encodeURIComponent(name!)}/versions/${encodeURIComponent(version!)}`),
    enabled: !!name && !!version,
    staleTime: Infinity
  });
}

export function uploadModule(body: { name: string; source: string; version?: string; filename?: string }) {
  return apiFetch<ModuleSource>("/python-modules", { method: "POST", body: JSON.stringify(body) });
}

/** A module name from a file name: `hotel-helpers.py` → `hotel_helpers`. */
export function moduleNameFromFile(filename: string): string {
  const base = filename.replace(/\.py$/i, "").replace(/[^A-Za-z0-9_]/g, "_").replace(/^[^A-Za-z]+/, "");
  return (base || "module").slice(0, 64);
}

export const MODULE_NAME_RE = /^[A-Za-z][A-Za-z0-9_]{0,63}$/;
export const MODULE_VERSION_RE = /^[0-9]+(\.[0-9]+){0,2}$/;

/** Validation errors from a 422 upload response (`error.details.errors`). */
export function uploadErrors(details: unknown): string[] {
  if (typeof details === "object" && details !== null && Array.isArray((details as { errors?: unknown }).errors)) {
    return ((details as { errors: unknown[] }).errors).map(String);
  }
  return [];
}

export function formatDefault(v: unknown): string {
  if (v === null || v === undefined) return "";
  return typeof v === "string" ? v : JSON.stringify(v);
}
