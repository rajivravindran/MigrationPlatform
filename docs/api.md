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
| POST   | `/jobs`                                    | operator | Start a job. Body: `{ rule_template_id, source_ref }`. |
| GET    | `/jobs/{id}`                               | viewer+  | Fetch + counters + `source` summary and `batch_id`, plus `progress` (throughput, ETA, SLA, stall; see below). |
| POST   | `/jobs/{id}/pause`                         | operator | Signal Temporal to pause. |
| POST   | `/jobs/{id}/resume`                        | operator | Resume a paused job. |
| POST   | `/jobs/{id}/cancel`                        | operator | Cancel; rows in-flight finish. |
| GET    | `/jobs/{id}/rows`                          | viewer+  | Paginated; `?status=failed&cursor=...`. Includes `payload_json`, `response_json`, `last_error` (single-call request/response). |
| GET    | `/jobs/{id}/rows/{row_index}/steps`        | viewer+  | Per-step trail for multi-step templates: request/response JSON, HTTP status, error. |
| POST   | `/jobs/{id}/rows/{row_index}/retry`        | operator | Retry a single row. Body `{ "from_start": true }` re-runs succeeded steps too. |
| POST   | `/jobs/{id}/retry-failed`                  | operator | Enqueue retries for all failed rows. |
| GET    | `/jobs/{id}/results`                       | viewer+  | Download results CSV (`?failed=true` for failed rows only). Prefers the MinIO object written at finalize; falls back to a live DB export of ops columns. |
| GET    | `/jobs/{id}/stream`                        | viewer+  | SSE: live counters + row events. |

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
| GET    | `/reports/executive`            | viewer+             | Organization totals from canonical row outcomes (planned, read, processed, failed, unresolved, reconciled, `reconciled_pct` only when every job's size is known), summed committed rows/sec over running jobs, combined ETA (`available` only when every running job has one), hourly committed rows for 24 h, SLA/stall risk, blocked packages and plan runs, notification delivery health. |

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
  - `migration_notification_deliveries_total{kind,outcome}` (`outcome`: `delivered`, `retry`, `failed`)
  - `migration_notification_backlog` (deliveries pending or in flight)
- `GET /healthz` — liveness.
- `GET /readyz` — readiness (checks DB, Redis, Temporal, MinIO).
