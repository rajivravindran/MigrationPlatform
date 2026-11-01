"use client";

import { clsx } from "clsx";
import Link from "next/link";

/**
 * Design / Versions / Activity switch for a template's pages. The designer
 * header places it too, so the three views read as one template.
 */
export function TemplateTabs({ templateId, current }: { templateId: number | string; current: "design" | "versions" | "activity" }) {
  const tabs = [
    { id: "design", label: "Design", href: `/templates/${templateId}` },
    { id: "versions", label: "Versions", href: `/templates/${templateId}/versions` },
    { id: "activity", label: "Activity", href: `/templates/${templateId}/activity` }
  ] as const;
  return (
    <nav aria-label="Template views" className="flex gap-1 rounded-lg border border-slate-200 bg-white p-[3px]">
      {tabs.map((t) => (
        <Link
          key={t.id}
          href={t.href}
          aria-current={t.id === current ? "page" : undefined}
          className={clsx(
            "rounded-md px-3 py-1.5 text-[13px]",
            t.id === current ? "bg-brand-50 font-semibold text-brand-700" : "text-slate-600 hover:bg-slate-50 hover:text-slate-900"
          )}
        >
          {t.label}
        </Link>
      ))}
    </nav>
  );
}
