"use client";

import { PlanEditor } from "@/components/plans/PlanEditor";
import { Breadcrumbs, EmptyState, PageHeader } from "@/components/ui";
import { useMe } from "@/lib/auth";
import { useCan } from "@/lib/can";

export default function NewPlanPage() {
  const me = useMe();
  const canPlan = useCan("manage_plans");
  if (me.data && !canPlan) {
    return <EmptyState title="You can't design plans here" hint="Designing a plan needs the operator, editor or admin role, outside the read-only Executive workspace." />;
  }
  return (
    <div className="space-y-6">
      <PageHeader
        title="Design a plan"
        eyebrow={<Breadcrumbs items={[{ label: "Plans", href: "/plans" }, { label: "New" }]} />}
        description="Lay out the steps of the migration and what each must wait for. No files are needed now: they arrive later, and each one is held until the steps it depends on have completed."
      />
      <PlanEditor />
    </div>
  );
}
