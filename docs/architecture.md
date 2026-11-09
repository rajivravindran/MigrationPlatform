# Architecture

## 30 second summary

Rule templates (authored in the UI) describe a source, preprocess steps,
payload mapping, and an HTTP destination. A **Migration Job** materialises a
template against a specific source (uploaded file or connector). A Go-based
Temporal **worker pool** drives the job: ingest rows, hand off batches to a
Python transform worker, POST to the destination, and persist row-level
outcomes. Redis powers progress pub/sub for the SSE stream; Postgres stores
jobs, rows, templates, connectors, audit log, and schedules. Recurring jobs
are implemented via Temporal **Schedules**.

## Components

```
 ┌──────────┐    HTTP/JSON     ┌─────────────┐   gRPC     ┌─────────────────┐
 │ Next.js  │ ───────────────▶ │  Rust API   │ ─────────▶ │ Temporal Server │
 │  (web)   │ ◀─── SSE ─────── │  (axum)     │            └────────┬────────┘
 └────┬─────┘                  │             │                     │ task q's
      │ uploads                │             │                     ▼
      ▼                        │             │            ┌─────────────────┐
 ┌──────────┐                  │             │            │ orchestrator-go │
 │  MinIO   │◀── S3 API ──────▶│             │            │ workers (Go)    │
 │  (S3)    │                  │             │            └──────┬──────────┘
 └────┬─────┘                  │             │                   │ gRPC
      │ reads                  │             │                   ▼
      ▼                        │             │            ┌─────────────────┐
 ┌──────────┐      sqlx        │             │            │ transform-worker │
 │ Postgres │◀────────────────▶│             │            │ Python sandbox   │
 └──────────┘                  │             │            └──────────────────┘
                               │             │   pub/sub
                               │             │◀──────┐   ┌──────────┐
                               └──────┬──────┘       └───│  Redis   │
                                      │                  └──────────┘
                                      │  OTLP
                                      ▼
                              ┌──────────────────┐
                              │ OTEL Collector   │──▶ Prometheus / Loki / Tempo ──▶ Grafana
                              └──────────────────┘
```

## Data flow for one job

1. **Start**: `POST /jobs` resolves the source the caller's organization
   owns, writes a `jobs` row (`pending`), and starts `MigrationWorkflow`.
   The job becomes `running` only while it is still `pending`; a fast
   finish is not overwritten.
2. **Ingest**: 500-row batches. The connector streams from the registered
   source; a typed checkpoint (`offset`, `nextRowIndex`, totals, source
   version) is carried through continue-as-new when history grows.
3. **Row chunks (DEF-009 / DEF-012).** One job is one workflow run at a
   time, but its rows are not processed by that workflow. Each ingested
   batch (≤ 500 rows) is handed to one `ProcessRowChunk` activity on the
   `migration-row-chunks` task queue, which every orchestrator replica
   polls, so the chunks of one job spread over every worker and the
   per-row Temporal round trips (one activity per call and per outcome)
   become plain function calls inside the activity
   (`activities/chunk.go`, `workflows/chunked_rows.go`). The workflow reads
   the next batch while chunks run and records only one activity per
   chunk, so its history stays bounded; before it continues as new it
   drains every chunk it dispatched, so the checkpoint never skips or
   repeats a row.
   - Templates without `execution.rows = "independent"` keep strict source
     order: one chunk at a time, one row in flight, each row's outcome
     recorded before the next starts. Such a job uses one worker at a time.
   - Templates that declare `execution: {"rows": "independent",
     "maxParallelRows": N}` (N ≤ 64, default 4) run up to
     `ROW_CHUNKS_MAX_ACTIVE` chunks at once, each with up to N rows in
     flight; the coordinated destination quota (below) is the only rate
     limiter.
   - Operation identities, idempotency keys and the row/step attempt ids
     are the same as in the per-row loop, so a chunk retried after worker
     loss (heartbeat timeout) skips the rows the lost attempt recorded,
     replays receipts for operations it sent and sends nothing twice (ADR
     0003). A pause cancels the running chunks: no further row starts,
     rows in flight finish, the rest run first after the resume.
   - Templates whose payloads use `$py` stay on the per-row path inside
     the workflow (`workflows/parallel_rows.go` for independent rows):
     their expressions are evaluated on the Python task queue. So does a
     deployment with `ROW_CHUNKS=off`, and every history recorded before
     the change (`workflow.GetVersion("row-chunks")`, consulted only when
     `LoadTemplate` reports chunks enabled).
   - Live progress (DEF-008): the `job_rows` trigger keeps
     `jobs.totals_json` counts exact per row (migration 0027); the
     workflow writes `totals_json.execution` (mode, chunks created / active
     / done / total, workers) at most every 2 s; the API's sampler reads
     those counts for rate and ETA, never scanning `job_rows`.
   The legacy `concurrency` field is accepted and not enforced.
4. **Per-row**:
   1. Template preprocess (if any) runs on the Python transform worker.
   2. Each step is rendered and sent by `CallEndpoint`. Delivery is
      `idempotent`, `lookup` or `manual` (ADR 0003). There is no circuit
      breaker: retries follow the template's `retry` policy (5xx / 429 /
      transport-before-headers). Before the ledger opens an attempt,
      `CallEndpoint` takes a token from the destination quota (below); a
      429 blocks that quota for `Retry-After` for every worker and the
      activity retry is scheduled after it.
   3. `PersistOutcome` / `PersistStepOutcome` write the ledger. A
      persistence error stops the chain.
   4. `PublishProgress` updates totals and Redis SSE.
5. **Control**: pause/resume/cancel are Temporal signals and conditional
   status updates. Row retry is one `RetryRowWorkflow` / `RetryFailedRowsWorkflow`
   per job at a time. Export retry is `ExportResultsWorkflow` and makes no
   destination calls.
6. **Completion**: `FinalizeJob` records the outcome on every exit
   (including cancel) on a disconnected context. Results are then exported.
   Jobs left non-terminal are repaired by the reconciler (ADR 0004).

## Storage model

- Postgres: `organizations`, `users`, `rule_templates`, `jobs`, `job_rows`
  (hash partitioned by `job_id`), `connectors`, `secrets`,
  `audit_log`, `schedules`, `schedule_runs`.
- MinIO/S3: raw input uploads under `uploads/<content_hash>/<original_name>`;
  connector "watched_prefix" scans user buckets with a cursor in
  `connectors.config_json.cursor`.
- Redis: pub/sub channel `job:{id}:progress` (processed/failed counters).
  There is no per-row events channel and no Redis lock for schedule
  triggers (Temporal schedule overlap policy owns that).

## Fault tolerance

- Temporal persists every workflow event; orchestrator pods are stateless.
- Destination delivery policy (ADR 0003) decides whether an unknown
  outcome is retried, looked up, or left `unresolved`. An idempotency
  header is not enough on its own if the destination ignores it.
- Ingest carries a typed checkpoint through continue-as-new so a large
  file does not restart at row zero.
- File uploads are content-hashed; the same file re-uploaded is deduped.
- HPA + PDB keep the orchestrator pool above min replicas; node drains
  wait for active activities to heartbeat-complete.
- Destination quota (`internal/quota`) degrades rather than fails: if Redis
  is unreachable each worker admits requests at `rate / fallback divisor`
  per process, sets `destination_quota_degraded` and logs it, and probes
  Redis again after 5s.

## Destination admission (architecture review A6)

Every destination request — send or lookup — takes one token from a
budget keyed by **organization + destination account**:
`destination.quota.key` when declared, otherwise the destination host plus
the auth `secretRef`. Budgets are never shared across organizations.

- **Coordinated** (default): one token bucket per budget in Redis,
  updated by an atomic Lua script that reads Redis `TIME` (no worker clock
  skew). Any number of workers together admit at most `rate·t + burst`.
- **Backpressure**: a caller without a token sleeps (heartbeating) and
  retries, up to `DESTINATION_QUOTA_MAX_WAIT` and never into the last 35s
  of the activity's deadline. Only then it returns the retryable
  `DestinationQuotaWait` error; nothing was sent and no ledger attempt was
  opened, because admission precedes `operations` lease acquisition.
- **Fairness**: jobs active on a budget in the last 2s each get a
  sub-bucket of `rate/n`; a job may also take spare shared tokens (≥ half
  the burst) so idle shares are not wasted.
- **429 / Retry-After**: the budget is blocked for Retry-After (default
  1s, cap 60s) for every worker, emptied, and its rate multiplied by 0.5
  (at most once per second, floor 5%), recovering by 5% of the configured
  rate per second. The activity's next retry is scheduled after
  Retry-After (`NextRetryDelay`).
- **Rate declarations**: when active jobs declare different rates for one
  key, the lowest wins; a higher one applies after the lower declaration
  has been unused for 60s.
- The interim per-process host limiter (`security.HostLimiter`,
  `DESTINATION_RPS / DESTINATION_RATE_WORKERS` per worker) is installed only
  when `DESTINATION_QUOTA_MODE=off`; the quota supersedes it, and its
  fallback applies the same per-process share during a Redis outage.

Redis ≥ 5 is required (scripts call `TIME` and write). Keys are
`mpq:{<hash>}:bucket|jobs|job:<id>` (one Cluster hash slot) and expire
after 10 minutes idle.

## Scaling knobs

| Knob                               | Where                          | Default |
| ---------------------------------- | ------------------------------ | ------- |
| Ingest batch size (= chunk size)   | Workflow constant              | 500     |
| Rows in flight per chunk           | Template `execution`           | 1 (sequential); 4 when `rows: independent`; max 64 |
| Row chunks                         | `ROW_CHUNKS`                   | `on` (`off`: rows run inside the workflow) |
| Chunks of one job in flight        | `ROW_CHUNKS_MAX_ACTIVE`        | 8 (max 64; sequential templates always 1) |
| Chunk activities per worker        | `ROW_CHUNKS_PER_WORKER`        | 16 (the `migration-row-chunks` queue's activity slots) |
| Rows in flight per worker          | `ROW_CHUNK_ROW_SLOTS`          | 256 (0 = per-chunk limit only) |
| Destination quota per account      | Template `destination.quota` (`key`, `requestsPerSecond`, `burst`) | deployment default |
| Destination quota mode             | `DESTINATION_QUOTA_MODE`       | `coordinated` (`local`, `off`) |
| Default quota rate / burst         | `DESTINATION_QUOTA_DEFAULT_RPS` / `_BURST` (fall back to `DESTINATION_RPS` / `DESTINATION_BURST`) | 50 / 100 |
| Fallback divisor (Redis down, `local`) | `DESTINATION_QUOTA_FALLBACK_DIVISOR` (falls back to `DESTINATION_RATE_WORKERS`) | 4 (Helm: 40) |
| Max quota wait per request         | `DESTINATION_QUOTA_MAX_WAIT`   | 75s     |
| Quota Redis                        | `DESTINATION_QUOTA_REDIS_URL` (falls back to `REDIS_URL`) | `REDIS_URL` |
| Interim per-process host budget (quota `off` only) | `DESTINATION_RPS` / `BURST` / `DESTINATION_RATE_WORKERS` | 50 / 100 / 1 |
| Activity concurrency               | `ACTIVITY_CONCURRENCY`         | 64      |
| Orchestrator replicas              | Compose / Helm `replicaCount`  | 1 locally |
| Transform-worker replicas          | Compose / Helm `replicaCount`  | 1 locally |
| API replicas                       | Compose / Helm `replicaCount`  | 1 locally |
| Postgres `job_rows` partitions     | Migration 0001                 | 32      |
| Reconciler interval / staleness    | `RECONCILE_*`                  | 1m / 5m |

`mapping.sharding` and a circuit breaker are not implemented. Adding
replicas does not by itself parallelize one job; only templates that
declare independent rows overlap rows, bounded per job and by the shared
destination quota. Status: implemented-unverified. Aggregate quota,
fairness and 429 behaviour are tested with several limiter instances
against one real Redis; one-million-row runs, multi-pod worker loss and
measured throughput under a fixed quota are not yet done (roadmap R15,
plan P5).
