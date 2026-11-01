"use client";

import { clsx } from "clsx";
import * as React from "react";

import { Button } from "@/components/ui";

/**
 * A page that fits the window with no page scroll (DEF-010). The height is
 * the window less the top bar (3.5rem, border included) and the main
 * padding (3rem, 4rem from lg). The header keeps
 * its height and the body takes the rest; panels inside the body set
 * `min-h-0` and page or tab their own content instead of growing the page.
 * Below the md breakpoint the page flows normally so phones can scroll.
 */
export function FitPage({ header, children, className }: { header?: React.ReactNode; children: React.ReactNode; className?: string }) {
  return (
    <div className={clsx("flex flex-col gap-3 md:h-[calc(100dvh-3.5rem-3rem)] md:min-h-[560px] md:overflow-hidden lg:h-[calc(100dvh-3.5rem-4rem)]", className)}>
      {header ? <div className="shrink-0">{header}</div> : null}
      <div className="flex min-h-0 flex-1 flex-col gap-3">{children}</div>
    </div>
  );
}

/** A bordered panel that fills its share of a FitPage and never grows it. */
export function Panel({ title, actions, children, className, bodyClassName }: {
  title?: React.ReactNode;
  actions?: React.ReactNode;
  children: React.ReactNode;
  className?: string;
  bodyClassName?: string;
}) {
  return (
    <section className={clsx("flex min-h-0 flex-col overflow-hidden rounded-lg border border-slate-200 bg-white", className)}>
      {title || actions ? (
        <div className="flex shrink-0 items-center gap-3 border-b border-slate-200 px-4 py-2.5">
          {title ? <h2 className="text-[15px] font-semibold text-slate-900">{title}</h2> : null}
          {actions ? <div className="ml-auto flex items-center gap-2">{actions}</div> : null}
        </div>
      ) : null}
      <div className={clsx("min-h-0 flex-1", bodyClassName)}>{children}</div>
    </section>
  );
}

/** Rows that fit a panel of the given height; keeps paged tables screen-sized. */
export function usePageSize(rowHeight: number, fallback = 10) {
  const ref = React.useRef<HTMLDivElement>(null);
  const [size, setSize] = React.useState(fallback);
  React.useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      const rows = Math.floor(entry.contentRect.height / rowHeight);
      setSize(Math.max(3, rows));
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [rowHeight]);
  return { ref, size };
}

/** "Showing 11–20 of 1,234 · Previous · Page 2 of 124 · Next" footer for paged lists. */
export function Pager({ page, pageSize, total, onPage, className }: {
  page: number;
  pageSize: number;
  total: number;
  onPage: (page: number) => void;
  className?: string;
}) {
  const pages = Math.max(1, Math.ceil(total / pageSize));
  const from = total === 0 ? 0 : (page - 1) * pageSize + 1;
  const to = Math.min(page * pageSize, total);
  const fmt = (n: number) => n.toLocaleString();
  return (
    <div className={clsx("flex shrink-0 items-center gap-2 border-t border-slate-200 px-3 py-2 text-[13px] text-slate-600", className)}>
      <span>{total === 0 ? "Nothing to show" : `Showing ${fmt(from)}–${fmt(to)} of ${fmt(total)}`}</span>
      <div className="ml-auto flex items-center gap-1.5">
        <Button variant="secondary" size="sm" aria-label="First page" disabled={page <= 1} onClick={() => onPage(1)}>«</Button>
        <Button variant="secondary" size="sm" disabled={page <= 1} onClick={() => onPage(page - 1)}>Previous</Button>
        <span className="px-1.5">Page {fmt(Math.min(page, pages))} of {fmt(pages)}</span>
        <Button variant="secondary" size="sm" disabled={page >= pages} onClick={() => onPage(page + 1)}>Next</Button>
        <Button variant="secondary" size="sm" aria-label="Last page" disabled={page >= pages} onClick={() => onPage(pages)}>»</Button>
      </div>
    </div>
  );
}
