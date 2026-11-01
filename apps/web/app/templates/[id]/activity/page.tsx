"use client";

import { useQuery } from "@tanstack/react-query";
import { useParams } from "next/navigation";

import { ActivityFeed } from "@/components/activity";
import { FitPage } from "@/components/layout";
import { TemplateTabs } from "@/components/template-tabs";
import { Breadcrumbs, ErrorState } from "@/components/ui";
import { apiFetch } from "@/lib/api";

/** A template's history across all its versions (DEF-015). */
export default function TemplateActivityPage() {
  const { id } = useParams<{ id: string }>();
  const tplQ = useQuery({
    queryKey: ["template", id],
    queryFn: () => apiFetch<{ id: number; name: string; version: number }>(`/rule-templates/${id}`)
  });
  const name = tplQ.data?.name ?? "Template";
  return (
    <FitPage
      header={
        <div className="flex flex-wrap items-center gap-3">
          <div className="min-w-0">
            <Breadcrumbs items={[{ label: "Templates", href: "/templates" }, { label: name, href: `/templates/${id}` }, { label: "Activity" }]} />
            <h1 className="text-2xl font-semibold tracking-tight text-slate-950">{name} · activity</h1>
          </div>
          <div className="ml-auto">
            <TemplateTabs templateId={id} current="activity" />
          </div>
        </div>
      }
    >
      {tplQ.isError ? <ErrorState error={tplQ.error} retry={() => tplQ.refetch()} /> : <ActivityFeed entity="template" entityId={id} className="flex-1" />}
    </FitPage>
  );
}
