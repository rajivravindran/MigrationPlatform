"use client";

import { useQuery } from "@tanstack/react-query";

import { apiFetch } from "@/lib/api";

/** An active data key as the designer needs it (BL-005). Never key material. */
export type DataKeyOption = { name: string; label?: string; current_version: number };

/** The organization's active data keys, for Protect steps. */
export function useDataKeys() {
  return useQuery({
    queryKey: ["crypto-keys", "active"],
    queryFn: () => apiFetch<{ items: DataKeyOption[] }>("/crypto-keys?include_revoked=false"),
    staleTime: 30_000
  });
}
