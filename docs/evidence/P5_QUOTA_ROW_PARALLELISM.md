# P5 slice: coordinated destination quota and bounded row parallelism

- Date: 2026-10-22
- Scope: architecture review A6 (destination rate scope), delivery plan P5
  (aggregate quotas, bounded within-job parallelism), roadmap R15 (partial).
- Status: **implemented-unverified.** Unit, Redis-backed and workflow
  replay tests pass locally. One-million-row runs, multi-pod worker loss and
  resume, and measured throughput under a fixed quota have not been run.

## What changed

| Area | Change |
|---|---|
| `internal/quota` | Coordinated token bucket per (organization, destination account) in Redis via atomic Lua (`scripts.go`), using Redis `TIME`. Per-job fair share, lowest-declared-rate-wins, 429 block + multiplicative backoff with linear recovery. Per-process fallback limiter (`local.go`) when Redis errors, recorded in metrics/logs; Redis re-probed after 5s. |
| `activities/destination_quota.go`, `call_endpoint.go` | `CallEndpoint` takes a token **before** the operation ledger opens an attempt (a long wait never leaves an operation `sending`). Lookup-then-send takes a second token for the send; if it cannot, the operation stays `unknown` so the next attempt looks up again. A 429 records backoff on the shared budget and returns `DestinationThrottled` with `NextRetryDelay` = Retry-After. Quota timeouts return `DestinationQuotaWait` (nothing sent). |
| `workflows/parallel_rows.go` | `processIndependentRows`: up to `execution.maxParallelRows` rows of a chunk in flight, one coroutine per row through the unchanged `processOneRow`. Gated by `GetVersion("parallel-independent-rows")`, consulted only for templates declaring `execution.rows = "independent"`. |
| Template schema (JSON Schema, zod, Rust, Python, Go) | `destination.quota {key, requestsPerSecond, burst}`; top-level `execution {rows, maxParallelRows ≤ 64}`. Legacy `concurrency` remains accepted and unenforced. |
| Metrics | `rows_committed_total{status}` (once per attempt, redelivery-safe via the prior `last_attempt_id`), `destination_requests_total{kind,class}`, `destination_quota_*`. See `docs/observability.md`. |
| Deployment | Helm orchestrator env `DESTINATION_QUOTA_MODE=coordinated`, `DESTINATION_QUOTA_FALLBACK_DIVISOR=40` (= HPA max). No DB migration. |

## Tests executed (2026-10-22)

Go 1.22 toolchain at `$HOME/.local/go/bin`; `apps/orchestrator-go`.

```
gofmt -l .                       # clean
go vet ./...                     # clean
QUOTA_TEST_REDIS_URL=redis://127.0.0.1:56391/0 go test -count=1 -race ./...   # all packages ok
QUOTA_TEST_REDIS_URL=... go test -count=3 -run Redis -v ./internal/quota/      # stable across runs
```

The Redis was a disposable `redis:7` container (`docker run -d --rm -p
127.0.0.1:56391:6379 redis:7`); without `QUOTA_TEST_REDIS_URL` the Redis
tests skip. Each simulated worker is a separate `Coordinator` with its own
connection pool, sharing only Redis.

| Test | Observed |
|---|---|
| `TestRedisAggregateRateHoldsAcrossWorkers` — 4 workers × 2 jobs × 8 goroutines, 50 rps, burst 10, 3s | 156–159 grants (ceiling rate·t+burst = 160; per-process limiters would allow ~640) |
| `TestRedisFairShareAcrossJobs` — job A 16 callers vs job B 1 caller, 40 rps | B share 0.48–0.49 (FIFO would give ~0.06) |
| `TestRedisLowestDeclaredRateWins` — 200 and 20 rps declared on one key | 44–45 grants in 2s (20 rps + burst) |
| `TestRedisThrottleBlocksEveryWorkerAndHalvesRate` — two workers report one 429 burst | other worker waited ≥ Retry-After; 42 grants/2s at 40 rps configured (halved once, not per worker) |
| `TestRedisLongRetryAfterEndsTheWaitEarly` | a 30s block with a 2s wait budget returns `WaitExceeded` immediately with RetryAfter ≈ 30s |
| `TestRedisOutageDegradesToLocalLimitAndRecovers` | outage → fallback path at 40/4 = 10 rps (11 in 1s), gauge 1, error counter up; recovery → coordinated, gauge 0 |
| `TestRedisUnreachableFailsOverFast` | unreachable Redis → fallback in < 3s |
| Activity tests (`destination_quota_test.go`) | admission precedes the ledger attempt; org-scoped key; quota wait sends nothing/opens nothing; 429 → shared backoff + `NextRetryDelay`; lookup+send takes two tokens |
| Workflow tests (`parallel_rows_test.go`) | ≤ maxParallelRows in flight and > 1; per-row step order; each (row, step) sent once; idempotency keys identical to the sequential loop; redelivery keeps the operation key; error stops dispatch while in-flight rows persist; dispatch gate (pause) before every row; `GetVersion` default → sequential |
| `TestParallelRowsHistoryReplays` | `testdata/p5_parallel_rows.json`, recorded on a Temporal 1.25 dev server (9 rows, 2 steps, 3 in flight, 278 events), replays without nondeterminism; pre-R03 histories still replay |
| Schema parity | `packages/rule-schema` vitest 15/15; Rust `rule_template_types` 4/4; Python golden tests (run in the transform-worker image) |

The history was recorded with `RECORD_TEMPORAL_ADDRESS=127.0.0.1:57233 go
test -tags recordhistory -run TestRecordParallelRowsHistory
./internal/workflows/` against `temporal server start-dev` in a disposable
container.

## Not done / still needed for P5 exit

- One-million-row runs with declared formats, row sizes, steps,
  destination latency and quota; memory and history size measured.
- Multi-pod worker loss/resume on the live stack with the destination
  fixture; combined outbound rate measured at the destination, not only
  at the limiter.
- Measured committed rows/sec under a fixed quota (no throughput claim is
  made).
- Format-aware resume / immutable chunks (CSV prefix re-parse) and
  preprocessing queue bounds.
- Parallelism applies to `MigrationWorkflow` ingest chunks only; row
  retries (`RetryFailedRowsWorkflow`) remain sequential.
- Fallback over-admission is real and observed: in one `-race` run of the
  whole module, the production 500ms Redis timeouts tripped under CPU
  load, some simulated workers fell back to `rate / divisor` locally on
  top of the shared bucket, and the aggregate test saw 165 grants against
  a 160 ceiling. The tests now use 5s client timeouts and assert no
  fallback during the aggregate measurement; production keeps 500ms so a
  dead Redis does not stall requests. Size `DESTINATION_QUOTA_FALLBACK_DIVISOR`
  accordingly and alert on `destination_quota_degraded`.
- A quota wait longer than the activity retry budget (5 attempts × 75s)
  fails the step as not-sent (`failed`, retryable by the operator); it is
  never unresolved.

## Proposed status text for the plan and review

`PRODUCT_VISION_AND_DELIVERY_PLAN.md` and `ARCHITECTURE_REVIEW_2026-10-17.md`
are not tracked on this branch; apply when merging:

- Plan, P0 table: `| A6 destination rate scope | coordinated per-account quota implemented-unverified; multi-pod rate not yet measured | [P5 evidence](evidence/P5_QUOTA_ROW_PARALLELISM.md) |`
- Plan, P5 row: append "First slice implemented-unverified (coordinated quota, bounded independent-row parallelism, throughput metrics); one-million-row and multi-pod evidence outstanding."
- Review A6: "**Status (2026-10-22): coordinated quota implemented-unverified.** Budgets are keyed by organization + destination account (declared `destination.quota.key`, else host + auth secret) in Redis with backpressure, per-job fairness and 429/Retry-After backoff; per-process fallback (`rate / DESTINATION_QUOTA_FALLBACK_DIVISOR`) when Redis is unavailable, recorded in `destination_quota_degraded`. Verified with several limiter instances against one Redis; combined outbound rate across real pods not yet measured."
