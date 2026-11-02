# Agents and the MCP server (BL-009)

AI agents (Claude, IDE assistants, CI bots) can design templates, check them
and run migrations through the same REST API people use. They do it as a
**service account** with a scoped **API key**, usually through the optional
**MCP server** in `apps/mcp-server`. This page is the agent playbook: how an
agent should work, and what it must never do.

- Running the MCP server: [install.md → MCP server](install.md#mcp-server-for-agents-bl-009)
- Service accounts and keys: [security.md → Service accounts and API keys](security.md#service-accounts-and-api-keys-bl-009),
  [api.md → Service accounts](api.md#service-accounts-and-api-keys-bl-009)
- In the UI: **Settings → Service accounts** ([handbook](USER_HANDBOOK.md#4a-service-accounts-and-agents))

## How it fits together

```
agent ──MCP (stdio or streamable HTTP)──▶ migration-mcp ──REST, Bearer mpk_…──▶ API
                                            │ validates every tool input (strict Zod)
                                            │ validates template JSON (packages/rule-schema)
                                            ▼
                                     compact, paged JSON results
```

The MCP server holds no state and no credentials of its own besides the
API key it is given. Everything it does is an ordinary API call, checked by
the API with the service account's role and the key's scopes, and recorded
in **Activity** under the service account's name.

**Why TypeScript.** The MCP server is a small Node.js/TypeScript program.
The reference MCP SDK (`@modelcontextprotocol/sdk`) is TypeScript and
implements both transports the brief needs (stdio and streamable HTTP) and
the schema-to-JSON-Schema tool listing, so the server is mostly a tool
catalogue. More importantly, the rule-template validator the platform
already ships — the JSON Schema and the Zod rules in `packages/rule-schema`,
used by the web designer — is TypeScript: the server compiles that exact
code in, so an agent's template is checked by the same rules as the
designer's before the API checks it again. A Rust server would have meant a
second MCP implementation and a re-implementation of the Zod rules; Go has
neither the SDK maturity nor the schema package. Node is already a
toolchain of this repo (web, rule-schema), so nothing new is needed to build
or test it.

## Set up an agent identity

1. An administrator creates a service account in **Settings → Service
   accounts** (or `migration-admin create-service-account`, see
   [install.md](install.md#mcp-server-for-agents-bl-009)) with the least role
   that does the job:

   | Agent does | Role | Scopes |
   |------------|------|--------|
   | Reads status and exceptions (reporting) | `viewer` | `jobs:read`, `exceptions:read`, `batches:read`, `templates:read` |
   | Runs approved templates, watches them | `operator` | `templates:read`, `files:write`, `preflight:write`, `jobs:write`, `exceptions:read`, `batches:read`, `schedules:trigger` |
   | Designs templates and runs tests | `editor` | the operator set plus `templates:write`, `python:read`, `dry_run`, `mapping_suggestions` |

   `batches:read` also reads the cross-package dependency graph
   (`GET /dependencies`) and `jobs:read` the business-key relationships
   (`GET /business-keys`). Avoid `*`: it includes scopes added later. Never
   give an agent `admin`. No scope opens data keys, destination credentials
   or service accounts: those routes refuse every API key.
2. Issue a key with an expiry. The full key (`mpk_…`) is shown **once**;
   put it straight into the agent host's secret store or the
   `MIGRATION_API_KEY` environment of the MCP server. Never paste it into a
   chat, a prompt, a template or a ticket.
3. Rotate by issuing a new key, switching the agent, then revoking the old
   one. **Revoke** a key, or **Disable** the account, the moment it may be
   exposed: it stops on its next request.

## Tools

Every tool takes a strict JSON object (unknown keys are refused) and returns
compact JSON. Lists are paged: `page`/`page_size` (at most 100) or a
`cursor`/`next_cursor` pair; each result says `has_more`.

| Tool | What it does | API |
|------|--------------|-----|
| `whoami` | The account, role and organization the server acts as | `GET /auth/me` |
| `list_templates` | Templates (one row each), or every version of one key | `GET /rule-templates` |
| `get_template` | One version with its JSON and its validation result | `GET /rule-templates/{id}` |
| `validate_template` | Checks JSON against `packages/rule-schema`; sends nothing | — |
| `create_template` | Saves a draft, **idempotently** (see below) | `POST /rule-templates`, `…/{id}/versions` |
| `publish_template` | Publishes a draft (re-validated first); idempotent | `POST /rule-templates/{id}/publish` |
| `list_python_modules` | Python library modules and their functions | `GET /python-modules` |
| `dry_run_template` | Up to 20 sample rows through the real transform path; no destination call | `POST /dry-run` |
| `upload_file` | Uploads a CSV/JSON/XML file or a `.tar.gz` package | `POST /files` |
| `preflight_file` | Checks a whole file against a version; waits for the result | `POST /preflight`, `GET /preflight/{id}` |
| `get_preflight` | A preflight's summary, issues paged | `GET /preflight/{id}` |
| `start_job` | Starts a job, `execution_mode` `test` or `live` | `POST /jobs` |
| `pause_job`, `resume_job`, `cancel_job` | Job control | `POST /jobs/{id}/pause` … |
| `get_job_progress` | Status, counts, rate, ETA, destination share | `GET /jobs/{id}`, `GET /jobs/{id}/progress` |
| `list_jobs` | Jobs, newest first, filterable | `GET /jobs` |
| `list_packages` | Packages (batches) | `GET /batches` |
| `list_schedules`, `trigger_schedule` | Schedules; run one now | `GET /schedules`, `POST /schedules/{id}/trigger` |
| `suggest_mapping` | An LLM draft template, validated, **not saved** | `POST /mapping-suggestions` |
| `list_exceptions` | Records that need attention, cursor-paged | `GET /exceptions` |

## The playbook

### 1. Know who you are

Call `whoami` first. If the role or scopes do not allow a step, stop and
tell the person; do not look for another way in.

### 2. Design a template

- Start from the file: `upload_file` the sample, or read its columns.
- `suggest_mapping` returns a **draft** checked against
  `packages/rule-schema`. It is not saved. Treat it as untrusted model
  output: read it, fix it, and run `validate_template` until `valid` is true.
- Reuse the Python library (`list_python_modules`) in field pipelines
  rather than writing `$py` code.
- Name credentials only by `secretRef` (a destination credential a person
  stored in **Settings → Destination credentials**). Never put a token,
  password or key in template JSON.

### 3. Save it idempotently

`create_template` is safe to call again with the same JSON:

- the template key is `template_key` or, by default, the JSON's `id`;
- if any version of that key already has exactly this JSON (key order does
  not matter), that version is returned with `outcome: "unchanged"` and
  nothing is created;
- if the key exists with different JSON, a new **draft version** is added
  (`outcome: "new_version"`);
- otherwise the template is created (`outcome: "created"`).

So after a timeout or a retry, call it again rather than guessing; you will
not create duplicates. `publish_template` is idempotent too
(`already_published`). Both re-validate the JSON and refuse invalid JSON
before anything reaches the API.

### 4. Dry-run before any job

Run `dry_run_template` with 5–20 representative rows (normal, empty,
edge-case values) before every first job of a version. Check, per row and
step:

- `payload` is what the destination should receive;
- `errors` and `trace_errors` are empty (a field pipeline step that fails
  shows here);
- `placeholders` is 0, or you supplied `responses` for chained steps;
- `expectations.failed` is empty when you passed `expected`.

A dry-run never calls a destination. It runs the template's Python in the
sandbox, which is why unvalidated JSON is refused.

### 5. Preflight the real file

`preflight_file` checks every record of the real file against the exact
version (parse errors, missing columns, types, mapping and Python on every
row) without calling a destination. Proceed only when
`summary.verdict` is `passed`, or `warnings` you understand. Page through
`issues` with `get_preflight`.

### 6. Test execution before live

`start_job` with `execution_mode: "test"` (use `limit_records` for a first
slice, e.g. 50). Test executions call the destination for real, but failed
records can be corrected and retried one at a time by a person. A version
an agent published can run test executions only.

Then read the outcome (below). Fix the template, save a new version, dry-run
and test again until the test run is clean.

### 7. A person approves; then live

A **live** job (`execution_mode: "live"`, the API's `standard`) needs:

- a template version a **person** published or activated (in the UI:
  **Templates → Versions → Publish / Make active**, or a release a person
  activated) — the API refuses a live job from an API key on any other
  version with `403`;
- `confirm_live: true` in the call;
- live jobs allowed on this MCP server (`MIGRATION_MCP_ALLOW_LIVE`, default
  on).

Ask the person to review the version (its JSON, dry-run and test results)
and publish it. Do not try to approve it yourself.

### Reading progress

`get_job_progress` returns `job.status` (`pending`, `running`, `paused`,
`succeeded`, `failed`, `cancelled`), `job.totals`, and while it runs
`progress`: `processed` of `expected`, `failed`, `unresolved`, `rate_rps`,
`eta_seconds` / `eta_status`, `recent_rate` (last points) and `capacity`
(this job's share of each destination's limit). Poll every 5–30 s, not in
a tight loop. When it finishes, read exceptions.

### Reading exceptions

`list_exceptions` with `job_id` lists records that need attention:

| `kind` | Meaning | What to do |
|--------|---------|------------|
| `failed` | The destination refused the record | Read `last_error`; usually a mapping fix and a new version |
| `unresolved` | The outcome is unknown (timeout after sending) | Do not resend; a person checks the destination |
| `mismatched`, `missing`, `unverifiable` | Reconciliation found a difference | Report to a person |

Records' contents are not returned, only the error and state. Resolving,
assigning and retrying records are a person's actions in the UI.

### Pause, resume, cancel

Pause when the destination reports trouble (rising `failed`, `429`s) and
tell the person. `cancel_job` cannot be undone and records already sent
stay sent; cancel only a job you started, or when asked.

## What an agent must never do

1. **Never start a live job on a template version no person approved.**
   Use `test` until a person publishes or activates the version. (Enforced
   by the API for API keys.)
2. **Never handle credential values.** Do not ask for, accept, store, log
   or send passwords, tokens, client secrets or API keys — including your
   own `mpk_…` key. Templates name credentials by `secretRef` only.
   Credentials are managed by administrators in the UI.
3. **Never publish or execute unvalidated model JSON.** Every template goes
   through `packages/rule-schema` first. (Enforced by the MCP server and
   again by the API.)
4. **Never work around a refusal.** A `401`, `403` or `409` is an answer:
   do not retry with another key, ask for a wider role or scope, or call the
   API another way. Report it.
5. **Never run the same live work twice.** `start_job`, `trigger_schedule`
   and re-runs are not idempotent: idempotency keys are per job, so the
   destination sees duplicates. After a timeout, `list_jobs` first.
6. **Never cancel or pause other people's jobs** unless asked.
7. **Never send real personal data to `suggest_mapping`** when the
   organization's LLM configuration has PII redaction turned off; use
   synthetic sample rows.
8. **Never manage identities, keys or credentials.** Service accounts, API
   keys, data keys (`/crypto-keys`) and destination credentials
   (`/secrets`) are managed by a signed-in administrator; the API refuses
   API keys on those routes, whatever their scopes.
9. **Never reopen dependency evidence or acknowledge an affected
   dependent.** These record a person's judgement and refuse API keys.
   Read the graph (`GET /dependencies`, `batches:read`) and report what
   blocks a package or plan.

## Results and limits

- Results are compact JSON (selected fields, long strings shortened) and at
  most ~30,000 characters; ask for a smaller page if a result says
  `truncated`.
- Uploads through the MCP server are capped by
  `MIGRATION_MCP_MAX_UPLOAD_MB` (default 25). For larger files the
  operator can set `MIGRATION_MCP_UPLOAD_DIR` and the agent passes
  `file.path` inside it.
- `dry_run_template` takes at most 20 rows, `suggest_mapping` at most 20
  sample rows.
