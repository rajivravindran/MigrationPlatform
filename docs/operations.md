# Operations

This runbook covers deploy, upgrade, day-2 operations, and incident response.

## Kubernetes deployment

### Prerequisites

- Kubernetes 1.27+ with an Ingress controller (nginx/traefik).
- A managed Postgres 15+ or the bundled chart (`postgresql.enabled=true`).
- Temporal server reachable over gRPC (recommend Temporal Cloud for prod).
- MinIO or S3-compatible object storage.
- An OTLP endpoint (this chart ships a collector by default).

### Install

```bash
helm repo add migration-platform ./infra/helm
kubectl create namespace migration
kubectl -n migration create secret generic migration-platform \
  --from-literal=JWT_SIGNING_KEY="$(openssl rand -hex 64)" \
  --from-literal=AES_MASTER_KEY="$(openssl rand -hex 32)" \
  --from-literal=DATABASE_URL="postgres://migration:...@pg:5432/migration" \
  --from-literal=TEMPORAL_ADDRESS=temporal.svc:7233

helm install migration ./infra/helm/migration-platform -n migration \
  -f infra/helm/values.prod.yaml
```

Helm applies in order: CRDs → secrets/configmaps → **init Job** that runs
`migration-admin migrate` → Deployments → Services/Ingress/HPA/PDB →
CronJobs (backups).

### Post-install bootstrap

```bash
kubectl -n migration exec deploy/migration-api -- \
  migration-admin create-org --name "Production" --slug prod
kubectl -n migration exec deploy/migration-api -- \
  migration-admin create-user --org 1 --role admin \
  --email "ops@example.com" --password "$(openssl rand -hex 24)"
```

## Upgrades

1. `helm diff upgrade migration ./infra/helm/migration-platform -f values.prod.yaml`
2. Scale orchestrator to `minReplicas` just below the target to guarantee
   headroom during rollout.
3. `helm upgrade ...`. The `preUpgrade` Helm hook reruns migrations.
4. Watch Temporal UI for stuck Workflows (usually none; all activities idempotent).
5. Roll back with `helm rollback migration` if SLOs regress.

## Backups

A CronJob `migration-pg-backup` runs daily at 02:00 UTC, stores
`pg_dump --format=custom` into MinIO under `backups/<yyyy-mm-dd>/`, and
retains 30 days (configurable).

### Restore

```bash
kubectl -n migration scale deploy --all --replicas=0
kubectl -n migration exec -it deploy/postgres -- bash
# inside:
aws s3 cp s3://migration-backups/2026-04-18/migration.dump /tmp/
pg_restore --clean --if-exists -d migration /tmp/migration.dump
# then:
kubectl -n migration scale deploy migration-api --replicas=2
kubectl -n migration scale deploy migration-orchestrator --replicas=2
kubectl -n migration scale deploy migration-transform-worker --replicas=2
```

Full restore runbook (with Temporal resetworkflow guidance) lives in
`docs/runbooks/restore.md`.

## Day-2 operations

### Job stuck in `running`

1. Check Temporal Web: is the Workflow still heartbeating? If not, inspect
   history for a terminal failure.
2. Check orchestrator pod logs: `kubectl logs -l app=migration-orchestrator --tail=200`.
3. Look at Grafana → "Migration / Overview" → Shard backlog panel.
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

1. Alert `MigrationHighFailureRate` fires at `failed/total > 0.5%` for 10 min.
2. Identify the endpoint via the Grafana "Per-destination" panel.
3. Pause the job: `POST /jobs/{id}/pause`.
4. Inspect a few failed rows: `GET /jobs/{id}/rows?status=failed`.
5. When the downstream is healthy, resume or `POST /jobs/{id}/retry-failed`.

### Schedule never fires

1. `GET /schedules/{id}` — confirm `enabled=true` and `next_run_at` is set.
2. Open Temporal Web → Schedules → see last 5 actions; if "skipped: another
   run active" repeats, switch `overlap_policy` to `buffer_one`.
3. Check timezone; Temporal runs in `spec_json.timezone`, not cluster UTC.

### Rotating the AES master key

1. Generate a new key; update the Secret with both `AES_MASTER_KEY` and
   `AES_MASTER_KEY_PREV`.
2. Restart the API (`kubectl rollout restart deploy/migration-api`). New
   writes use the new key; reads try current then previous.
3. Run `migration-admin rotate-secrets` to rewrap all `secrets.ciphertext`.
4. Remove `AES_MASTER_KEY_PREV` from the Secret.

### Rotating JWT keys

1. `migration-admin rotate-jwt` generates a new RSA keypair in `jwt_keys`.
2. The API publishes both kids in `/.well-known/jwks.json`.
3. After `JWT_OLD_KEY_TTL` (default 24h), the old key is archived.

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
- `job_rows` hot columns are indexed; cold audit data is pruned after 180d.
- Set `storage.retention.daysInput=30` and `daysResults=90` in values.yaml.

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
