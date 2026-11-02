/**
 * Builds the MCP server: every tool in tools.ts, registered with its strict
 * input schema, run through one wrapper that validates input with the full
 * schema (refinements included), and returns compact JSON — or a compact,
 * structured error — as the tool result.
 */
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";

import { ApiError } from "./api.js";
import { truncate } from "./compact.js";
import { TOOLS, baseObject, type ToolContext, type ToolDef } from "./tools.js";
import { TemplateInvalidError } from "./validate.js";

export const SERVER_NAME = "migration-platform";
export const SERVER_VERSION = "0.1.0";
/** Longest tool result text; longer results are shortened further. */
export const MAX_RESULT_CHARS = 30_000;

export const INSTRUCTIONS = `Tools for the Migration Platform, acting as a service account (call whoami first).
Playbook (docs/agents.md):
1. Design: suggest_mapping or write template JSON; validate_template; create_template (idempotent: same JSON returns the same version).
2. Check: dry_run_template on sample rows before any job; preflight_file on the real file.
3. Run: start_job with execution_mode "test" first; read get_job_progress and list_exceptions; fix and repeat.
4. Live: only on a template version a person published or activated, with confirm_live: true. Never ask for or send credential values; templates name credentials by secretRef only.
Results are compact and paged: pass page / cursor to see more.`;

export function okResult(value: unknown): CallToolResult {
  let text = JSON.stringify(value);
  if (text.length > MAX_RESULT_CHARS) {
    text = JSON.stringify(truncate(value, 120));
  }
  if (text.length > MAX_RESULT_CHARS) {
    text = JSON.stringify({ truncated: true, note: "the result was too large; ask for a smaller page", preview: text.slice(0, MAX_RESULT_CHARS - 200) });
  }
  return { content: [{ type: "text", text }] };
}

export function errorResult(error: Record<string, unknown>): CallToolResult {
  return { isError: true, content: [{ type: "text", text: JSON.stringify({ error: truncate(error, 1000) }) }] };
}

/** Validates `args` against the tool's full schema, runs it, shapes the result. */
export async function runTool(t: ToolDef, args: unknown, ctx: ToolContext): Promise<CallToolResult> {
  const parsed = t.input.safeParse(args ?? {});
  if (!parsed.success) {
    return errorResult({
      code: "invalid_input",
      message: `${t.name}: the input does not match the tool's schema; nothing was sent`,
      issues: parsed.error.issues.slice(0, 20).map((i) => ({ path: i.path.join("."), message: i.message }))
    });
  }
  try {
    return okResult(await t.run(parsed.data, ctx));
  } catch (e) {
    if (e instanceof TemplateInvalidError) {
      return errorResult({ code: "template_invalid", message: e.message, issues: e.issues.slice(0, 25), issue_count: e.issues.length });
    }
    if (e instanceof ApiError) {
      return errorResult({ code: e.code, status: e.status, message: e.message, details: e.details });
    }
    return errorResult({ code: "tool_error", message: e instanceof Error ? e.message : String(e) });
  }
}

export function createServer(ctx: ToolContext): McpServer {
  const server = new McpServer({ name: SERVER_NAME, version: SERVER_VERSION }, { instructions: INSTRUCTIONS });
  // The SDK's generic signature recurses too deep for these Zod schemas
  // (TS2589); this is the same call without the type-level inference.
  const register = server.registerTool.bind(server) as unknown as (
    name: string,
    config: { title: string; description: string; inputSchema: unknown; annotations: Record<string, unknown> },
    cb: (args: unknown) => Promise<CallToolResult>
  ) => void;
  for (const t of TOOLS) {
    register(
      t.name,
      { title: t.title, description: t.description, inputSchema: baseObject(t.input), annotations: { title: t.title, ...t.annotations } },
      async (args: unknown) => runTool(t, args, ctx)
    );
  }
  return server;
}
