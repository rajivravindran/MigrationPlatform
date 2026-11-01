# Observability

The platform ships a full telemetry stack locally and in production so that
the same dashboards, alerts, and trace links work on a laptop and in k8s.

## Pipeline

```
 apps ──OTLP─▶ OTEL Collector ──▶ Prometheus    (metrics)
                              ├──▶ Loki          (logs)
                              └──▶ Tempo         (traces)
                                    ▲
                                Grafana datasources
```

Collector config: `infra/otel-collector.yaml`. Prometheus scrape rules:
`infra/prometheus.yml`. Grafana is provisioned from
`infra/grafana/provisioning`.

## Metrics

Custom metrics exposed by every service on `/metrics` (port `9464` for all three
services; the API keeps this off its public `8080` listener):

| Service          | Metric                                                  | Type       |
| ---------------- | ------------------------------------------------------- | ---------- |
| API              | `http_request_duration_seconds{route,method,status}`    | Histogram  |
| API              | `migration_jobs_total{status}`                          | Counter    |
| API              | `migration_sse_subscribers`                             | Gauge      |
| API              | `migration_notification_deliveries_total{kind,outcome}` | Counter    |
| API              | `migration_notification_backlog`                        | Gauge      |
| Orchestrator (Go)| `rows_processed_total` / `rows_failed_total`            | Counter    |
| Orchestrator     | `endpoint_call_seconds`                                 | Histogram  |
| Orchestrator     | `jobs_reconciled_total{workflow_status,job_status}`     | Counter    |
| Orchestrator     | `batches_reconciled_total{workflow_status,batch_status}` | Counter    |
| Orchestrator     | `job_reconcile_errors_total`                            | Counter    |
| Orchestrator     | `rows_committed_total{status}`                          | Counter    |
| Orchestrator     | `destination_requests_total{kind,class}`                | Counter    |
| Orchestrator     | `destination_quota_wait_seconds{path}`                  | Histogram  |
| Orchestrator     | `destination_quota_throttled_total{path}`               | Counter    |
| Orchestrator     | `destination_quota_wait_exceeded_total{path}`           | Counter    |
| Orchestrator     | `destination_quota_backoffs_total`                      | Counter    |
| Orchestrator     | `destination_quota_redis_errors_total`                  | Counter    |
| Orchestrator     | `destination_quota_degraded`                            | Gauge      |
| Orchestrator     | `row_chunks_total{outcome}`                             | Counter    |
| Orchestrator     | `row_chunk_rows_total{how}`                             | Counter    |
| Orchestrator     | `row_chunk_rows_in_flight`                              | Gauge      |
| Transform worker | `migration_transform_batch_latency_seconds`             | Histogram  |
| Transform worker | `migration_transform_sandbox_kills_total{reason}`       | Counter    |
| All              | `process_*`, `go_*`, `tokio_*`                          | Std        |

### Throughput and destination admission

Committed useful work and API attempts are separate series; never derive
throughput from requests:

- **Committed rows/sec**: `rate(rows_committed_total{status="succeeded"}[5m])`.
  Incremented after the `job_rows` write commits, once per processing
  attempt (an activity redelivery of the same attempt is not counted
  again). `status` is `succeeded`, `failed` or `unresolved`.
- **API attempts/sec**: `rate(destination_requests_total[5m])`, every HTTP
  request actually issued (`kind` = `send` | `lookup`; `class` = `2xx`,
  `3xx`, `4xx`, `429`, `5xx`, `transport`). Attempts per committed row =
  the ratio of the two.
- **Throttle/wait time**: `destination_quota_wait_seconds` observes every
  admission (0 when a token was free); `_sum` rate is seconds spent waiting
  per second. `path` = `coordinated` (Redis), `fallback` (Redis down) or
  `local` (`DESTINATION_QUOTA_MODE=local`).
  `destination_quota_throttled_total` counts admissions that waited;
  `destination_quota_wait_exceeded_total` counts gives-up (nothing sent,
  activity retried).
- **Destination pushback**: `destination_quota_backoffs_total` (429s that
  blocked a budget for Retry-After and halved its rate) and
  `destination_requests_total{class="429"}`.
- **Degraded admission**: `destination_quota_degraded` is 1 while a worker
  uses the per-process fallback; `destination_quota_redis_errors_total`
  counts failed Redis operations. Alert if degraded for more than a few
  minutes: the deployment-wide budget then holds only if the fallback
  divisor ≥ the number of running orchestrator replicas.

Label policy: labels are bounded enumerations (status, class, kind, path).
Job, row, organization, destination host and quota key are never metric
labels; use logs/traces or the job's evidence in Postgres for those. The
older `rows_processed_total{job_id}` / `rows_failed_total{job_id}` carry a
per-job label and should not be used for new dashboards.

Labels stay low-cardinality: no job, row or channel identifiers. Per-job
throughput lives in Postgres, not in metric labels.

## Throughput, ETA and product notifications (P7)

Separate from the infrastructure alerts below, the product measures and
notifies per job (BL-006 / BL-008, `docs/api.md`):

- **Progress sampling.** Every `PROGRESS_SAMPLE_SECS` (default 15) one API
  replica (Postgres advisory lock) records committed and settled row counts
  for each running job in `job_progress_samples` (7-day retention) and
  refreshes `job_progress.last_progress_at`. Counts are recomputed from
  `job_rows` only when the job's `outcome_revision` moved, so retries never
  inflate progress.
- **Throughput** is committed rows/sec over a 5-minute sliding window.
  **ETA** needs a known denominator (`jobs.expected_rows`, counted from a
  registered csv/json/xml file before the first batch, within 45 s and 5M
  rows, or set exactly when ingestion completes) and a sustained rate; it is
  otherwise reported as `uncertain`/`unavailable` with a reason. Uncertainty
  remains from destination latency changes, retries, throttling and
  concurrency; the estimate never projects from fewer than 20 rows.
- **Stall/SLA monitor.** A running job with no row reaching an outcome for
  the organization's stall threshold records `job.stalled` once per episode;
  a job whose template SLA is at risk or breached records `job.sla_at_risk`
  once per state.
- **Delivery.** Fan-out and delivery run every `NOTIFY_TICK_SECS` (default 5)
  on every replica with `SKIP LOCKED` claims and a 60 s lease. Watch
  `migration_notification_backlog` (should drain to 0) and
  `rate(migration_notification_deliveries_total{outcome="failed"}[1h])`.
  Delivery state is in `notification_deliveries` and
  `notification_delivery_attempts`; the Settings → Notifications page and
  `GET /notification-deliveries` show it per organization.

## Logs

- Structured JSON, one event per line, from `tracing` (Rust), `zap` (Go),
  and `logging` (Python).
- Common fields: `timestamp`, `level`, `service`, `trace_id`, `span_id`,
  `request_id`, `job_id`, `schedule_id`, `message`.
- Secrets scrubber is in the formatter, not downstream, so leaks can't
  reach disk.
- Loki labels: `{service, namespace, job, status}`.

## Traces

- OTLP gRPC to the collector, then to Tempo.
- Sampled at 10% by default; errors always sampled.
- Every API request span includes `job.id` and `template.id` attributes
  when available; propagated into orchestrator and worker via the standard
  W3C traceparent headers.
- Grafana's Explore view → click a `trace_id` from a log line → opens the
  trace in Tempo.

## Dashboards

Provisioned dashboards in Grafana:

1. **Migration / Overview** — jobs per status, rows processed/failed,
   p95 endpoint latency, jobs reconciled.
2. **Migration / Jobs** — drill-down by `job_id`, transform vs call latency.
3. **Migration / Schedules** — last run status, catch-up queue, next fires.
4. **Infra / API** — http_request_duration heatmap, error rate, SSE connects.
5. **Infra / Postgres** — connections, long queries, table sizes.

## Alerts

Defined in `infra/grafana/provisioning/alerts/migration.yaml`:

| Alert                           | For  | Condition                                                        |
| ------------------------------- | ---- | ---------------------------------------------------------------- |
| `MigrationHighFailureRate`      | 10m  | `failed/total_rows > 0.5%` on any running job                    |
| `MigrationStalled`              | 5m   | `rate(migration_rows_processed_total[5m]) == 0` while `status=running` |
| `MigrationReconcileErrors`      | 15m  | `rate(job_reconcile_errors_total[15m]) > 0`                      |
| `MigrationSandboxKills`         | 10m  | `rate(migration_transform_sandbox_kills_total[5m]) > 0.1`        |
| `APIHighErrorRate`              | 5m   | `rate(http_requests_total{status=~"5.."}[5m]) > 0.02`            |
| `TemporalWorkerDown`            | 2m   | `up{job="orchestrator-go"} == 0`                                 |
| `PostgresConnectionsSaturation` | 10m  | `> 90%` of configured `max_connections`                          |

Route critical alerts to the primary on-call channel; warnings to the
team channel. `infra/alertmanager.yml` has a ready-to-edit template.

## Local parity

`docker compose -f infra/docker-compose.yml up -d` brings up the full
collector + Prometheus + Loki + Tempo + Grafana stack so dashboards you
iterate on locally render the same in production.
