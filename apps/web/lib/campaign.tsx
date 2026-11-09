"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { createContext, useContext, useEffect, useMemo, useState } from "react";

import { apiFetch } from "./api";
import { useMe } from "./auth";

/**
 * Campaign and environment context (product plan P1).
 *
 * The environment is the installation's (Development, UAT or Production are
 * separate installations), reported by the API — never chosen here. The
 * campaign is chosen per browser: it scopes the migration, package and plan
 * lists, and new submissions are recorded in it. "All campaigns" shows
 * everything; submissions then go to the organization's default campaign.
 * The API authorizes and records the campaign; this context only remembers
 * the choice.
 */
export type Campaign = {
  id: number;
  campaign_key: string;
  name: string;
  description?: string | null;
  is_default: boolean;
  jobs?: number;
  batches?: number;
  plans?: number;
};

export type Installation = { environment: "development" | "uat" | "production"; installation_id: string };

export const ENVIRONMENT_LABEL: Record<Installation["environment"], string> = {
  development: "Development",
  uat: "UAT",
  production: "Production"
};

/** Display label for a stored environment value; truthful when absent. */
export function environmentLabel(env?: string | null): string {
  if (!env) return "Environment not recorded";
  return ENVIRONMENT_LABEL[env as Installation["environment"]] ?? env;
}

const KEY = "migration.campaign";

type Ctx = {
  campaigns: Campaign[];
  /** The selected campaign, or null for "All campaigns". */
  selected: Campaign | null;
  /** The campaign new submissions are recorded in. */
  submitTo: Campaign | null;
  environment?: Installation["environment"];
  select: (id: number | null) => void;
  create: (name: string) => Promise<Campaign>;
  /** Query-string fragment that scopes a list to the selected campaign. */
  listFilter: string;
};

const CampaignContext = createContext<Ctx>({
  campaigns: [],
  selected: null,
  submitTo: null,
  select: () => {},
  create: async () => {
    throw new Error("no campaign context");
  },
  listFilter: ""
});

export function CampaignProvider({ children }: { children: React.ReactNode }) {
  const me = useMe();
  const qc = useQueryClient();
  const signedIn = !!me.data;
  const campaigns = useQuery({
    queryKey: ["campaigns"],
    queryFn: () => apiFetch<{ items: Campaign[] }>("/campaigns"),
    enabled: signedIn
  });
  const installation = useQuery({
    queryKey: ["installation"],
    queryFn: () => apiFetch<Installation>("/installation"),
    enabled: signedIn,
    staleTime: Infinity
  });
  const [chosen, setChosen] = useState<number | null>(null);

  useEffect(() => {
    try {
      const saved = window.localStorage.getItem(KEY);
      if (saved) setChosen(Number(saved) || null);
    } catch {}
  }, []);

  const createCampaign = useMutation({
    mutationFn: (name: string) => apiFetch<Campaign>("/campaigns", { method: "POST", body: JSON.stringify({ name }) }),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["campaigns"] })
  });

  const value = useMemo<Ctx>(() => {
    const items = campaigns.data?.items ?? [];
    // A remembered campaign that no longer exists (another account, another
    // installation) falls back to "All campaigns".
    const selected = items.find((c) => c.id === chosen) ?? null;
    const submitTo = selected ?? items.find((c) => c.is_default) ?? null;
    const select = (id: number | null) => {
      setChosen(id);
      try {
        if (id) window.localStorage.setItem(KEY, String(id));
        else window.localStorage.removeItem(KEY);
      } catch {}
    };
    return {
      campaigns: items,
      selected,
      submitTo,
      environment: installation.data?.environment,
      select,
      create: async (name: string) => {
        const c = await createCampaign.mutateAsync(name);
        select(c.id);
        return c;
      },
      listFilter: selected ? `campaign_id=${selected.id}` : ""
    };
  }, [campaigns.data, installation.data, chosen, createCampaign]);

  return <CampaignContext.Provider value={value}>{children}</CampaignContext.Provider>;
}

export function useCampaign() {
  return useContext(CampaignContext);
}

/**
 * States where a submission will be recorded: the campaign (chosen in the
 * top bar) and the installation environment. Shown beside submit buttons so
 * the scope is explicit before anything starts.
 */
export function SubmissionScope({ campaign }: { campaign?: { name: string } | null }) {
  const { submitTo, environment } = useCampaign();
  const target = campaign ?? submitTo;
  return (
    <p className="text-sm text-slate-500" data-testid="submission-scope">
      Recorded in campaign <span className="text-slate-800">{target?.name ?? "…"}</span> ·{" "}
      <span className="text-slate-800">{environment ? ENVIRONMENT_LABEL[environment] : "environment loading"}</span>
      {campaign ? null : <> · change the campaign in the top bar</>}
    </p>
  );
}

/** Appends the campaign filter to a list path that may already have a query. */
export function withFilter(path: string, filter: string): string {
  if (!filter) return path;
  return path + (path.includes("?") ? "&" : "?") + filter;
}
