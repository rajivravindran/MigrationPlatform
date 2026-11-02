# Operations

This runbook covers deploy, upgrade, day-2 operations, and incident response.

## Kubernetes deployment

### Prerequisites

- Kubernetes 1.27+ with an Ingress controller (nginx/traefik).
- A managed Postgres 15+ or the bundled chart (`postgresql.enabled=true`).
- Temporal server reachable over gRPC (recommend Temporal Cloud for prod).
- MinIO or S3-compatible object storage.
- An OTLP collector reachable as `otel-collector.<namespace>:4317` (the
  chart points `OTEL_EXPORTER_OTLP_ENDPOINT` there; it does not install
  one).

### Install

The chart is `infra/k8s/helm` (Postgres, Redis, MinIO and Temporal are
optional subcharts). Secrets come from values and are rendered into the
Secret `<release>-migration-platform-secrets`, which every pod loads:
`secrets.masterKey` (`MASTER_KEY`), `secrets.bridgeToken` (`BRIDGE_TOKEN`,
required, at least 32 characters), `secrets.jwtPrivateKey` /
`secrets.jwtPublicKey` (PEM; the API reads them from `/run/secrets/`), and
optionally `secrets.licenseServerToken` and `secrets.masterKeyPrev`.
`DATABASE_URL`, `REDIS_URL` and `TEMPORAL_ADDRESS` are derived from the
release in the ConfigMap `<release>-migration-platform-env`.

```bash
openssl genpkey -algorithm RSA -out jwt_private.pem -pkeyopt rsa_keygen_bits:2048
openssl rsa -in jwt_private.pem -pubout -out jwt_public.pem

helm dependency build infra/k8s/helm
helm upgrade --install migration infra/k8s/helm \
  --namespace migration --create-namespace \
  -f infra/k8s/helm/values.yaml -f infra/k8s/helm/values-prod.yaml \
  --set secrets.masterKey="$(openssl rand -base64 32)" \
  --set secrets.bridgeToken="$(openssl rand -hex 32)" \
  --set-file secrets.jwtPrivateKey=jwt_private.pem \
  --set-file secrets.jwtPublicKey=jwt_public.pem
```

Keep the master key: everything stored encrypted needs it. A
`pre-install,pre-upgrade` hook Job (`<release>-migration-platform-migrate`)
runs `/app/migration-admin migrate` before the Deployments roll.

### Post-install bootstrap

The admin CLI is `/app/migration-admin` in the API image (`/app` is not on
`PATH`). With release `migration` the API Deployment is
`migration-migration-platform-api`:

```bash
API=deploy/migration-migration-platform-api
kubectl -n migration exec $API -- /app/migration-admin create-org --name "Production"
kubectl -n migration exec $API -- /app/migration-admin create-user --org 1 --role admin \
  --email "ops@example.com" --password "$(openssl rand -hex 24)"
```

`create-user` does not check password strength; generate one as above.

## Upgrades

1. Review the change: `helm template` (or the `helm diff` plugin) against
   the running release.
2. `helm upgrade ...` with the same values. The `pre-upgrade` hook reruns
   migrations first.
3. Watch Temporal UI for stuck Workflows.
4. Roll back with `helm rollback migration` if SLOs regress (migrations
   are not rolled back; read the release notes before downgrading).

## Backups

With `backup.enabled` (default), the CronJob
`<release>-migration-platform-pg-backup` runs `backup.schedule` (default
`0 2 * * *`, 02:00 UTC), uploads `pg_dump --format=custom` to
`s3://<backup.bucket>/pg/migration-<UTC timestamp>.dump` at
`backup.endpoint`, and deletes dumps older than `backup.retentionDays`
(default 14). It reads S3 credentials from the Secret named by
`backup.accessKeySecretRef` / `backup.secretKeySecretRef` (default
`migration-backup-s3`), which you create.

### Restore

```bash
kubectl -n migration scale deploy --all --replicas=0
# from a pod with psql/pg_restore and the AWS CLI:
aws --endpoint-url "$S3_ENDPOINT" s3 cp s3://migration-backups/pg/migration-20260418T020000Z.dump /tmp/
pg_restore --clean --if-exists -d migration /tmp/migration-20260418T020000Z.dump
# then scale the platform back up (release `migration`):
kubectl -n migration scale deploy migration-migration-platform-api --replicas=2
kubectl -n migration scale deploy migration-migration-platform-orchestrator --replicas=2
kubectl -n migration scale deploy migration-migration-platform-transform-worker --replicas=2
```

Full restore runbook (with Temporal resetworkflow guidance) lives in
`docs/runbooks/restore.md`.

## Day-2 operations

### Job stuck in `running`

1. Check Temporal Web: is the Workflow still heartbeating? If not, inspect
   history for a terminal failure.
2. Check orchestrator pod logs:
   `kubectl logs -l app.kubernetes.io/component=orchestrator --tail=200`.
3. Look at Grafana → "Migration Platform — Overview" → "Temporal backlog".
4. If a pod is wedged, `kubectl delete pod` it; Temporal resumes cleanly.
5. If Postgres is the culprit, look at `pg_stat_activity` for long queries
   on `job_rows`; all row writes use `INSERT ... ON CONFLICT DO NOTHING` so
   blocking is unusual.

### Notifications (BL-006 / R14) and throughput sampling

API environment (all optional):

| Variable | Default | Purpose |
| -------- | ------- | ------- |
| `APP_BASE_URL` | `http://localhost:3000` | Base of the links in messages. Set it to the URL operators open. |
| `NOTIFY_WORKER_ENABLED` | `true` | Run sampling, stall/SLA monitoring and delivery in this replica. Safe on every replica. |
| `NOTIFY_TICK_SECS` | `5` | Delivery pass interval. |
| `PROGRESS_SAMPLE_SECS` | `15` | Progress sample interval (throughput/ETA/stall input). |
| `NOTIFY_MAX_ATTEMPTS` | `8` | Attempts before a delivery is marked failed. |
| `NOTIFY_BACKOFF_BASE_SECS` | `30` | First retry delay; doubles per attempt, capped at 1 h. |
| `SMTP_HOST`, `SMTP_FROM` | unset | Both required to offer email channels. |
| `SMTP_PORT`, `SMTP_USERNAME`, `SMTP_PASSWORD`, `SMTP_SECURITY` | `587`, –, –, `starttls` | `SMTP_SECURITY` is `starttls`, `tls` or `none` (local relay only). |
| `ALLOW_PRIVATE_DESTINATIONS` | `false` | Also lets webhook/Slack targets resolve to private or loopback addresses and use `http`. |

Webhook and Slack targets are resolved and checked against the egress
policy at save time and on every send; the connection is pinned to the
checked address and redirects are not followed. Webhook signing keys and
Slack incoming-webhook URLs are encrypted with `MASTER_KEY` in `secrets`
(kind `internal`); rotating the master key must re-encrypt them like any
other secret.

Runbook:

1. **"Alerts failed to deliver" on the executive view.** Open Settings →
   Notifications → Recent deliveries. The last error says whether the
   receiver refused (HTTP 4xx: fix the receiver or the URL; not retried),
   was unavailable (5xx/429/timeout: retried with backoff), or the target
   was refused by egress policy. After fixing, use **Retry** (same event ID,
   so the receiver can drop a repeat) or **Send test**.
2. **Backlog not draining** (`migration_notification_backlog` rising): check
   API logs for `notification delivery pass failed` / `fan-out failed`, and
   that at least one replica has `NOTIFY_WORKER_ENABLED` on.
3. **ETA shows "unavailable"** with "total row count is not known": the
   source is not a registered csv/json/xml file, the counting pass exceeded
   45 s or 5M rows, or the orchestrator predates this change. It becomes
   exact when ingestion reaches the end. "Progress samples are stale" means
   no replica is sampling.
4. A notification failure never changes a migration's outcome: capture is a
   trigger that swallows its own errors, and delivery state is separate.

Deploying: apply migration `0017_notifications_throughput.sql` (adds
triggers on `jobs`, `batches`, `plan_runs`) before rolling the API; the
orchestrator change (recording `jobs.expected_rows`) needs the same
migration and is otherwise independent.

### High failure rate

1. Alert `JobFailedRowsRatio` (`infra/prometheus-alerts.yml`) fires when a
   job fails more than 5% of its rows for 10 min.
2. Find the job and its destination: Grafana → "Migration Platform — Job
   Throughput" → "Rows failed / sec", then the job's page.
3. Pause the job: `POST /jobs/{id}/pause`.
4. Inspect a few failed rows: `GET /jobs/{id}/rows?status=failed`.
5. When the downstream is healthy, resume or `POST /jobs/{id}/retry-failed`.

### Schedule never fires

1. `GET /schedules/{id}` — confirm `enabled=true` and `next_run_at` is set.
2. Open Temporal Web → Schedules → see last 5 actions; if "skipped: another
   run active" repeats, switch `overlap_policy` to `buffer_one`.
3. Check timezone; Temporal runs in `spec_json.timezone`, not cluster UTC.

### Rotating the master key

`MASTER_KEY` wraps every stored credential (destination, connector, LLM and
notification secrets) and every data key (`crypto_key_versions`) and
token-vault lookup key (`crypto_keys`). The API and the orchestrator both
read it.

1. Generate a new key (`openssl rand -base64 32`). Set it as `MASTER_KEY`
   and the current one as `MASTER_KEY_PREV` (Helm: `secrets.masterKey` and
   `secrets.masterKeyPrev`; compose: the `api`, `orchestrator` and `migrate`
   environments).
2. Restart the API **and** the orchestrator. New writes use the new key;
   reads try `MASTER_KEY`, then `MASTER_KEY_PREV`. The API logs a warning
   while `MASTER_KEY_PREV` is set.
3. Re-wrap everything:
   `/app/migration-admin rotate-secrets --dry-run` (counts, changes nothing),
   then `/app/migration-admin rotate-secrets` (`--batch-size n`, default
   200). It prints a JSON report per kind (`scanned`, `current`,
   `rewrapped`, `cleared` for revoked credentials whose value was wiped,
   `unreadable`) and records a `master_key rewrap` Activity entry per
   organization and batch it changed. It is idempotent: if it stops, run
   it again. It exits non-zero if any value opens with neither key.
4. When it reports nothing left to re-wrap ("MASTER_KEY_PREV can be
   removed"), remove `MASTER_KEY_PREV` and restart the API and the
   orchestrator.

### Rotating the JWT signing key

The API signs with one RSA keypair (`JWT_PRIVATE_KEY_PATH` /
`JWT_PUBLIC_KEY_PATH`; Helm `secrets.jwtPrivateKey` / `secrets.jwtPublicKey`).
Generate a new pair, update the values or files, and restart the API.
Tokens signed with the old key are refused at once, so everyone signs in
again (tokens live 12 h). There is no dual-key period or JWKS endpoint.

## Cost controls

- Replica counts are set in Helm / Compose. There is no shard-queue
  custom metric and no HPA on it: one job is one sequential workflow.
- `DESTINATION_RPS` / activity timeouts bound how long a stalled
  destination holds a worker slot.

### Destination rate limits: interim per-process budget

The orchestrator's limiter (`internal/security/ratelimit.go`) is an in-memory
token bucket per destination host **in each worker process**. It is not a
destination-wide guarantee: N replicas allow about N times the configured
rate, and one host may serve several separately limited destination accounts.

`DESTINATION_RPS` and `DESTINATION_BURST` are therefore read as the
deployment-wide budget per host, and each worker enforces
`DESTINATION_RPS / DESTINATION_RATE_WORKERS` (burst divided likewise, minimum
1). Set `DESTINATION_RATE_WORKERS` to the **maximum** number of orchestrator
processes that can run (the HPA `maxReplicas`, 40 in the default chart). With
fewer replicas the budget is under-used; it is never exceeded unless more
processes run than declared. The worker logs its share at startup
(`destination rate budget per host`). Verify the combined outbound rate with
several workers against a counting fixture before relying on any figure; a
coordinated quota at the dispatch seam is the planned replacement (R15,
architecture review A6).

### Coordinated destination quota (supersedes the per-process budget)

With `DESTINATION_QUOTA_MODE=coordinated` (the default) or `local`, the
per-process host limiter above is not installed: the destination quota
(`internal/quota`, architecture.md "Destination admission") keys budgets by
organization and destination account and shares them across replicas
through Redis. During a Redis outage each worker falls back to
`rate / DESTINATION_QUOTA_FALLBACK_DIVISOR` (default
`DESTINATION_RATE_WORKERS`); keep it at the maximum replica count and watch
`destination_quota_degraded`. `DESTINATION_QUOTA_MODE=off` restores the
interim per-process budget.

### Row chunks: one job across every replica

Since WS5 (DEF-009, DEF-012) the rows of a job run in `ProcessRowChunk`
activities on the `migration-row-chunks` task queue, which every
orchestrator replica polls, instead of one activity per call inside the
job's workflow. Adding replicas makes one large job faster until the
destination quota caps it; a sequential template (no
`execution.rows: independent`) still runs one chunk at a time, in order, on
one worker at a time, but without the per-row Temporal round trips.

| Variable | Default | Meaning |
|---|---|---|
| `ROW_CHUNKS` | `on` | `off` keeps rows inside the workflow (per-row activities). Takes effect for runs started after the change; runs in flight finish the way they started. |
| `ROW_CHUNKS_MAX_ACTIVE` | `8` | Chunks (500-row batches) of one job in flight at once for independent-row templates (1–64). |
| `ROW_CHUNKS_PER_WORKER` | `16` | Chunk activities one replica runs at once (its slots on the chunk queue). Control-plane activities keep `ACTIVITY_CONCURRENCY` on the `migration` queue. |
| `ROW_CHUNK_ROW_SLOTS` | `256` | Rows one replica processes at once across its chunks (0: only each chunk's `maxParallelRows`). |

A replica that dies mid-chunk is noticed by the chunk's 10 s heartbeat
timeout; the chunk is retried on another replica, which counts the rows
the lost attempt recorded and sends nothing twice (operation ledger).
Watch `row_chunks_total{outcome}`, `row_chunk_rows_total{how}` and
`row_chunk_rows_in_flight` per pod to see how a job's work spreads.
- Activity (`audit_log`) is never pruned automatically; run
  `migration-admin audit-prune --org <id>` (keeps `AUDIT_RETENTION_DAYS`,
  default 2555). Uploaded files and results in object storage have no
  lifecycle rule from the chart; set one on the bucket.

### Database connections

Every orchestrator replica opens a pool of up to `DB_MAX_CONNECTIONS`
connections (default 32; `pool_max_conns` in `DATABASE_URL` wins), and every
API replica up to its own `DB_MAX_CONNECTIONS` (default 16). Temporal's
stores take about 45 more when Temporal shares the server (Compose). Keep

    orchestrator replicas × 32 + API replicas × 16 + Temporal + admin tools

under Postgres `max_connections`. When the limit is reached, new
connections fail with `FATAL: sorry, too many clients already`: rows whose
ledger attempt could not be opened are marked failed (nothing was sent;
retry them), and a chunk that cannot record an outcome fails its job
(DEF-029, DEF-030). Compose sets `max_connections=300`, enough for
`--scale orchestrator=4`; the Helm chart's bundled Postgres keeps the
default 100, which its default replica counts already exceed — size
`postgresql.primary.extendedConfiguration` (`max_connections = …`) and the
pools together, or put PgBouncer in front, before scaling.

### Intake admission queue (BL-007)

Without a cap every job starts as soon as its workflow does. To keep a
burst of watched files from all starting at once, and to start the
important ones first, cap the running jobs; the rest wait in a queue
ordered by priority band. The exact rule is in
[scheduling](scheduling.md#admission).

| Variable | Default | Meaning |
|---|---|---|
| `ADMISSION_MAX_RUNNING` | `0` | Jobs that may run at once across the installation (every replica, every organization). `0` = no cap, nothing queues. Paused jobs keep their slot. |
| `ADMISSION_FAIR_SHARE_EVERY` | `4` | Consecutive starts that may pass over waiting lower-band jobs before the longest-waiting lower-band job starts. `0` = strict priority (P2 waits until P0 and P1 are empty). |
| `ADMISSION_POLL_INTERVAL` | `15s` | How often a queued job asks for a slot (1s–10m). A freed slot goes to the next job in the rule's order whichever queued job polls, and that job notices at its own next poll, so a job starts at most about one interval after its slot frees. |

Every replica must use the same values: each gate call records them in
`admission_state`, and the API shows the last ones reported.

Sizing: set `ADMISSION_MAX_RUNNING` to how many jobs the destinations and
the chunk workers can serve at useful speed together (with row chunks, a
job of an independent-row template uses up to `ROW_CHUNKS_MAX_ACTIVE`
chunk slots). Too low leaves workers idle; the cap is on jobs, not rows.

Watch `intake_queued_jobs{band}` (waiting jobs per band at the last
decision) and `intake_admissions_total{band,how}` (`how` = `head` or
`fair_share`). Queued jobs show in **Jobs → Running now → Waiting to
start** with their place, band and reason.

Rollout: deploy every orchestrator replica (and the API, whose migration
0034 adds the columns) before setting `ADMISSION_MAX_RUNNING`. The gate and
the watch ordering are versioned workflow changes (`admission-queue`,
`watch-intake-priority`): runs started before the upgrade replay as they
were and never queue, and jobs already running count against the cap.

Waiting counts toward a job's workflow execution timeout where it has one:
24 h for a watched file, a plan run or each package stage, and 48 h for a
package's own workflow. A job that cannot start within it times out and the
reconciler fails it, so keep the cap high enough that the queue drains
within hours. Jobs started through the API (upload, Run again) have no
execution timeout.

## Deploying the 19 October 2026 P0 changes

Order matters:

1. Apply migration `0011_integrity_contracts.sql` first. Workers and the API
   read the new columns (`operations.decision_generation`,
   `jobs.outcome_revision`, `jobs.control_*`) unconditionally.
2. Roll the orchestrator workers and the API together. Pause/resume needs the
   bridge's `/v1/workflows/query` endpoint; on an older bridge the API
   records the command and returns 409 "recorded but not confirmed" until the
   reconciler converges it.
3. Mixed orchestrator versions are safe for batch finalisation (both the
   counter status and `DeriveFromStages` are sent). Running workflows pick up
   row-level pause and batch sizing only after their next continue-as-new.

Before rolling the orchestrator *back* past this change, run
`migration-admin merge-cursors` (ADR 0005).
