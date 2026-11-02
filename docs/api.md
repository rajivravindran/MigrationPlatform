# API reference

All endpoints are served by `apps/api` under the same base URL. The machine-
readable description at `GET /openapi.json` is partial (the main routes
only, hand-written); there is no Swagger UI. This page is the reference.

## Conventions

- All mutating endpoints require `Authorization: Bearer <credential>`: a
  person's JWT from `POST /auth/login`, or a service-account API key
  (`mpk_…`, see [Service accounts and API keys](#service-accounts-and-api-keys-bl-009)).
- JSON bodies; content type negotiation supports `application/json`.
- Every response includes `X-Request-Id`; pass it back when filing issues.
- Errors are `{"error": {"code", "message", "details"?}}` with the HTTP
  status: `code` is one of `bad_request`, `unauthorized`, `forbidden`,
  `not_found`, `conflict`, `validation_failed` (`422`, with `details`),
  `license_required` (`402`), `external_error` (`502`) and
  `internal_error`:
  ```json
  { "error": { "code": "bad_request",
               "message": "state \"x\" is not one of pending, confirmed, ..." } }
  ```
- `GET /jobs/{id}/stream` (SSE) relays the job's Redis progress channel as
  unnamed `data:` frames (each the published JSON), with a keep-alive every
  15 s.

## Auth

### `POST /auth/login`

```json
{ "email":"admin@example.com", "password":"..." }
```

Returns `{ "token":"<jwt>", "role", "org_id", "user_id" }`. The JWT is
RS256 and expires after 12 hours; sign in again then. Failed attempts are
recorded in Activity (`auth login_failed`).

### `GET /auth/me`

Returns the caller: `{ id, email, org_id, role, kind }`. `kind` is
`person` or `service`; for a service account `email` is `null` and the
response adds `service_account` (its name) and `api_key_id` (the key the
request used). Used by the UI for RBAC gating and by agents (`whoami`).

## Service accounts and API keys (BL-009)

Machine identities for agents, the MCP server ([agents.md](agents.md)) and
CI. A service account belongs to one organization and has a role like a
person; it authenticates with long-lived API keys sent as
`Authorization: Bearer mpk_…` on every route of this API. Details and key
handling: [security.md](security.md#service-accounts-and-api-keys-bl-009).

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| GET    | `/service-accounts` | admin (person) | List: `{items, total, limit, offset}`; `q`, `limit` (≤ 200), `offset`. Each item: `id`, `name`, `description`, `role`, `disabled`, `key_count`, `active_key_count`, `last_used_at`, `created_at`, `updated_at`. |
| POST   | `/service-accounts` | admin (person) | Create: `{ name, role, description? }`. `name` is 1–64 letters, digits, spaces, `-_.`, unique in the organization (`409`). `role` is `admin`, `editor`, `operator` or `viewer`. |
| GET    | `/service-accounts/scopes` | admin | The scope catalogue: `{items: [{scope, description}]}`. |
| GET    | `/service-accounts/{id}` | admin (person) | The account plus `keys`. |
| PATCH  | `/service-accounts/{id}` | admin (person) | `{ role?, description?, disabled? }`. A new role applies to the account's next request. `disabled: true` stops every key at once; `false` restores them. |
| GET    | `/service-accounts/{id}/keys` | admin (person) | `{items}`: `id`, `name`, `key_prefix`, `scopes`, `expires_at`, `last_used_at`, `revoked_at`, `created_at`. Never the key or its hash. |
| POST   | `/service-accounts/{id}/keys` | admin (person) | Issue: `{ name, scopes: [...], expires_in_days? }` (1–3650; omitted = never). Returns the key's metadata plus **`key`, the full key, returned only this once**. `400` for an unknown or empty scope list, `409` for a disabled account. |
| DELETE | `/service-accounts/{id}/keys/{key_id}` | admin (person) | Revoke; the key fails (`401`) on its next request. Revoking again returns the key unchanged. |

"(person)": these routes refuse API keys (`403`
`this action needs a signed-in person, not an API key`), even an admin
account's key with every scope, so a key can never mint or extend keys. The
same holds for data keys (`/crypto-keys/**`), destination credentials
(`/secrets/**`, reads included) and the two dependency actions that record
a person's judgement (`POST /dependencies/completions/{id}/reopen`,
`POST /dependencies/claims/{id}/acknowledge`). Another
organization's accounts and keys are `404`. Every create, update,
disable/enable, issue and revoke is recorded in Activity (`service_account`
/ `api_key` entries naming the key by prefix); the key itself is never
recorded.

**Scopes.** A key needs the scope of the route it calls, on top of the
account's role; a missing scope is `403` with
`this API key lacks the <scope> scope`. A write scope includes its read
scope; `schedules:trigger` includes `schedules:read`; `*` is every scope.
Routes not listed need `*`, except the person-only routes above, which no
key can call.

| Scope | Routes |
| ----- | ------ |
| `templates:read` / `templates:write` | `/rule-templates/**`, `/templates/match`, fixtures |
| `python:read` / `python:write` | `/python-modules/**` |
| `dry_run` | `POST /dry-run` |
| `files:write` | `POST /files`, `POST /files/sample` |
| `preflight:read` / `preflight:write` | `/preflight/**` |
| `jobs:read` / `jobs:write` | `/jobs/**` (including reconciliations), `GET /destinations/capacity`, `GET /business-keys/**` (read) |
| `exceptions:read` / `exceptions:write` | `/exceptions/**` |
| `batches:read` / `batches:write` | `/batches/**`, `/plans/**`, `/plan-runs/**`, `GET /dependencies/**` (read) |
| `schedules:read` / `schedules:trigger` / `schedules:write` | `/schedules/**` (`trigger`, `pause`, `resume` need `schedules:trigger`) |
| `mapping_suggestions` | `POST /mapping-suggestions` |
| `reports:read` | `GET` of `/reports/**`, `/activity/**`, `/notifications/**`, `/notification-events`, `/notification-deliveries`, `/campaigns/**` |
| none | `GET /auth/me`, `/healthz`, `/readyz`, `/openapi.json` |
| person only (no key) | `/service-accounts/**` (except `GET /service-accounts/scopes`), `/crypto-keys/**`, `/secrets/**`, `POST /dependencies/**` |

Job and schedule `priority` (BL-007) is a field of `POST /jobs`,
`POST /jobs/{id}/rerun` (`jobs:write`), `POST /schedules` and
`PUT /schedules/{id}` (`schedules:write`); it needs no scope of its own. Connector
`priority`/`priority_rules` are part of `/connectors` (`*`).

**Live jobs from API keys.** `POST /jobs` and `POST /jobs/{id}/rerun` with
`execution_mode` `standard` (a live run) from an API key are `403` unless
a person approved the template version: published it or made it the active
version (a `rule_template publish` or `activate` Activity entry by a person
account), or activated a release that carried it.
`test` executions are not affected, and neither are people.

## Rule templates

| Method | Path                              | Role         | Purpose                                  |
| ------ | --------------------------------- | ------------ | ---------------------------------------- |
| GET    | `/rule-templates`                 | viewer+      | List templates, one row per `template_key` (latest version). Filters: `?published=true` (the **active** version per key, DEF-016 — what new uploads use), `?template_key=...` (all versions of one key). |
| POST   | `/rule-templates`                 | editor       | Create a new template (draft).           |
| GET    | `/rule-templates/{id}`            | viewer+      | Fetch one.                               |
| POST   | `/rule-templates/{id}/publish`    | editor       | Publish version `N` — only published templates can be used in jobs/schedules. |
| DELETE | `/rule-templates/{id}`            | admin        | Soft-delete (publishes are archived).    |

### Versions and the active version (DEF-016)

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| GET  | `/rule-templates/{id}/versions` | viewer+ | Every version of the template `{id}` belongs to, newest first. |
| POST | `/rule-templates/{id}/versions` | editor | Save a new draft version (body `{name, schema_json}`). |
| POST | `/rule-templates/{id}/activate` | editor, admin | Make published version `{id}` the active version. Body `{ "reason": "…" }` (required, shown in Activity). `409` for a draft or for the version that is already active. Returns `{ "active": {…} }`. |
| GET  | `/rule-templates/{id}/jobs` | viewer+ | Jobs that ran version `{id}` (`?scope=version`, default) or any version of the template (`?scope=template`), newest first, with their file. `?page`, `?page_size` (≤ 100). Returns `{items, total, page, page_size}`; each item `{id, rule_template_id, rule_template_version, status, execution_mode, source_ref, filename, records, created_at, finished_at, campaign_id}`. |
| GET  | `/rule-templates/{id}/activity` | viewer+ | The template's Activity across all its versions (see [Activity](#activity-audit-trail-def-015)). |

`GET /rule-templates/{id}/versions` returns:

```json
{
  "template_key": "rt_guest",
  "name": "CRS Guest Migration",
  "active": { "rule_template_id": 41, "version": 1, "activated_at": "…",
              "activated_by": 2, "activated_by_name": "dana@example.com",
              "reason": "v2 sends codes CRS rejects" },
  "items": [
    { "id": 42, "org_id": 1, "template_key": "rt_guest", "version": 2, "name": "CRS Guest Migration",
      "published": true, "active": false,
      "created_by": "dana@example.com", "created_by_id": 2,
      "created_at": "…", "published_at": "…",
      "summary": "1 mapping change, speed changed",
      "changes": [ { "what": "last_name → profile.lastName", "before": "no transformation", "after": "Upper case" },
                   { "what": "Speed", "before": "one record at a time", "after": "16 records in parallel" } ],
      "jobs_count": 3 }
  ]
}
```

`changes` compares each version with the one before it (for v1: what it
contains). It covers mappings added, removed or changed, each field's
transformation steps (`$steps` on a mapping value, read generically, and
`preprocess` steps per field), destination method/URL, sign-in **type** and
delivery mode (never secret names or values), calls added or removed, speed,
concurrency and retries.

**What follows the active version.** Every template has one active version
(organization + `template_key`). New uploads (the web picks the template from
`?published=true`), schedules with `follow_active_version` (the default, also
for existing schedules), plan steps that name a default template, package
stages that do not pin a version, and release export use it. A job keeps the
version it was created with. A schedule keeps the version it was created with
only when `schedules.follow_active_version` is false. Publishing a version
**newer** than the active one makes it active; activating an older one is a
rollback until a newer version is published or another is activated.
Release activation makes the release's version active. Server code resolves
it with `template_versions::active_for_key` / `active_for_template`; the
orchestrator with `activities.ActiveFirstOrderSQL`.

Request body validates against `packages/rule-schema/schema/rule-template.schema.json`.
The `destination.url`, `destination.pathParams`, `destination.queryParams`,
and `destination.headers` fields support per-row templating — see
[`docs/url-templating.md`](./url-templating.md).

A body value may be a **field pipeline** (DEF-006): the input plus ordered
`$steps`, each a built-in, inline Python or a Python library function:

```json
"contact": {"phone": {"$from": "phone", "$steps": [
  {"fn": "builtin.trim"},
  {"fn": "python", "code": "result = value.replace('-', '')"},
  {"lib": {"module": "hotel_helpers", "version": "1.2.0", "function": "normalize_phone"},
   "args": {"default_country": "PT"}}
]}},
"displayName": {"$from": ["first_name", "last_name"], "$steps": [{"fn": "builtin.join", "args": {"separator": " "}}]}
```

`$from` names one field or lists several (the value is then a list);
`$fromResponse` + `path` reads an earlier step's response. A step has
exactly one of `fn` (`python`, which requires `code`, or `builtin.<name>`)
or `lib`. Saving does not check that `lib.version` exists in the
organization's Python library; a missing version makes the step fail as
"not available" in previews and jobs. Up to 20 steps per field.

## Python library

Plug-and-play transformation functions shared by an organization's
templates. A module is the text of a `.py` file; each upload stores a new
**immutable** version. Every top-level `def f(value, row, **settings)`
(public, two or more positional parameters) becomes a step; parameters after
`value` and `row` become its settings, with their defaults. Allowed imports:
`re`, `datetime`, `math`, `decimal`, `json`, `string`; no classes,
decorators, `global`, names starting with `_`, or `eval`/`open`/… (the same
sandbox as `$py`).

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| POST | `/python-modules` | admin, editor | Upload `{name, source, version?, filename?, description?}`. The transform worker inspects the source (syntax, sandbox rules, import allowlist); the API's own checks run when the worker cannot be reached and `warnings` says so. `201` with the version; `200` with `unchanged: true` when the same code already exists; `409` when the named version exists with different code; `422` with `error.details.errors` listing every problem. Without `version` the next number is used (`1` → `2`, `1.2` → `1.3`, `1.2.7` → `1.3.0`). |
| GET | `/python-modules?q=&limit=&offset=` | viewer+ | Modules with their latest version's functions (`[{name, params: [{name, default}], doc}]`), `version_count`, `used_by_count` and `used_by` (latest and published template versions that pin a version). `q` matches module and function names. |
| GET | `/python-modules/{name}` | viewer+ | All versions (newest first) with functions, imports, who uploaded and the release that brought it, and `used_by`. |
| GET | `/python-modules/{name}/versions/{version}` | viewer+ | One version with its `source` and `sha256`. |

Templates pin a version in each `lib` step. Release bundles carry every
module version a selected template uses in `content.pythonModules`
(`{name, version, source, sha256}`); import refuses a bundle whose version
exists locally with different code, and activation restores missing
versions. The orchestrator's `LoadPythonModulesWorkflow` serves module
sources to the transform worker, scoped by organization (previews) or job.

## Jobs

| Method | Path                                       | Role     | Purpose |
| ------ | ------------------------------------------ | -------- | ------- |
| GET    | `/jobs`                                    | viewer+  | List, newest first. Filters: `status` (one status, `running` = pending + running, or `all`), `campaign_id`, `template_id` (id or template key; `template` is an alias), `q` (template name, source file name, or `#id`). `page` and `page_size` (≤ 200) page by offset and return `total`, `page`, `page_size` and `counts` per status (plus `all`, `running`, `active`) under the same filters, for the status chips; without `page`, `limit`/`cursor` paging is unchanged. Each item includes `template_name`, `template_key`, `expected_rows`, `batch_id`, `campaign_id`, `campaign_name`, `environment`, `execution_mode` and a `source` summary (filename, package vs stage file, size, etag). |
| POST   | `/jobs`                                    | operator | Start a job. Body: `{ rule_template_id, source_ref, campaign_id?, execution_mode?, limit_records?, priority? }`. `priority` is the intake band, `"P0"`/`"P1"`/`"P2"` or `0`–`2` (default P1, `400` otherwise; see [Intake priority](#intake-priority-and-the-admission-queue-bl-007)). Without `campaign_id` the job is recorded in the organization's default campaign; another organization's campaign is `400`. `execution_mode` is `standard` (default) or `test`, is fixed at submission and is returned on every job. `limit_records` (1–10,000, uploaded files only) runs the first N records: the API stores them as their own source (`<name> (first N).<ext>`, same format) so the job, its results and retries read exactly those records. |
| GET    | `/jobs/{id}`                               | viewer+  | Fetch + counters + `source` summary, `batch_id`, campaign, environment, `execution_mode`, the intake fields (`priority`, `priority_source`, `priority_reason`, `queue_state`, `queued_at`, `admitted_at`; while queued also `queue_position` and `queue`) and `progress` (throughput, ETA, SLA, stall; see below). |
| POST   | `/jobs/{id}/pause`                         | operator | Signal Temporal to pause. |
| POST   | `/jobs/{id}/resume`                        | operator | Resume a paused job. |
| POST   | `/jobs/{id}/cancel`                        | operator | Cancel; rows in-flight finish. |
| GET    | `/jobs/{id}/rows`                          | viewer+  | Paginated; `?status=` (a row status, `in_flight` = pending + running, or `all`) `&cursor=...` by row index. With `page`/`page_size` (≤ 200), `q` (row number, or text in the record or its error) or `sort=recent` (latest outcome first) the response is a page: `items`, `total`, `page`, `page_size`, `counts` by status (`all`, `succeeded`, `failed`, `unresolved`, `blocked`, `in_flight`, `skipped`) and `counts_exact` (false above 200,000 rows, when the counts come from the job's running totals). Includes `payload_json`, `response_json`, `last_error` (single-call request/response). |
| GET    | `/jobs/{id}/rows/{row_index}/steps`        | viewer+  | Per-step trail for multi-step templates: request/response JSON, HTTP status, error. |
| POST   | `/jobs/{id}/rows/{row_index}/retry`        | operator | Retry a single row. Body `{ "from_start": true }` re-runs succeeded steps too. |
| POST   | `/jobs/{id}/retry-failed`                  | operator | Enqueue retries for all failed and blocked rows (a blocked row sent nothing and looks its parent up again, R10). `unresolved` rows are excluded. |
| GET    | `/jobs/{id}/results`                       | viewer+  | Download results CSV (`?failed=true` for failed rows only). Prefers the MinIO object written at finalize; falls back to a live DB export of ops columns. |
| GET    | `/jobs/{id}/stream`                        | viewer+  | SSE: live counters + row events. |
| GET    | `/jobs/{id}/progress`                      | viewer+  | The job page's live view (DEF-008): everything a `/jobs/running` item has plus `series` (records per second between consecutive progress samples over `window_seconds`) and `capacity` (the destinations this job writes to, with every running job's share; see `/destinations/capacity`). |
| GET    | `/jobs/{id}/timeline`                      | viewer+  | The job's timeline in words, newest first, paged (`page`, `page_size` ≤ 200): audit records of the job and its rows, lifecycle events, notifications and reconciliation runs. Each item: `at`, `source` (`audit`, `event`, `reconciliation`, `job`), `action`, `actor`, `text`. |
| GET    | `/jobs/running`                            | viewer+  | Every pending, running or paused job of the organization (DEF-011), newest first, with live figures: `expected` (total records, null until known) and `expected_basis`, `processed`, `failed`, `unresolved`, `done`, `read`, `in_flight`, `remaining`, `rate_rps` (records reaching an outcome per second over the last minute), `throughput` (BL-008), `eta_seconds` with `eta_status` (`available` = the BL-008 ETA; `estimated` = a projection from the current rate while BL-008 is still measuring; else `uncertain`/`unavailable` with `eta_reason`), `completes_at`, `elapsed_seconds`, `file`, `destination` (quota key or URL host) and `destinations` (each with `limit_rps`, `declared_limit`, `calls_per_record`), `mode` (`rows`, `max_parallel_rows`, `chunks` when the run reports them), `counts_source` and the intake fields. Also `combined_rps` and `sample_seconds`. Jobs waiting in the admission queue are not in `items` but in `queue.items`, in start order, each with `queue_position` and `queue_wait_seconds`; `queue` also carries the settings (see [Intake priority](#intake-priority-and-the-admission-queue-bl-007)). Counts come from `jobs.totals_json`; without the engine's per-row totals trigger (migration 0027) an active job's counts are taken from its `job_rows` (`counts_source: "job_rows"`) so they move per row. |
| GET    | `/destinations/capacity`                   | viewer+  | Per destination (quota key, else URL host) written to by a running job: `limit_rps` (the template's `destination.quota.requestsPerSecond`, the lowest when several share a key; `declared_limit` false when it is the orchestrator default `DESTINATION_QUOTA_DEFAULT_RPS`, 50), `used_rps`, `used_pct` and `jobs` (`job_id`, `name`, `rps`, counting one call per step per record). |
| GET    | `/jobs/{id}/rows/{row_index}/inputs`       | viewer+  | Input revisions of a row (revision 0 is the record as read), whether it can be corrected and why not. |
| POST   | `/jobs/{id}/rows/{row_index}/inputs`       | operator | Test executions only: save a correction as a new revision. |
| POST   | `/jobs/{id}/rows/{row_index}/preview`      | operator | Test executions only: payloads a retry would send. |
| POST   | `/jobs/{id}/rows/{row_index}/inputs/{revision}/retry` | operator | Test executions only: retry just this row from a revision. |
| GET    | `/jobs/{id}/rows/{row_index}/attempts`     | viewer+  | Correction retries (with the evidence each replaced) and operation-ledger sends for the row. |
| POST   | `/jobs/{id}/rerun`                         | operator | **Run again** (DEF-016): a new job on the same `source_ref` (no re-upload), in the same campaign. Body `{ "rule_template_id"?: <a published version of the same template; default the job's own>, "execution_mode"?: "test" \| "standard", "priority"?: "P0" \| "P1" \| "P2" }`. Without `priority` the new job takes the original's band (`priority_source: "rerun"`); either way it is the new job's own, and neither band changes later. Returns `{ "job": <job>, "rerun_of": <id>, "warning": "Records already sent by job #N will be sent again…" }`: idempotency keys are per job, so the destination sees duplicates unless it de-duplicates itself. Recorded in Activity as `job rerun` on the new job, linked from the original job's Activity. `400` for another template's version, a draft, or a source that can no longer be resolved. |
| GET    | `/jobs/{id}/activity`                      | viewer+  | The job's Activity, including its records' corrections and exceptions and its re-runs. |

Rows in `GET /jobs/{id}/rows` carry `input_revision` (`null` = the record as
read).

### Intake priority and the admission queue (BL-007)

Fields on every job (`GET /jobs`, `GET /jobs/{id}`, `POST /jobs`,
`/jobs/running`, `/jobs/{id}/progress`):

| Field | Meaning |
|---|---|
| `priority` | `"P0"`, `"P1"` or `"P2"`; fixed when the job is recorded (the database refuses changes). |
| `priority_source` | `schedule`, `connector`, `pattern` (connector filename rule), `metadata` (object metadata or tag), `package` (stage job of a package), `request` (`POST /jobs` or Run again), `rerun` (kept from the original) or `default`. |
| `priority_reason` | Why, in words, e.g. `filename a.vip.csv matches the connector rule "*.vip.csv" (P0)`. |
| `queue_state` | `queued` while waiting for a running-job slot, `admitted` once given one, `null` when the job never went through the gate (no cap, or started before the upgrade). |
| `queued_at`, `admitted_at` | When it joined the queue and when it was admitted. |
| `queued` | Live views only: waiting now (`queue_state` = `queued` and not finished). |
| `queue_wait_seconds` | Live views only: time in the queue so far, or until admission. |
| `queue_position` | While queued (`/jobs/{id}`, `/jobs/{id}/progress`, `/jobs/running` → `queue.items`): 1 = starts next, in queue order (band, then arrival). It counts every organization's queued jobs, because the installation's slots are shared; nothing else about them is returned. The fair-share exception can start a lower-band job first. |

`queue` (on `/jobs/running`, and on a queued job's `/jobs/{id}` and
`/jobs/{id}/progress`): `max_running` and `fair_share_every` as the
orchestrator last reported them (`ADMISSION_MAX_RUNNING`,
`ADMISSION_FAIR_SHARE_EVERY`), `capped` (`max_running` > 0),
`reported_at`, `total_queued` (installation-wide) and, on `/jobs/running`
only, `items`. The rule itself is in
[scheduling](scheduling.md#admission).

Packages return `priority`, `priority_source` and `priority_reason` too
(`GET /batches`, `GET /batches/{id}`), and `POST /batches` takes an optional
`priority` (default P1). A package's stage jobs take its band
(`priority_source: "package"`). Packages recorded before bands existed are
P1 with a `null` source.

### Correcting a failed row in a test execution (UX-04)

Only failed or unresolved rows of a job submitted with
`execution_mode: "test"` can be corrected. Every write below returns `403`
with a reason for any other execution, `404` for another organization's job,
and `409` for a row that did not fail or whose record was not retained.

**Save a correction** — `POST /jobs/{id}/rows/{row}/inputs`

```json
{ "base_revision": 0, "values": { "city": "Oslo" }, "note": "city was blank" }
```

`base_revision` must be the latest revision (`409` otherwise). Only existing
columns can be edited; a non-empty value keeps the JSON kind of the value it
replaces (text stays text); fields declared in the template's
`source.schema` are type-checked; at least one value must change. Invalid
input returns `422` with `error.details.fields: [{field, message}]` and
stores nothing. `201` returns `{revision, preview}`. The original record is
stored as revision 0 before the first correction; revisions are never
updated. Each save is audited (`job_row` / `correct_input`) with the old
and new values, the user and the time.

**Preview** — `POST /jobs/{id}/rows/{row}/preview`

Body `{revision?}` previews a stored revision (default: the latest), or
`{values, base_revision?}` previews unsaved values; `mode` is `resume`
(default) or `restart`. The payload, URL and headers of each step are
rendered with the template version the job is bound to. Response:
`{valid, field_errors, plan: {steps: [{step_name, action, url, payload,
errors, notes, affected_by}], reuse_steps, resume_allowed,
resume_blocked_reason, errors}, recovery: {required, reason, in_flight},
dispatchable}`. Step `action` is `reuse` (earlier result kept, not sent),
`send`, `resend` (restart) or `blocked` (succeeded earlier, but the
correction changes what it sends). Values from the response of a step this
retry sends, and `$py` expressions, are shown as placeholders and resolved
at dispatch.

**Retry** — `POST /jobs/{id}/rows/{row}/inputs/{revision}/retry`

```json
{ "request_id": "3f2b9c1e-…", "mode": "resume", "recovery_decision": "not_applied" }
```

- `request_id` (1–128 of `[A-Za-z0-9._:-]`) is the idempotency key. A
  repeated submission returns `200 {retry, duplicate: true}` and dispatches
  nothing new; if the first start was never confirmed it is started again
  with the same input and decision generation, so the operation ledger
  applies the decision at most once. Reusing an id for a different
  revision/mode/decision is `409`.
- `mode`: `resume` keeps earlier succeeded steps only when the correction
  cannot change what they sent (see ADR 0003, amendment 2026-10-22);
  otherwise `409` naming the affected steps, and `restart` must be chosen
  to send every step again.
- `recovery_decision: "not_applied"` is required (`409` without it) when the
  row is unresolved or any of its operations has an unknown outcome, and
  refused (`400`) otherwise. A call still holding its lease is `409`.
- A plan with render errors (e.g. a cleared path parameter) is `422` and is
  not dispatched. The job must be finished (`409` while pending, running or
  paused), and retries of one job share the workflow ID `{workflow}-retry`
  (`409` while another runs; the request is recorded `not_started`).
- `202 {retry, duplicate: false, plan}`. The retry is listed by
  `GET …/attempts` immediately as `queued` with `prior_evidence` (the row
  and step outcome it replaces) and becomes `succeeded`, `failed` or
  `unresolved` when the worker records the row outcome. Audited as
  `job_row` / `correction_retry`.

## Activity (audit trail, DEF-015)

Every change is recorded in `audit_log`: who (the actor's name, email and
role **as they were at the time**, so the trail survives a user being
deleted), when, the item (`entity`, `entity_id`), the `action`, a readable
`summary` and `changes` (`[{what, before, after}]`), and the client IP
(first `X-Forwarded-For` hop, else `X-Real-IP`, else the peer address).

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| GET | `/activity` | admin | The organization's trail, newest first. Filters: `actor` (a user id, or text matched against name/email), `entity` (one or comma-separated), `entity_id`, `action` (one or comma-separated), `from` / `to` (RFC 3339 or `YYYY-MM-DD`; a `to` date includes that whole day), `q` (summary, item id, action, actor, after-JSON), `campaign_id` (the campaign and the jobs and records in it), `page` (1-based), `page_size` (default 25, max 200). |
| GET | `/activity/export.csv` | admin | Same filters, streamed as CSV (`id,time,actor,actor_email,actor_role,entity,entity_id,action,summary,changes,ip,seq,hash`). |
| GET | `/activity/actors` | admin | People in the trail, for the Who filter: `{items: [{actor, name, email, entries}]}`. |
| GET | `/activity/verify` | admin | Re-checks the hash chain: `{ok, checked, first_seq, last_seq, head_hash, problems: []}`. |
| GET | `/jobs/{id}/activity`, `/rule-templates/{id}/activity`, `/releases/{id}/activity` | anyone who can see the item | One item's trail, same paging and filters. |

```json
{
  "items": [
    { "id": 24186, "ts": "2026-10-30T14:58:07Z",
      "actor": { "id": 3, "name": "dana", "email": "dana@example.com", "role": "editor", "kind": "user" },
      "entity": "rule_template", "entity_id": "42", "action": "publish",
      "summary": "Published CRS Guest Migration v3 — 2 mapping changes, speed changed since v2; now the active version",
      "changes": [ { "what": "last_name → profile.lastName", "before": "no transformation", "after": "Upper case" } ],
      "ip": "10.0.4.33", "seq": 812, "hash": "…" }
  ],
  "total": 2418, "page": 1, "page_size": 25, "retention_days": 2555
}
```

`actor.kind` is `user`, `system` (the platform itself), `cli`
(`migration-admin`) or `anonymous` (a failed sign-in).

**What is recorded** — in addition to the changes listed under each API:
job start, pause, resume (with the status change), cancel, retries and
**Run again**; template create, new version and publish (with the readable
diff against the previous version) and **active-version changes** (with the
reason); sign-ins and failed sign-ins (`auth login` / `auth login_failed`:
the email attempted and why, never the password; a failed sign-in for an
email with no account is recorded only when the installation has one
organization); file uploads (`source upload`: name, size, sha256); users
created or changed with `migration-admin create-user` (`user create` /
`user update`, never the password).

**Append-only and tamper-evident.** Database triggers reject `UPDATE`,
`DELETE` and `TRUNCATE` on `audit_log`. Each organization's entries form a
hash chain: `seq` is the position, `prev_hash` the previous entry's hash,
`hash` = sha256 of the canonical entry (`audit_log_canonical`); the chain
head is kept in `audit_chain_heads`. `GET /activity/verify` or
`migration-admin audit-verify --org <id>` re-checks every hash, link and
sequence number and the head; record `head_hash` elsewhere to also detect a
rewrite of the whole chain.

**Retention.** `AUDIT_RETENTION_DAYS` (default 2555 = 7 years). Nothing is
removed automatically. `migration-admin audit-prune --org <id> [--days n]`
is the retention job: it removes the oldest entries past the retention
period as a prefix of the chain, in one transaction, and records an
`audit_log prune` entry (who ran it, how many, the hash the remaining chain
is anchored to). The append-only trigger also stops an organization that
has activity from being deleted (its entries would cascade); that is
deliberate.

## Reconciliation and evidence (R11, ADR 0006)

A reconciliation run compares every admitted source row of a finished job with
what the destination is observed to hold. Each row gets exactly one verdict per
run (`matched`, `missing`, `mismatched`, `unverifiable`) and a basis
(`receipt`: the recorded response, not read back; `readback`: the template's
read-only verification call; `outcome`: the row's recorded outcome alone).
Retries never add records. Rows that report the same destination id are
`mismatched`. A run is `clean` only when every row matched and the source was
read in full; unresolved rows prevent a clean sign-off.

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| POST | `/jobs/{id}/reconciliations` | operator, editor, admin | Start a run. Body `{ "verify": false }` (receipts only) or `{ "verify": true }` (read-back; needs `reconciliation.verify` in the template version the job ran, else `400`). `409` while the job is pending/running/paused or another run of the job is running. `202 { run_id, revision, mode, outcome_revision, workflow_id }`. Audited (`job` / `reconcile`). |
| GET | `/jobs/{id}/reconciliations` | viewer+ | Runs, newest first, each with `freshness` (`current`, `outdated`, `superseded`) and `current`. Also `current_revision`, `outcome_revision`, `verify_available`, `identity_step`. |
| GET | `/jobs/{id}/reconciliations/{revision}` | viewer+ | One run: `status` (`pending`, `running`, `completed`, `stale`, `failed`), `verdict` (`clean`, `discrepancies`), `counts_json`, `config_json`, `evidence_sha256`. |
| GET | `/jobs/{id}/reconciliations/{revision}/rows` | viewer+ | Per-row results; `?verdict=`, `?cursor=` (last `row_index`), `?limit=` (≤ 1000). |
| GET | `/jobs/{id}/reconciliations/{revision}/evidence` | viewer+ | Evidence for that revision. `?format=json` (default: bundle) or `csv` (rows only). Header `X-Evidence-Current: false` when it no longer describes the job. |
| GET | `/jobs/{id}/evidence` | viewer+ | Evidence of the job's **current** reconciliation. `409` when there is none, or when row outcomes changed since it ran (the revision fence). |

**Revision fence.** A run records the job's `outcome_revision` (bumped by
every row-outcome write) when it is requested. It publishes itself as
`jobs.reconciliation_revision` only if that revision is unchanged when it
finishes and no newer revision is published; otherwise it is `stale`.
`/jobs/{id}/evidence` serves only a published run whose outcome revision is
still current.

**Evidence.** The CSV has columns `row_index, row_status, verdict, basis,
destination_id, http_status, reason, detail, checked_at`, one line per
admitted row, unresolved cases included. The first generation after a run
completes stores its SHA-256 (`evidence_sha256`, the seal); later downloads
must reproduce it, otherwise `409`. The JSON bundle (`bundle_version: 1`)
holds `job` (status, template version, source inventory, totals),
`reconciliation` (revision, mode, counts, frozen config, freshness), `rows`,
`discrepancy_rows`, `resolutions` (exception-queue decisions as of
generation) and `integrity` (`rows_csv_sha256`, `sealed_sha256`,
`resolutions_sha256`). These are checksums, not a cryptographic signature.
Response headers: `X-Reconciliation-Revision`, `X-Evidence-SHA256`,
`X-Evidence-Current`.

## Exception queue (R12, ADR 0006)

An exception is a `failed`, `unresolved` or `blocked` row (R10: a record whose
`$lookup` parent is absent, failed or unresolved; its `last_error` names the
parent and why), or a `missing`, `mismatched`
or `unverifiable` row in the job's current reconciliation. A row appears once,
under its row status when it failed or is unresolved. Resolving records a
decision; it never retries the row, confirms an unknown outcome, or calls the
destination. A resolution applies to the evidence it was made against: a
later attempt on the row, or a different kind of exception, reopens it.

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| GET | `/exceptions` | viewer+ | Across the organization's jobs. Filters: `kind`, `state` (`open` default, `resolved`, `all`), `job_id`, `assignee` (`me`, `unassigned`, user id), `limit` (≤ 500), `cursor` (`job_id:row_index`). Returns `items`, `next_cursor`, `counts.{open,resolved}.{kind}`. With `group` (a key from `/exceptions/groups`) or `page`, the list is one page by offset instead: `scope` (`open` default, `mine`, `resolved`, `all`), `job_id`, `page`, `page_size` (≤ 200) → `items`, `total`, `page`, `page_size`, newest job first. |
| GET | `/exceptions/groups` | viewer+ | Exceptions grouped by cause (DEF-010): the exception kind plus the normalised error (SQL `exception_cause`: the HTTP status when the error names one, and the destination's message with quoted values, identifiers, e-mail addresses and numbers replaced, so one cause covers many records). `scope` (`open` default, `mine`, `resolved`, `all`), `job_id`. Each item: `key`, `kind`, `cause`, `title`, `http_status`, `count`, `job_count`, `jobs` (up to 10 newest: `id`, `name`, `template_id`), `latest_at`, `suggested_fix`, `primary_action` (`retry`, `open_template`, `open_job`, `resolve`), `retryable` (failed rows only). Plus `counts.{open,mine,resolved}`. Largest first, ≤ 500 groups. |
| POST | `/exceptions/bulk` | operator, editor, admin | One action on a cause or a selection: `{ action: "retry" \| "assign" \| "resolve", group?, scope?, items?: [{ job_id, row_index, version? }], assignee_id?, reason? }` (`group` or `items`, ≤ 50,000 records). Same rules as the single-row calls: an `items` `version` that is no longer current is reported under `conflicts`; `resolve` needs a reason; already resolved rows are skipped. `retry` covers `failed` and `blocked` rows (`unresolved` rows are skipped: whether the call was applied needs a per-row decision) and skips jobs still pending, running or paused; a job whose failed rows are all selected gets one `RetryFailedRowsWorkflow`, any other selection is queued (`row_retry_queue`, migration 0022) and sent one row per job at a time through `RetryRowWorkflow` by the API's retry drainer, skipping rows that changed after they were queued. Returns `request_id`, `requested`, `applied`, `started_jobs`, `queued`, `skipped_total`, `skipped` (first 200 with reasons), `conflicts`. Audited per job (`job` / `exceptions_bulk_<action>`, listing the rows). |
| GET | `/exceptions/{job_id}/{row_index}` | viewer+ | One exception; `409` when the row has none. |
| GET | `/exceptions/assignees` | viewer+ | Active admins, editors and operators of the organization. |
| POST | `/exceptions/{job_id}/{row_index}/assign` | operator, editor, admin | `{ "assignee_id": 12 \| null, "version": 3 }`. |
| POST | `/exceptions/{job_id}/{row_index}/resolve` | operator, editor, admin | `{ "reason": "...", "version": 3 }`. Reason required (≤ 2000 chars). `409` if already resolved or if `version` is not the current one (another operator acted first). |
| POST | `/exceptions/{job_id}/{row_index}/reopen` | operator, editor, admin | `{ "reason": "...", "version": 4 }`; only a resolved exception. |

Each action is written to `audit_log` (`entity = job_row_exception`) in the
same transaction, with the previous state as `before_json`.

Blocked records group by their parent's cause (the parent's error is part of
the reason) under the title *Waiting for a parent record*, with
`primary_action: "retry"` and `retryable: true`.

## Business keys (R10, ADR 0009)

The business-key map links `(entity, source business key)` to the confirmed
destination record, per organization and campaign. The orchestrator writes
it: a `confirmed` entry only from the operation ledger's receipt transaction,
`pending` while the identity call is in flight, and `failed`, `unresolved`
or `blocked` claims with their reason. These endpoints are read-only.

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| GET | `/business-keys` | viewer+ | Entries of one campaign: `campaign_id` (default: the organization's default campaign; another organization's campaign is `404`), `entity`, `key` (exact; composite keys joined with `\|`), `state` (`pending`, `confirmed`, `failed`, `unresolved`, `blocked`; else `400`), `limit` (≤ 500), `cursor` (last `business_key`, with `entity`). Each item: `entity`, `business_key`, `state`, `destination_id`, `reason`, `job_id`, `row_index`, `step_name`, `environment`, `confirmed_at`, `updated_at`. Returns `campaign_id`, `items`, `next_cursor`. |
| GET | `/business-keys/entities` | viewer+ | Per entity of the campaign: `total`, `confirmed`, `pending`, `failed`, `unresolved`, `blocked`, `updated_at` (the designer offers these names for `$lookup`). |

Templates declare `identity` (`entity`, `key`, `step?`, `idPath?`,
`onDuplicate?`) and read parents with `{"$lookup": {entity, key, field?,
path?, optional?}}`; `POST /rule-templates` and new versions are refused with
`422` when the identity names no real step, has no id path (its own or
`reconciliation.idPath`), or a `$lookup`/key is malformed (keys come from
source fields and literals only). See [url-templating.md](url-templating.md).

Row status `blocked` appears in `/jobs/{id}/rows` (filter and counts),
`totals_json.blocked`, the results export of failed rows, and the job
verdict: a job with blocked rows is `failed` until they are retried.
Reconciliation adds basis `relationship`: a record whose parent link no
longer matches the confirmed parent is `mismatched`; a `first_wins`
duplicate that was skipped is `matched`.

### `source_ref`

A JSON object that *names* a source owned by the caller's organization
(ADR 0001). Exactly three shapes are accepted:

```json
{ "source_id": 17 }
{ "type": "minio", "bucket": "migration", "key": "uploads/1/ab/ab…", "filename": "orders.csv" }
{ "type": "connector", "connector_id": 3, "extra": { "soql": "SELECT Id FROM Account" } }
```

- The first two come from `POST /files`; the object must be registered to
  your organization.
- `extra` may only set `soql`, `cursorField` and `cursor`. Endpoints and
  credentials always come from the stored connector.
- `path`, `url`, inline `secret`, JSON strings and unknown types are refused
  with `400` before any job row is written. Another organization's source is
  indistinguishable from a missing one.

The stored and dispatched reference is canonical:
`{type, source_id, bucket, key, filename, size, sha256, etag}`. The worker
re-checks ownership and the object's ETag/size before reading; a changed
object fails the job with `SourceChanged` instead of reading different bytes.

## Campaigns and installation (P1)

Every job, package (`batch`), plan, plan run and plan intake records the
campaign it was submitted to and the installation environment it ran in
(ADR 0007). Dependency completion between plan steps is scoped to campaign +
environment + dependency version.

| Method | Path               | Role     | Notes |
| ------ | ------------------ | -------- | ----- |
| GET    | `/installation`    | viewer+  | `{ installation_id, environment, configured_at }`. `environment` ∈ `development`, `uat`, `production`, set by the `INSTALLATION_ENVIRONMENT` env var and recorded at first start; a later mismatch stops the API. Not settable through the API. |
| GET    | `/campaigns`       | viewer+  | The organization's campaigns (the default campaign first, created on first use) with `jobs`, `batches`, `plans` counts. |
| POST   | `/campaigns`       | operator, editor, admin | `{ name, campaign_key?, description? }`. The key defaults to a slug of the name (`^[a-z0-9][a-z0-9._-]{0,63}$`); `default` is reserved; a duplicate key is `409`. |
| GET    | `/campaigns/{id}`  | viewer+  | One campaign; another organization's is `404`. |

Campaign and environment are immutable once recorded. Executions recorded
before campaigns existed belong to the default campaign; scheduled and
watched executions currently record the default campaign.

## Packages (batches)

| Method | Path              | Role     | Notes |
| ------ | ----------------- | -------- | ----- |
| GET    | `/batches`        | viewer+  | Filters: `status`, `campaign_id`. |
| POST   | `/batches`        | operator | `{ source_ref, connector_id?, campaign_id?, stages? }` for a `.tar.gz`/`.tgz`/`.zip` with a root `manifest.json`. `stages` (`[{ path, template_id }]`, from the Upload dialog) names the files to run and the template for each, in order. When that is exactly what a v1 manifest says, the original archive runs; otherwise the API stores a rewritten `.zip` with a v1 manifest (manifest stage ids, dependencies between kept stages and failure policies preserved; a package without `manifest.json` gets ids from the file names) and runs that. A path not in the package, a duplicate path or an unpublished template is `400`. |
| GET    | `/batches/{id}`   | viewer+  | Batch plus stages. P1 fields: `campaign_id`, `campaign_name`, `environment`, `manifest_version` (1 or 2; `null` before P1 or before admission), `plan_id` (a v2 plan reference), `binding_json` (the pinned form every file runs under: per file `sha256`, `template {key, id, version, digest}`, `requires`, `provides`, `dependsOn`, `onFailure`). Stages add `sha256`, `template_digest`, `requires`, `provides`. P4: `prerequisites[]` — per stage requirement, the evidence it was dispatched on (see [Dependencies](#dependencies-p4-adr-0008)). |

`manifest.json` version 1 is unchanged (stages run in array order without
`dependsOn`, as a DAG with it). Version 2:

```json
{
  "version": 2,
  "packageKey": "wave-1-subscriptions",
  "plan": {"key": "<plan_key>", "version": "1"},
  "files": [
    {"id": "customers", "path": "customers.csv", "sha256": "<hex>",
     "template": {"key": "customers", "version": 1},
     "provides": [{"key": "customers", "version": "1"}]},
    {"id": "subscriptions", "path": "subscriptions.csv", "sha256": "<hex>",
     "template": {"key": "subscriptions", "version": 3, "digest": "<hex>"},
     "requires": [{"key": "customers", "version": "1"}],
     "provides": [{"key": "subscriptions", "version": "1"}],
     "onFailure": "stop"}
  ]
}
```

`plan` is optional; `template.digest` is optional (sha256 of the bound
version's stored definition, provisional until release bundles). Admission
quarantines the archive when: the version is not 1 or 2; a field is unknown
or invalid; ids or paths repeat; a file is missing or its sha256 differs; an
archive entry appears twice; a pinned template version is not published or
its digest differs; two files provide the same key and version; a
requirement matches only another version, its own file, or forms a cycle;
the plan reference is missing, unpublished or in another campaign; a
requirement no file provides forms a loop with the campaign's in-flight
packages or published plans (`cross-package dependency cycle: …`); or the
campaign provides a required key only at other versions (`version mismatch:
…`). Without requires/provides edges files run in array order.

P4: a requirement no file in the package provides is satisfied at dispatch
by a qualified completion of an earlier package or plan run in the same
campaign and environment (ADR 0008). Each stage with `requires` claims its
evidence before its job starts; while unsatisfied it waits (up to one hour
by default) with the reason in the stage's `error_message`, then fails with
that reason.

## Plans

See [PLANS.md](./PLANS.md). P1 additions: `POST /plans` accepts
`campaign_id` (fixed at creation, copied to every revision); `GET /plans`
accepts `?campaign_id=`; plans carry `campaign_id`, `campaign_name`,
`environment`; steps accept `dependency_version` (default `"1"`);
`step_status[].completed` counts only completions in the plan's campaign and
environment at the version this plan version requires, and
`completed_versions` lists every version the step completed at.
`POST /plans/{id}/runs` refuses a `campaign_id` other than the plan's.

P4 additions (ADR 0008):

- Plans carry `completion_policy`: `execution` (default) or `reconciled`
  (a prerequisite also needs a clean published reconciliation). Set on
  `POST /plans` and `PUT /plans/{id}` (drafts); copied by `revise`; frozen
  once published.
- Steps accept `requires: [{key, version}]` — keys another package or plan of
  the campaign provides. A key that names a step of the same plan is `400`
  (use `depends_on`).
- `POST /plans/{id}/publish` is `400` with `cross-package dependency cycle:
  …` when the version's requirements form a loop with other published plans
  or in-flight packages of the campaign.
- A published version's steps and policy cannot change (`409` from the API,
  refused by the database too); revise to create the next version. Runs keep
  the version they were submitted to.
- `GET /plans/{id}` adds `requirements[]` (`step_key`, `key`, `version`,
  `outcome`, `reason`, `completion_id`, `job_id`, resolved now under the
  plan's policy) and `claims[]` (the evidence each run of the plan started
  on, same shape as package `prerequisites`).
- A waiting run counts a completed in-plan prerequisite only while its
  completion evidence qualifies; reopened or contradicted evidence blocks it.

## Dependencies (P4, ADR 0008)

A dependency is a key at a version (`customers@1`) provided by package files
(manifest v2 `provides`) and plan steps (the step key at its
`dependency_version`). Its completions form an index scoped to campaign +
installation environment; requirements resolve against it with the rule in
ADR 0008 (latest qualified completion of a single provider; more than one
provider is ambiguous and refused).

| Method | Path | Role | Notes |
| ------ | ---- | ---- | ----- |
| GET | `/dependencies?campaign_id=` | viewer+ | The campaign graph (default campaign when omitted; another organization's campaign is `400`). `nodes[]`: `id` (`key@version`), `key`, `version`, `status` (`satisfied`, `in_progress`, `waiting`, `blocked`, `not_started`), `outcome` (`selected`, `ambiguous`, `invalidated`, `awaiting_reconciliation`, `version_mismatch`, `missing`; execution policy), `reason`, `selected_completion_id`, `selected_job_id`, `reconciled`, `providers[]`, `completions`, `required_by[]`, `provided_by[]`, `affected`, `in_flight`. `edges[]`: `{from, to, via[]}` — `via` names the package files / plan steps that require `from` and provide `to`. |
| GET | `/dependencies/node?campaign_id=&key=&version=` | viewer+ | History drilldown: `resolution` (execution policy), `reconciled_resolution`, `selected` completion, `completions[]` (provider, job, package/plan run ids, `clean`, `execution_status`, `reconciliation_status`, `reconciliation_run_id`, `evidence_revision`, `qualifies`, `disqualification`, claim counts), `attempts[]` (every package stage and plan run that provides it, any status, newest first, with exact `job_id`, `batch_id`, `batch_stage_id`, `plan_id`, `plan_run_id`, status, reason, totals and `completion_id`), `dependents[]` (stages and runs that require it, with their claim: state, completion, provider job, evidence revision, affected reason, acknowledgement), `planned_dependents[]`, `other_versions[]`, `errors[]`. |
| POST | `/dependencies/completions/{id}/reopen` | operator, editor, admin (person) | `{reason}` (required). The completion stops satisfying requirements; dependents that started on it become `affected`. Audited. `409` when already reopened. Destination data is not changed. |
| POST | `/dependencies/claims/{id}/acknowledge` | operator, editor, admin (person) | `{note}` (required). Records the investigation of an `affected` dependent (`acknowledged`). `409` otherwise. Audited. |

Claim states: `satisfied` (started on evidence that still qualifies),
`affected` (the evidence was withdrawn after it started — investigate),
`acknowledged`, `released` (withdrawn before its job was created; it did not
start). Package `prerequisites[]` and plan `claims[]` items: `id`,
`batch_stage_id` or `plan_run_id`, `dependency_key`, `dependency_version`,
`source` (`package` — same package/plan; `history`), `completion_id`,
`provider_key`, `provider_batch_id`, `provider_plan_run_id`,
`provider_plan_id`, `provider_job_id`, `evidence_revision` (claimed),
`current_evidence_revision`, `completion_policy`, `state`,
`affected_reason`, `claimed_at`, `acknowledged_by`, `acknowledgement`.

## Files

### `POST /files`

Multipart upload. Stores in MinIO under `uploads/<org>/<sha[..2]>/<sha256>`,
registers the object for the caller's organization and returns
`{ source_id, source_ref }`. Client-side proxy at `/api/files` fronts this
for browser uploads.

### `POST /templates/match`

`{ source_ref }` of an uploaded file (viewer+). Reads the start of the file
(1 MiB) and ranks the organization's published templates (latest published
version per template key) by how well their declared source fits it: CSV
header names, JSON keys, or the XML record tag (detected as the element that
repeats under the root) and its fields. Returns `kind: "file"`, `file`
(`name`, `size`, `format`, `fields`, `record_tag`, `error`),
`best_template_id` (null when no compatible template matches a field) and
`candidates` (≤ 12: `template_id`, `name`, `version`, `matched`, `total`,
`compatible`, `score`, `reason`, `missing`, `unused`, and the expected
`rows_per_sec` with `rate_basis` `history` — the template's last five
finished jobs — or `settings` — row mode and destination limit). A template
of another format, or an XML template whose record tag has no records in the
file, is `compatible: false`.

For a `.tar.gz`/`.tgz`/`.zip` package the whole archive is read and the
response is `kind: "package"` with `package.files` (manifest files first, in
manifest order, then data files it does not name; each with its own
`candidates`, `manifest_template_id` and `suggested_template_id`), `manifest`,
`manifest_version`, `manifest_error`, `package_key`, `on_stage_failure` and
`ignored` (entries that are not data files). Powers the Jobs page's "Upload a
file" dialog; `POST /batches` with `stages` runs the choices.

### `POST /files/sample`

Reads the first 8 MiB of a previously uploaded object via an S3 Range request
and returns up to 25 typed columns + 25 preview rows. Powers the Designer's
"Sample input file" button. Pass `source_id`, or `bucket`/`key` of an upload
registered to your organization. Supports CSV, JSON, NDJSON, and XML. See
[`docs/sampling.md`](./sampling.md) for the request/response shape, type
inference rules, and limits.

## Connectors

| Method | Path                     | Role    | Notes |
| ------ | ------------------------ | ------- | ----- |
| GET    | `/connectors`            | viewer+ | Returns config minus secrets. |
| POST   | `/connectors`            | editor  | Secrets encrypted AES-GCM. |
| GET    | `/connectors/{id}`       | viewer+ | One connector, config minus secrets. |
| DELETE | `/connectors/{id}`       | admin   | Deletes the connector (hard delete). |
| POST   | `/connectors/{id}/test`  | operator+ | Test connection. |
| GET    | `/connectors/salesforce/oauth/callback` | — | Placeholder redirect target: logs the callback and returns instructions. There is no interactive OAuth flow; Salesforce uses client credentials stored with the connector. |

There is no update route: to change a connector, create a new one.

Watched connectors (`watched_prefix`, `watched_sftp`) accept intake
priority settings in `config_json` (BL-007): `priority` (one band for
everything picked up) and `priority_rules`
(`[{ "pattern": "*.vip.csv", "priority": "P0" }, …]`, first match wins, at
most 100). Bands are `"P0"`/`"P1"`/`"P2"` or `0`–`2`; a bad band, a
pattern with an unclosed `[` or a trailing `\`, or these keys on another
connector kind are `400`. See
[connectors](connectors.md#intake-priority-bl-007).

## Destination credentials

Credentials that templates name in `destination.auth.secretRef` (for
`oauth2_client`, the client secret). Values are write-only: no endpoint
returns them, and the audit log never stores them. See
[USER_HANDBOOK §9](USER_HANDBOOK.md#9-destinations-auth-retries-idempotency).

| Method | Path | Role | Notes |
| ------ | ---- | ---- | ----- |
| GET    | `/secrets` | admin, editor (person) | List. Optional `limit` (1–200; omitted = all), `offset`, `q` (substring of name or label), `include_revoked` (default `true`). |
| GET    | `/secrets/{name}` | admin, editor (person) | One credential's metadata (no `used_by`). |
| PUT    | `/secrets/{name}` | admin (person) | Create or rotate: `{value, label?}`. Leaving out `label` keeps the current one; `""` clears it. Reactivates a revoked name. `409` if the name belongs to a connector or LLM credential. |
| DELETE | `/secrets/{name}` | admin (person) | Revoke: erases the value; calls that use it fail with "not available" and send nothing. |
| POST   | `/destinations/test` | admin, editor | Test connection. Never creates data; see below. |

`GET /secrets` →

```json
{
  "items": [{
    "name": "crm_client_secret",
    "kind": "destination",
    "label": "CRM OAuth2 client secret",
    "created_at": "2026-10-30T09:12:00Z",
    "updated_at": "2026-10-30T10:02:00Z",
    "updated_by_email": "admin@example.com",
    "revoked_at": null,
    "used_by": [{"template_id": 42, "name": "CRM contacts", "version": 3}]
  }],
  "total": 1
}
```

- `label` and `updated_by_email` are left out when they are not set.
  `updated_by_email` is the user who last created, rotated or revoked the
  credential.
- `used_by` lists, per template, the newest version whose destination
  auth (single destination or any step) names the credential.
- Existing callers that read only `items[].name` keep working.

`POST /destinations/test`, body
`{destination: {url, method?, auth?, headers?}}`. `auth` follows the
template's `destination.auth` rules. `headers` takes static values only:
strings or `{"$literal": …}`; per-row values are skipped. Response:

```json
{"ok": false, "status": 401, "message": "Credentials rejected (status 401)",
 "details": {"method": "HEAD", "host": "api.example.com"}}
```

- **OAuth2:** only the token request runs. On success `status` is the
  token endpoint's status and `details` carries `tokenType`, `expiresIn`
  and `scope`. On failure the message reads, for example,
  `OAuth2 token request failed: 401 invalid_client`.
- **Other auth types (or none):** a `HEAD` with the auth header (a `GET`
  when `HEAD` answers `405` or `501`).
  - `2xx`, `3xx`, `404` or `405`: `ok: true`, "Reachable, credentials
    accepted (status N)".
  - `401` or `403`: "Credentials rejected (status N)".
  - Anything else: "Destination responded with status N".
  - A missing or revoked credential, or no answer: `ok: false`, `status: 0`
    and the reason.
- The orchestrator runs the check through its internal bridge
  (`POST /v1/destinations/test`) with the same SSRF / private-address
  guard as real calls.
- `400` for a malformed URL or auth block; `502` when the orchestrator
  cannot be reached.
- Audited as `destination` / `test_connection` with the scheme, host and
  path (no query), the auth type, the credential name and the verdict.

## Data keys (BL-005)

Organization data keys that `$crypto` steps name in `keyRef` (see
[url-templating.md](url-templating.md#crypto-values-bl-005) and
[security.md](security.md#field-level-data-keys-crypto-bl-005)). The
platform generates the key material, wraps it with the master key and
never returns it; responses carry metadata and version numbers only.

| Method | Path | Role | Notes |
| ------ | ---- | ---- | ----- |
| GET    | `/crypto-keys` | admin, editor (person) | List. Optional `limit` (1–200; omitted = all), `offset`, `q` (substring of name or label), `include_revoked` (default `true`). |
| GET    | `/crypto-keys/{name}` | admin, editor (person) | One key's metadata. |
| POST   | `/crypto-keys` | admin (person) | Create: `{name, label?}` → version 1. `409` if the name exists in the organization (also when revoked: names are never reused). `400` for a bad name (`^[A-Za-z0-9_.-]{1,128}$`) or a label over 120 characters. |
| POST   | `/crypto-keys/{name}/rotate` | admin (person) | New current version. Earlier versions stay, so older ciphertexts and tokens still decrypt. `409` when revoked. |
| DELETE | `/crypto-keys/{name}` | admin (person) | Revoke. Every `$crypto` use of the key fails before anything is sent. `404` if already revoked. |

`GET /crypto-keys` →

```json
{
  "items": [{
    "name": "pii-field-key",
    "label": "Aadhaar numbers",
    "current_version": 2,
    "versions": [
      {"version": 2, "created_at": "2026-11-02T09:00:00Z", "created_by_email": "ops@example.com"},
      {"version": 1, "created_at": "2026-10-30T09:12:00Z", "created_by_email": "admin@example.com"}
    ],
    "token_count": 0,
    "created_at": "2026-10-30T09:12:00Z",
    "updated_at": "2026-11-02T09:00:00Z",
    "updated_by_email": "ops@example.com",
    "revoked_at": null,
    "used_by": [{"template_id": 42, "name": "Patients", "version": 3}]
  }],
  "total": 1
}
```

- `used_by` lists, per template, the newest version with a `"keyRef"` that
  names the key anywhere in the template.
- `token_count` is the number of tokens in the key's vault.
- Audited as `crypto_key` / `create`, `rotate`, `revoke` with name, label
  and version; never key material.
- Saving a template validates every `$crypto` node: `op`, `keyRef`,
  `alg` (`aes-gcm`), `format` (`token`), `persistDecrypted` (boolean),
  exactly one input when standalone, none as a pipeline step, a pipeline
  step only last, and no `$crypto` in `delivery.lookup` or
  `reconciliation.verify` (`422`).
- When a job runs, a missing, revoked or other-organization key fails the
  row with `CryptoKeyUnavailable`; an input that is not a ciphertext or
  token of the key fails it with `CryptoFailed`. Neither is retried and
  nothing is sent.

## Schedules

| Method | Path                              | Role     | Notes |
| ------ | --------------------------------- | -------- | ----- |
| GET    | `/schedules`                      | viewer+  | |
| POST   | `/schedules`                      | editor   | Creates Temporal Schedule + DB row. |
| GET    | `/schedules/{id}`                 | viewer+  | |
| PUT    | `/schedules/{id}`                 | editor   | Updates cron/overlap/paused state. |
| DELETE | `/schedules/{id}`                 | admin    | Removes Temporal Schedule. |
| POST   | `/schedules/{id}/pause`           | operator | |
| POST   | `/schedules/{id}/resume`          | operator | |
| POST   | `/schedules/{id}/trigger`         | operator | Fires "now". |
| GET    | `/schedules/{id}/runs`            | viewer+  | Last N runs from `schedule_runs`. |

A schedule's `rule_template_id` / `rule_template_version` name the template
and the version it was created with. Each file it picks up runs the
template's **active version** (DEF-016) unless the schedule's
`follow_active_version` column is false (default true; not yet settable
through the API), in which case it keeps the created version.

Schedules carry `priority` (BL-007): `"P0"`, `"P1"`, `"P2"` or `null`.
`POST /schedules` and `PUT /schedules/{id}` accept it (`"P0"`–`"P2"` or
`0`–`2`); on `PUT`, `null` clears it and an omitted field leaves it. When
set, every file the schedule picks up gets that band, ahead of the
connector's settings and the object's metadata. It applies to files picked
up after the change; jobs already recorded keep their band. Recorded in
the audit trail.

## Releases (promotion between installations)

Digest-addressed release bundles of published templates and plans, moved
between separate Dev / UAT / Prod installations through GitHub. Format,
bindings and lifecycle: [`docs/promotion.md`](./promotion.md).

| Method | Path                                   | Role          | Notes |
| ------ | -------------------------------------- | ------------- | ----- |
| GET    | `/releases/installation`               | viewer+       | `environment` (the recorded installation environment, see `/installation`), `installation_id` (the `INSTALLATION_ID` name), `approval_required`, bundle `format_version`, API version, transform runtime, rule-schema checksum, supported capabilities. |
| GET    | `/releases`                            | viewer+       | `{ installation, items: [imported release with provenance], exports: [bundles exported here] }`. |
| POST   | `/releases/export`                     | editor, admin | `{ templates?: [key], plans?: [plan_key], all?, fixtures?: [{template, name, rows, expected?}], label?, commit? }` → the bundle JSON. Latest published versions; plans bring their templates. Same input → same `digest`. `422` when a destination URL has no binding, a literal credential is present, a stored secret value would appear, fixtures fail, or a plan/template has no published version. |
| POST   | `/releases/verify`                     | editor, admin | `{ bundle }` → `{ ok, verification, missing_bindings, problems, already_imported }`. Stores nothing. |
| POST   | `/releases/import`                     | admin         | `{ bundle, commit? }` → `{ release, already_imported }`. Idempotent per digest. `422` on tampering (digest/checksum mismatch), incompatible format/API/runtime/capability, or missing local bindings (all listed). Status `pending_approval` (UAT/Prod) or `ready` (Dev). Body limit 16 MiB. |
| GET    | `/releases/{id}`                       | viewer+       | Release, approvals, activations, contents summary, provenance. |
| GET    | `/releases/{id}/bundle`                | viewer+       | The stored, immutable bundle. |
| POST   | `/releases/{id}/approve`               | admin         | `{ note?, evidence? }`. Production: approver must differ from the importer and `evidence` is required. Append-only record. |
| POST   | `/releases/{id}/reject`                | admin         | `{ note }` (required). Also withdraws an approval; blocks activation. |
| POST   | `/releases/{id}/activate`              | admin         | Requires approval in UAT/Prod. Re-verifies and re-resolves bindings, then makes each template/plan the latest published version (reusing identical versions). Returns `{ release, items }`. Activating an earlier release reverts future executions. `409` without approval, `422` on missing bindings. |
| GET    | `/release-bindings`                    | viewer+       | Logical → local names: `destination` (base URL), `secret`, `connector`. |
| PUT    | `/release-bindings/{kind}/{name}`      | admin         | `{ local_value }`. Each local value has one logical name per kind. |
| DELETE | `/release-bindings/{kind}/{name}`      | admin         | |

## OpenAPI specs (Designer operation picker)

| Method | Path                                | Role    | Notes |
| ------ | ----------------------------------- | ------- | ----- |
| GET    | `/openapi-specs`                    | viewer+ | List imported specs. |
| POST   | `/openapi-specs`                    | editor  | Import by inline `spec` or `url` (OpenAPI 3.x JSON, ≤4 MiB; URL fetch is SSRF-guarded). Upserts by name. |
| GET    | `/openapi-specs/{id}`               | viewer+ | Full stored document. |
| GET    | `/openapi-specs/{id}/operations`    | viewer+ | Flattened operations: method, path, url, parameters, ref-resolved request/response schemas. |
| DELETE | `/openapi-specs/{id}`               | editor  | |
| POST   | `/openapi-specs/parse-preview`      | viewer+ | Parse an inline spec without persisting. |

## LLM mapping suggestions

| Method | Path                    | Role    | Notes |
| ------ | ----------------------- | ------- | ----- |
| GET    | `/llm-config`           | viewer+ | Org provider config (key never returned). |
| PUT    | `/llm-config`           | admin   | `{ base_url, model, api_key?, redact_pii?, enabled? }`. OpenAI-compatible endpoints; key AES-GCM encrypted. |
| POST   | `/mapping-suggestions`  | editor  | `{ columns, sample_rows, spec_id?, operation_id?, instructions? }` → schema-validated rule-template draft. Sample rows are PII-redacted (emails/phones/long digit runs) before leaving the platform unless `redact_pii=false`. Invalid LLM output is retried once with the validation error, then rejected. |

## License

| Method | Path              | Role    | Notes |
| ------ | ----------------- | ------- | ----- |
| GET    | `/license`        | viewer+ | Status of the deployment license: `licensed`, `enforce`, `kind`, `licensee`, `expires_at`, `days_remaining`, short `fingerprint` (install ID), `mode` / `problem` when unlicensed (`expired`, `revoked`, `grace_expired`, `fingerprint_mismatch`, `unlicensed`, `development`), `trial_available`, and a `heartbeat` object (`required`, `status` ∈ `not_required|ok|degraded|grace_expired|revoked`, `last_attested_at`, `grace_until`, `last_error`). |
| POST   | `/license/trial`  | admin   | `{ email }` → starts or resumes the 10-day phone-home trial for this install via `LICENSE_SERVER_URL` and activates it without a restart. Returns the same shape as `GET /license`. `400` bad email / server not configured, `409` when a valid commercial license is active, `502` when the license server refuses. Audited as `license.trial_start`. |

The API validates `LICENSE_FILE` or the durable store (RSA-signed JSON, see
`migration-admin license-sign`) at startup; without one it runs in development
mode unless `LICENSE_ENFORCE=true`. Licenses with `requires_heartbeat` are
re-attested with the license server every 24h and lapse 72h after the last
signed attestation. Work-producing endpoints return `402 license_required`
with the reason in the message when the gate closes.

## Throughput, ETA and SLA (BL-008)

`GET /jobs/{id}` carries an additive `progress` object (other job fields are
unchanged):

```json
"progress": {
  "throughput": { "status": "measured", "window_seconds": 300, "measured_seconds": 300,
                  "committed_rows_per_sec": 10.0, "settled_rows_per_sec": 10.0 },
  "eta": { "status": "available", "seconds": 700, "completes_at": "...",
           "expected_rows": 10000, "expected_rows_basis": "source_count", "remaining_rows": 7000 },
  "sla": { "target_seconds": 3600, "deadline": "...", "state": "on_track", "reason": "..." },
  "stalled": null,
  "last_progress_at": "..."
}
```

- `committed_rows_per_sec` counts rows the destination accepted (not API
  attempts, not rows read), as the slope of progress samples over a 5-minute
  sliding window. `throughput.status` is `measured`, `measuring` (under 60 s
  or 3 samples), `stale` (sampler behind) or `not_running`.
- `eta.status` is `available` only when the total row count is known
  (`expected_rows`, from a counting pass over a registered file or from the
  reader reaching the end) **and** the rate is sustained (at least 20 rows
  reached an outcome in the window, and both halves of the window agree
  within 3×). Otherwise it is `uncertain` or `unavailable` with `reason`, and
  `seconds` is null. The ETA uses the rate at which rows reach any outcome.
- `sla` is present when the template has a target: `on_track`, `unknown` (no
  reliable ETA, under 80% of the target elapsed), `at_risk`, `breached`,
  `met`, `missed`. The clock starts at job creation.
- `stalled` is set when a running job has had no row reach an outcome for the
  organization's stall threshold.

| Method | Path                            | Role                | Purpose |
| ------ | ------------------------------- | ------------------- | ------- |
| GET    | `/sla-targets`                  | admin/editor/operator | List per-template targets. |
| PUT    | `/sla-targets/{template_key}`   | admin/editor        | `{ "target_minutes": 1..43200 }`; applies to every version of the template. |
| DELETE | `/sla-targets/{template_key}`   | admin/editor        | Remove the target. |
| GET    | `/reports/executive`            | viewer+             | Executive summary, see below. |

### Executive summary (`GET /reports/executive`)

Query: `campaign_id` (limits jobs, packages and plan runs to one campaign;
notification health stays organization-wide), `objects_page` (1-based,
default 1), `objects_page_size` (default 8, at most 50), `tz` (IANA zone for
day and hour buckets; unknown or missing zones fall back to `UTC`).

Totals come from canonical row outcomes (`totals_json`, one outcome per
source row, so retries never inflate them):

- `rows.planned`: expected rows of every job (a finished job counts its read
  total); `rows.jobs_without_known_size` jobs are not included, and
  `*_pct` fields are `null` while any job's size is unknown.
- `rows.migrated` (= `rows.processed`): rows accepted by the destination;
  `rows.migrated_pct` of planned.
- `rows.reconciled`: rows with a `matched` verdict in each job's **current,
  completed** reconciliation run (`jobs.reconciliation_revision` > 0 and that
  run's status `completed`; DEF-004). Jobs never reconciled contribute 0;
  `rows.not_yet_reconciled` = migrated − reconciled. `rows.reconciled_pct`
  of planned. `rows.completed_clean` keeps the old figure (rows of jobs that
  finished `succeeded`) under its own name.
- `rows.failed`, `rows.unresolved`, `rows.needs_attention` (their sum).
- `jobs`: `total`, `active`, `running`, `paused`, `succeeded`, `failed`,
  `cancelled`, `reconciled` (jobs with a current completed reconciliation).
- `forecast`: `{status, completes_at, reason?}`. `complete` (nothing active
  or waiting; `completes_at` is the last finish), `available` (every running
  job has an ETA and nothing is queued or waiting), `uncertain` or
  `unavailable`.
- `eta`, `throughput.committed_rows_per_sec`, `risk` (SLA and stalls),
  `packages`, `plan_runs`, `notifications`: as before.
- `throughput.hourly_committed_rows`: `[{hour, rows}]` for the last 24 h,
  hours with rows only. `throughput.daily_committed_rows`: exactly 7
  `[{day: "YYYY-MM-DD", rows, today}]`, oldest first, in `time_zone`.
  Both come from progress samples (DEF-005): a job's first sample counts
  from zero when the job started inside the window (from its last earlier
  sample otherwise), and a finished job adds its final count at
  `finished_at`, so a job that ended between samples, or before the first,
  is still counted, never twice.
- `objects`: what is being migrated, one item per business object
  (template key), paged: `{items, total, page, page_size}`. Item:

```json
{
  "template_key": "rt_guests", "template_id": 12, "name": "CRS guests",
  "source_pattern": "pms_guests_*.csv", "last_file": "pms_guests_03.csv",
  "destination_host": "crs.example.com",
  "jobs": 3, "running_jobs": 1,
  "planned": 420000, "planned_known": true,
  "migrated": 300000, "reconciled": 250000, "failed": 12, "unresolved": 0,
  "migrated_pct": 71.4, "reconciled_pct": 59.5,
  "status": "running",
  "finished_at": null,
  "eta": {"status": "available", "completes_at": "2026-11-12T18:00:00Z"},
  "waiting_runs": 0, "waiting_reason": null, "next_run_at": null
}
```

  `template_id` is the latest version's id; `name` its name;
  `destination_host` the host of its first destination URL. `source_pattern`
  is a plan step's file pattern for the template, `last_file` the newest
  job's file. `status`: `running` (a job is running), `waiting` (queued or
  paused jobs, or plan runs waiting for prerequisites), `failed` /
  `cancelled` / `complete` (the newest job's outcome), `scheduled` (only an
  enabled schedule, included for all campaigns or the default campaign).
  Running objects sort first, then failed, waiting, scheduled, cancelled,
  complete.
- `attention`: `{failed_rows, unresolved_rows, total, items, destination_outages}`;
  each item `{kind: plan_step|package|records|job, tone: fail|warn, title,
  detail, href, id?}`, at most 6 (blocked or failed plan steps first, then
  failed/partial/quarantined packages, records awaiting correction, stalled
  or at-risk jobs). `destination_outages` is `null`: not derived yet.
- `time_zone`: the zone the buckets use.

## Notifications (BL-006 / R14)

Events are recorded in a transactional outbox by database triggers (job
`failed`; job finished with unresolved rows; batch `failed`/`partial`/
`quarantined`; plan run `failed` or `blocked`) and by the API's monitor
(`job.stalled`, `job.sla_at_risk`). Each event has a stable `event_id`
derived from its identity (for example job 42 failing at outcome revision
17); retries reuse it. Event types: `job.failed`, `job.unresolved`,
`job.stalled`, `job.sla_at_risk`, `batch.failed`, `plan_run.failed`,
`plan_run.blocked`.

| Method | Path                                       | Role                  | Purpose |
| ------ | ------------------------------------------ | --------------------- | ------- |
| GET    | `/notifications/capabilities`              | admin/editor/operator | Event types, available channel kinds (email only when SMTP is configured), app base URL. |
| GET    | `/notification-channels`                   | admin/editor/operator | Channels with subscribed `events`, `has_secret` and 7-day delivery health. Secrets are never returned. |
| POST   | `/notification-channels`                   | admin | Create. `kind`: `webhook` (`url`, optional `signing_secret` ≥ 16 chars), `slack` (`webhook_url`, stored as an encrypted secret), `email` (`recipients`, 1–20). `events`: list of event types. |
| GET/PATCH/DELETE | `/notification-channels/{id}`    | read: admin/editor/operator; write: admin | PATCH fields as above plus `enabled`; omitted secrets are kept, `signing_secret: ""` removes it. DELETE erases the stored secret. |
| POST   | `/notification-channels/{id}/test`         | admin | Send a `test` event to this channel now; returns the delivery record. |
| GET/PUT | `/notification-settings`                  | read: admin/editor/operator; write: admin | `{ "stall_minutes": 1..1440 }` (default 30). |
| GET    | `/notification-events`                     | admin/editor/operator | Captured events (`?event_type=`, cursor paging), with delivery counts. |
| GET    | `/notification-deliveries`                 | admin/editor/operator | Delivery log (`?status=`, `?channel_id=`, cursor paging). |
| GET    | `/notification-deliveries/{id}`            | admin/editor/operator | One delivery with its `attempt_log`. |
| POST   | `/notification-deliveries/{id}/retry`      | admin/operator | Re-queue a `failed` delivery (same event identity). |

Webhook requests are `POST` with a JSON body
`{event_id, event_type, occurred_at, organization_id, subject: {kind, id, url}, title, facts, test}`
and headers `X-MP-Event-Id`, `X-MP-Event-Type`, `X-MP-Delivery-Attempt`,
`X-MP-Timestamp` and, when a signing secret is set,
`X-MP-Signature: t=<unix>,v1=<hex>` where `v1 = HMAC-SHA256(secret, "<t>.<raw body>")`.
Receivers should verify the signature, reject stale timestamps and
deduplicate on `X-MP-Event-Id`. `facts` holds identifiers, counts, template
and file names only: never row payloads, destination responses, error text
or credentials. A 2xx is delivered; 408/425/429/5xx and network errors are
retried (30 s doubling to 1 h, `NOTIFY_MAX_ATTEMPTS` default 8); other
responses, including redirects, fail permanently.

## Preview, fixtures and preflight

None of these endpoints call a destination. Details and the issue kinds are
in [`sampling.md`](./sampling.md#preview-dry-run).

| Method | Path | Role | Purpose |
| ------ | ---- | ---- | ------- |
| POST | `/dry-run` | admin, editor | Preview up to 20 rows of an inline (draft) template through the real transform path. |
| GET | `/rule-templates/{id}/fixtures` | viewer+ | Saved fixtures for the template's key. |
| POST | `/rule-templates/{id}/fixtures` | admin, editor | Create or replace (by `name`) a fixture; records the version it was saved with. |
| DELETE | `/rule-templates/{id}/fixtures/{fixture_id}` | admin, editor | Delete a fixture. |
| POST | `/rule-templates/{id}/fixtures/{fixture_id}/run` | admin, editor | Preview stored version `{id}` against the fixture and compare expected payloads. |
| POST | `/preflight` | admin, editor, operator | Start a full-file preflight; returns the `preflight_runs` row. |
| GET | `/preflight/{id}` | viewer+ | Status (`pending`, `running`, `completed`, `failed`) and summary with issues. |
| GET | `/preflight?rule_template_id=&source_id=&limit=` | viewer+ | Recent preflights, newest first; summaries without the issue list. |

### `POST /dry-run`

```json
{
  "template":      { "...": "rule template JSON (may be an unsaved draft)" },
  "rows":          [ { "email": "a@x.test" } ],
  "responses":     { "createCustomer": { "id": "cus_1" } },
  "row_responses": [ { "createCustomer": { "id": "cus_override" } } ],
  "expected":      [ { "createCustomer": { "email": "a@x.test" } } ],
  "fixture_id":    12
}
```

`fixture_id` loads rows, responses and expectations from a saved fixture;
non-empty request fields override it. The template must pass the same
validation as saving a version (`422` otherwise). Field pipelines
(`$steps`) report a `trace` per field: the input, the value (or error)
after each step in order — steps after a failing one are not run — and the
output. The response:

```json
{
  "engine": "transform-worker",
  "python_evaluated": true,
  "truncated": false,
  "rows": [{
    "index": 0, "input": {}, "preprocessed": {},
    "error": "set when preprocessing failed",
    "steps": [{
      "step": "addAddress", "method": "POST", "url": "https://…/cus_1/address",
      "headers": {}, "payload": {},
      "placeholders": [{"location": "tagId", "step": "addTag", "path": "$.id",
                        "text": "<placeholder: response of addTag at $.id>"}],
      "errors": [{"kind": "python|mapping|destination", "location": "score", "error": "…"}],
      "traces": [{"location": "contact.phone", "input": " 912 345 678",
                  "steps": [{"value": "912 345 678"}, {"error": "step 2 (hotel_helpers.normalize_phone): …"}],
                  "output": null, "error": "…"}],
      "response": {}, "response_source": "fixture|none",
      "not_reached": "set when an earlier step fails and stops the chain"
    }]
  }],
  "previews": [ "pre-P2 shape: payload, or {steps:[{step,payload}]}" ],
  "warnings": [],
  "expectations": {"checked": 2, "passed": 1,
                   "failed": [{"row": 0, "step": "createCustomer",
                               "mismatches": [{"path": "$.score", "expected": 4, "actual": 3}]}]}
}
```

`$crypto` values (BL-005) never run in a dry-run: the payload, URL or
header shows a labelled placeholder such as `<encrypted with pii-field-key>`
and `placeholders` lists it (`step` and `path` empty). Pipeline steps before
a Protect step still run and appear in `traces`.

`engine` is `local-placeholder` only when the API runs without an
orchestrator bridge (isolated development); Python and responses are then
placeholders and a warning says so. When the bridge is configured but the
preview cannot run (for example no transform worker), the API returns `422`
with the reason instead of falling back.

### `POST /preflight`

```json
{ "rule_template_id": 41, "source_ref": { "source_id": 7 },
  "fixture_id": 12, "evaluate_rows": 1000 }
```

The source must be an uploaded file (`source_id` or the `source_ref` from
`POST /files`); connector sources are rejected. `rule_template_id` may name
any version, draft or published. `fixture_id` supplies step responses;
`evaluate_rows` limits mapping/Python evaluation (default: all rows the job
would read). Poll `GET /preflight/{id}`; `summary` is described in
[`sampling.md`](./sampling.md#preflight).

## Observability

- `GET /metrics` — served on the dedicated metrics listener (`METRICS_BIND`, default `:9464`),
  not on the API port. Prometheus text format, includes custom metrics:
  - `migration_jobs_total{status}`
  - `migration_rows_processed_total{job_template}`
  - `migration_row_latency_seconds_bucket{phase}`
  - `migration_sse_subscribers`
  - `migration_notification_deliveries_total{kind,outcome}` (`outcome`: `delivered`, `retry`, `failed`)
  - `migration_notification_backlog` (deliveries pending or in flight)
- `GET /healthz` — liveness.
- `GET /readyz` — readiness (checks the database with `SELECT 1`).
