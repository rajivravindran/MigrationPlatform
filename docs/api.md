# API reference

All endpoints are served by `apps/api` under the same base URL. The machine-
readable spec lives at `GET /openapi.json`; Swagger UI at `GET /swagger-ui`.
This page is a human-readable summary of the most important routes.

## Conventions

- All mutating endpoints require `Authorization: Bearer <jwt>`.
- JSON bodies; content type negotiation supports `application/json`.
- Every response includes `X-Request-Id`; pass it back when filing issues.
- Errors use RFC 7807 Problem Details with a platform extension `code`:
  ```json
  { "type":"/errors/invalid-request", "title":"Invalid request",
    "status":400, "code":"template.invalid",
    "detail":"$.mapping.payload.email: $from references unknown column" }
  ```
- SSE streams emit `event: progress`, `event: row`, `event: done` frames.

## Auth

### `POST /auth/login`

```json
{ "email":"admin@example.com", "password":"..." }
```

Returns `{ "token":"<jwt>", "expires_at":"..." }`. JWT is RS256, 1h TTL.

### `GET /auth/me`

Returns the caller's user record + role. Used by the UI for RBAC gating.

## Rule templates

| Method | Path                              | Role         | Purpose                                  |
| ------ | --------------------------------- | ------------ | ---------------------------------------- |
| GET    | `/rule-templates`                 | viewer+      | List templates, one row per `template_key` (latest version). Filters: `?published=true` (latest *published* version per key), `?template_key=...` (all versions of one key). |
| POST   | `/rule-templates`                 | editor       | Create a new template (draft).           |
| GET    | `/rule-templates/{id}`            | viewer+      | Fetch one.                               |
| PUT    | `/rule-templates/{id}`            | editor       | Save a new version (bumps `version`).    |
| POST   | `/rule-templates/{id}/publish`    | editor       | Publish version `N` — only published templates can be used in jobs/schedules. |
| DELETE | `/rule-templates/{id}`            | admin        | Soft-delete (publishes are archived).    |

Request body validates against `packages/rule-schema/schema/rule-template.schema.json`.
The `destination.url`, `destination.pathParams`, `destination.queryParams`,
and `destination.headers` fields support per-row templating — see
[`docs/url-templating.md`](./url-templating.md).

## Jobs

| Method | Path                                       | Role     | Purpose |
| ------ | ------------------------------------------ | -------- | ------- |
| GET    | `/jobs`                                    | viewer+  | List with filters: `status`, `template_id`, `schedule_id`. Each item includes `batch_id` and a `source` summary (filename, package vs stage file, size, etag). |
| POST   | `/jobs`                                    | operator | Start a job. Body: `{ rule_template_id, source_ref, execution_mode? }`. `execution_mode` is `standard` (default) or `test`, is fixed at submission and is returned on every job. |
| GET    | `/jobs/{id}`                               | viewer+  | Fetch + counters + `source` summary and `batch_id`. |
| POST   | `/jobs/{id}/pause`                         | operator | Signal Temporal to pause. |
| POST   | `/jobs/{id}/resume`                        | operator | Resume a paused job. |
| POST   | `/jobs/{id}/cancel`                        | operator | Cancel; rows in-flight finish. |
| GET    | `/jobs/{id}/rows`                          | viewer+  | Paginated; `?status=failed&cursor=...`. Includes `payload_json`, `response_json`, `last_error` (single-call request/response). |
| GET    | `/jobs/{id}/rows/{row_index}/steps`        | viewer+  | Per-step trail for multi-step templates: request/response JSON, HTTP status, error. |
| POST   | `/jobs/{id}/rows/{row_index}/retry`        | operator | Retry a single row. Body `{ "from_start": true }` re-runs succeeded steps too. |
| POST   | `/jobs/{id}/retry-failed`                  | operator | Enqueue retries for all failed rows. |
| GET    | `/jobs/{id}/results`                       | viewer+  | Download results CSV (`?failed=true` for failed rows only). Prefers the MinIO object written at finalize; falls back to a live DB export of ops columns. |
| GET    | `/jobs/{id}/stream`                        | viewer+  | SSE: live counters + row events. |
| GET    | `/jobs/{id}/rows/{row_index}/inputs`       | viewer+  | Input revisions of a row (revision 0 is the record as read), whether it can be corrected and why not. |
| POST   | `/jobs/{id}/rows/{row_index}/inputs`       | operator | Test executions only: save a correction as a new revision. |
| POST   | `/jobs/{id}/rows/{row_index}/preview`      | operator | Test executions only: payloads a retry would send. |
| POST   | `/jobs/{id}/rows/{row_index}/inputs/{revision}/retry` | operator | Test executions only: retry just this row from a revision. |
| GET    | `/jobs/{id}/rows/{row_index}/attempts`     | viewer+  | Correction retries (with the evidence each replaced) and operation-ledger sends for the row. |

Rows in `GET /jobs/{id}/rows` carry `input_revision` (`null` = the record as
read).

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

## Files

### `POST /files`

Multipart upload. Stores in MinIO under `uploads/<org>/<sha[..2]>/<sha256>`,
registers the object for the caller's organization and returns
`{ source_id, source_ref }`. Client-side proxy at `/api/files` fronts this
for browser uploads.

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
| PUT    | `/connectors/{id}`       | editor  | Patch semantics. |
| DELETE | `/connectors/{id}`       | admin   | Soft-delete. |
| POST   | `/connectors/{id}/oauth/salesforce/start` | editor | Returns Salesforce auth URL. |
| GET    | `/connectors/{id}/oauth/salesforce/callback` | — | OAuth redirect target. |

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

## Dry-run

### `POST /dry-run`

Runs preprocess + mapping against a body-supplied sample (max 100 rows),
returns the rendered payloads without calling the destination. Backs the
UI designer's "Preview" pane.

## Observability

- `GET /metrics` — served on the dedicated metrics listener (`METRICS_BIND`, default `:9464`),
  not on the API port. Prometheus text format, includes custom metrics:
  - `migration_jobs_total{status}`
  - `migration_rows_processed_total{job_template}`
  - `migration_row_latency_seconds_bucket{phase}`
  - `migration_sse_subscribers`
- `GET /healthz` — liveness.
- `GET /readyz` — readiness (checks DB, Redis, Temporal, MinIO).
