"use client";

import { useQuery } from "@tanstack/react-query";
import Link from "next/link";
import { useParams } from "next/navigation";

import { PlanEditor } from "@/components/plans/PlanEditor";
import { Breadcrumbs, Button, EmptyState, ErrorState, LoadingState, PageHeader } from "@/components/ui";
import { useMe } from "@/lib/auth";
import { useCan } from "@/lib/can";
import { apiFetch } from "@/lib/api";
import type { PlanDetail } from "@/lib/plans";

export default function EditPlanPage() {
  const { id } = useParams<{ id: string }>();
  const { data, isLoading, error } = useQuery({
    queryKey: ["plans", id, "edit"],
    queryFn: () => apiFetch<PlanDetail>(`/plans/${id}`),
    refetchOnWindowFocus: false
  });
  const me = useMe();
  const canPlan = useCan("manage_plans");
  if (me.data && !canPlan) {
    return <EmptyState title="You can't edit plans here" hint="Editing a plan needs the operator, editor or admin role, outside the read-only Executive workspace." action={<Link href={`/plans/${id}`}><Button variant="secondary">View the plan</Button></Link>} />;
  }
  if (isLoading) return <LoadingState label="Loading plan" />;
  if (error || !data) return <ErrorState title="Plan not found" error={error} />;
  const crumbs = [{ label: "Plans", href: "/plans" }, { label: data.plan.name, href: `/plans/${data.plan.id}` }, { label: "Edit" }];
  if (data.plan.status !== "draft") {
    return (
      <div className="space-y-4">
        <PageHeader title={data.plan.name} eyebrow={<Breadcrumbs items={crumbs} />} description={`Version ${data.plan.version} is published and can no longer change. Revise it from the plan page to create version ${data.plan.version + 1}.`} />
        <Link href={`/plans/${data.plan.id}`}><Button variant="secondary">Back to plan</Button></Link>
      </div>
    );
  }
  return (
    <div className="space-y-6">
      <PageHeader title={`Edit ${data.plan.name}`} eyebrow={<Breadcrumbs items={crumbs} />} description={`Draft version ${data.plan.version}.`} />
      <PlanEditor key={data.plan.id} existing={data} />
    </div>
  );
}
