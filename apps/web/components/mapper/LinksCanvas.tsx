"use client";

import { clsx } from "clsx";
import { Crosshair, ListOrdered, Plus, Trash2 } from "lucide-react";
import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import ReactFlow, {
  Background,
  BaseEdge,
  ControlButton,
  Controls,
  EdgeLabelRenderer,
  Handle,
  MiniMap,
  Position,
  getBezierPath,
  type Connection,
  type Edge,
  type EdgeProps,
  type EdgeTypes,
  type Node,
  type NodeProps,
  type NodeTypes,
  type ReactFlowInstance
} from "reactflow";
import "reactflow/dist/style.css";
import { toast } from "sonner";

import { useTheme } from "@/lib/theme";

import { builtinFor } from "./builtins";
import { NEW_DEST_ID, NODE_H, linkGraph, linkInto, nearestNode, tidyOrder, type LinkEdge, type LinkGraph, type LinkNode } from "./links";
import {
  cryptoPlaceholder,
  display,
  sampleInput,
  sourceFields,
  stepKind,
  stepName,
  stepValues,
  traceFor,
  valueAt,
  type FieldRow,
  type LinkSource,
  type PreviewRow,
  type TemplateJson
} from "./model";
import { inputLabel, type Selection } from "./PipelineRows";
import { StepTag, stepSurface } from "./ui";

type Props = {
  tpl: TemplateJson;
  call: string;
  rows: FieldRow[];
  /** The sample record whose values the nodes show. */
  record?: Record<string, unknown>;
  /** The preview of that record, when one ran. */
  previewRow?: PreviewRow;
  selection: Selection;
  /** While a step is being added on a link: where it goes. */
  addAt: number | null;
  canEdit: boolean;
  onSelectRow: (row: FieldRow) => void;
  onSelectStep: (row: FieldRow, index: number) => void;
  onLink: (row: FieldRow, source: LinkSource, add: boolean) => void;
  onUnlink: (row: FieldRow, field?: string) => void;
  onAddStepAt: (row: FieldRow, at: number) => void;
  onNewDestination: (source: LinkSource | null) => void;
  onMapField: () => void;
  status: React.ReactNode;
};

const builtinName = (fn: string) => builtinFor(fn)?.name;

const TARGET_LABEL: Record<FieldRow["kind"], string> = { body: "Body", path: "Path", query: "Query", header: "Header" };

type Tone = "source" | "missing" | "response" | "lookup" | "fixed" | "python" | "builtin" | "library" | "crypto" | "dest" | "dest-error" | "new";

type NodeData = {
  node: LinkNode;
  tone: Tone;
  chip?: string;
  step?: FieldRow["steps"][number];
  title: string;
  value: string;
  valueTone: "plain" | "ok" | "error" | "muted" | "crypto";
  /** Hover text: the full value or error. */
  hint?: string;
  label: string;
  pending: boolean;
  eligible: boolean;
  selected: boolean;
  targetHandle: boolean;
  sourceHandle: boolean;
  connectableSource: boolean;
  connectableTarget: boolean;
  onActivate: (id: string, shift: boolean) => void;
  onKey: (id: string, e: React.KeyboardEvent<HTMLButtonElement>) => void;
  onFocusNode: (id: string, el: HTMLButtonElement) => void;
};

type EdgeData = {
  link: LinkEdge;
  hovered: boolean;
  selected: boolean;
  insert: boolean;
  /** + Step is offered on this link. */
  canAdd: boolean;
  onAdd: (link: LinkEdge) => void;
  onRemove: (link: LinkEdge) => void;
  onHover: (id: string | null) => void;
};

/* ------------------------------------------------------------- nodes */

const SURFACE: Record<Tone, string> = {
  source: "border-slate-300 bg-slate-50",
  missing: "border-rose-300 bg-rose-50",
  response: "border-emerald-300 bg-emerald-50",
  lookup: "border-emerald-300 bg-emerald-50",
  fixed: "border-slate-300 bg-white border-dashed",
  python: "border-violet-300 bg-violet-50",
  builtin: stepSurface("builtin"),
  library: stepSurface("library"),
  crypto: stepSurface("crypto"),
  dest: "border-brand-200 bg-brand-50",
  "dest-error": "border-rose-300 bg-rose-50",
  new: "border-dashed border-slate-300 bg-white"
};

const VALUE_TONE: Record<NodeData["valueTone"], string> = {
  plain: "text-slate-600",
  ok: "text-emerald-700",
  error: "text-rose-700",
  muted: "text-slate-400",
  crypto: "text-amber-800"
};

const HANDLE = "!h-3 !w-3 !rounded-full !border-2 !border-white";

function LinkNodeView({ data }: NodeProps<NodeData>) {
  const { node } = data;
  const isStep = node.kind === "step";
  return (
    <div style={{ width: node.width, height: NODE_H }} className="relative">
      {data.targetHandle ? (
        <Handle
          type="target"
          position={Position.Left}
          isConnectable={data.connectableTarget}
          className={clsx(HANDLE, data.connectableTarget ? "!bg-brand-500" : "!bg-slate-400 !opacity-0")}
        />
      ) : null}
      <button
        type="button"
        data-link-node={node.id}
        aria-label={data.label}
        aria-pressed={node.kind === "source" || node.kind === "response" ? data.pending : undefined}
        title={data.hint}
        onClick={(e) => data.onActivate(node.id, e.shiftKey)}
        onKeyDown={(e) => data.onKey(node.id, e)}
        onFocus={(e) => data.onFocusNode(node.id, e.currentTarget)}
        className={clsx(
          "flex h-full w-full flex-col justify-center rounded-lg border px-2 text-left shadow-sm transition-shadow",
          SURFACE[data.tone],
          node.kind === "new" && "items-center text-slate-600 hover:bg-slate-50",
          data.pending && "ring-2 ring-brand-500 ring-offset-2 ring-offset-white",
          data.selected && "outline outline-2 outline-offset-2 outline-brand-500",
          data.eligible && !data.pending && "ring-2 ring-emerald-400/80 hover:ring-emerald-500",
          !data.eligible && !data.pending && "hover:shadow-md"
        )}
      >
        {node.kind === "new" ? (
          <span className="flex items-center gap-1 text-xs font-semibold">
            <Plus className="h-3.5 w-3.5" aria-hidden /> New destination field
          </span>
        ) : (
          <>
            <span className="flex min-w-0 items-center gap-1.5">
              {isStep && data.step ? <StepTag step={data.step} /> : null}
              {data.chip ? (
                <span className="shrink-0 rounded bg-slate-200/70 px-1 py-px text-[9.5px] font-semibold uppercase tracking-wide text-slate-700">{data.chip}</span>
              ) : null}
              <span className={clsx("truncate font-mono text-[12.5px] font-semibold", data.tone === "missing" ? "text-rose-800" : data.tone === "dest" ? "text-brand-800" : "text-slate-900")}>
                {data.title}
              </span>
            </span>
            <span className={clsx("block truncate font-mono text-[11.5px]", VALUE_TONE[data.valueTone])}>{data.value}</span>
          </>
        )}
      </button>
      {data.sourceHandle ? (
        <Handle
          type="source"
          position={Position.Right}
          isConnectable={data.connectableSource}
          className={clsx(HANDLE, data.connectableSource ? "!bg-sky-500" : "!bg-slate-400 !opacity-0")}
        />
      ) : null}
    </div>
  );
}

function ColumnHead({ data }: NodeProps<{ label: string; width: number }>) {
  return (
    <div style={{ width: data.width }} className="pointer-events-none select-none truncate px-1 text-[11.5px] font-semibold uppercase tracking-wide text-slate-500">
      {data.label}
    </div>
  );
}

const nodeTypes: NodeTypes = { link: memo(LinkNodeView), head: memo(ColumnHead) };

/* ------------------------------------------------------------- edges */

/** A point along React Flow's left-to-right bezier, for labels near an end. */
function bezierPoint(sx: number, sy: number, tx: number, ty: number, t: number) {
  const off = Math.abs(tx - sx) * 0.5;
  const c1x = sx + off;
  const c2x = tx - off;
  const u = 1 - t;
  return {
    x: u * u * u * sx + 3 * u * u * t * c1x + 3 * u * t * t * c2x + t * t * t * tx,
    y: u * u * u * sy + 3 * u * u * t * sy + 3 * u * t * t * ty + t * t * t * ty
  };
}

function LinkEdgeView({ id, sourceX, sourceY, targetX, targetY, sourcePosition, targetPosition, style, data }: EdgeProps<EdgeData>) {
  const [path, lx, ly] = getBezierPath({ sourceX, sourceY, sourcePosition, targetX, targetY, targetPosition });
  if (!data) return <BaseEdge id={id} path={path} style={style} />;
  const { link } = data;
  const order = link.order ? bezierPoint(sourceX, sourceY, targetX, targetY, 0.18) : null;
  const showTools = data.hovered || data.selected || data.insert;
  return (
    <>
      <BaseEdge id={id} path={path} style={style} interactionWidth={18} />
      {order ? (
        <EdgeLabelRenderer>
          <span
            style={{ transform: `translate(-50%, -50%) translate(${order.x}px, ${order.y}px)` }}
            className="pointer-events-none absolute rounded-full border border-slate-300 bg-white px-1.5 font-mono text-[10px] font-semibold text-slate-700"
            title="Input order"
          >
            {link.order}
          </span>
        </EdgeLabelRenderer>
      ) : null}
      {showTools ? (
        <EdgeLabelRenderer>
          <div
            // Above the link, so the link itself stays clickable (to select it).
            style={{ transform: `translate(-50%, -100%) translate(${lx}px, ${ly - 3}px)`, pointerEvents: "all" }}
            className="nodrag nopan absolute flex items-center gap-0.5"
            data-testid={`link-tools-${id}`}
            onMouseEnter={() => data.onHover(id)}
            onMouseLeave={() => data.onHover(null)}
          >
            {data.insert ? (
              <span className="rounded-full bg-brand-600 px-1.5 py-px text-[10.5px] font-semibold text-white shadow-sm" title="The step you choose goes here">
                here
              </span>
            ) : (
              <>
                {data.canAdd ? (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      data.onAdd(link);
                    }}
                    className="whitespace-nowrap rounded-full border border-brand-300 bg-white px-1.5 py-px text-[10.5px] font-semibold text-brand-700 shadow-sm hover:bg-brand-50"
                  >
                    + Step
                  </button>
                ) : null}
                {data.selected ? (
                  <button
                    type="button"
                    aria-label="Remove this link"
                    title="Remove this link"
                    onClick={(e) => {
                      e.stopPropagation();
                      data.onRemove(link);
                    }}
                    className="rounded-full border border-rose-300 bg-white p-0.5 text-rose-700 shadow-sm hover:bg-rose-50"
                  >
                    <Trash2 className="h-3 w-3" aria-hidden />
                  </button>
                ) : null}
              </>
            )}
          </div>
        </EdgeLabelRenderer>
      ) : null}
    </>
  );
}

const edgeTypes: EdgeTypes = { link: LinkEdgeView };

/* ----------------------------------------------------------- helpers */

const HEAD_Y = -30;
const MIN_READABLE_ZOOM = 0.6;
const FIT_HEIGHT_ZOOM = 0.8;
/** Room left of the content for the zoom controls, and right padding. */
const INSET_L = 60;
const INSET_R = 24;

/** Zoom (at most `maxZoom`, at least readable) and x offset that fit a width beside the controls. */
function fitWidth(boxWidth: number, width: number, maxZoom: number) {
  const room = boxWidth - INSET_L - INSET_R;
  const zoom = Math.max(MIN_READABLE_ZOOM, Math.min(maxZoom, room / width));
  const x = width * zoom <= room ? INSET_L + (room - width * zoom) / 2 : INSET_L;
  return { zoom, x };
}

function isEditable(t: EventTarget | null) {
  const el = t as HTMLElement | null;
  if (!el || !el.closest) return false;
  return !!el.closest("input, textarea, select, [contenteditable=true], .monaco-editor");
}

function sourceOf(node: LinkNode | undefined): LinkSource | null {
  if (!node) return null;
  if (node.kind === "source" && node.field && !node.missing) return { kind: "field", field: node.field };
  if (node.kind === "response" && node.response) return { kind: "response", step: node.response.step, path: node.response.path };
  return null;
}

function sourceText(s: LinkSource) {
  return s.kind === "field" ? s.field : `${s.step} → ${s.path}`;
}

/**
 * Links view of one call: the file's fields on the left, each value's steps
 * in the middle and what is sent on the right, joined by links. Click a
 * source then a destination to link them; select a link to add a step on it
 * or remove it. The canvas pans and zooms inside its panel.
 */
export function LinksCanvas({
  tpl,
  call,
  rows,
  record,
  previewRow,
  selection,
  addAt,
  canEdit,
  onSelectRow,
  onSelectStep,
  onLink,
  onUnlink,
  onAddStepAt,
  onNewDestination,
  onMapField,
  status
}: Props) {
  const { theme } = useTheme();
  const wrapRef = useRef<HTMLDivElement>(null);
  const bannerRef = useRef<HTMLDivElement>(null);
  const flow = useRef<ReactFlowInstance | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const [selectedLink, setSelectedLink] = useState<string | null>(null);
  const [hoverNode, setHoverNode] = useState<string | null>(null);
  const [hoverEdge, setHoverEdge] = useState<string | null>(null);
  const hoverTimer = useRef<number | undefined>(undefined);

  const schema = sourceFields(tpl);
  // Destinations line up with the fields they read: sorted when the view
  // opens, on a new call and on Tidy, not on every edit (nodes stay put while linking).
  const [tidyTick, setTidyTick] = useState(0);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const order = useMemo(() => tidyOrder(rows, schema), [call, tidyTick]);
  const graph: LinkGraph = useMemo(() => linkGraph(rows, schema, order), [rows, schema, order]);
  const byId = useMemo(() => new Map(graph.nodes.map((n) => [n.id, n])), [graph]);
  const rowById = useMemo(() => new Map(rows.map((r) => [r.id, r])), [rows]);
  const link = selectedLink ? graph.edges.find((e) => e.id === selectedLink) ?? null : null;
  const pendingNode = pending ? byId.get(pending) : undefined;
  const pendingSource = sourceOf(pendingNode);

  // A new call or a changed template clears what was half done.
  useEffect(() => {
    setPending(null);
    setSelectedLink(null);
  }, [call]);
  useEffect(() => setSelectedLink(null), [rows]);
  useEffect(() => {
    if (pending && !byId.has(pending)) setPending(null);
  }, [byId, pending]);

  /* -------------------------------------------------------- viewport */

  /** Fit the width at a readable size and start at the top (dozens of fields stay legible). */
  const fitTop = useCallback(
    (duration = 0) => {
      const inst = flow.current;
      const box = wrapRef.current?.getBoundingClientRect();
      if (!inst || !box || box.width === 0) return;
      const h = graph.height - HEAD_Y;
      // Fit the width; fit the height only while text stays readable, then pan (scroll) down.
      const { zoom, x } = fitWidth(box.width, graph.width, Math.min(1, Math.max(FIT_HEIGHT_ZOOM, (box.height - 48) / h)));
      const y = 16 - HEAD_Y * zoom;
      inst.setViewport({ x, y, zoom }, { duration });
    },
    [graph.width, graph.height]
  );
  const fitKey = `${call}`;
  const fitted = useRef<string | null>(null);
  useEffect(() => {
    if (fitted.current === fitKey) return;
    const t = window.setTimeout(() => {
      fitTop();
      fitted.current = fitKey;
    }, 30);
    return () => window.clearTimeout(t);
  }, [fitKey, fitTop]);

  // A step column added or removed changes the width: keep every column in
  // view (zoom out only if needed) and keep the top of the view where it was.
  const lastWidth = useRef(graph.width);
  useEffect(() => {
    if (lastWidth.current === graph.width) return;
    lastWidth.current = graph.width;
    const inst = flow.current;
    const box = wrapRef.current?.getBoundingClientRect();
    if (!inst || !box || box.width === 0) return;
    const { y, zoom } = inst.getViewport();
    const next = fitWidth(box.width, graph.width, zoom);
    inst.setViewport({ x: next.x, y: (y / zoom) * next.zoom, zoom: next.zoom }, { duration: 200 });
  }, [graph.width]);

  /** Pan a node into view (keyboard focus), keeping the zoom. */
  const reveal = useCallback(
    (id: string) => {
      const inst = flow.current;
      const n = byId.get(id);
      const box = wrapRef.current?.getBoundingClientRect();
      // Focus can scroll the canvas's clipped boxes; React Flow positions by transform only.
      wrapRef.current?.querySelectorAll<HTMLElement>(".react-flow, .react-flow__renderer, .react-flow__pane, .react-flow__viewport").forEach((el) => {
        if (el.scrollTop || el.scrollLeft) {
          el.scrollTop = 0;
          el.scrollLeft = 0;
        }
      });
      if (!inst || !n || !box) return;
      const { x, y, zoom } = inst.getViewport();
      const left = n.x * zoom + x;
      const top = n.y * zoom + y;
      const right = left + n.width * zoom;
      const bottom = top + NODE_H * zoom;
      const m = 12;
      if (left >= m && top >= m && right <= box.width - m && bottom <= box.height - 48) return;
      inst.setCenter(n.x + n.width / 2, n.y + NODE_H / 2, { zoom, duration: 150 });
    },
    [byId]
  );

  // Keep the value being edited in view (e.g. a destination just added from the dialog).
  useEffect(() => {
    if (!selection) return;
    const id = selection.step === null ? `dst:${selection.rowId}` : `step:${selection.rowId}#${selection.step}`;
    if (!byId.has(id)) return;
    const t = window.setTimeout(() => reveal(id), 60);
    return () => window.clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selection?.rowId, selection?.step]);

  const focusNode = useCallback((id: string) => {
    const el = wrapRef.current?.querySelector<HTMLButtonElement>(`[data-link-node="${CSS.escape(id)}"]`);
    el?.focus();
  }, []);

  /* --------------------------------------------------------- actions */

  const rowOf = useCallback((node: LinkNode | undefined) => (node ? rowById.get(node.rowIds[0]) : undefined), [rowById]);

  const linkTo = useCallback(
    (target: LinkNode, source: LinkSource, add: boolean) => {
      if (!canEdit) return;
      if (target.kind === "new") return onNewDestination(source);
      const row = rowOf(target);
      if (!row) return;
      onLink(row, source, add);
    },
    [canEdit, onLink, onNewDestination, rowOf]
  );

  const canAddOn = useCallback(
    (e: LinkEdge) => {
      const row = rowById.get(e.rowId);
      if (!row || !canEdit || !row.canHaveSteps) return false;
      // A Protect step stays last: nothing goes after it.
      return !(e.at > 0 && row.steps[e.at - 1]?.$crypto);
    },
    [rowById, canEdit]
  );

  const addOn = useCallback(
    (e: LinkEdge) => {
      const row = rowById.get(e.rowId);
      if (!row || !canAddOn(e)) return;
      setSelectedLink(e.id);
      onAddStepAt(row, e.at);
    },
    [rowById, canAddOn, onAddStepAt]
  );

  const removeLink = useCallback(
    (e: LinkEdge) => {
      const row = rowById.get(e.rowId);
      if (!row || !canEdit) return;
      setSelectedLink(null);
      onUnlink(row, e.field);
    },
    [rowById, canEdit, onUnlink]
  );

  const activate = useCallback(
    (id: string, shift: boolean) => {
      const node = byId.get(id);
      if (!node) return;
      setSelectedLink(null);
      const src = sourceOf(node);
      if (src) {
        if (!canEdit) return;
        setPending((p) => (p === id ? null : id));
        return;
      }
      if (node.kind === "source" && node.missing) {
        toast.message(`"${node.field}" is not a field of the source`, { description: "Sample a file that has it, or link its values to another field." });
        return;
      }
      if (node.kind === "new") {
        if (canEdit) onNewDestination(pendingSource);
        return;
      }
      const row = rowOf(node);
      if (!row) return;
      if (pendingSource && (node.kind === "dest" || (node.kind === "step" && node.index === 0))) {
        linkTo(node, pendingSource, shift);
        return;
      }
      if (pendingSource && node.kind === "step") {
        toast.message("A value enters its pipeline at the start", { description: "Link to the first step or to the destination." });
        return;
      }
      if (node.kind === "step" && row.kind === "body") onSelectStep(row, node.index ?? 0);
      else onSelectRow(row);
    },
    [byId, canEdit, linkTo, onNewDestination, onSelectRow, onSelectStep, pendingSource, rowOf]
  );

  const onKey = useCallback(
    (id: string, e: React.KeyboardEvent<HTMLButtonElement>) => {
      const dirs: Record<string, "up" | "down" | "left" | "right"> = { ArrowUp: "up", ArrowDown: "down", ArrowLeft: "left", ArrowRight: "right" };
      if (dirs[e.key]) {
        e.preventDefault();
        const next = nearestNode(graph, id, dirs[e.key]);
        if (next) focusNode(next.id);
        return;
      }
      if (e.key === "Enter") {
        // Shift+Enter adds a source as another input, like Shift+click.
        e.preventDefault();
        activate(id, e.shiftKey);
        return;
      }
      const into = linkInto(graph, id);
      if (!into) return;
      if (e.key === "+" || e.key === "=") {
        e.preventDefault();
        addOn(into);
      } else if (e.key === "Delete" || e.key === "Backspace") {
        e.preventDefault();
        e.stopPropagation();
        setSelectedLink(into.id);
        window.setTimeout(() => bannerRef.current?.querySelector<HTMLButtonElement>("[data-remove-link]")?.focus(), 0);
      }
    },
    [graph, focusNode, activate, addOn]
  );

  const onFocusNode = useCallback(
    (id: string, el: HTMLButtonElement) => {
      if (el.matches(":focus-visible")) reveal(id);
    },
    [reveal]
  );

  const onHoverEdge = useCallback((id: string | null) => {
    window.clearTimeout(hoverTimer.current);
    if (id) setHoverEdge(id);
    else hoverTimer.current = window.setTimeout(() => setHoverEdge(null), 160);
  }, []);

  // Esc stops linking; Delete removes the selected link.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setPending(null);
        setSelectedLink(null);
        return;
      }
      if ((e.key === "Delete" || e.key === "Backspace") && link && !isEditable(e.target)) {
        e.preventDefault();
        removeLink(link);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [link, removeLink]);

  /* ------------------------------------------------------ highlighting */

  const focusRows = useMemo(() => {
    const out = new Set<string>();
    const add = (ids: string[] | undefined) => ids?.forEach((i) => out.add(i));
    if (pending) add(byId.get(pending)?.rowIds);
    if (hoverNode) add(byId.get(hoverNode)?.rowIds);
    if (hoverEdge) add([graph.edges.find((e) => e.id === hoverEdge)?.rowId ?? ""]);
    if (link) add([link.rowId]);
    if (selection) add([selection.rowId]);
    out.delete("");
    return out;
  }, [pending, hoverNode, hoverEdge, link, selection, byId, graph.edges]);

  /* ------------------------------------------------------- flow nodes */

  const stepPreview = previewRow?.steps.find((s) => s.step === call);

  const nodes: Node[] = useMemo(() => {
    const out: Node[] = [];
    const first = (kind: LinkNode["kind"]) => graph.nodes.find((n) => n.kind === kind);
    const heads: [string, LinkNode | undefined, number][] = [
      ["From the file", first("source"), HEAD_Y],
      ["Other inputs", first("source"), graph.otherY ?? NaN],
      ["Steps · value after each", first("step"), HEAD_Y],
      ["Sent as", first("dest") ?? first("new"), HEAD_Y]
    ];
    for (const [label, n, y] of heads) {
      if (!n || Number.isNaN(y)) continue;
      out.push({ id: `head:${label}`, type: "head", position: { x: n.x, y }, data: { label, width: n.width + 40 }, draggable: false, selectable: false, connectable: false, focusable: false });
    }

    for (const n of graph.nodes) {
      const row = n.kind === "source" || n.kind === "response" || n.kind === "new" ? undefined : rowById.get(n.rowIds[0]);
      const base = {
        node: n,
        pending: pending === n.id,
        selected: false,
        eligible: false,
        targetHandle: false,
        sourceHandle: false,
        connectableSource: false,
        connectableTarget: false,
        valueTone: "plain" as NodeData["valueTone"],
        onActivate: activate,
        onKey,
        onFocusNode
      };
      let d: NodeData;
      switch (n.kind) {
        case "source": {
          const v = record && n.field !== undefined ? record[n.field] : undefined;
          const feeds = n.rowIds.length;
          d = {
            ...base,
            tone: n.missing ? "missing" : "source",
            title: n.field ?? "",
            value: n.missing ? "not in the source" : record ? display(v) : n.fieldType ?? "—",
            valueTone: n.missing ? "error" : record ? "plain" : "muted",
            hint: n.missing ? `${n.field} is not a field of the source` : record ? display(v) : undefined,
            label: `Source field ${n.field}${feeds ? `, feeds ${feeds} value${feeds === 1 ? "" : "s"}` : ", not linked"}${canEdit ? ". Enter to link it" : ""}`,
            sourceHandle: true,
            connectableSource: canEdit && !n.missing
          };
          break;
        }
        case "response":
          d = {
            ...base,
            tone: "response",
            chip: "Response",
            title: n.response?.path ?? "",
            value: `response of ${n.response?.step}`,
            valueTone: "muted",
            hint: `Response of call ${n.response?.step} at ${n.response?.path}`,
            label: `Response of ${n.response?.step} at ${n.response?.path}${canEdit ? ". Enter to link it" : ""}`,
            sourceHandle: true,
            connectableSource: canEdit
          };
          break;
        case "lookup":
        case "fixed":
        case "python": {
          const sample = row ? sampleInput(row, record) : undefined;
          const chip = n.kind === "lookup" ? "Parent" : n.kind === "fixed" ? "Fixed" : "$py";
          const title = row ? (n.kind === "fixed" ? display(row.input.kind === "literal" ? row.input.value : undefined) : n.kind === "python" && row.input.kind === "python" ? row.input.expr : inputLabel(row)) : "";
          d = {
            ...base,
            tone: n.kind,
            chip,
            title,
            value: n.kind === "lookup" ? "migrated parent record" : n.kind === "fixed" ? "fixed value" : "Python expression",
            valueTone: "muted",
            hint: row ? `${inputLabel(row)}${sample !== undefined ? ` · ${display(sample)}` : ""}` : undefined,
            label: `${n.kind === "lookup" ? "Parent record" : n.kind === "fixed" ? "Fixed value" : "Python expression"} ${title} for ${row?.label}. Enter to edit it`,
            selected: !!row && selection?.rowId === row.id && selection.step === null,
            targetHandle: n.kind === "lookup",
            sourceHandle: true
          };
          break;
        }
        case "step": {
          const s = row?.steps[n.index ?? 0];
          const trace = row ? traceFor(previewRow, call, row.path) : undefined;
          const v = stepValues(trace, n.index ?? 0);
          const kind = s ? stepKind(s) : "builtin";
          const shown = s?.$crypto ? cryptoPlaceholder(s.$crypto) : null;
          d = {
            ...base,
            tone: kind,
            step: s,
            title: s ? stepName(s, builtinName) : "",
            value: shown ?? (v.error ? `error: ${v.error}` : v.ran ? display(v.after) : trace?.error ? "not run" : "…"),
            valueTone: shown ? "crypto" : v.error ? "error" : v.ran ? "ok" : "muted",
            hint: shown ? "Runs only when the job sends the call" : v.error ?? (v.ran ? display(v.after) : undefined),
            label: `Step ${(n.index ?? 0) + 1} of ${row?.label}: ${s ? stepName(s, builtinName) : ""}${v.ran ? `, value after it ${display(v.after)}` : ""}. Enter to open it`,
            selected: !!row && selection?.rowId === row.id && selection.step === n.index,
            eligible: !!pendingSource && n.index === 0 && canEdit,
            targetHandle: true,
            sourceHandle: true,
            connectableTarget: canEdit && n.index === 0
          };
          break;
        }
        case "dest": {
          if (!row) continue;
          const sample = sampleInput(row, record);
          const rowError = stepPreview?.errors?.find((e) => e.location === row.label)?.error;
          const final = row.kind === "body" ? (stepPreview?.payload ? valueAt(stepPreview.payload, row.path) : row.steps.length ? undefined : sample) : sample;
          d = {
            ...base,
            tone: rowError ? "dest-error" : "dest",
            chip: TARGET_LABEL[row.kind],
            title: row.label,
            value: rowError ? `error: ${rowError}` : display(final),
            valueTone: rowError ? "error" : "plain",
            hint: rowError ?? display(final),
            label: `Destination ${TARGET_LABEL[row.kind].toLowerCase()} ${row.label}${pendingSource ? `. Enter to link ${sourceText(pendingSource)} to it` : ". Enter to open it"}`,
            selected: selection?.rowId === row.id && selection.step === null,
            eligible: !!pendingSource && canEdit,
            targetHandle: true,
            connectableTarget: canEdit
          };
          break;
        }
        case "new":
          if (!canEdit) continue;
          d = {
            ...base,
            tone: "new",
            title: "New destination field",
            value: "",
            label: pendingSource ? `New destination field from ${sourceText(pendingSource)}` : "New destination field",
            eligible: !!pendingSource,
            targetHandle: true,
            connectableTarget: true
          };
          break;
      }
      // nopan: a press on a node is a click (pick, link, open), never the start of a pan.
      out.push({ id: n.id, type: "link", className: "nopan", position: { x: n.x, y: n.y }, data: d, draggable: false, selectable: false, connectable: canEdit, focusable: false });
    }
    return out;
  }, [graph, rowById, record, previewRow, stepPreview, call, pending, pendingSource, selection, canEdit, activate, onKey, onFocusNode]);

  /* ------------------------------------------------------- flow edges */

  // The focused values' links are drawn last, on top: where links leave one
  // source together, the one being worked on is the one hovered and clicked.
  const edges: Edge<EdgeData>[] = useMemo(
    () =>
      [...graph.edges.filter((e) => !focusRows.has(e.rowId)), ...graph.edges.filter((e) => focusRows.has(e.rowId))].map((e) => {
        const focused = focusRows.has(e.rowId);
        const dim = focusRows.size > 0 && !focused;
        const selected = link?.id === e.id;
        const insert = addAt !== null && selection?.rowId === e.rowId && selection.step === null && e.at === addAt;
        const stroke = selected || insert ? "rgb(var(--c-brand-600))" : focused ? "rgb(var(--c-brand-500))" : "rgb(var(--c-slate-400))";
        return {
          id: e.id,
          source: e.source,
          target: e.target,
          type: "link",
          focusable: false,
          selectable: false,
          data: {
            link: e,
            hovered: hoverEdge === e.id,
            selected,
            insert,
            canAdd: canAddOn(e),
            onAdd: addOn,
            onRemove: removeLink,
            onHover: onHoverEdge
          },
          style: {
            stroke,
            strokeWidth: selected || insert ? 3.5 : focused ? 2.5 : 1.75,
            strokeDasharray: insert ? "7 5" : undefined,
            opacity: dim ? 0.28 : 1
          }
        };
      }),
    [graph.edges, focusRows, link, addAt, selection, hoverEdge, canAddOn, addOn, removeLink, onHoverEdge]
  );

  /* ---------------------------------------------------- connect (drag) */

  const isValidConnection = useCallback(
    (c: Connection) => {
      const s = c.source ? byId.get(c.source) : undefined;
      const t = c.target ? byId.get(c.target) : undefined;
      return !!sourceOf(s) && !!t && (t.kind === "dest" || t.kind === "new" || (t.kind === "step" && t.index === 0));
    },
    [byId]
  );
  const onConnect = useCallback(
    (c: Connection) => {
      const s = sourceOf(c.source ? byId.get(c.source) : undefined);
      const t = c.target ? byId.get(c.target) : undefined;
      if (s && t) linkTo(t, s, false);
    },
    [byId, linkTo]
  );

  /* ----------------------------------------------------------- banner */

  const nodeName = (id: string) => {
    const n = byId.get(id);
    if (!n) return id;
    if (n.kind === "source") return n.field ?? id;
    if (n.kind === "response") return `${n.response?.step} ${n.response?.path}`;
    const row = rowById.get(n.rowIds[0]);
    if (n.kind === "step" && row) return stepName(row.steps[n.index ?? 0], builtinName);
    if (n.kind === "dest" && row) return row.label;
    return row ? inputLabel(row) : id;
  };
  const linkRow = link ? rowById.get(link.rowId) : undefined;
  const partial = !!link?.field && linkRow?.input.kind === "field" && linkRow.input.fields.length > 1;
  const stepCount = linkRow?.steps.length ?? 0;
  const addBlocked = link && linkRow && !canAddOn(link)
    ? !canEdit
      ? "Read-only"
      : !linkRow.canHaveSteps
        ? linkRow.kind === "body"
          ? "A fixed value or $py expression takes no steps; link a source to it first."
          : "Path, query and header values take no steps; protect one in the Field panel."
        : "A Protect step stays last; add steps before it."
    : null;

  const feedsCount = pendingNode?.rowIds.length ?? 0;
  // A map only once the canvas holds more than a panel shows at a readable size.
  const minimap = graph.height > 900 || graph.width > 1400;

  return (
    <>
      <div
        ref={bannerRef}
        data-testid="links-hint"
        className={clsx(
          // Room for two lines, so selecting a link does not move the canvas.
          "flex min-h-[46px] shrink-0 items-center gap-2 border-b px-4 py-1.5 text-xs",
          link || pendingSource ? "border-brand-200 bg-brand-50 text-brand-900" : "border-slate-200 bg-slate-50 text-slate-600"
        )}
      >
        {link && linkRow ? (
          <>
            <p className="line-clamp-2 min-w-0 flex-1 leading-snug">
              <span className="whitespace-nowrap">
                Link <strong className="font-mono">{nodeName(link.source)}</strong> → <strong className="font-mono">{nodeName(link.target)}</strong>
                {link.target !== `dst:${linkRow.id}` ? <> · for <span className="font-mono">{linkRow.label}</span></> : null}
              </span>
              {canEdit ? (
                <span className="text-slate-600">
                  {" "}
                  · Remove {partial ? `drops ${link.field} from the inputs of ${linkRow.label}; its steps stay.` : `stops sending ${linkRow.label}${stepCount ? ` and deletes its ${stepCount} step${stepCount === 1 ? "" : "s"} too` : ""} (Undo in the message).`}
                </span>
              ) : null}
            </p>
            {canEdit ? (
              <>
                <button
                  type="button"
                  disabled={!!addBlocked}
                  title={addBlocked ?? "Add a transformation at this point"}
                  onClick={() => addOn(link)}
                  className="shrink-0 rounded-md border border-brand-300 bg-white px-2 py-1 font-semibold text-brand-700 hover:bg-brand-50 disabled:opacity-50"
                >
                  + Step here
                </button>
                <button
                  type="button"
                  data-remove-link
                  onClick={() => removeLink(link)}
                  className="shrink-0 rounded-md border border-rose-300 bg-white px-2 py-1 font-semibold text-rose-700 hover:bg-rose-50"
                >
                  Remove link
                </button>
              </>
            ) : null}
            <button type="button" onClick={() => setSelectedLink(null)} className="shrink-0 rounded-md px-2 py-1 text-slate-600 hover:bg-white">
              Close
            </button>
          </>
        ) : pendingSource ? (
          <>
            <p className="min-w-0 flex-1 truncate">
              Linking from <strong className="font-mono">{sourceText(pendingSource)}</strong>
              {feedsCount ? ` (feeds ${feedsCount})` : ""}: click each destination it should feed, or <em>New destination field</em>. Shift+click adds it as another input. Esc when done.
            </p>
            <button type="button" onClick={() => setPending(null)} className="shrink-0 rounded-md border border-brand-200 bg-white px-2 py-1 font-semibold text-brand-700 hover:bg-brand-50">
              Done
            </button>
          </>
        ) : (
          <p className="min-w-0 flex-1 truncate" title="Keyboard: Tab to a node, Enter to pick a source, Enter on a destination to link it. Arrow keys move between nodes; on a step or destination, + adds a step before it and Delete selects the link into it.">
            {canEdit ? (
              <>
                <strong>Click</strong> a source, then a destination, to link them directly. Select a link to add a step on it or remove it. Dragging from a dot works too.
              </>
            ) : (
              "Each value: where it comes from, its steps and what is sent. Click a step or a destination to see its settings."
            )}
          </p>
        )}
      </div>
      <div ref={wrapRef} className="links-canvas relative min-h-0 flex-1 bg-slate-50/60" data-testid="links-canvas">
        <ReactFlow
          nodes={nodes}
          edges={edges}
          nodeTypes={nodeTypes}
          edgeTypes={edgeTypes}
          onInit={(inst) => {
            flow.current = inst;
            window.requestAnimationFrame(() => fitTop());
          }}
          onConnect={onConnect}
          isValidConnection={isValidConnection}
          onEdgeClick={(_, e) => {
            const d = e.data as EdgeData | undefined;
            if (!d) return;
            setPending(null);
            setSelectedLink((cur) => (cur === e.id ? null : e.id));
          }}
          // Node mouse handlers also give React Flow's non-draggable nodes their pointer events.
          onNodeMouseEnter={(_, n) => setHoverNode(n.type === "link" ? n.id : null)}
          onNodeMouseLeave={() => setHoverNode(null)}
          onEdgeMouseEnter={(_, e) => onHoverEdge(e.id)}
          onEdgeMouseLeave={() => onHoverEdge(null)}
          onPaneClick={() => {
            setPending(null);
            setSelectedLink(null);
          }}
          nodesDraggable={false}
          nodesConnectable={canEdit}
          nodesFocusable={false}
          edgesFocusable={false}
          elementsSelectable={false}
          disableKeyboardA11y
          deleteKeyCode={null}
          selectionKeyCode={null}
          multiSelectionKeyCode={null}
          zoomOnDoubleClick={false}
          panOnScroll
          zoomOnPinch
          connectionRadius={36}
          minZoom={0.15}
          maxZoom={1.5}
          connectionLineStyle={{ stroke: "rgb(var(--c-brand-500))", strokeWidth: 2.5 }}
          proOptions={{ hideAttribution: true }}
        >
          <Background gap={18} size={1} color={theme === "light" ? "#cbd5e1" : "#283449"} />
          <Controls showInteractive={false} fitViewOptions={{ padding: 0.08, minZoom: 0.15 }}>
            <ControlButton onClick={() => fitTop(200)} title="Readable size, from the top" aria-label="Readable size, from the top">
              <Crosshair aria-hidden />
            </ControlButton>
            <ControlButton onClick={() => setTidyTick((t) => t + 1)} title="Tidy: line destinations up with the fields they read" aria-label="Tidy: line destinations up with the fields they read">
              <ListOrdered aria-hidden />
            </ControlButton>
          </Controls>
          {minimap ? (
            <MiniMap
              pannable
              zoomable
              style={{ width: 150, height: 100 }}
              nodeColor={(n) => {
                const k = (n.data as NodeData | undefined)?.node?.kind;
                const light = theme === "light";
                if (k === "source") return light ? "#7dd3fc" : "#1e5283";
                if (k === "step") return light ? "#c4b5fd" : "#533d8e";
                if (k === "dest") return light ? "#a5b4fc" : "#3c5aa0";
                return light ? "#cbd5e1" : "#344158";
              }}
            />
          ) : null}
        </ReactFlow>
      </div>
      <div className="flex shrink-0 items-center gap-3 border-t border-slate-200 px-4 py-2 text-xs text-slate-600">
        {canEdit ? (
          <button type="button" onClick={onMapField} className="rounded-md border border-dashed border-slate-400 bg-white px-2.5 py-1.5 text-[13px] text-slate-700 hover:bg-slate-50">
            + Map a field
          </button>
        ) : null}
        <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm border border-slate-300 bg-slate-50" aria-hidden />File field</span>
        <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm border border-brand-200 bg-brand-50" aria-hidden />Built-in</span>
        <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm border border-violet-300 bg-violet-50" aria-hidden />Python</span>
        <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-sm border border-amber-300 bg-amber-50" aria-hidden />Protect</span>
        <span className="ml-auto min-w-0 truncate text-right">{status}</span>
      </div>
    </>
  );
}
