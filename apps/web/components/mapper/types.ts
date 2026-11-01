import type { Edge, Node } from "reactflow";

export const NODE_KINDS = {
  src: { prefix: "src:", x: 40, label: "Source", tone: "source" as const },
  resp: { prefix: "resp:", x: 40, label: "Response", tone: "response" as const },
  dst: { prefix: "dst:", x: 520, label: "Body", tone: "body" as const },
  path: { prefix: "path:", x: 520, label: "Path", tone: "path" as const },
  query: { prefix: "query:", x: 520, label: "Query", tone: "query" as const },
  hdr: { prefix: "hdr:", x: 520, label: "Header", tone: "header" as const }
} as const;

export type NodeKind = keyof typeof NODE_KINDS;
export type TargetKind = Exclude<NodeKind, "src" | "resp">;
export type SourceKind = "src" | "resp";

export type FieldNodeData = {
  label: string;
  kind: NodeKind;
  fieldName: string;
  fieldType?: string;
  /** Partner labels connected to this node (for display) */
  connectedTo?: string[];
  /** True while this node is the pending click-to-connect source */
  selected?: boolean;
  /** True when a source is selected and this target is eligible */
  eligible?: boolean;
  /** True when already mapped (has at least one edge) */
  mapped?: boolean;
  onFieldClick?: (nodeId: string) => void;
};

/** A destination's authentication as a template stores it (`destination.auth`). */
export type AuthType = "bearer" | "basic" | "api_key" | "oauth2_client";
export type DestinationAuth = {
  type: AuthType;
  /** Name of a destination credential (Settings → Destination credentials). */
  secretRef?: string;
  /** api_key: header that carries the value (default X-API-Key). */
  headerName?: string;
  /** oauth2_client: token endpoint, client id and optional scope / audience. */
  tokenUrl?: string;
  clientId?: string;
  scope?: string;
  audience?: string;
  clientAuth?: "basic" | "post";
};

export type StepUI = {
  name: string;
  /** After this step definitively fails: stop (default) or continue. */
  onFailure?: "stop" | "continue";
  nodes: Node<FieldNodeData>[];
  edges: Edge[];
  url: string;
  method: string;
  /** Destination authentication; undefined sends no credential. */
  auth?: DestinationAuth;
  /**
   * Destination settings the designer does not show (idempotencyKey,
   * idempotencyHeader, quota, delivery, lookup, …). Saved back verbatim so a
   * save never drops them (DEF-014).
   */
  destinationExtras?: Record<string, unknown>;
  /** Step settings the designer does not show (description, …), kept the same way. */
  stepExtras?: Record<string, unknown>;
  responseSchema?: Record<string, unknown> | null;
};

export function nodeIdFor(kind: NodeKind, name: string) {
  return `${NODE_KINDS[kind].prefix}${name}`;
}

export function kindOfNode(id: string): NodeKind | null {
  for (const k of Object.keys(NODE_KINDS) as NodeKind[]) {
    if (id.startsWith(NODE_KINDS[k].prefix)) return k;
  }
  return null;
}

export function bareName(id: string) {
  const kind = kindOfNode(id);
  if (!kind) return id;
  return id.slice(NODE_KINDS[kind].prefix.length);
}

/** resp node ids look like `resp:stepName|$.json.path` */
export function respNodeId(step: string, path: string) {
  return `resp:${step}|${path}`;
}

export function parseRespNode(id: string): { step: string; path: string } | null {
  if (!id.startsWith("resp:")) return null;
  const rest = id.slice("resp:".length);
  const sep = rest.indexOf("|");
  if (sep < 0) return null;
  return { step: rest.slice(0, sep), path: rest.slice(sep + 1) };
}

export function isSourceKind(kind: NodeKind | null): kind is SourceKind {
  return kind === "src" || kind === "resp";
}

export function isTargetKind(kind: NodeKind | null): kind is TargetKind {
  return kind === "dst" || kind === "path" || kind === "query" || kind === "hdr";
}

export function isValidFieldConnection(sourceId: string, targetId: string): boolean {
  return isSourceKind(kindOfNode(sourceId)) && isTargetKind(kindOfNode(targetId));
}

/**
 * Vertical pitch between field cards. It must exceed the card's fixed height
 * (FieldNode: 92px) or later cards cover earlier ones and hide their connect
 * handles, which is what stopped a source field from being mapped to a
 * second destination.
 */
export const ROW_H = 108;
export const COL_PAD = 24;
export const CARD_H = 92;

export function layoutY(index: number) {
  return COL_PAD + index * ROW_H;
}
