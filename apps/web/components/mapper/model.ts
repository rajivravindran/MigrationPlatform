/**
 * Template designer model (DEF-006, DEF-009, DEF-013, DEF-014).
 *
 * The template JSON is the single source of truth. The designer derives the
 * rows it shows from the JSON and every edit is a small, immutable update of
 * that JSON, so settings the designer does not show (destination auth,
 * idempotency header, quota, retry, delivery, unknown keys) are never
 * dropped: loading and saving without changes gives back the same JSON.
 *
 * Pure TypeScript without imports so it runs under `node --test` as well as
 * in the Next.js app.
 */

export type Obj = Record<string, unknown>;

export type LibraryRef = { module: string; version: string; function: string };

export type CryptoOp = "encrypt" | "decrypt" | "tokenize" | "detokenize";

/**
 * A field-level crypto operation bound to an organization data key
 * (BL-005). As a pipeline step it takes the value so far; standalone it
 * names its input with `$from` or `$fromResponse` + `path`. It runs only
 * in the orchestrator when the call is sent, never in a preview.
 */
export type CryptoSpec = {
  op: CryptoOp;
  keyRef: string;
  alg?: "aes-gcm";
  format?: "token";
  /** decrypt / detokenize: keep the plaintext in the recorded response. */
  persistDecrypted?: boolean;
  $from?: string;
  $fromResponse?: string;
  path?: string;
};

/** One transformation of a field pipeline (`$steps` item). */
export type PipelineStep = {
  fn?: string;
  lib?: LibraryRef;
  args?: Record<string, unknown>;
  code?: string;
  $crypto?: CryptoSpec;
};

export const CRYPTO_OPS: { op: CryptoOp; name: string; hint: string }[] = [
  { op: "encrypt", name: "Encrypt", hint: "send a ciphertext" },
  { op: "tokenize", name: "Tokenize", hint: "send a stable token" },
  { op: "decrypt", name: "Decrypt", hint: "ciphertext → value" },
  { op: "detokenize", name: "Detokenize", hint: "token → value" }
];

const CRYPTO_VERB: Record<CryptoOp, string> = { encrypt: "encrypted", decrypt: "decrypted", tokenize: "tokenized", detokenize: "detokenized" };

/** What previews and job records show instead of a protected value. */
export function cryptoPlaceholder(spec: Pick<CryptoSpec, "op" | "keyRef">): string {
  return `<${CRYPTO_VERB[spec.op] ?? spec.op} with ${spec.keyRef || "?"}>`;
}

export function isCryptoNode(node: unknown): node is { $crypto: CryptoSpec } {
  return isObj(node) && isObj(node.$crypto);
}

/** The spec without its input keys (as a pipeline step carries it). */
export function cryptoStepSpec(spec: CryptoSpec): CryptoSpec {
  const { $from: _f, $fromResponse: _r, path: _p, ...rest } = spec;
  return rest as CryptoSpec;
}

export type SourceField = { name: string; type: string };

export type TemplateJson = Obj & {
  source: Obj & { type: string; schema?: SourceField[]; options?: Obj };
  preprocess?: unknown[];
  mapping?: { payload: Obj } & Obj;
  destination?: Obj;
  steps?: Obj[];
  execution?: Obj;
  identity?: Obj;
  reconciliation?: Obj;
};

export type TargetKind = "body" | "path" | "query" | "header";

/** One part of a business key: a source field or a fixed text. */
export type KeyPart = { field: string } | { literal: string };

/** A parent record another row or job migrated (`$lookup`, ADR 0009). */
export type LookupInput = {
  kind: "lookup";
  entity: string;
  key: KeyPart[];
  /** "id": the parent's confirmed destination id; "receipt": a value of its confirmed response. */
  field: "id" | "receipt";
  path?: string;
  /** A record without a key value has no parent (null) instead of failing. */
  optional: boolean;
};

/** Where a row's value comes from. */
export type FieldInput =
  | { kind: "field"; fields: string[] }
  | { kind: "response"; step: string; path: string }
  | { kind: "literal"; value: unknown }
  | { kind: "python"; expr: string }
  | LookupInput
  | { kind: "none" };

/** One mapped destination value as the designer shows it. */
export type FieldRow = {
  /** Stable id: kind + path. */
  id: string;
  kind: TargetKind;
  /** Payload path (body) or the single param/header name. */
  path: string[];
  /** Display name: dotted body path, {param}, ?query, header name. */
  label: string;
  input: FieldInput;
  steps: PipelineStep[];
  /** Whether + Step is offered (body values read from a field or response). */
  canHaveSteps: boolean;
  node: unknown;
};

export const STEP_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

export function clone<T>(v: T): T {
  return v === undefined ? v : (JSON.parse(JSON.stringify(v)) as T);
}

function isObj(v: unknown): v is Obj {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/* ------------------------------------------------------------- calls */

/** The calls (HTTP steps) of a template. A single-destination template is one call named "main". */
export function calls(tpl: TemplateJson): Obj[] {
  if (Array.isArray(tpl.steps) && tpl.steps.length > 0) return tpl.steps;
  return [{ name: "main", mapping: tpl.mapping ?? { payload: {} }, destination: tpl.destination ?? {} }];
}

export function isChain(tpl: TemplateJson): boolean {
  return Array.isArray(tpl.steps) && tpl.steps.length > 0;
}

export function callName(call: Obj): string {
  return typeof call.name === "string" ? call.name : "main";
}

/** Convert a single-destination template to the chain shape (only when needed). */
function toChain(tpl: TemplateJson): TemplateJson {
  if (isChain(tpl)) return tpl;
  const { mapping, destination, ...rest } = tpl;
  const step: Obj = { name: "main", destination: destination ?? { type: "http", method: "POST", url: "" } };
  if (mapping !== undefined) step.mapping = mapping;
  return { ...rest, steps: [step] } as TemplateJson;
}

/**
 * Apply `update` to call `index`. A single-destination template keeps its
 * shape when only its mapping or destination change; anything else (a
 * rename, onFailure, a description) moves it to the chain shape.
 */
export function updateCall(tpl: TemplateJson, index: number, update: (call: Obj) => Obj): TemplateJson {
  if (isChain(tpl)) {
    const steps = tpl.steps!.map((s, i) => (i === index ? update(s) : s));
    return { ...tpl, steps };
  }
  if (index !== 0) throw new Error(`call ${index} does not exist`);
  const current = calls(tpl)[0];
  const next = update(current);
  const keys = Object.keys(next).filter((k) => !["name", "mapping", "destination"].includes(k));
  if (next.name === "main" && keys.length === 0) {
    const out: TemplateJson = { ...tpl };
    if (next.mapping !== undefined) out.mapping = next.mapping as TemplateJson["mapping"];
    else delete out.mapping;
    out.destination = next.destination as Obj;
    return out;
  }
  const chain = toChain(tpl);
  return { ...chain, steps: [next] };
}

export function addCall(tpl: TemplateJson, name: string): TemplateJson {
  const chain = toChain(tpl);
  const step: Obj = {
    name,
    mapping: { payload: {} },
    destination: { type: "http", method: "POST", url: "" }
  };
  return { ...chain, steps: [...(chain.steps ?? []), step] };
}

export function removeCall(tpl: TemplateJson, index: number): TemplateJson {
  const chain = toChain(tpl);
  const steps = (chain.steps ?? []).filter((_, i) => i !== index);
  if (steps.length === 0) throw new Error("a template needs at least one call");
  return { ...chain, steps };
}

/** Names of calls whose mappings or destinations read `name`'s response. */
export function callsReading(tpl: TemplateJson, name: string): string[] {
  return calls(tpl)
    .filter((c) => callName(c) !== name && JSON.stringify([c.mapping, c.destination]).includes(`"$fromResponse":${JSON.stringify(name)}`))
    .map(callName);
}

export function renameCall(tpl: TemplateJson, index: number, name: string): TemplateJson {
  return updateCall(tpl, index, (c) => ({ ...c, name }));
}

/* ------------------------------------------------------- destination */

export function destinationOf(call: Obj): Obj {
  return isObj(call.destination) ? call.destination : {};
}

/**
 * Merge `patch` onto a call's destination: keys set to `undefined` are
 * removed, every other key of the loaded destination is kept (DEF-014).
 */
export function patchDestination(tpl: TemplateJson, index: number, patch: Obj): TemplateJson {
  return updateCall(tpl, index, (call) => {
    const next: Obj = { ...destinationOf(call) };
    for (const [k, v] of Object.entries(patch)) {
      if (v === undefined) delete next[k];
      else next[k] = v;
    }
    return { ...call, destination: next };
  });
}

export function patchCall(tpl: TemplateJson, index: number, patch: Obj): TemplateJson {
  return updateCall(tpl, index, (call) => {
    const next: Obj = { ...call };
    for (const [k, v] of Object.entries(patch)) {
      if (v === undefined) delete next[k];
      else next[k] = v;
    }
    return next;
  });
}

export type AuthType = "none" | "bearer" | "basic" | "api_key" | "oauth2_client";

export type AuthSettings = {
  type: AuthType;
  secretRef?: string;
  headerName?: string;
  tokenUrl?: string;
  clientId?: string;
  scope?: string;
  audience?: string;
  /** oauth2_client: client_secret_basic (default) or client_secret_post. */
  clientAuth?: "basic" | "post";
};

export function authOf(call: Obj): AuthSettings {
  const a = destinationOf(call).auth;
  if (!isObj(a) || typeof a.type !== "string") return { type: "none" };
  return a as AuthSettings;
}

/** The auth block for a destination, keeping only the keys its type uses. */
export function authBlock(a: AuthSettings): Obj | undefined {
  if (a.type === "none") return undefined;
  const out: Obj = { type: a.type };
  const put = (k: keyof AuthSettings) => {
    const v = a[k];
    if (typeof v === "string" && v.trim() !== "") out[k] = v.trim();
  };
  put("secretRef");
  if (a.type === "api_key") put("headerName");
  if (a.type === "oauth2_client") {
    put("tokenUrl");
    put("clientId");
    put("scope");
    put("audience");
    if (a.clientAuth === "basic" || a.clientAuth === "post") out.clientAuth = a.clientAuth;
  }
  return out;
}

/** Problems with an auth setting the runtime could not resolve. */
export function authProblems(a: AuthSettings): string[] {
  if (a.type === "none") return [];
  const out: string[] = [];
  if (!a.secretRef) out.push(a.type === "oauth2_client" ? "Choose the client secret." : "Choose the secret that holds the credential.");
  if (a.type === "oauth2_client") {
    if (!/^https?:\/\/[^\s/@]+/.test(a.tokenUrl ?? "")) out.push("Token URL must be an absolute http(s) URL without a user or password.");
    if (!a.clientId?.trim()) out.push("Client ID is required.");
  }
  if (a.type === "api_key" && !a.headerName?.trim()) out.push("Header name is required for an API key.");
  return out;
}

/** Destination keys in `before` that are missing from `after`, per call ("call: key"). */
export function removedDestinationKeys(before: TemplateJson, after: TemplateJson): string[] {
  const out: string[] = [];
  const afterCalls = new Map(calls(after).map((c) => [callName(c), c]));
  for (const c of calls(before)) {
    const next = afterCalls.get(callName(c));
    if (!next) continue;
    const a = destinationOf(next);
    for (const k of Object.keys(destinationOf(c))) {
      if (!(k in a)) out.push(`${callName(c)}: ${k}`);
    }
  }
  return out;
}

/* ----------------------------------------------------------- payload */

export function payloadOf(call: Obj): Obj {
  const m = call.mapping;
  return isObj(m) && isObj(m.payload) ? m.payload : {};
}

/** A value node (sigil, pipeline or literal) rather than a nested body object. */
export function isValueNode(v: unknown): boolean {
  if (!isObj(v)) return true;
  const keys = Object.keys(v);
  return keys.length === 0 || keys.some((k) => k.startsWith("$"));
}

export const ENTITY_RE = /^[A-Za-z][A-Za-z0-9_.-]{0,63}$/;

function keyPartsOf(key: unknown): KeyPart[] {
  const parts = Array.isArray(key) ? key : [key];
  const out: KeyPart[] = [];
  for (const p of parts) {
    if (typeof p === "string") out.push({ literal: p });
    else if (isObj(p) && typeof p.$from === "string") out.push({ field: p.$from });
    else if (isObj(p) && typeof p.$literal === "string") out.push({ literal: p.$literal });
  }
  return out;
}

/** The template JSON for a business key: one part, or a list (joined with "|"). */
export function keyExpr(parts: KeyPart[]): unknown {
  const nodes = parts.map((p) => ("field" in p ? { $from: p.field } : { $literal: p.literal }));
  return nodes.length === 1 ? nodes[0] : nodes;
}

function lookupOf(body: unknown): LookupInput {
  const b = isObj(body) ? body : {};
  const out: LookupInput = {
    kind: "lookup",
    entity: typeof b.entity === "string" ? b.entity : "",
    key: keyPartsOf(b.key),
    field: b.field === "receipt" ? "receipt" : "id",
    optional: b.optional === true
  };
  if (typeof b.path === "string") out.path = b.path;
  return out;
}

function lookupBody(input: LookupInput): Obj {
  const body: Obj = { entity: input.entity, key: keyExpr(input.key) };
  if (input.field === "receipt") {
    body.field = "receipt";
    if (input.path) body.path = input.path;
  }
  if (input.optional) body.optional = true;
  return body;
}

export function inputOf(node: unknown): FieldInput {
  if (!isObj(node)) return { kind: "literal", value: node };
  if ("$lookup" in node) return lookupOf(node.$lookup);
  if (isCryptoNode(node)) {
    const c = node.$crypto;
    if (typeof c.$from === "string") return { kind: "field", fields: [c.$from] };
    if (typeof c.$fromResponse === "string") return { kind: "response", step: c.$fromResponse, path: String(c.path ?? "$") };
    return { kind: "none" };
  }
  if (typeof node.$from === "string") return { kind: "field", fields: [node.$from] };
  if (Array.isArray(node.$from)) return { kind: "field", fields: node.$from.filter((f): f is string => typeof f === "string") };
  if (typeof node.$fromResponse === "string") return { kind: "response", step: node.$fromResponse, path: String(node.path ?? "$") };
  if ("$literal" in node) return { kind: "literal", value: node.$literal };
  if ("$const" in node) return { kind: "literal", value: node.$const };
  if (typeof node.$py === "string") return { kind: "python", expr: node.$py };
  return { kind: "none" };
}

export function stepsOf(node: unknown): PipelineStep[] {
  // A standalone $crypto value shows as its input plus one Protect step.
  if (isCryptoNode(node)) return [{ $crypto: cryptoStepSpec(node.$crypto) }];
  return isObj(node) && Array.isArray(node.$steps) ? (node.$steps as PipelineStep[]) : [];
}

/** The input keys a standalone $crypto value takes, or null if it cannot. */
function cryptoInputKeys(input: FieldInput): Partial<CryptoSpec> | null {
  if (input.kind === "field" && input.fields.length === 1) return { $from: input.fields[0] };
  if (input.kind === "response") return { $fromResponse: input.step, path: input.path };
  return null;
}

/**
 * Protect a path, query or header value with a data key (standalone
 * `$crypto`), change how, or (with `undefined`) remove the protection.
 */
export function withCrypto(node: unknown, crypto: CryptoSpec | undefined): unknown {
  const input = inputOf(node);
  if (!crypto) return isCryptoNode(node) ? nodeFor(input) : node;
  const keys = cryptoInputKeys(input);
  if (!keys) return node;
  return { $crypto: { ...cryptoStepSpec(crypto), ...keys } };
}

export function nodeFor(input: FieldInput): unknown {
  switch (input.kind) {
    case "field":
      return { $from: input.fields.length === 1 ? input.fields[0] : input.fields };
    case "response":
      return { $fromResponse: input.step, path: input.path };
    case "literal":
      return { $literal: input.value };
    case "python":
      return { $py: input.expr };
    case "lookup":
      return { $lookup: lookupBody(input) };
    case "none":
      return { $steps: [] };
  }
}

/** Replace a node's input, keeping its steps. */
export function withInput(node: unknown, input: FieldInput): unknown {
  if (isCryptoNode(node)) {
    const keys = cryptoInputKeys(input);
    if (keys) return { $crypto: { ...cryptoStepSpec(node.$crypto), ...keys } };
  }
  const steps = stepsOf(node);
  const base = nodeFor(input) as Obj;
  if (steps.length === 0 || !(input.kind === "field" || input.kind === "response" || input.kind === "lookup" || input.kind === "none")) return base;
  return { ...base, $steps: steps };
}

/** Set a node's steps; with none left the plain input remains. */
export function withSteps(node: unknown, steps: PipelineStep[]): unknown {
  // A standalone $crypto value becomes the equivalent pipeline when edited.
  if (isCryptoNode(node)) node = nodeFor(inputOf(node));
  const base: Obj = isObj(node) ? { ...node } : { $literal: node };
  if (steps.length === 0) {
    delete base.$steps;
    return Object.keys(base).length ? base : { $literal: null };
  }
  return { ...base, $steps: steps };
}

function flatten(payload: Obj, prefix: string[], out: { path: string[]; node: unknown }[]) {
  for (const [k, v] of Object.entries(payload)) {
    const path = [...prefix, k];
    if (isObj(v) && !isValueNode(v)) flatten(v, path, out);
    else out.push({ path, node: v });
  }
}

export function getAt(obj: Obj, path: string[]): unknown {
  let cur: unknown = obj;
  for (const p of path) {
    if (!isObj(cur)) return undefined;
    cur = cur[p];
  }
  return cur;
}

export function setAt(obj: Obj, path: string[], value: unknown): Obj {
  if (path.length === 0) return obj;
  const [head, ...rest] = path;
  const child = isObj(obj[head]) && !isValueNode(obj[head]) ? (obj[head] as Obj) : {};
  return { ...obj, [head]: rest.length ? setAt(child, rest, value) : value };
}

/** Delete a path, removing parents it leaves empty. */
export function deleteAt(obj: Obj, path: string[]): Obj {
  if (path.length === 0) return obj;
  const [head, ...rest] = path;
  if (!(head in obj)) return obj;
  const out = { ...obj };
  if (rest.length === 0) {
    delete out[head];
    return out;
  }
  const child = out[head];
  if (!isObj(child)) return out;
  const next = deleteAt(child, rest);
  if (Object.keys(next).length === 0) delete out[head];
  else out[head] = next;
  return out;
}

function paramRows(kind: TargetKind, params: unknown): FieldRow[] {
  if (!isObj(params)) return [];
  return Object.entries(params).map(([key, expr]) => {
    const label = kind === "path" ? `{${key}}` : kind === "query" ? `?${key}` : key;
    const first = Array.isArray(expr) ? expr[0] : expr;
    return {
      id: `${kind}:${key}`,
      kind,
      path: [key],
      label,
      input: typeof first === "string" ? { kind: "literal", value: first } : inputOf(first),
      // A protected value shows its Protect step (edited in the Field panel).
      steps: isCryptoNode(first) ? stepsOf(first) : [],
      canHaveSteps: false,
      node: expr
    } satisfies FieldRow;
  });
}

/** Rows for one call: body values (pipelines) first, then path, query and header values. */
export function fieldRows(call: Obj): FieldRow[] {
  const flat: { path: string[]; node: unknown }[] = [];
  flatten(payloadOf(call), [], flat);
  const body = flat.map(({ path, node }) => {
    const input = inputOf(node);
    return {
      id: `body:${JSON.stringify(path)}`,
      kind: "body" as const,
      path,
      label: path.join("."),
      input,
      steps: stepsOf(node),
      canHaveSteps:
        input.kind === "field" || input.kind === "response" || input.kind === "lookup" || (input.kind === "none" && isObj(node) && "$steps" in node),
      node
    };
  });
  const d = destinationOf(call);
  return [...body, ...paramRows("path", d.pathParams), ...paramRows("query", d.queryParams), ...paramRows("header", d.headers)];
}

const PARAM_KEY: Record<Exclude<TargetKind, "body">, string> = { path: "pathParams", query: "queryParams", header: "headers" };

/** Set (or with `undefined` remove) one mapped value of a call. */
export function setRowNode(tpl: TemplateJson, index: number, kind: TargetKind, path: string[], node: unknown): TemplateJson {
  if (kind === "body") {
    return updateCall(tpl, index, (call) => {
      const mapping = isObj(call.mapping) ? call.mapping : {};
      const payload = payloadOf(call);
      const next = node === undefined ? deleteAt(payload, path) : setAt(payload, path, node);
      return { ...call, mapping: { ...mapping, payload: next } };
    });
  }
  const key = PARAM_KEY[kind];
  return updateCall(tpl, index, (call) => {
    const d = destinationOf(call);
    const params: Obj = isObj(d[key]) ? { ...(d[key] as Obj) } : {};
    if (node === undefined) delete params[path[0]];
    else params[path[0]] = node;
    const dest: Obj = { ...d };
    if (Object.keys(params).length) dest[key] = params;
    else delete dest[key];
    return { ...call, destination: dest };
  });
}

/** Why a new body key cannot be used next to the existing ones, or null. */
export function bodyKeyProblem(path: string[], call: Obj): string | null {
  if (path.some((p) => p.trim() === "")) return "Each part between dots needs a name, e.g. data.guest.email";
  const existing = fieldRows(call).filter((r) => r.kind === "body").map((r) => r.path);
  for (const other of existing) {
    const shorter = Math.min(other.length, path.length);
    if (other.slice(0, shorter).join("\u0000") === path.slice(0, shorter).join("\u0000")) {
      return other.length === path.length
        ? `"${path.join(".")}" is already mapped.`
        : `"${path.join(".")}" and "${other.join(".")}" can't both be body fields: one would contain the other.`;
    }
  }
  return null;
}

/* ------------------------------------------------- pipeline editing */

export function updateRowSteps(tpl: TemplateJson, index: number, row: FieldRow, steps: PipelineStep[]): TemplateJson {
  if (row.kind !== "body") throw new Error("only body values have transformation steps");
  const call = calls(tpl)[index];
  const node = getAt(payloadOf(call), row.path);
  return setRowNode(tpl, index, "body", row.path, withSteps(node, steps));
}

export function moveStep(steps: PipelineStep[], from: number, to: number): PipelineStep[] {
  if (to < 0 || to >= steps.length || from === to) return steps;
  const out = [...steps];
  const [s] = out.splice(from, 1);
  out.splice(to, 0, s);
  return out;
}

/**
 * Add a step to a pipeline: a Protect step always goes (or stays) last,
 * and a second one replaces the first.
 */
export function appendStep(steps: PipelineStep[], step: PipelineStep): PipelineStep[] {
  const plain = steps.filter((s) => !s.$crypto);
  const crypto = steps.filter((s) => s.$crypto);
  if (step.$crypto) return [...plain, step];
  return [...plain, step, ...crypto];
}

/**
 * Insert a step at position `at` of a pipeline (0 = first). A Protect step
 * always goes (or stays) last, as with appendStep, so a plain step asked for
 * after a Protect step lands just before it.
 */
export function insertStep(steps: PipelineStep[], at: number, step: PipelineStep): PipelineStep[] {
  if (step.$crypto) return appendStep(steps, step);
  const firstCrypto = steps.findIndex((s) => s.$crypto);
  const limit = firstCrypto < 0 ? steps.length : firstCrypto;
  const i = Math.max(0, Math.min(at, limit));
  return [...steps.slice(0, i), step, ...steps.slice(i)];
}

/* ------------------------------------------------------------- links */

/** What a link can start from in the Links view: a file field or a prior call's response. */
export type LinkSource = { kind: "field"; field: string } | { kind: "response"; step: string; path: string };

/** What linking did: a new input, one more input field, a replaced input, or nothing. */
export type LinkOutcome = "linked" | "added" | "replaced" | "unchanged";

/** A row's node with a new input; a param list keeps its other values. */
function rowNodeWithInput(row: FieldRow, input: FieldInput): unknown {
  if (Array.isArray(row.node)) return [withInput(row.node[0], input), ...row.node.slice(1)];
  return withInput(row.node, input);
}

/**
 * Link a source to a mapped value of call `index` (Links view). The value's
 * steps are kept; only where it comes from changes:
 *
 * - a value that reads one field (or anything else) now reads `source`;
 * - a body value that already combines several fields (`$from` list) gets
 *   `source` as one more input field, and `add` does the same for a value
 *   that reads a single field (Shift+click), so several fields can be
 *   joined without opening the Field panel.
 *
 * Path, query and header values take a single input, so they are replaced.
 */
export function linkSource(tpl: TemplateJson, index: number, row: FieldRow, source: LinkSource, add = false): { tpl: TemplateJson; outcome: LinkOutcome } {
  const cur = row.input;
  if (source.kind === "response") {
    if (cur.kind === "response" && cur.step === source.step && cur.path === source.path) return { tpl, outcome: "unchanged" };
    const node = rowNodeWithInput(row, { kind: "response", step: source.step, path: source.path });
    return { tpl: setRowNode(tpl, index, row.kind, row.path, node), outcome: cur.kind === "none" ? "linked" : "replaced" };
  }
  const reads = cur.kind === "field" ? cur.fields : [];
  // A standalone $crypto value takes exactly one input field.
  const combine = row.kind === "body" && cur.kind === "field" && reads.length > 0 && (add || reads.length > 1) && !isCryptoNode(row.node);
  if (combine) {
    if (reads.includes(source.field)) return { tpl, outcome: "unchanged" };
    // Keep the `$from` list shape (and key order) the steps were built for.
    const node = isObj(row.node) ? { ...row.node, $from: [...reads, source.field] } : nodeFor({ kind: "field", fields: [...reads, source.field] });
    return { tpl: setRowNode(tpl, index, row.kind, row.path, node), outcome: "added" };
  }
  if (reads.length === 1 && reads[0] === source.field) return { tpl, outcome: "unchanged" };
  const node = rowNodeWithInput(row, { kind: "field", fields: [source.field] });
  return { tpl: setRowNode(tpl, index, row.kind, row.path, node), outcome: cur.kind === "none" ? "linked" : "replaced" };
}

/**
 * Remove a link into a mapped value. With `field` naming one of several
 * input fields, only that field is dropped (the value keeps its `$from`
 * list and steps). Otherwise the value is no longer sent: it is removed
 * from the call together with its steps.
 */
export function unlinkSource(tpl: TemplateJson, index: number, row: FieldRow, field?: string): TemplateJson {
  if (field !== undefined && row.input.kind === "field" && row.input.fields.length > 1 && row.input.fields.includes(field) && isObj(row.node) && Array.isArray(row.node.$from)) {
    const fields = row.input.fields.filter((f) => f !== field);
    return setRowNode(tpl, index, row.kind, row.path, { ...row.node, $from: fields });
  }
  return setRowNode(tpl, index, row.kind, row.path, undefined);
}

/** Data keys referenced anywhere in a template. */
export function cryptoKeyRefs(tpl: TemplateJson): string[] {
  const out = new Set<string>();
  const walk = (v: unknown) => {
    if (Array.isArray(v)) return v.forEach(walk);
    if (!isObj(v)) return;
    if ("$literal" in v) return;
    if (isObj(v.$crypto) && typeof v.$crypto.keyRef === "string") out.add(v.$crypto.keyRef);
    Object.values(v).forEach(walk);
  };
  calls(tpl).forEach((c) => {
    walk(c.mapping);
    walk(c.destination);
  });
  return [...out].sort();
}

/** Library modules referenced anywhere in a template. */
export function libraryRefs(tpl: TemplateJson): LibraryRef[] {
  const out = new Map<string, LibraryRef>();
  const walk = (v: unknown) => {
    if (Array.isArray(v)) return v.forEach(walk);
    if (!isObj(v)) return;
    if ("$literal" in v) return;
    if (Array.isArray(v.$steps)) {
      for (const s of v.$steps as PipelineStep[]) {
        if (s?.lib) out.set(`${s.lib.module}@${s.lib.version}.${s.lib.function}`, s.lib);
      }
    }
    Object.values(v).forEach(walk);
  };
  calls(tpl).forEach((c) => walk(c.mapping));
  return [...out.values()];
}

/* ------------------------------------------------------ source / speed */

export function sourceFields(tpl: TemplateJson): SourceField[] {
  return Array.isArray(tpl.source?.schema) ? tpl.source.schema : [];
}

export function setSourceFields(tpl: TemplateJson, fields: SourceField[]): TemplateJson {
  return { ...tpl, source: { ...tpl.source, schema: fields } };
}

export function setFieldType(tpl: TemplateJson, name: string, type: string): TemplateJson {
  return setSourceFields(tpl, sourceFields(tpl).map((f) => (f.name === name ? { ...f, type } : f)));
}

export type Speed = { independent: boolean; maxParallelRows: number };

export const DEFAULT_PARALLEL_ROWS = 16;

export function speedOf(tpl: TemplateJson): Speed {
  const e = isObj(tpl.execution) ? tpl.execution : {};
  const n = typeof e.maxParallelRows === "number" ? e.maxParallelRows : DEFAULT_PARALLEL_ROWS;
  return { independent: e.rows === "independent", maxParallelRows: n };
}

/** execution.rows / maxParallelRows; other execution keys are kept. */
export function setSpeed(tpl: TemplateJson, speed: Speed): TemplateJson {
  const e: Obj = isObj(tpl.execution) ? { ...tpl.execution } : {};
  if (speed.independent) {
    e.rows = "independent";
    e.maxParallelRows = Math.max(1, Math.min(64, Math.round(speed.maxParallelRows)));
  } else {
    e.rows = "sequential";
    delete e.maxParallelRows;
  }
  return { ...tpl, execution: e };
}

/** Requests per second the destinations allow (lowest declared quota, default 50). */
export function quotaRps(tpl: TemplateJson, fallback = 50): number {
  const declared = calls(tpl)
    .map((c) => destinationOf(c).quota)
    .map((q) => (isObj(q) && typeof q.requestsPerSecond === "number" ? q.requestsPerSecond : undefined))
    .filter((n): n is number => typeof n === "number" && n > 0);
  return declared.length ? Math.min(...declared) : fallback;
}

/**
 * Estimated run time in seconds for `records`: each record makes one request
 * per call; orchestration costs about `perCallSeconds` per call (DEF-009
 * measured 0.2 s), and the destination quota caps the request rate.
 */
export function estimateSeconds(records: number, callCount: number, speed: Speed, rps: number, perCallSeconds = 0.2): number {
  if (records <= 0) return 0;
  const parallel = speed.independent ? speed.maxParallelRows : 1;
  const perRecord = Math.max(1, callCount) * perCallSeconds;
  const byWorkers = parallel / perRecord;
  const byQuota = rps / Math.max(1, callCount);
  return records / Math.min(byWorkers, byQuota);
}

export function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "—";
  if (seconds < 90) return `${Math.max(1, Math.round(seconds))} s`;
  const minutes = seconds / 60;
  if (minutes < 90) return `${Math.round(minutes)} min`;
  const hours = minutes / 60;
  if (hours < 36) return `${hours.toFixed(hours < 10 ? 1 : 0)} h`;
  return `${(hours / 24).toFixed(1)} days`;
}

/* ------------------------------------------------- sample type hints */

/**
 * Type of a sampled column (DEF-007): phone numbers, zero-padded codes and
 * long digit strings are text even when every value is digits.
 */
export function inferType(values: unknown[]): string {
  const texts = values.filter((v) => v !== null && v !== undefined && String(v).trim() !== "").map((v) => String(v).trim());
  if (texts.length === 0) return "string";
  if (values.some((v) => typeof v === "object")) return "object";
  if (texts.some((t) => /^\+?\d+$/.test(t) && (t.startsWith("+") || (t.length > 1 && t.startsWith("0")) || t.replace("+", "").length >= 10))) {
    return "string";
  }
  if (texts.every((t) => /^(true|false|0|1)$/i.test(t))) return "boolean";
  if (texts.every((t) => /^-?\d+$/.test(t))) return "integer";
  if (texts.every((t) => /^-?\d+(\.\d+)?([eE][-+]?\d+)?$/.test(t))) return "number";
  if (texts.every((t) => !Number.isNaN(Date.parse(t)) && /^\d{4}-\d{2}-\d{2}/.test(t))) return "datetime";
  return "string";
}

/* ----------------------------------------------------------- preview */

export type StepTrace = { value?: unknown; error?: string };
export type FieldTrace = { location: string; input: unknown; steps: StepTrace[]; output: unknown; error?: string };

export type PreviewStep = {
  step: string;
  method?: string;
  url?: string;
  headers?: Record<string, string>;
  payload: Record<string, unknown> | null;
  errors?: { kind: string; location: string; error: string }[];
  placeholders?: { location: string; step: string; path: string; text: string }[];
  traces?: FieldTrace[];
  not_reached?: string;
};

export type PreviewRow = { index: number; input: Record<string, unknown>; preprocessed?: Record<string, unknown>; error?: string; steps: PreviewStep[] };

export function traceFor(row: PreviewRow | undefined, call: string, path: string[]): FieldTrace | undefined {
  const location = path.join(".");
  return row?.steps.find((s) => s.step === call)?.traces?.find((t) => t.location === location);
}

/** "k of n pass" for one pipeline step across preview rows. */
export function stepPassCount(rows: PreviewRow[], call: string, path: string[], stepIndex: number): { pass: number; total: number } {
  let pass = 0;
  let total = 0;
  for (const r of rows) {
    const t = traceFor(r, call, path);
    if (!t) continue;
    total += 1;
    const s = t.steps[stepIndex];
    if (s && !s.error) pass += 1;
  }
  return { pass, total };
}

/** Records whose rendered requests have no errors. */
export function passingRecords(rows: PreviewRow[]): { pass: number; total: number } {
  const total = rows.length;
  const pass = rows.filter((r) => !r.error && r.steps.every((s) => !(s.errors?.length) && !s.not_reached)).length;
  return { pass, total };
}

export function valueAt(payload: unknown, path: string[]): unknown {
  return isObj(payload) ? getAt(payload, path) : undefined;
}

export function display(v: unknown): string {
  if (v === undefined) return "—";
  if (v === null) return "(empty)";
  if (typeof v === "string") return v === "" ? '""' : /^\s|\s$/.test(v) ? JSON.stringify(v) : v;
  return JSON.stringify(v);
}

/* -------------------------------------------------------- validation */

export function sourceFieldNames(tpl: TemplateJson): string[] {
  return sourceFields(tpl).map((f) => f.name);
}

/** Source fields a row reads that the template's source no longer declares. */
export function missingSourceFields(tpl: TemplateJson, row: FieldRow): string[] {
  const known = new Set(sourceFieldNames(tpl));
  if (row.input.kind === "lookup") return keyFieldsOf(row.input.key).filter((f) => !known.has(f));
  if (row.input.kind !== "field") return [];
  return row.input.fields.filter((f) => !known.has(f));
}

export function keyFieldsOf(parts: KeyPart[]): string[] {
  return parts.flatMap((p) => ("field" in p ? [p.field] : []));
}

/** Problems with a parent lookup, in plain words. */
export function lookupProblems(input: LookupInput): string[] {
  const out: string[] = [];
  if (!ENTITY_RE.test(input.entity)) out.push("name the parent entity (letters, digits, _ . -; starts with a letter), e.g. customer");
  if (input.key.length === 0) out.push("choose the field(s) that hold the parent's business key");
  if (input.key.some((p) => ("field" in p ? !p.field : !p.literal))) out.push("a key part is empty");
  if (input.field === "receipt" && input.path !== undefined && !input.path.startsWith("$")) out.push("the receipt path is a JSONPath starting with $");
  return out;
}

/* ---------------------------------------------------------- identity */

export type DuplicatePolicy = "fail" | "first_wins" | "latest_wins";

/** The template's record identity (ADR 0009) as the designer edits it. */
export type IdentitySettings = {
  entity: string;
  key: KeyPart[];
  /** Call whose confirmed receipt carries the id; "" = reconciliation step / last call. */
  step: string;
  /** JSONPath of the destination id; "" = reconciliation.idPath. */
  idPath: string;
  onDuplicate: DuplicatePolicy;
};

export function identityOf(tpl: TemplateJson): IdentitySettings | null {
  const id = tpl.identity;
  if (!isObj(id)) return null;
  return {
    entity: typeof id.entity === "string" ? id.entity : "",
    key: keyPartsOf(id.key),
    step: typeof id.step === "string" ? id.step : "",
    idPath: typeof id.idPath === "string" ? id.idPath : "",
    onDuplicate: id.onDuplicate === "first_wins" || id.onDuplicate === "latest_wins" ? id.onDuplicate : "fail"
  };
}

/** Set (or with null remove) the identity; empty optional settings are left out. */
export function setIdentity(tpl: TemplateJson, id: IdentitySettings | null): TemplateJson {
  const out: TemplateJson = { ...tpl };
  if (id === null) {
    delete out.identity;
    return out;
  }
  const block: Obj = { entity: id.entity, key: keyExpr(id.key) };
  if (id.step) block.step = id.step;
  if (id.idPath) block.idPath = id.idPath;
  // The default is left out, unless the loaded template spelled it out.
  const before = isObj(tpl.identity) ? tpl.identity : {};
  if (id.onDuplicate !== "fail" || "onDuplicate" in before) block.onDuplicate = id.onDuplicate;
  out.identity = block;
  return out;
}

function reconciliationOf(tpl: TemplateJson): Obj {
  return isObj(tpl.reconciliation) ? tpl.reconciliation : {};
}

/** Problems with the identity the API would refuse, in plain words. */
export function identityProblems(tpl: TemplateJson): string[] {
  const id = identityOf(tpl);
  if (!id) return [];
  const out: string[] = [];
  if (!ENTITY_RE.test(id.entity)) out.push("Record identity: name the entity, e.g. customer.");
  if (id.key.length === 0) out.push("Record identity: choose the field(s) that hold the business key.");
  const missing = keyFieldsOf(id.key).filter((f) => !sourceFieldNames(tpl).includes(f));
  if (missing.length) out.push(`Record identity reads ${missing.map((m) => `"${m}"`).join(", ")}, which the source does not have.`);
  if (id.step && !calls(tpl).some((c) => callName(c) === id.step)) out.push(`Record identity: call "${id.step}" does not exist.`);
  const path = id.idPath || (typeof reconciliationOf(tpl).idPath === "string" ? (reconciliationOf(tpl).idPath as string) : "");
  if (!path.startsWith("$")) out.push("Record identity: give the JSONPath of the destination id in the response, e.g. $.id.");
  return out;
}

/** Entities this template's lookups read. */
export function lookupEntities(tpl: TemplateJson): string[] {
  const out = new Set<string>();
  for (const c of calls(tpl)) {
    for (const r of fieldRows(c)) if (r.input.kind === "lookup" && r.input.entity) out.add(r.input.entity);
  }
  return [...out].sort();
}

/**
 * What stops a template from being saved or previewed, in plain words. The
 * API validates again on save; this list keeps the buttons honest.
 */
export function templateProblems(tpl: TemplateJson): string[] {
  const out: string[] = [];
  if (sourceFields(tpl).length === 0) out.push("Add at least one source field (sample a file or add one).");
  calls(tpl).forEach((call, i) => {
    const name = callName(call);
    const d = destinationOf(call);
    const where = calls(tpl).length > 1 ? `Call ${i + 1} (${name})` : "The destination";
    if (!/^https?:\/\//.test(String(d.url ?? ""))) out.push(`${where} needs an absolute http(s) URL.`);
    for (const p of authProblems(authOf(call))) out.push(`${where}: ${p}`);
    const rows = fieldRows(call);
    if (rows.length === 0) out.push(`${where} has no mapped fields.`);
    for (const row of rows) {
      const missing = missingSourceFields(tpl, row);
      if (missing.length) out.push(`${row.label} reads ${missing.map((m) => `"${m}"`).join(", ")}, which the source does not have.`);
      if (row.input.kind === "field" && row.input.fields.length === 0) out.push(`${row.label} has no input field.`);
      if (row.input.kind === "lookup") for (const p of lookupProblems(row.input)) out.push(`${row.label}: ${p}.`);
      row.steps.forEach((s, j) => {
        if (s.fn === "python" && !(s.code ?? "").trim()) out.push(`${row.label}: step ${j + 1} (Python) has no code.`);
        if (s.lib && !(s.lib.module && s.lib.version && s.lib.function)) out.push(`${row.label}: step ${j + 1} does not name a library function.`);
        if (s.$crypto && !s.$crypto.keyRef) out.push(`${row.label}: step ${j + 1} (Protect) has no data key.`);
        if (s.$crypto && j !== row.steps.length - 1) out.push(`${row.label}: the Protect step must be the last step.`);
      });
    }
  });
  out.push(...identityProblems(tpl));
  return out;
}

/** Replace the source schema with sampled columns; mappings are kept. */
export function applySampleColumns(tpl: TemplateJson, columns: SourceField[], type?: string): TemplateJson {
  const next = setSourceFields(tpl, columns.map((c) => ({ name: c.name, type: c.type })));
  if (type && type !== next.source.type) {
    return { ...next, source: { ...next.source, type, options: type === "csv" ? { header: true, delimiter: "," } : {} } };
  }
  return next;
}

/** What kind of step this is, for labels and colours. */
export function stepKind(step: PipelineStep): "builtin" | "python" | "library" | "crypto" {
  if (step.$crypto) return "crypto";
  if (step.lib) return "library";
  return step.fn === "python" ? "python" : "builtin";
}

/** A short name for a step: the library function, "Python", or the builtin's name. */
export function stepName(step: PipelineStep, builtinName?: (fn: string) => string | undefined): string {
  if (step.$crypto) {
    const op = CRYPTO_OPS.find((o) => o.op === step.$crypto!.op)?.name ?? step.$crypto.op;
    return `${op} · ${step.$crypto.keyRef || "no key"}`;
  }
  if (step.lib) return step.lib.function;
  if (step.fn === "python") return "Python";
  const fn = step.fn ?? "";
  return builtinName?.(fn) ?? fn.replace(/^builtin\./, "").replace(/_/g, " ");
}

/** Sample value of a row's input for one record (a list for several fields). */
export function sampleInput(row: FieldRow, record: Record<string, unknown> | undefined): unknown {
  switch (row.input.kind) {
    case "field":
      if (!record) return undefined;
      return row.input.fields.length === 1 ? record[row.input.fields[0]] : row.input.fields.map((f) => record[f]);
    case "literal":
      return row.input.value;
    case "response":
      return `response of ${row.input.step} at ${row.input.path}`;
    case "lookup":
      return `id of the migrated ${row.input.entity || "parent"} record`;
    case "python":
      return undefined;
    case "none":
      return undefined;
  }
}

/** Value before and after step `index` for one previewed record. */
export function stepValues(trace: FieldTrace | undefined, index: number): { before: unknown; after: unknown; error?: string; ran: boolean } {
  if (!trace) return { before: undefined, after: undefined, ran: false };
  const before = index === 0 ? trace.input : trace.steps[index - 1]?.value;
  const s = trace.steps[index];
  if (!s) return { before, after: undefined, ran: false };
  return { before, after: s.value, error: s.error, ran: true };
}

/* ------------------------------------------------------- suggestions */

/**
 * Apply an AI mapping suggestion: its source schema and mappings replace
 * the template's; each destination keeps the settings the designer does not
 * show (auth, quota, idempotency…) under the suggested URL and method.
 */
export function applySuggestion(tpl: TemplateJson, suggestion: TemplateJson): TemplateJson {
  const current = calls(tpl);
  const suggested = calls(suggestion);
  const merged = suggested.map((c, i) => ({
    ...c,
    destination: { ...destinationOf(current[i] ?? {}), ...destinationOf(c) }
  }));
  const schema = Array.isArray(suggestion.source?.schema) ? suggestion.source.schema : sourceFields(tpl);
  const base = setSourceFields(tpl, schema);
  if (merged.length === 1 && !isChain(tpl) && !isChain(suggestion)) {
    return updateCall(base, 0, () => merged[0]);
  }
  const { mapping: _m, destination: _d, ...rest } = base;
  return { ...rest, steps: merged } as TemplateJson;
}
