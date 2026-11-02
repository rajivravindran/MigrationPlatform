/**
 * Template validation against packages/rule-schema, run before any
 * template JSON leaves the MCP server (create, publish, dry-run).
 *
 * Two checks, both from the same package the API and the web designer use:
 *
 * 1. The authoritative JSON Schema (`schema/rule-template.schema.json`,
 *    draft 2020-12) — the API compiles the same file into its own validator.
 * 2. The Zod mirror (`RuleTemplateSchema`), which adds cross-field rules
 *    such as the OAuth2 fields a destination needs.
 *
 * A template that fails either is never sent to the API, so LLM-produced
 * JSON is never stored, published or executed (dry-run runs the template's
 * Python in the sandbox) unvalidated. The API validates again on its side.
 */
import { Ajv2020, type ErrorObject } from "ajv/dist/2020.js";

import ruleTemplateJsonSchema from "../../../packages/rule-schema/schema/rule-template.schema.json" with { type: "json" };
import { RuleTemplateSchema } from "../../../packages/rule-schema/src/index.js";

export type ValidationIssue = { path: string; message: string; source: "json-schema" | "rule-schema" };
export type ValidationResult = { valid: true; issues: [] } | { valid: false; issues: ValidationIssue[] };

/** Most issues reported back to the agent; the count says how many there were. */
export const MAX_ISSUES = 25;

const ajv = new Ajv2020({ allErrors: true, strict: false, validateFormats: false });
const validateJsonSchema = ajv.compile(ruleTemplateJsonSchema as object);

function ajvIssue(e: ErrorObject): ValidationIssue {
  const extra =
    e.keyword === "additionalProperties"
      ? ` (${String((e.params as { additionalProperty?: string }).additionalProperty)})`
      : e.keyword === "enum"
        ? ` (one of ${JSON.stringify((e.params as { allowedValues?: unknown }).allowedValues)})`
        : "";
  return { path: e.instancePath || "/", message: `${e.message ?? e.keyword}${extra}`, source: "json-schema" };
}

/** Validates a rule template; never throws. */
export function validateTemplate(template: unknown): ValidationResult {
  const issues: ValidationIssue[] = [];
  if (!template || typeof template !== "object" || Array.isArray(template)) {
    return { valid: false, issues: [{ path: "/", message: "a rule template must be a JSON object", source: "json-schema" }] };
  }
  if (!validateJsonSchema(template)) {
    // oneOf failures repeat every branch's errors; keep the distinct ones.
    const seen = new Set<string>();
    for (const e of validateJsonSchema.errors ?? []) {
      const i = ajvIssue(e);
      const key = `${i.path}|${i.message}`;
      if (!seen.has(key)) {
        seen.add(key);
        issues.push(i);
      }
    }
  }
  const zod = RuleTemplateSchema.safeParse(template);
  if (!zod.success) {
    for (const i of zod.error.issues) {
      issues.push({ path: "/" + i.path.map(String).join("/"), message: i.message, source: "rule-schema" });
    }
  }
  return issues.length === 0 ? { valid: true, issues: [] } : { valid: false, issues };
}

/** Thrown by tools when a template fails validation; carries the issues. */
export class TemplateInvalidError extends Error {
  constructor(public issues: ValidationIssue[]) {
    super(`the template is not valid against packages/rule-schema (${issues.length} issue${issues.length === 1 ? "" : "s"}); nothing was sent to the API`);
    this.name = "TemplateInvalidError";
  }
}

export function assertValidTemplate(template: unknown): void {
  const r = validateTemplate(template);
  if (!r.valid) throw new TemplateInvalidError(r.issues);
}

/** Stable JSON for comparing templates (key order does not matter). */
export function canonicalJson(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`;
  if (value && typeof value === "object") {
    const entries = Object.entries(value as Record<string, unknown>)
      .filter(([, v]) => v !== undefined)
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return `{${entries.map(([k, v]) => `${JSON.stringify(k)}:${canonicalJson(v)}`).join(",")}}`;
  }
  return JSON.stringify(value);
}
