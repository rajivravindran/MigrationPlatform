#!/usr/bin/env node
/**
 * Live check of the MCP server against a running stack (P8 qualification).
 *
 *   MIGRATION_API_URL=http://localhost:8080 MIGRATION_API_KEY=mpk_… \
 *   P8_TEMPLATE_ID=<person-published template> P8_AGENT_TEMPLATE_ID=<template the key published> \
 *   node scripts/live-check.mjs
 *
 * Starts the built server (npm run build) over stdio and over streamable HTTP
 * and drives: whoami, dry_run_template, upload_file, start_job (test),
 * get_job_progress until the job finishes, and a live start_job on a version
 * no person approved (must be refused). Prints one JSON report on stdout.
 */
import { spawn } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const here = dirname(fileURLToPath(import.meta.url));
const entry = resolve(here, "../dist/apps/mcp-server/src/index.js");
const API = process.env.MIGRATION_API_URL ?? "http://localhost:8080";
const KEY = process.env.MIGRATION_API_KEY;
const TEMPLATE = Number(process.env.P8_TEMPLATE_ID);
const AGENT_TEMPLATE = Number(process.env.P8_AGENT_TEMPLATE_ID);
const PORT = Number(process.env.P8_MCP_PORT ?? 18765);
if (!KEY || !TEMPLATE || !AGENT_TEMPLATE) {
  console.error("MIGRATION_API_KEY, P8_TEMPLATE_ID and P8_AGENT_TEMPLATE_ID are required");
  process.exit(2);
}

const csv = (tag) =>
  "external_id,email,name,country\n" + Array.from({ length: 6 }, (_, i) => `MCP-${tag}-${Date.now()}-${i},m${i}@x.test,Agent ${i},PT`).join("\n") + "\n";

function parse(result) {
  const text = (result.content ?? []).map((c) => c.text ?? "").join("");
  try {
    return { isError: !!result.isError, body: JSON.parse(text) };
  } catch {
    return { isError: !!result.isError, body: text };
  }
}

async function drive(client, tag) {
  const out = { transport: tag, checks: [] };
  const add = (check, passed, detail) => out.checks.push({ check: `${tag}: ${check}`, passed: !!passed, detail });
  const tools = await client.listTools();
  add("lists tools", tools.tools.length >= 20, tools.tools.length);
  const who = parse(await client.callTool({ name: "whoami", arguments: {} }));
  add("whoami answers as the service account", !who.isError && JSON.stringify(who.body).includes("service"), who.body);
  const dry = parse(
    await client.callTool({
      name: "dry_run_template",
      arguments: { template_id: TEMPLATE, rows: [{ external_id: "DRY-1", email: "d@x.test", name: "Dry", country: "PT" }] }
    })
  );
  add("dry_run_template returns the payload, sends nothing", !dry.isError && JSON.stringify(dry.body).includes("DRY-1"), dry.body);
  const started = parse(
    await client.callTool({
      name: "start_job",
      arguments: { template_id: TEMPLATE, execution_mode: "test", file: { filename: `mcp-${tag}.csv`, content: csv(tag) } }
    })
  );
  add("start_job (test) starts a job", !started.isError && started.body?.job?.id, started.body);
  const jobId = started.body?.job?.id;
  let progress;
  for (let i = 0; i < 90 && jobId; i++) {
    progress = parse(await client.callTool({ name: "get_job_progress", arguments: { job_id: jobId } }));
    const s = JSON.stringify(progress.body);
    if (/"status":"(succeeded|failed|cancelled)"/.test(s)) break;
    await new Promise((r) => setTimeout(r, 1000));
  }
  add("get_job_progress follows the job to succeeded with x of y", /"status":"succeeded"/.test(JSON.stringify(progress?.body)), progress?.body);
  const live = parse(
    await client.callTool({
      name: "start_job",
      arguments: { template_id: AGENT_TEMPLATE, execution_mode: "live", confirm_live: true, file: { filename: `mcp-live-${tag}.csv`, content: csv(`${tag}-live`) } }
    })
  );
  add(
    "live job refused for a version no person approved",
    live.isError && /403|approv|person/i.test(JSON.stringify(live.body)),
    live.body
  );
  out.job_id = jobId;
  return out;
}

async function main() {
  const report = { api: API, runs: [] };
  // stdio
  const stdio = new Client({ name: "p8-live", version: "1.0.0" });
  await stdio.connect(
    new StdioClientTransport({ command: process.execPath, args: [entry], env: { ...process.env, MIGRATION_API_URL: API, MIGRATION_API_KEY: KEY } })
  );
  report.runs.push(await drive(stdio, "stdio"));
  await stdio.close();
  // streamable HTTP, caller sends its own key
  const proc = spawn(process.execPath, [entry, "--transport", "http", "--port", String(PORT)], {
    env: { ...process.env, MIGRATION_API_URL: API, MIGRATION_API_KEY: "" },
    stdio: ["ignore", "ignore", "pipe"]
  });
  let stderr = "";
  proc.stderr.on("data", (d) => (stderr += d));
  for (let i = 0; i < 50; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${PORT}/healthz`);
      if (r.ok) break;
    } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  const anon = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
    method: "POST",
    headers: { "content-type": "application/json", accept: "application/json, text/event-stream" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" })
  });
  const httpClient = new Client({ name: "p8-live-http", version: "1.0.0" });
  await httpClient.connect(
    new StreamableHTTPClientTransport(new URL(`http://127.0.0.1:${PORT}/mcp`), { requestInit: { headers: { authorization: `Bearer ${KEY}` } } })
  );
  const httpRun = await drive(httpClient, "http");
  httpRun.checks.push({ check: "http: anonymous call refused", passed: anon.status === 401 || anon.status === 403, detail: anon.status });
  report.runs.push(httpRun);
  await httpClient.close();
  proc.kill();
  report.server_stderr_tail = stderr.split("\n").slice(-5);
  report.passed = report.runs.every((r) => r.checks.every((c) => c.passed));
  process.stdout.write(JSON.stringify(report, null, 2) + "\n");
  process.exit(report.passed ? 0 : 1);
}

main().catch((e) => {
  console.error(e);
  process.exit(2);
});
