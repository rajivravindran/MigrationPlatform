# Product backlog

Living list of product work that is **not** in the active implementation queue.
Prioritize against paying-customer value; see also the GTM-oriented roadmap in
[`docs/research/real-world-gtm-and-enterprise-value.md`](research/real-world-gtm-and-enterprise-value.md).

**Status legend:** `proposed` · `accepted` · `in progress` · `done` · `wontfix`

---

## Items

### BL-001 — Results export for BA analysis (CSV / Excel)

| Field | Value |
|-------|--------|
| **Status** | `done` |
| **Priority** | P0 (analyst / cutover evidence) |
| **Added** | 2026-08-07 |
| **Related** | Failed-row DLQ export (GTM P0); Jobs UI; `job_rows` / step trail |

**Problem**

Jobs can ingest CSV (or other sources), call HTTP APIs, and persist per-row /
per-step responses, but business analysts cannot download a flat file of
**source columns + extracted response fields** for offline analysis in Excel
or BI tools. Destination types today are HTTP-only.

**Outcome**

After a job (or batch stage job) completes, a BA can download:

- **CSV** (P0) of projected columns
- **XLSX** (P1, optional) of the same projection

Columns include selected source fields, JSONPath extracts from one or more
step responses (`$fromResponse`-style paths), plus row status / error.

**Scope — P0**

- Column projector on the rule template or job run (source field and/or
  response JSONPath → output column name)
- Write results object to MinIO (e.g. `jobs/{jobId}/results.csv`) when the
  job finalizes
- Jobs UI: **Download results**
- Failed-rows-only variant (overlaps DLQ export)
- API: authenticated download URL or streaming export endpoint

**Out of scope (initially)**

- Live Excel streaming while the job is running
- Arbitrary multi-sheet workbooks
- Fan-out “one response array → many result rows” (separate epic)

**Why**

Closes the “CSV in → API → spreadsheet out” BA workflow without forcing SQL
access to Postgres. Strengthens cutover evidence and post-run analysis.

**Depends on**

- Existing `job_rows` / step-outcome persistence
- MinIO (or S3) object store already used for sources

**Notes / acceptance sketch**

1. Template or job defines projection: e.g. `family` ←
   `fetchPatient:$.name[?(@.use=='official')].family`, `mrn` ←
   `fetchPatient:$.identifier[?(@.system=='…mrn')].value`, plus `email` ←
   source column.
2. On job success/partial/fail finalize, results file is available.
3. Viewer+ role can download; file retained per job retention policy.
4. Empty projection still allows export of core ops columns
   (`row_index`, `status`, `error`).

---

### BL-002 — Jobs UI: show source file / batch context

| Field | Value |
|-------|--------|
| **Status** | `done` |
| **Priority** | P0 (operability) |
| **Added** | 2026-08-07 |
| **Related** | Batches UI; `jobs.source_ref`; `jobs.batch_id` (DB column exists) |

**Problem**

Job detail (e.g. Job #14) shows only `Template #N · Started …`. Operators cannot
tell which archive (`.tar.gz` / `.zip`), staged CSV, bucket/key, etag, size, or
parent **batch** produced the job. For batch stages the job’s `source_ref` is
usually the *extracted stage file* under `batches/{id}/stages/…`, while the
package archive lives on the **batch** — neither is surfaced in the Jobs UI.
The GET `/jobs/{id}` payload already includes `source_ref`, but the web client
ignores it; `batch_id` exists on `jobs` in Postgres but is not selected into
the API `JobRow` model.

**Outcome**

Job header (and jobs list) shows:

- Source summary: type, bucket/key or upload filename, size, etag when present
- If `batch_id` set: link to Batch #N, stage key, and the parent archive
  `source_ref` (the `.tar.gz`)
- Clear distinction: “Package: demo_batch.tar.gz” vs “Stage file: contacts.csv”

**Acceptance sketch**

1. Open a batch-stage job → see package name + stage file + link to batch.
2. Open a plain CSV upload job → see uploaded object key/filename.
3. API returns `batch_id` (and optionally denormalized batch/stage labels).

---

### BL-003 — Jobs UI: errors and response bodies for single-call templates

| Field | Value |
|-------|--------|
| **Status** | `done` |
| **Priority** | P0 (operability) |
| **Added** | 2026-08-07 |
| **Related** | `job_rows.last_error`, `payload_json`, `response_json`; multi-step step trail |

**Problem**

Failed rows only show a truncated `last_error` string in the list (when the UI
receives it). Multi-step templates get a rich step trail (HTTP status, request,
response JSON). **Single-call templates** show “No per-step records”, even
though the API already returns `payload_json` / `response_json` /
`last_error` on `job_rows` — the Jobs page type omits those fields and never
renders them. Operators cannot see HTTP status codes or response bodies without
SQL.

**Outcome**

- Row list: status, attempts, **error summary** (and HTTP status if known)
- Row detail for single-call: Request / Response panels (same UX as step trail)
  plus `last_error`
- Multi-step: keep step trail; ensure failed steps always show `response_status`
  and body when persisted

**Acceptance sketch**

1. Force a 4xx/5xx destination → open failed row → see HTTP code + body + error.
2. Succeeded single-call row → can still inspect last request/response.
3. List view shows non-truncated error on hover/expand.

---

### BL-004 — Edit payload (or source row) then retry

| Field | Value |
|-------|--------|
| **Status** | `implemented-unverified` (2026-10-22, test executions only; see UX-04) |
| **Priority** | P1 (ops recovery) |
| **Added** | 2026-08-07 |
| **Related** | `POST /jobs/{id}/rows/{row}/retry`; BL-001 export; UX-04; migration `0014` |

**Implementation (2026-10-22, UX-04)**

- Scope: failed or unresolved rows of a **test execution** (`POST /jobs`
  with `execution_mode: "test"`, fixed at submission). The API refuses
  corrections for any other execution with `403`.
- A correction is a new **input revision** (`job_row_input_revisions`):
  revision 0 is the record as read, captured before anything is replaced;
  every revision records who saved it, when, which columns changed and an
  optional note, and the audit log records old and new values
  (`correct_input`). Edits replace values of existing columns only; a value
  keeps its JSON kind and the template's declared source types are checked.
- `POST /jobs/{id}/rows/{row}/preview` renders the payload each step would
  send from the edited input with the job's bound template version.
- `POST /jobs/{id}/rows/{row}/inputs/{revision}/retry` re-runs only that
  row (`RetryRowWorkflow` with `inputRevision`), idempotent per client
  `request_id`; the request (`job_row_retries`) keeps the row and step
  evidence it replaces and is settled by the worker with the new outcome.
- Idempotency keys: an edited payload is a new intent, so its key changes
  (the key hashes the payload); steps whose payload did not change keep
  their key. Retry policy (resume vs restart, unknown outcomes): ADR 0003
  amendment 2026-10-22.
- Not done: editing the last request payload directly, succeeded rows,
  and live-stack evidence.

**Problem**

Retry today re-runs the **same** stored source row / rendered chain
(`from_start` optional). There is **no** UI or API to correct a bad field
(typo in email, wrong ID) and retry with the edited payload. BAs and operators
must fix the source file and re-run the whole job.

**Outcome**

On a failed (and optionally succeeded) row:

1. View editable **source row** JSON and/or last **request payload**
2. Save a one-off override (audited)
3. Retry using the override (clear or bump idempotency key policy documented)

**Out of scope (initially)**

- Editing mid-chain `$fromResponse` history by hand
- Bulk “fix-up spreadsheet → retry” (may fold into BL-001 later)

**Acceptance sketch**

1. Failed row → Edit → change one field → Retry → new attempt uses override.
2. Audit log records who changed what.
3. Idempotency behavior is explicit in UI copy (new key vs reuse).

---

### BL-005 — Field-level encrypt / tokenize / decrypt + key management

| Field | Value |
|-------|--------|
| **Status** | `implemented-unverified` (2026-11-02, P0 scope) |
| **Priority** | P1 (regulated / PII pipelines) |
| **Added** | 2026-08-07 |
| **Related** | Existing AES-GCM `secrets` + `AES_MASTER_KEY` ([security.md](security.md)); preprocess / `$fromResponse`; destination `secretRef` |

**Problem**

Today secrets cover **connector/auth credentials** (encrypt at rest with the
platform master key). There is **no** first-class way to:

1. **Encrypt or tokenize a source field** before it is placed in an outbound
   payload (e.g. Aadhaar → token for a downstream API)
2. **Decrypt a value from a prior HTTP response** before using it in the next
   step’s URL/payload (e.g. encrypted account id from system A → plaintext for
   system B)
3. Let customers manage **data keys** separately from the platform master key
   (per-org keys, KMS/HSM, rotation, dual-control)

Putting crypto in `$py` is unsafe and impractical (no key access in sandbox;
keys must not enter Temporal history or job_rows plaintext carelessly).

**Outcome**

Declarative field transforms bound to a **named crypto key** (org-scoped),
executed only in a trusted activity (API or orchestrator), never in the
Python sandbox:

```json
{ "$crypto": { "op": "encrypt", "keyRef": "pii-field-key", "alg": "aes-gcm", "$from": "aadhaar" } }
{ "$crypto": { "op": "tokenize", "keyRef": "mrn-vault", "format": "token", "$from": "mrn" } }
{ "$crypto": { "op": "decrypt", "keyRef": "partner-wrap", "$fromResponse": "stepA", "path": "$.encryptedId" } }
```

Key management:

- **P0:** Org-managed data keys stored like today’s `secrets` table (AES-GCM
  wrapped by `AES_MASTER_KEY`), with rotate + audit; keys never returned to UI
- **P1:** Optional external KMS (AWS KMS / GCP KMS / Azure Key Vault /
  HashiCorp Vault transit) via `keyRef` provider config; platform holds only
  KMS references / IAM
- Clear policy: plaintext decrypted values live only in memory for the
  CallEndpoint activity; redaction in logs/audit; optional “do not persist
  decrypted response” flag on steps

**Out of scope (initially)**

- Format-preserving encryption productization beyond a documented alg set
- Client-side (browser) encryption
- Homomorphic / searchable encryption

**Acceptance sketch**

1. Template encrypts a CSV column into payload; ciphertext in request; plaintext
   never in `payload_json` dump shown to viewers (or redacted).
2. Step 2 decrypts `$.cipher` from step 1 response and uses plaintext in path
   param; Temporal inputs do not contain the DEK.
3. Admin can create/rotate `keyRef`; old ciphertexts decrypt via key version.
4. Docs state threat model vs platform `AES_MASTER_KEY` (auth secrets) vs
   field DEKs (data plane).

**Implementation (2026-11-02, implemented-unverified).** P0 is built and
covered by automated tests; it has not been exercised end to end on a
running stack.

- *Keys:* migration `0033_crypto_keys.sql` (`crypto_keys`,
  `crypto_key_versions`, `crypto_tokens`). `/crypto-keys` create / rotate
  / revoke / list with the destination-credential role rules; DEKs are
  generated server-side, wrapped with the master key, never returned and
  never audited (audit carries name, label, version). **Settings → Data
  keys** page.
- *Steps:* `$crypto` `{op: encrypt|decrypt|tokenize|detokenize, keyRef,
  alg?, format?, persistDecrypted?, $from | $fromResponse+path}` as a
  standalone value (payload, path, query, headers) or the last step of a
  field pipeline; JSON Schema, Zod, save-time validation; designer
  **Protect** steps and a Field-panel section for path/query/header values.
- *Trusted tier only:* the workflow renders slots and markers; the
  `CallEndpoint` activity loads the key by name and version from Postgres,
  computes results into a send-only copy and zeroes keys. The Python
  sandbox never sees `$crypto` (and refuses it). Templates with `$crypto`
  are not chunk-eligible.
- *Formats:* `mpenc1:<version>:<base64url>` (AES-256-GCM, AAD binds key and
  version) and `tok1_<26 base32>` with an HMAC-keyed vault; tokens are
  stable per (key, value) across rotation; old versions keep decrypting.
- *Redaction:* job records show `<encrypted with KEY>` placeholders;
  decrypted values are scrubbed from responses, receipts and errors unless
  `persistDecrypted: true`; preview and dry-run show placeholders and never
  run crypto.
- *Evidence:* Rust route tests (`apps/api/tests/crypto_keys.rs`), Go unit
  tests (`internal/fieldcrypto`, `internal/template/crypto_test.go`,
  `internal/activities/crypto_test.go`), the workflow test
  `TestCryptoKeysNeverEnterActivityInputsOrHistory`, the Postgres vault test
  `TestPGCryptoVaultTokenizeDetokenizeAndRotation`, rule-schema vitest,
  designer model tests, transform-worker pytest.

*Not built (P1 / out of scope):* external KMS / HSM providers (AWS KMS, GCP
KMS, Azure Key Vault, Vault transit) and dual control; protecting source
fields at rest in `job_rows.row_json` (it still holds the source record for
retries); re-wrapping data keys on a master-key change (no admin command
re-wraps secrets or keys yet); un-revoke; format-preserving encryption;
running crypto in previews. See
[security.md](security.md#field-level-data-keys-crypto-bl-005).

---

### BL-006 — Notify a person when a job (or batch) fails

| Field | Value |
|-------|--------|
| **Status** | `in progress` — implemented-unverified (P7, 22 Oct 2026) |
| **Priority** | P0 (ops) |
| **Added** | 2026-08-07 |
| **Related** | Prometheus `JobFailedRowsRatio` ([prometheus-alerts.yml](../infra/prometheus-alerts.yml)); audit log; SSE job stream |

**Problem**

Failure is visible in the Jobs UI and (if Grafana/Alertmanager is wired)
via infra metrics alerts. There is **no product feature** to notify a named
person or channel when *this* job/batch/schedule fails (email, Slack, Teams,
webhook, PagerDuty).

**Outcome**

Configurable notification targets (org or schedule/job scoped):

- On job status → `failed` / `cancelled`, or failed-row ratio above threshold
- On batch → `failed` / `quarantined` / `partial`
- Channels: webhook (P0), email/Slack (P1)
- Payload includes job/batch id, source summary, error excerpt, deep link

**Notes**

Ops can approximate today with Alertmanager → Slack on `JobFailedRowsRatio`,
but that is cluster-wide metrics, not “email Alice when schedule Nightly fails.”

**Implementation (P7, implemented-unverified).** Organization-level channels
(signed webhook, Slack-compatible incoming webhook, SMTP email when
`SMTP_HOST`/`SMTP_FROM` are set) subscribe to `job.failed`, `job.unresolved`,
`job.stalled`, `job.sla_at_risk`, `batch.failed` (failed/partial/quarantined)
and `plan_run.failed`/`plan_run.blocked`. Events are captured by database
triggers in a transactional outbox with a stable event ID, fanned out once
per channel, retried with backoff and logged per attempt. Messages carry
identifiers, counts and a link, never row data, error text or credentials,
so the "error excerpt" above is deliberately left on the job page. Not yet:
schedule- or template-scoped subscriptions, Teams/PagerDuty adapters, a
failed-row-ratio threshold. See `docs/api.md` → Notifications and
`docs/evidence/P7_NOTIFICATIONS_THROUGHPUT.md`.

---

### BL-007 — Intake priority queues for watched buckets / SFTP

| Field | Value |
|-------|--------|
| **Status** | `implemented-unverified` (2026-11-02) |
| **Priority** | P1 (multi-tenant / cutover) |
| **Added** | 2026-08-07 |
| **Related** | Watched prefix `sort`: `lexical` \| `mtime` ([connectors](connectors.md#intake-priority-bl-007)); admission rule in [scheduling](scheduling.md#intake-priority-and-the-admission-queue-bl-007); knobs in [operations](operations.md#intake-admission-queue-bl-007); BL-008 SLA targets |

**Problem**

Under load, WatchPrefix lists new objects and starts children in list order
(lexical or mtime). There is **no** priority class so “VIP / SLA files” are
always drained before best-effort drops when workers are saturated.

**Outcome**

- Priority bands (e.g. `P0` / `P1` / `P2`) derived from prefix, filename
  pattern, object metadata/tags, or connector config lists
- Scheduler / worker admission: always start highest-priority pending
  packages/files first; fair-share optional so P2 is not starved forever
- Visible in UI: queued with priority + position

**Out of scope (initially)**

- Cross-org global priority preemption of in-flight jobs (cancel running
  low priority to free capacity) — separate, dangerous epic

**Implementation (2 Nov 2026, implemented-unverified).** Migration
`0034_intake_priority`: a band (0 = P0, 1 = P1 default, 2 = P2) with
`priority_source` and `priority_reason` on jobs and packages, an optional
band on schedules, `queue_state`/`queued_at`/`admitted_at` on jobs,
`admission_state` (fair-share counter and reported settings), and a
trigger that refuses any change to a recorded band.

- *Bands.* Watched files and packages take, in order, the schedule's band,
  the connector's `priority`, the connector's `priority_rules` (filename or
  key glob, first match), the object's metadata or tag `priority` (object
  store only), else P1 (`internal/priority`). Stage jobs take their
  package's band; plan-run jobs their schedule's. `POST /jobs` and
  `POST /batches` take an optional `priority`; Run again takes one, else
  the original's band, as its own choice.
- *Admission.* With `ADMISSION_MAX_RUNNING` > 0, a new `MigrationWorkflow`
  asks `AdmitJob` before loading its template and polls while the cap is
  reached. Next start: the oldest job of the highest waiting band; after
  `ADMISSION_FAIR_SHARE_EVERY` (default 4) consecutive starts that pass over
  waiting lower-band work, the longest-waiting lower-band job starts. The
  k-th oldest bypassed job starts within k×(N+1) starts. Running and paused
  jobs keep their slots (no preemption). Within one fire, a watch also
  starts new files and packages highest band first. Both workflow changes
  are behind `GetVersion`; long waits continue as new.
- *Visibility.* `/jobs/running` lists waiting jobs under `queue` in start
  order with `queue_position`, band, source, reason and wait; job, list,
  progress and package responses carry the band. Jobs page: **Waiting to
  start** in Running now, a Priority column, Queued status. Job page: queue
  place and rule, and the band with why. Metrics
  `intake_queued_jobs{band}`, `intake_admissions_total{band,how}`.
- *BL-008.* No second taxonomy: bands order intake only; SLA targets stay
  per template, and their clock includes queue time. Queued jobs are not
  reported as stalled.

Executed (2 Nov 2026, local): Go unit tests for band derivation, the
picker, `Drain` and the starvation bound (randomised, 200 trials); Go
workflow tests for the gate, continue-as-new on a long wait, ordering of six
concurrent jobs under a cap of 1 (fair share and strict), watch ordering and
pre-change histories; existing replay tests; Go Postgres integration
(`AdmitJob` ordering and cap on the real tables, recording, redelivery,
package inheritance, immutability); Rust unit and route tests
(`tests/intake_priority.rs`); web lint, type check and build.

Not done / not evidenced:

- No live-stack run: never exercised with real Temporal, several worker
  replicas or MinIO object metadata (the metadata read is untested against
  a real store).
- The queue is installation-wide; there is no per-organization fairness,
  and positions count other organizations' queued jobs.
- Queue wait counts toward the 24 h / 48 h execution timeouts of watched,
  plan-run and stage workflows; a job that cannot start in time fails.
- A freed slot is taken at the next poll (`ADMISSION_POLL_INTERVAL`, 15 s),
  not immediately; no signal wakes the next job.
- No UI to set a schedule's or connector's band (API only); no per-band SLA.
- Retries of existing jobs' rows and preview/preflight runs are not gated.

---

### BL-008 — Processing ETA + per-file / per-class SLA

| Field | Value |
|-------|--------|
| **Status** | `in progress` — implemented-unverified (P7, 22 Oct 2026) |
| **Priority** | P1 (program management) |
| **Added** | 2026-08-07 |
| **Related** | `PublishProgress.ETASeconds` field exists but is not a user-facing SLA product; progress SSE |

**Problem**

Users cannot set or see “this file must finish by 02:00” or get a reliable
completion estimate. Progress SSE exposes counters; an `etaSeconds` field
exists on the progress payload shape but there is no SLA policy, breach
alert, or ETA grounded in measured rows/sec + queue depth.

**Outcome**

- **ETA (P0):** job UI shows estimated completion from rolling rows/sec ×
  remaining rows (+ optional queue wait for watched intake)
- **SLA (P1):** attach policy to schedule, connector prefix, or object tag
  (e.g. max age from object `LastModified` → job finished, or wall-clock
  deadline). Breach → notification (BL-006) + badge on job/batch
- Document uncertainty (destination latency, retries, concurrency)

**Acceptance sketch**

1. Running job with 10k rows shows ETA that updates as throughput changes.
2. Object under `incoming/sla/` with 30m SLA; if not finished in 30m after
   discovery → notify + `sla_breached` flag.
3. ETA never claims false precision when sample size is tiny.

**Implementation (P7, implemented-unverified).** Per-job committed rows/sec
over a 5-minute sliding window of progress samples; ETA only with a known
denominator (`jobs.expected_rows` from a bounded counting pass over
registered files, or exact at end of ingestion) and a sustained rate,
otherwise `uncertain`/`unavailable` with the reason (criterion 3). Per-template
SLA target (wall clock from job creation) with `at_risk`/`breached` states that
raise `job.sla_at_risk`; shown on the job page and the executive view. Not yet:
SLA attached to schedules, connector prefixes or object tags; queue wait for
watched intake; criterion 2 (object age from discovery) is approximated by job
creation time.

---

### BL-009 — First-class agent / MCP surface

| Field | Value |
|-------|--------|
| **Status** | `implemented-unverified` (2026-11-02) |
| **Priority** | P1 (ecosystem) |
| **Added** | 2026-08-07 |
| **Related** | REST + `/openapi.json`; `POST /mapping-suggestions`; dry-run; `apps/mcp-server`; [agents.md](agents.md); migration 0035 |

**Problem**

External agents can already drive the platform via JWT + REST, but there is
**no MCP server**, no agent-oriented tool catalog, and no service account /
scoped API keys. NL template design exists only as `POST /mapping-suggestions`
(plus UI “Suggest mapping”), not as an always-on chat agent that runs jobs.

**Outcome**

- Optional MCP server exposing tools: login/token, list/create/publish
  templates, dry-run, start/pause job, list batches, trigger schedule,
  mapping-suggestions
- Machine identity (service account or long-lived API key with role)
- Documented “agent playbook” (idempotent publish, dry-run before job)
- Keep LLM output schema-validated (never execute unvalidated model JSON)

**Implementation (2026-11-02, implemented-unverified).**

Done:

- **Machine identity** (migration 0035): service accounts with a role,
  backed by a non-login `users` row (`account_kind = 'service'`), and
  scoped, long-lived API keys (`mpk_…`): SHA-256 hashed at rest, prefix
  shown, full key shown once, optional expiry, revocable, `last_used_at`,
  every change in Activity (the actor of a key's actions is the service
  account). Keys are bearer credentials on the existing REST API through the
  same `AuthUser` extractor as JWTs; the account's current role applies and
  each key's scopes are checked per route (unlisted routes need `*`).
- **Guards**: keys can never manage accounts or keys; a key may start a live
  (`standard`) job or re-run only on a template version a person published
  or activated (else `403`), test executions are always allowed.
- **Admin API** `/service-accounts…`, **Settings → Service accounts** page
  (FitPage / Panel / Pager, light and dark), and
  `migration-admin create-service-account` (prints the key once).
- **MCP server** `apps/mcp-server` (TypeScript, official SDK; stdio and
  stateless streamable HTTP): 22 tools — whoami; list / get / validate /
  create (idempotent) / publish (idempotent) templates; list Python
  modules; dry-run; upload, preflight, get preflight; start job (test or
  live, live needs `confirm_live` and can be disabled by the operator);
  pause / resume / cancel; job progress; list jobs, packages, schedules;
  trigger schedule; mapping suggestions; list exceptions. Strict Zod input
  schemas checked before any API call; template JSON validated against
  `packages/rule-schema` (JSON Schema + Zod) before create, publish and
  dry-run; compact, paged results. HTTP callers must authenticate (own key
  passed through, or a shared host token). Dockerfile, opt-in compose
  profile `mcp`, `make test-mcp`, CI job `mcp`.
- **Agent playbook** [agents.md](agents.md); api.md, security.md,
  install.md, USER_HANDBOOK.md §4a, development.md.
- Tests: Rust route tests on Postgres (`tests/service_accounts.rs`: role and
  scope limits, revoked / expired / disabled / forged keys, cross-org,
  editors refused, keys refused on key management, the live-job rule); MCP
  unit tests (every tool schema, validation) and integration against a
  stubbed API over in-memory, streamable HTTP and stdio.

Not done / open:

- Not verified against a running stack: the MCP integration test uses a
  stubbed API, not the real API with Temporal and the transform worker; no
  Playwright test for the Settings page.
- No "login/token" tool: agents use an API key, never a person's password.
- No MCP resources or prompts (the playbook is in the server's
  `instructions` and in agents.md), no MCP OAuth for the HTTP transport (a
  bearer key or host token instead), no rate limit per key.
- Key scopes cover routes by path prefix; a finer, per-action scope model
  and IP allow-lists per key are not implemented.
- The live-job rule covers `POST /jobs` and re-runs; packages, plan runs and
  schedules created by a key are not gated (agents should not be given
  `batches:write` or `schedules:write`).
- Not an always-on chat agent inside the product.

---

## Index

| ID | Title | Priority | Status |
|----|-------|----------|--------|
| BL-001 | Results export for BA analysis (CSV / Excel) | P0 | done |
| BL-002 | Jobs UI: show source file / batch context | P0 | done |
| BL-003 | Jobs UI: errors and response bodies for single-call templates | P0 | done |
| BL-004 | Edit payload (or source row) then retry | P1 | implemented-unverified (test executions) |
| BL-005 | Field-level encrypt / tokenize / decrypt + key management | P1 | implemented-unverified (P0 scope, 2026-11-02) |
| BL-006 | Notify a person when a job (or batch) fails | P0 | in progress (implemented-unverified) |
| BL-007 | Intake priority queues for watched buckets / SFTP | P1 | implemented-unverified (2026-11-02) |
| BL-008 | Processing ETA + per-file / per-class SLA | P1 | in progress (implemented-unverified) |
| BL-009 | First-class agent / MCP surface | P1 | implemented-unverified (2026-11-02) |
