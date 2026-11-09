#!/usr/bin/env node
/**
 * migration-mcp: Model Context Protocol server for the Migration Platform.
 *
 *   migration-mcp                      stdio (for desktop agents / IDEs)
 *   migration-mcp --transport http     streamable HTTP on MIGRATION_MCP_HOST:PORT /mcp
 *
 * Configuration is by environment (see docs/install.md "MCP server"). In
 * stdio mode nothing but protocol messages is written to stdout.
 */
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";

import { ApiClient } from "./api.js";
import { startHttpHost } from "./http.js";
import { SERVER_VERSION, createServer } from "./server.js";
import type { ToolContext } from "./tools.js";

const HELP = `migration-mcp ${SERVER_VERSION} — MCP server for the Migration Platform API

Usage: migration-mcp [--transport stdio|http] [--host <addr>] [--port <n>]

Environment:
  MIGRATION_API_URL            API base URL (default http://localhost:8080)
  MIGRATION_API_KEY            service-account API key (mpk_…); required for stdio
  MIGRATION_MCP_ALLOW_LIVE     "false" refuses live jobs (default true; the API also
                               requires a person-approved template version)
  MIGRATION_MCP_MAX_UPLOAD_MB  largest upload (default 25)
  MIGRATION_MCP_UPLOAD_DIR     directory file.path may read from (default: disabled)
  HTTP only:
  MIGRATION_MCP_HOST / _PORT   bind address (default 127.0.0.1:8765)
  MIGRATION_MCP_HTTP_TOKEN     shared token for callers without their own key
                               (they then use MIGRATION_API_KEY)
  MIGRATION_MCP_ALLOWED_HOSTS  comma list of Host headers to accept (DNS-rebinding guard)
`;

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

function contextFromEnv(env: NodeJS.ProcessEnv): Omit<ToolContext, "api"> {
  const mb = Number(env.MIGRATION_MCP_MAX_UPLOAD_MB ?? 25);
  return {
    allowLive: (env.MIGRATION_MCP_ALLOW_LIVE ?? "true").toLowerCase() !== "false",
    maxUploadBytes: Math.max(1, Number.isFinite(mb) ? mb : 25) * 1024 * 1024,
    uploadDir: env.MIGRATION_MCP_UPLOAD_DIR || undefined,
    pollIntervalMs: 1000
  };
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes("--help") || args.includes("-h")) {
    process.stderr.write(HELP);
    return;
  }
  const env = process.env;
  const transport = flag(args, "--transport") ?? "stdio";
  const apiBaseUrl = env.MIGRATION_API_URL ?? "http://localhost:8080";
  const context = contextFromEnv(env);

  if (transport === "stdio") {
    if (!env.MIGRATION_API_KEY) throw new Error("MIGRATION_API_KEY is required (create one in Settings → Service accounts)");
    const api = new ApiClient({ baseUrl: apiBaseUrl, apiKey: env.MIGRATION_API_KEY });
    const server = createServer({ ...context, api });
    await server.connect(new StdioServerTransport());
    process.stderr.write(`migration-mcp ${SERVER_VERSION} on stdio, API ${apiBaseUrl}\n`);
    return;
  }
  if (transport === "http") {
    const host = flag(args, "--host") ?? env.MIGRATION_MCP_HOST ?? "127.0.0.1";
    const port = Number(flag(args, "--port") ?? env.MIGRATION_MCP_PORT ?? 8765);
    if (env.MIGRATION_MCP_HTTP_TOKEN && !env.MIGRATION_API_KEY) {
      throw new Error("MIGRATION_MCP_HTTP_TOKEN needs MIGRATION_API_KEY (the key callers with the token act as)");
    }
    if (env.MIGRATION_API_KEY && !env.MIGRATION_API_KEY.startsWith("mpk_")) {
      throw new Error("MIGRATION_API_KEY must be a service-account API key (it starts with mpk_)");
    }
    await startHttpHost({
      host,
      port,
      apiBaseUrl,
      apiKey: env.MIGRATION_API_KEY,
      hostToken: env.MIGRATION_MCP_HTTP_TOKEN,
      allowedHosts: (env.MIGRATION_MCP_ALLOWED_HOSTS ?? "").split(",").map((h) => h.trim()).filter(Boolean),
      context
    });
    process.stderr.write(`migration-mcp ${SERVER_VERSION} on http://${host}:${port}/mcp, API ${apiBaseUrl}\n`);
    return;
  }
  throw new Error(`unknown --transport ${transport}; use stdio or http`);
}

main().catch((e: unknown) => {
  process.stderr.write(`migration-mcp: ${e instanceof Error ? e.message : String(e)}\n`);
  process.exit(1);
});
