# P7 — notifications, throughput/ETA and executive numbers

Date: 22 October 2026. Base: `f46cdde` (`plans-dependency-graph`).
Status: **implemented-unverified**. Everything below ran locally against
throwaway Postgres (testcontainers / a disposable `postgres:16` container)
and in-process receivers. No live stack, no real recipients.

## What was built

- Migration `0017_notifications_throughput.sql`: `jobs.expected_rows(_basis)`,
  `job_progress`, `job_progress_samples`, `template_sla_targets`,
  `notification_settings`, `notification_channels`, `notification_subscriptions`,
  `notification_events` (outbox), `notification_deliveries`,
  `notification_delivery_attempts`; capture triggers on `jobs`, `batches`,
  `plan_runs` that swallow their own errors.
- API: `src/notifications/` (rendering, transports, dispatcher, monitor,
  worker), `src/progress.rs` (throughput, ETA, SLA, sampler),
  `routes/notifications.rs`, `routes/reports.rs`, `progress` on `GET /jobs/{id}`.
- Orchestrator: `activities/expected_rows.go` records the ETA denominator
  (bounded counting pass for registered csv/json/xml; exact at end of ingest).
  No workflow code changed, so no replay versioning was needed.
- Web: Settings → Notifications (channels, subscriptions, test send, stall
  threshold, SLA targets, delivery log), job page throughput/ETA/SLA panel,
  executive view fed by `/reports/executive`.

## Executed checks

| Check | Result |
|---|---|
| `cargo test -p migration-api --lib` | 119 passed (includes 12 throughput/ETA/SLA, 5 message, 4 transport, 2 config tests) |
| `cargo test -p migration-api --tests -- --ignored` (testcontainers Postgres) | integration_db 4, job_lifecycle 7, **notifications 9**, operations_api 2, source_authz 4: all passed |
| `cargo test -p migration-api --test template_validation` | 3 passed |
| `cargo fmt --check` | clean |
| `go vet ./...`, `gofmt -l`, `go test ./...` | clean / all packages pass (new `expected_rows_test.go`) |
| `go test -tags integration ./internal/...` with `MP_TEST_DATABASE_URL` (all migrations incl. 0017 applied) | activities, lifecycle pass: Finalize and plan writes work with the new triggers |
| `apps/web`: `tsc --noEmit`, `npm run lint` | clean |

`tests/notifications.rs` covers: a failed job delivered exactly once, HMAC
signature verified, event ID stable, no row payload or error text in the
body, re-finalizing does not re-notify, cross-organization isolation; 503
retried with ~30 s backoff then failed after max attempts with every attempt
logged and the job outcome untouched, operator re-queue; 410 not retried;
Slack URL never returned and stored encrypted, test send, deletion erases the
secret; batch/plan-run capture (blocked flapping notifies once); job API
throughput/ETA (available, unknown denominator, measuring) and SLA; executive
report totals and combined-ETA honesty; sampler recount only on outcome
revision change, stall and SLA events recorded once, paused jobs not stalled;
email through a local SMTP fixture with the event ID as Message-ID.

## Not yet evidenced

- Live stack: real orchestrator writing `expected_rows`, sampling under real
  row throughput, ETA accuracy against measured completion, multi-replica
  delivery (SKIP LOCKED / advisory lock behaviour is designed, not exercised
  with two API processes).
- P7 exit criterion "numbers reconcile to canonical outcomes" under retries
  and multi-pod workers (needs P4–P6 integrated).
- Reconciliation-failed events (R11/P6 lives on another branch).
- TLS SMTP against a real relay; browser accessibility review of the new UI.
