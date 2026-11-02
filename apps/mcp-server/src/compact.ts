/**
 * Helpers that keep tool results small: pick the fields an agent needs,
 * truncate long strings, and page arrays with a uniform envelope.
 */

export const DEFAULT_PAGE_SIZE = 20;
export const MAX_PAGE_SIZE = 100;
/** Longest string kept in a compact result (error messages, payload previews). */
export const MAX_STRING = 500;

export type Page<T> = {
  items: T[];
  page: number;
  page_size: number;
  /** Total when the API reports one; otherwise the count seen so far. */
  total?: number;
  has_more: boolean;
  /** Opaque cursor for APIs that page by cursor; pass it back as `cursor`. */
  next_cursor?: string | null;
};

export function clampPage(page?: number, pageSize?: number): { page: number; pageSize: number } {
  return {
    page: Math.max(1, Math.floor(page ?? 1)),
    pageSize: Math.min(MAX_PAGE_SIZE, Math.max(1, Math.floor(pageSize ?? DEFAULT_PAGE_SIZE)))
  };
}

/** Pages an array the API returned whole. */
export function pageArray<T>(all: T[], page?: number, pageSize?: number): Page<T> {
  const p = clampPage(page, pageSize);
  const start = (p.page - 1) * p.pageSize;
  return {
    items: all.slice(start, start + p.pageSize),
    page: p.page,
    page_size: p.pageSize,
    total: all.length,
    has_more: start + p.pageSize < all.length
  };
}

/** Wraps a page the API itself produced (offset or page based). */
export function pageFromApi<T>(items: T[], page: number, pageSize: number, total?: number, nextCursor?: string | null): Page<T> {
  const has_more = total !== undefined ? page * pageSize < total : nextCursor != null || items.length === pageSize;
  return { items, page, page_size: pageSize, total, has_more, next_cursor: nextCursor ?? undefined };
}

export function truncate(value: unknown, max = MAX_STRING): unknown {
  if (typeof value === "string") {
    return value.length > max ? `${value.slice(0, max)}… (${value.length - max} more chars)` : value;
  }
  if (Array.isArray(value)) return value.map((v) => truncate(v, max));
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) out[k] = truncate(v, max);
    return out;
  }
  return value;
}

/** Copies only `keys` from `obj`, skipping undefined values. */
export function pick<T extends Record<string, unknown>>(obj: T | null | undefined, keys: string[]): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (!obj) return out;
  for (const k of keys) {
    if (obj[k] !== undefined) out[k] = obj[k];
  }
  return out;
}

/** The keys agents need from a template row (never the whole schema_json). */
export function compactTemplate(t: Record<string, unknown>) {
  const schema = (t.schema_json ?? {}) as Record<string, unknown>;
  const source = (schema.source ?? {}) as Record<string, unknown>;
  const destination = (schema.destination ?? {}) as Record<string, unknown>;
  const steps = Array.isArray(schema.steps) ? (schema.steps as unknown[]).length : undefined;
  return {
    ...pick(t, ["id", "template_key", "version", "name", "published", "created_at"]),
    source_type: source.type,
    destination: destination.url ?? (steps !== undefined ? `${steps} steps` : undefined)
  };
}

export function compactJob(j: Record<string, unknown>) {
  const totals = (j.totals_json ?? {}) as Record<string, unknown>;
  return {
    ...pick(j, [
      "id",
      "status",
      "execution_mode",
      "rule_template_id",
      "rule_template_version",
      "template_name",
      "template_key",
      "batch_id",
      "campaign_name",
      "expected_rows",
      "created_at",
      "started_at",
      "finished_at",
      "last_error"
    ]),
    totals: pick(totals, ["total", "processed", "succeeded", "failed", "unresolved", "skipped", "pending", "running"]),
    source: pick((j.source ?? {}) as Record<string, unknown>, ["filename", "size", "kind"])
  };
}

export function compactException(e: Record<string, unknown>) {
  return truncate(
    pick(e, [
      "job_id",
      "row_index",
      "kind",
      "state",
      "cause",
      "message",
      "last_error",
      "assignee_id",
      "assignee_email",
      "resolved_at",
      "resolution",
      "template_name",
      "step",
      "http_status"
    ])
  );
}
