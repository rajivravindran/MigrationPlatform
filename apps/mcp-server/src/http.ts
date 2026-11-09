/**
 * Streamable HTTP host (MCP 2025-03-26 transport), stateless: each POST to
 * /mcp gets its own server and transport, so any replica can answer any
 * request and nothing is kept between calls.
 *
 * Callers must authenticate to this host; it never acts for an anonymous
 * caller. Either:
 *  - send their own service-account key, `Authorization: Bearer mpk_…`,
 *    which is used for the API calls of that request (pass-through), or
 *  - send `Authorization: Bearer <MIGRATION_MCP_HTTP_TOKEN>`, and the
 *    server's own MIGRATION_API_KEY is used.
 */
import { timingSafeEqual } from "node:crypto";
import { createServer as createHttpServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";

import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";

import { ApiClient } from "./api.js";
import { createServer } from "./server.js";
import type { ToolContext } from "./tools.js";

export type HttpHostOptions = {
  host: string;
  port: number;
  apiBaseUrl: string;
  /** Key used for callers that present the host token. */
  apiKey?: string;
  /** Shared token for callers without their own key. */
  hostToken?: string;
  /** Enables Host-header (DNS rebinding) checks when non-empty. */
  allowedHosts?: string[];
  context: Omit<ToolContext, "api">;
  fetchImpl?: typeof fetch;
  log?: (msg: string) => void;
};

function sameSecret(a: string, b: string): boolean {
  const x = Buffer.from(a);
  const y = Buffer.from(b);
  return x.length === y.length && timingSafeEqual(x, y);
}

function sendJson(res: ServerResponse, status: number, body: unknown) {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
}

async function readBody(req: IncomingMessage, limit: number): Promise<string> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    size += (chunk as Buffer).length;
    if (size > limit) throw Object.assign(new Error("request body too large"), { status: 413 });
    chunks.push(chunk as Buffer);
  }
  return Buffer.concat(chunks).toString("utf8");
}

/** Which API key a request may use, or null when it is not authenticated. */
export function keyForRequest(authorization: string | undefined, opts: Pick<HttpHostOptions, "apiKey" | "hostToken">): string | null {
  const bearer = authorization?.startsWith("Bearer ") ? authorization.slice(7).trim() : undefined;
  if (!bearer) return null;
  if (bearer.startsWith("mpk_")) return bearer;
  if (opts.hostToken && opts.apiKey && sameSecret(bearer, opts.hostToken)) return opts.apiKey;
  return null;
}

export function startHttpHost(opts: HttpHostOptions): Promise<Server> {
  // Inline uploads arrive base64 inside JSON: allow for that growth.
  const bodyLimit = Math.ceil(opts.context.maxUploadBytes * 1.4) + (1 << 20);
  const log = opts.log ?? ((m: string) => process.stderr.write(`${m}\n`));

  const server = createHttpServer(async (req, res) => {
    const url = new URL(req.url ?? "/", "http://localhost");
    if (url.pathname === "/healthz") return sendJson(res, 200, { ok: true });
    if (url.pathname !== "/mcp") return sendJson(res, 404, { error: "not found; the MCP endpoint is /mcp" });
    if (opts.allowedHosts?.length && !opts.allowedHosts.includes(String(req.headers.host))) {
      return sendJson(res, 403, { error: "host not allowed" });
    }
    if (req.method !== "POST") {
      res.setHeader("allow", "POST");
      return sendJson(res, 405, { jsonrpc: "2.0", error: { code: -32000, message: "stateless server: use POST /mcp" }, id: null });
    }
    const key = keyForRequest(req.headers.authorization, opts);
    if (!key) {
      res.setHeader("www-authenticate", 'Bearer realm="migration-mcp"');
      return sendJson(res, 401, { jsonrpc: "2.0", error: { code: -32001, message: "send Authorization: Bearer <service-account API key>" }, id: null });
    }
    let body: unknown;
    try {
      body = JSON.parse(await readBody(req, bodyLimit));
    } catch (e) {
      const status = (e as { status?: number }).status ?? 400;
      return sendJson(res, status, { jsonrpc: "2.0", error: { code: -32700, message: e instanceof Error ? e.message : "parse error" }, id: null });
    }
    try {
      const api = new ApiClient({ baseUrl: opts.apiBaseUrl, apiKey: key, fetchImpl: opts.fetchImpl });
      const mcp = createServer({ ...opts.context, api });
      const transport = new StreamableHTTPServerTransport({ sessionIdGenerator: undefined, enableJsonResponse: true });
      res.on("close", () => {
        void transport.close();
        void mcp.close();
      });
      await mcp.connect(transport);
      await transport.handleRequest(req, res, body);
    } catch (e) {
      log(`mcp request failed: ${e instanceof Error ? e.message : String(e)}`);
      if (!res.headersSent) sendJson(res, 500, { jsonrpc: "2.0", error: { code: -32603, message: "internal error" }, id: null });
    }
  });

  return new Promise((resolveListen, reject) => {
    server.once("error", reject);
    server.listen(opts.port, opts.host, () => {
      server.off("error", reject);
      resolveListen(server);
    });
  });
}
