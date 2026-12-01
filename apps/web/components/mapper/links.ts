/**
 * Links view of a call (owner request 2026-11-04): source fields on the
 * left, each field pipeline's steps in the middle and the destination values
 * on the right, with a link for every hop. It is derived from the same rows
 * as the Rows view; edits go through the model (linkSource, unlinkSource,
 * insertStep), so the template JSON stays the only state.
 *
 * Pure TypeScript with type-only imports so it runs under `node --test`.
 */
import type { FieldRow, SourceField } from "./model";

export type LinkNodeKind = "source" | "response" | "lookup" | "fixed" | "python" | "step" | "dest" | "new";

export type LinkNode = {
  id: string;
  kind: LinkNodeKind;
  /** Rows this node belongs to (step, destination, per-value input) or feeds (file field, response). */
  rowIds: string[];
  /** File field name (source). */
  field?: string;
  fieldType?: string;
  /** A field some value reads that the source does not declare. */
  missing?: boolean;
  /** Prior call response (response). */
  response?: { step: string; path: string };
  /** Step position (step). */
  index?: number;
  x: number;
  y: number;
  width: number;
};

export type LinkEdge = {
  id: string;
  source: string;
  target: string;
  rowId: string;
  /** Where a step added on this link goes in the pipeline (0 = first). */
  at: number;
  /** The input field this link carries into a value that reads several. */
  field?: string;
  /** 1-based input order for a value that reads several fields. */
  order?: number;
};

export type LinkGraph = {
  nodes: LinkNode[];
  edges: LinkEdge[];
  width: number;
  height: number;
  /** Top of the "Other inputs" group in the source column, when there is one. */
  otherY: number | null;
};

export const NODE_H = 46;
export const LANE_H = 56;
export const WIDTH = { source: 160, step: 140, dest: 176 } as const;
/** Horizontal room for a link; wide enough for its "+ Step" button. */
export const GAP_X = 56;

export const sourceNodeId = (field: string) => `src:${field}`;
export const responseNodeId = (step: string, path: string) => `resp:${step}|${path}`;
export const stepNodeId = (rowId: string, index: number) => `step:${rowId}#${index}`;
export const destNodeId = (rowId: string) => `dst:${rowId}`;
export const specialNodeId = (rowId: string) => `in:${rowId}`;
export const NEW_DEST_ID = "new-destination";

/** The node a value's input links into: its first step, or the destination itself. */
export function entryNodeId(row: FieldRow): string {
  return row.steps.length ? stepNodeId(row.id, 0) : destNodeId(row.id);
}

/**
 * A tidy order for the destination lanes: by the file position of the
 * (first) field each value reads, so most links run straight across; values
 * with other inputs follow in template order. The view computes it when it
 * opens and on "Tidy", not on every edit, so destinations stay put while
 * links are made.
 */
export function tidyOrder(rows: FieldRow[], schema: SourceField[]): string[] {
  const pos = new Map(schema.map((f, i) => [f.name, i]));
  const rank = (row: FieldRow) => {
    const fields = row.input.kind === "field" ? row.input.fields : [];
    const known = fields.map((f) => pos.get(f)).filter((i): i is number => i !== undefined);
    return known.length ? Math.min(...known) : Infinity;
  };
  return rows
    .map((row, i) => ({ row, i, r: rank(row) }))
    .sort((a, b) => (a.r === b.r ? a.i - b.i : a.r - b.r))
    .map(({ row }) => row.id);
}

/** Rows in `order` (by id); rows it does not name follow in their own order. */
function ordered(rows: FieldRow[], order?: string[]): FieldRow[] {
  if (!order?.length) return rows;
  const at = new Map(order.map((id, i) => [id, i]));
  return rows
    .map((row, i) => ({ row, k: at.has(row.id) ? at.get(row.id)! : order.length + i }))
    .sort((a, b) => a.k - b.k)
    .map(({ row }) => row);
}

/**
 * Nodes and links of one call, in columns: sources, steps (one column per
 * position), destinations. One lane per destination value, in `order` (see
 * tidyOrder) or else the template's order; file fields keep the file's
 * order. Inputs that are not a file field (a prior call's response, a
 * migrated parent record, a fixed value, a $py expression) are listed under
 * the file fields as "Other inputs", one node each (a response read by
 * several values is one node).
 */
export function linkGraph(allRows: FieldRow[], schema: SourceField[], order?: string[]): LinkGraph {
  const rows = ordered(allRows, order);
  const edges: LinkEdge[] = [];

  // Every file field, plus any field a value reads that the file lacks.
  const fields: { name: string; type?: string; missing?: boolean }[] = schema.map((f) => ({ name: f.name, type: f.type }));
  const known = new Set(fields.map((f) => f.name));
  const reads = (row: FieldRow): string[] =>
    row.input.kind === "field" ? row.input.fields : row.input.kind === "lookup" ? row.input.key.flatMap((p) => ("field" in p ? [p.field] : [])) : [];
  for (const row of rows) {
    for (const f of reads(row)) {
      if (!known.has(f)) {
        known.add(f);
        fields.push({ name: f, missing: true });
      }
    }
  }

  const maxSteps = rows.reduce((m, r) => Math.max(m, r.steps.length), 0);
  const stepX = (j: number) => WIDTH.source + GAP_X + j * (WIDTH.step + GAP_X);
  const destX = stepX(maxSteps);
  const laneY = (i: number) => i * LANE_H;

  const feeds = new Map<string, string[]>();
  const feed = (id: string, rowId: string) => {
    const list = feeds.get(id) ?? [];
    if (!list.includes(rowId)) list.push(rowId);
    feeds.set(id, list);
  };

  const sourceNodes: LinkNode[] = fields.map((f, i) => ({
    id: sourceNodeId(f.name),
    kind: "source",
    rowIds: [],
    field: f.name,
    fieldType: f.type,
    missing: f.missing,
    x: 0,
    y: laneY(i),
    width: WIDTH.source
  }));
  const otherNodes: LinkNode[] = [];
  const laneNodes: LinkNode[] = [];
  const responses = new Map<string, LinkNode>();

  rows.forEach((row, lane) => {
    const y = laneY(lane);
    const entry = entryNodeId(row);
    const input = row.input;
    if (input.kind === "field") {
      const several = input.fields.length > 1;
      input.fields.forEach((f, i) => {
        feed(sourceNodeId(f), row.id);
        edges.push({
          id: `${row.id}|0|${f}`,
          source: sourceNodeId(f),
          target: entry,
          rowId: row.id,
          at: 0,
          ...(several ? { field: f, order: i + 1 } : {})
        });
      });
    } else if (input.kind === "response") {
      const id = responseNodeId(input.step, input.path);
      let node = responses.get(id);
      if (!node) {
        node = { id, kind: "response", rowIds: [], response: { step: input.step, path: input.path }, x: 0, y: 0, width: WIDTH.source };
        responses.set(id, node);
        otherNodes.push(node);
      }
      node.rowIds.push(row.id);
      edges.push({ id: `${row.id}|0`, source: id, target: entry, rowId: row.id, at: 0 });
    } else if (input.kind !== "none") {
      const id = specialNodeId(row.id);
      const kind = input.kind === "lookup" ? "lookup" : input.kind === "python" ? "python" : "fixed";
      otherNodes.push({ id, kind, rowIds: [row.id], x: 0, y: 0, width: WIDTH.source });
      edges.push({ id: `${row.id}|0`, source: id, target: entry, rowId: row.id, at: 0 });
      // The parent's business key is read from file fields: they feed this value too.
      if (input.kind === "lookup") for (const f of reads(row)) feed(sourceNodeId(f), row.id);
    }
    row.steps.forEach((_, j) => {
      laneNodes.push({ id: stepNodeId(row.id, j), kind: "step", rowIds: [row.id], index: j, x: stepX(j), y, width: WIDTH.step });
      edges.push({
        id: `${row.id}|${j + 1}`,
        source: stepNodeId(row.id, j),
        target: j + 1 < row.steps.length ? stepNodeId(row.id, j + 1) : destNodeId(row.id),
        rowId: row.id,
        at: j + 1
      });
    });
    laneNodes.push({ id: destNodeId(row.id), kind: "dest", rowIds: [row.id], x: destX, y, width: WIDTH.dest });
  });

  for (const n of sourceNodes) n.rowIds = feeds.get(n.id) ?? [];
  // Other inputs follow the file fields after a gap for their heading.
  const otherY = otherNodes.length ? laneY(fields.length) + LANE_H / 2 : null;
  otherNodes.forEach((n, i) => (n.y = (otherY ?? 0) + LANE_H / 2 + laneY(i)));
  laneNodes.push({ id: NEW_DEST_ID, kind: "new", rowIds: [], x: destX, y: laneY(rows.length), width: WIDTH.dest });

  const nodes = [...sourceNodes, ...otherNodes, ...laneNodes];
  const height = Math.max(...nodes.map((n) => n.y)) + NODE_H;
  return { nodes, edges, width: destX + WIDTH.dest, height, otherY };
}

/**
 * The link entering a node (a step or a destination): the one a keyboard
 * user acts on from that node. For a value that reads several fields the
 * first of them is returned.
 */
export function linkInto(graph: LinkGraph, nodeId: string): LinkEdge | undefined {
  return graph.edges.find((e) => e.target === nodeId);
}

/** The nearest node from `from` in a direction, for arrow-key moves between nodes. */
export function nearestNode(graph: LinkGraph, from: string, dir: "up" | "down" | "left" | "right"): LinkNode | undefined {
  const a = graph.nodes.find((n) => n.id === from);
  if (!a) return undefined;
  const ax = a.x + a.width / 2;
  let best: LinkNode | undefined;
  let bestScore = Infinity;
  for (const b of graph.nodes) {
    if (b.id === a.id) continue;
    const bx = b.x + b.width / 2;
    const dx = bx - ax;
    const dy = b.y - a.y;
    let score: number;
    if (dir === "up" || dir === "down") {
      if (Math.abs(dx) > 1 || (dir === "up" ? dy >= 0 : dy <= 0)) continue;
      score = Math.abs(dy);
    } else {
      if (dir === "left" ? dx >= -1 : dx <= 1) continue;
      // The next column first, then the closest lane in it.
      score = Math.abs(dx) * 1000 + Math.abs(dy);
    }
    if (score < bestScore) {
      bestScore = score;
      best = b;
    }
  }
  return best;
}
