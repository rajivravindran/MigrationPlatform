/**
 * The designer's view of a rule template: how a stored template becomes the
 * canvas state (`initStepUI`) and how the canvas state becomes the JSON that
 * is saved (`deriveStepJson`). Pure functions, so the save path can be
 * tested without a browser (`npm test`).
 *
 * DEF-014: the designer edits only method, URL, path/query/header keys, the
 * body mapping and (since DEF-013) authentication. Every other destination
 * or step setting (idempotency key and header, quota, delivery policy,
 * lookup, description, …) is carried through `destinationExtras` /
 * `stepExtras` and written back exactly as it was loaded.
 */

import type { Edge, Node } from "reactflow";

import {
  NODE_KINDS,
  bareName,
  kindOfNode,
  layoutY,
  nodeIdFor,
  parseRespNode,
  respNodeId,
  type AuthType,
  type DestinationAuth,
  type FieldNodeData,
  type NodeKind,
  type StepUI,
  type TargetKind
} from "../components/mapper/types.ts";

export type ValueExpr =
  | string
  | { $from: string }
  | { $literal: string }
  | { $fromResponse: string; path: string };

export type Destination = {
  url: string;
  method: string;
  type?: string;
  pathParams?: Record<string, ValueExpr>;
  queryParams?: Record<string, ValueExpr | ValueExpr[]>;
  headers?: Record<string, ValueExpr>;
  auth?: DestinationAuth;
  /** Settings the designer does not edit; see the module comment. */
  [extra: string]: unknown;
};

export type StepDef = {
  name: string;
  description?: string;
  mapping?: { payload: Record<string, unknown> };
  destination: Destination;
  onFailure?: "stop" | "continue";
  [extra: string]: unknown;
};

export type TemplateSchema = {
  id?: string;
  version?: number;
  name?: string;
  source: { type: string; schema?: { name: string; type: string }[]; options?: Record<string, unknown> };
  preprocess?: unknown[];
  mapping?: { payload: Record<string, unknown> };
  destination?: Destination;
  steps?: StepDef[];
};

/** Destination keys the designer edits itself; everything else is an extra. */
const DESTINATION_EDITED = new Set(["type", "method", "url", "pathParams", "queryParams", "headers", "auth"]);
/** Step keys the designer edits itself. */
const STEP_EDITED = new Set(["name", "mapping", "destination", "onFailure"]);

export const AUTH_TYPES: { value: AuthType; label: string }[] = [
  { value: "bearer", label: "Bearer token" },
  { value: "basic", label: "Basic (user:password)" },
  { value: "api_key", label: "API key header" },
  { value: "oauth2_client", label: "OAuth2 client credentials" }
];

export function isValueExpr(v: unknown): boolean {
  return typeof v === "object" && v !== null && !Array.isArray(v) && Object.keys(v).some((k) => k.startsWith("$"));
}

// Body fields are flat on the canvas; a dotted key ("data.guest.email") is a
// nested object in the request body. These convert between the two shapes.
export function flattenPayload(payload: Record<string, unknown>, prefix = ""): Record<string, ValueExpr | ValueExpr[]> {
  const out: Record<string, ValueExpr | ValueExpr[]> = {};
  Object.entries(payload).forEach(([key, value]) => {
    const path = prefix + key;
    if (typeof value === "object" && value !== null && !Array.isArray(value) && !isValueExpr(value) && Object.keys(value).length > 0) {
      Object.assign(out, flattenPayload(value as Record<string, unknown>, `${path}.`));
    } else {
      out[path] = value as ValueExpr | ValueExpr[];
    }
  });
  return out;
}

export function nestPayload(flat: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  Object.entries(flat).forEach(([path, value]) => {
    const parts = path.split(".");
    let node = out;
    parts.slice(0, -1).forEach((part) => {
      node = (node[part] ??= {}) as Record<string, unknown>;
    });
    node[parts[parts.length - 1]] = value;
  });
  return out;
}

/** Why a body key cannot be used alongside the existing ones, or null. */
export function bodyKeyProblem(name: string, existing: string[]): string | null {
  if (name.split(".").some((part) => part === "")) return "Each part between dots needs a name, e.g. data.guest.email";
  const clash = existing.find((other) => other.startsWith(`${name}.`) || name.startsWith(`${other}.`));
  return clash ? `"${name}" and "${clash}" can't both be body fields: one would contain the other.` : null;
}

export function bodyKeys(step: StepUI): string[] {
  return step.nodes.filter((n) => kindOfNode(n.id) === "dst").map((n) => bareName(n.id));
}

export function makeFieldNode(
  kind: NodeKind,
  name: string,
  index: number,
  opts?: { label?: string; fieldType?: string }
): Node<FieldNodeData> {
  return {
    id: nodeIdFor(kind, name),
    type: "field",
    position: { x: NODE_KINDS[kind].x, y: layoutY(index) },
    data: {
      label: opts?.label ?? name,
      kind,
      fieldName: opts?.label ?? name,
      fieldType: opts?.fieldType
    }
  };
}

export function makeRespNode(step: string, path: string, index: number): Node<FieldNodeData> {
  return {
    id: respNodeId(step, path),
    type: "field",
    position: { x: NODE_KINDS.resp.x, y: layoutY(index) },
    data: {
      label: `${step} → ${path}`,
      kind: "resp",
      fieldName: path,
      fieldType: `from ${step}`
    }
  };
}

/** The ordered steps of a template; a legacy single destination becomes step "main". */
export function schemaSteps(schema: TemplateSchema): StepDef[] {
  if (schema.steps && schema.steps.length > 0) return schema.steps;
  return [
    {
      name: "main",
      mapping: schema.mapping ?? { payload: {} },
      destination: schema.destination ?? { url: "", method: "POST", type: "http" }
    }
  ];
}

export function initSrcNodes(schema: TemplateSchema): Node<FieldNodeData>[] {
  const source = schema.source.schema ?? [];
  return source.map((field, i) => makeFieldNode("src", field.name, i, { fieldType: field.type, label: field.name }));
}

function pickExtras(obj: Record<string, unknown>, edited: Set<string>): Record<string, unknown> | undefined {
  const extras: Record<string, unknown> = {};
  Object.entries(obj).forEach(([key, value]) => {
    if (!edited.has(key) && value !== undefined) extras[key] = value;
  });
  return Object.keys(extras).length ? extras : undefined;
}

/** A copy of `auth` without empty fields, or undefined when it names no type. */
export function normalizeAuth(auth: DestinationAuth | undefined | null): DestinationAuth | undefined {
  if (!auth || !auth.type) return undefined;
  const out: DestinationAuth = { type: auth.type };
  (["secretRef", "headerName", "tokenUrl", "clientId", "scope", "audience", "clientAuth"] as const).forEach((key) => {
    const value = auth[key];
    if (typeof value === "string" && value.trim() !== "") (out as Record<string, unknown>)[key] = value.trim();
  });
  return out;
}

/** What stops this auth block from being saved, or null. */
export function authProblem(auth: DestinationAuth | undefined): string | null {
  if (!auth) return null;
  if (!AUTH_TYPES.some((t) => t.value === auth.type)) return `Unknown authentication type "${auth.type}".`;
  if (!auth.secretRef) {
    return auth.type === "oauth2_client" ? "Pick the credential that holds the client secret." : "Pick a credential.";
  }
  if (auth.type !== "oauth2_client") return null;
  if (!auth.tokenUrl) return "OAuth2 needs a token URL.";
  if (!/^https?:\/\/[^\s/@]+/.test(auth.tokenUrl)) return "The token URL must be an absolute http(s) URL without a user or password.";
  if (!auth.clientId) return "OAuth2 needs a client ID.";
  return null;
}

export function initStepUI(def: StepDef, srcCount: number): StepUI {
  const nodes: Node<FieldNodeData>[] = [];
  const edges: Edge[] = [];
  const respSeen = new Map<string, number>();

  const bind = (
    kind: TargetKind,
    bindings: Record<string, ValueExpr | ValueExpr[]>,
    decorate?: (n: string) => string
  ) => {
    Object.keys(bindings).forEach((key) => {
      const idx = nodes.filter((n) => kindOfNode(n.id) === kind).length;
      nodes.push(
        makeFieldNode(kind, key, idx, {
          label: decorate ? decorate(key) : key
        })
      );
      const exprs = Array.isArray(bindings[key])
        ? (bindings[key] as ValueExpr[])
        : [bindings[key] as ValueExpr];
      exprs.forEach((expr, j) => {
        if (typeof expr !== "object" || expr === null) return;
        if ("$from" in expr) {
          edges.push({
            id: `e-${kind}-${expr.$from}-${key}-${j}`,
            source: nodeIdFor("src", expr.$from),
            target: nodeIdFor(kind, key),
            animated: true
          });
        } else if ("$fromResponse" in expr) {
          const rid = respNodeId(expr.$fromResponse, expr.path);
          if (!respSeen.has(rid)) {
            respSeen.set(rid, respSeen.size);
            nodes.push(makeRespNode(expr.$fromResponse, expr.path, srcCount + respSeen.get(rid)!));
          }
          edges.push({
            id: `e-${kind}-resp-${key}-${j}`,
            source: rid,
            target: nodeIdFor(kind, key),
            animated: true
          });
        }
      });
    });
  };

  bind("dst", flattenPayload(def.mapping?.payload ?? {}));
  bind("path", def.destination.pathParams ?? {}, (n) => `{${n}}`);
  bind("query", def.destination.queryParams ?? {}, (n) => `?${n}`);
  bind("hdr", def.destination.headers ?? {});

  return {
    name: def.name,
    onFailure: def.onFailure,
    nodes,
    edges,
    url: def.destination.url ?? "",
    method: def.destination.method ?? "POST",
    auth: normalizeAuth(def.destination.auth),
    destinationExtras: pickExtras(def.destination, DESTINATION_EDITED),
    stepExtras: pickExtras(def, STEP_EDITED),
    responseSchema: null
  };
}

export function deriveStepJson(step: StepUI): StepDef {
  const collect = (kind: TargetKind) => {
    const buckets: Record<string, ValueExpr[]> = {};
    step.edges.forEach((edge) => {
      if (kindOfNode(edge.target) !== kind) return;
      const key = bareName(edge.target);
      if (edge.source.startsWith("src:")) {
        (buckets[key] ??= []).push({ $from: bareName(edge.source) });
      } else if (edge.source.startsWith("resp:")) {
        const parsed = parseRespNode(edge.source);
        if (parsed) (buckets[key] ??= []).push({ $fromResponse: parsed.step, path: parsed.path });
      }
    });
    const out: Record<string, ValueExpr | ValueExpr[]> = {};
    step.nodes
      .filter((n) => kindOfNode(n.id) === kind)
      .forEach((n) => {
        const key = bareName(n.id);
        const exprs = buckets[key] ?? [];
        if (kind === "query" && exprs.length > 1) out[key] = exprs;
        else if (exprs.length >= 1) out[key] = exprs[0];
      });
    return out;
  };

  const payload = nestPayload(collect("dst"));
  const pathParams = collect("path") as Record<string, ValueExpr>;
  const queryParams = collect("query");
  const headers = collect("hdr") as Record<string, ValueExpr>;

  // Start from what was loaded, then overlay what the designer edits, so
  // nothing the designer cannot show is lost (DEF-014).
  const destination: Destination = { ...(step.destinationExtras ?? {}), type: "http", method: step.method, url: step.url };
  if (Object.keys(pathParams).length) destination.pathParams = pathParams;
  if (Object.keys(queryParams).length) destination.queryParams = queryParams;
  if (Object.keys(headers).length) destination.headers = headers;
  const auth = normalizeAuth(step.auth);
  if (auth) destination.auth = auth;

  return {
    ...(step.stepExtras ?? {}),
    name: step.name,
    mapping: { payload },
    destination,
    ...(step.onFailure && step.onFailure !== "stop" ? { onFailure: step.onFailure } : {})
  };
}

/** Human-readable summary of the settings a save keeps but the designer does not show. */
export function describeExtras(extras: Record<string, unknown> | undefined): string[] {
  if (!extras) return [];
  return Object.entries(extras).map(([key, value]) => {
    if (key === "quota" && value && typeof value === "object") {
      const q = value as { key?: string; requestsPerSecond?: number; concurrency?: number };
      const parts = [q.key, q.requestsPerSecond !== undefined ? `${q.requestsPerSecond} req/s` : null, q.concurrency !== undefined ? `${q.concurrency} in flight` : null].filter(Boolean);
      return `quota${parts.length ? ` (${parts.join(", ")})` : ""}`;
    }
    if (key === "delivery" && value && typeof value === "object") {
      const d = value as { mode?: string };
      return `delivery${d.mode ? ` (${d.mode})` : ""}`;
    }
    if (typeof value === "string") return `${key} (${value})`;
    return key;
  });
}

/** The destination JSON for a "Test connection" probe: static headers only. */
export function probeDestination(step: StepUI): { url: string; method: string; auth?: DestinationAuth; headers?: Record<string, unknown> } {
  const headers = deriveStepJson(step).destination.headers ?? {};
  const statics: Record<string, unknown> = {};
  Object.entries(headers).forEach(([name, expr]) => {
    if (typeof expr === "string" || (typeof expr === "object" && expr !== null && "$literal" in expr)) statics[name] = expr;
  });
  const auth = normalizeAuth(step.auth);
  return { url: step.url, method: step.method, ...(auth ? { auth } : {}), ...(Object.keys(statics).length ? { headers: statics } : {}) };
}
