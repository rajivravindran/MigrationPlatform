# DEF-009 / DEF-012: row chunks across workers, measured throughput

- Date: 2026-11-02 (WS5)
- Scope: DEF-009 (one row at a time, ~5 records/s), DEF-012 (one job on
  one worker, ~25 records/s ceiling), engine side of DEF-008 (live
  progress columns). Defect record: [DEFECTS.md](../DEFECTS.md).
- Status: **implemented, measured on Postgres and on a Temporal dev
  server with three workers; not yet run on the live stack.**

## What changed

| Area | Change |
|---|---|
| `activities/chunk.go` | `ProcessRowChunk`: one ingested batch through the template's step chain inside one activity, up to `Parallel` rows in flight; same operation identities, idempotency keys and `{run}:{row}` / `{run}:{row}:{step}` attempt ids as the workflow's per-row path; each call attempt its own ledger attempt id; retry policy mirrors the per-row activity options (template retry, 2 min per attempt, 10 min budget, `Retry-After` honoured); a retried chunk skips rows the earlier attempt settled; cancellation stops new rows, rows in flight finish on a detached context, the unstarted rows are returned as the cancel details. Runs on task queue `migration-row-chunks`. |
| `workflows/chunked_rows.go` | `chunkRunner`: queues batches, keeps ≤ `maxActive` chunks in flight, merges results into the job totals, re-queues a stopped chunk's remainder first, acknowledges a pause only once no chunk runs, drains before continue-as-new, publishes `totals_json.execution` at most every 2 s. Gated by `GetVersion("row-chunks")`, consulted only when `LoadTemplate` reports chunks enabled (recorded in history), for templates without `$py` payloads. |
| `cmd/worker/main.go` | Second worker on `migration-row-chunks` with `ROW_CHUNKS_PER_WORKER` slots; `DisableEagerActivities` on the workflow queue. |
| `config.go` | `ROW_CHUNKS` (on), `ROW_CHUNKS_MAX_ACTIVE` (8), `ROW_CHUNKS_PER_WORKER` (16), `ROW_CHUNK_ROW_SLOTS` (256). |
| `migrations/0027_live_job_progress.sql` | Per-row live counts in `jobs.totals_json` via the existing `job_rows` trigger; `expected` mirrored from `expected_rows`; `execution`/`expected` survive bare-count rewrites; final progress sample on a terminal transition; backfill. |
| `activities/progress.go`, `expected_rows.go` | `totals_json.execution` writer; expected rows seeded from a completed preflight of the same source and template version. |
| `apps/api/src/progress.rs` | Sampler reads committed/settled from `totals_json` (no `job_rows` scan per tick). |
| Metrics | `row_chunks_total{outcome}`, `row_chunk_rows_total{how}`, `row_chunk_rows_in_flight`. |

## Tests executed (2026-11-01/02)

Go 1.24.7; `apps/orchestrator-go`. Disposable containers: `postgres:16-alpine`
on 127.0.0.1:55433 (`MP_TEST_DATABASE_URL`), `temporalio/auto-setup:1.25.2`
`server start-dev` on 127.0.0.1:57234 (`RECORD_TEMPORAL_ADDRESS`). The
machine (12 cores) was shared with other builds on 1 November (load
average 15–40); the throughput table below is from 2 November on the idle
machine (load < 1 at the start of each run).

```
go build ./... && go vet ./... && gofmt -l .                       # clean
go test -count=1 ./...                                             # all ok
go test -race -count=1 ./internal/activities/ ./internal/workflows/   # ok
MP_TEST_DATABASE_URL=... go test -tags integration -count=1 -run 'TestPG' ./internal/...
RECORD_TEMPORAL_ADDRESS=127.0.0.1:57234 go test -tags recordhistory -run TestRecordRowChunksHistory ./internal/workflows/
cargo test --manifest-path apps/api/Cargo.toml; TEST_DATABASE_URL=... cargo test ... --tests -- --ignored
```

| Test | Observed |
|---|---|
| `chunk_test.go` (unit, fake effects) | identities as the workflow path; strict order for sequential rows; ≤ `Parallel` rows in flight; worker-wide row slots bound concurrent chunks; retry policy (transient, Retry-After, non-retryable, unknown → unresolved, attempt timeout → unresolved); rows settled by an earlier attempt resumed; stop starts no row and finishes rows in flight; outcome write failure stops the chunk non-retryably; render failures fail the row |
| `chunked_rows_test.go` (workflow test env) | 2,600 rows → 6 chunks, >1 and ≤ 3 in flight, totals merge, no per-row activities; sequential templates one chunk at a time in order; drain before continue-as-new and job-wide counters across runs; lost-worker chunk retried, rows counted once; chunk failure stops the job after running chunks finish; pause stops chunks, acknowledged once stopped, remainder runs first after resume; plan only when enabled and eligible; old checkpoints decode |
| `TestPGChunkRetryAfterWorkerLossSendsNothingTwice` | 10 rows, outcome write lost for 5 after the destination answered: retry resumes 5, replays receipts, destination saw 10 requests in all, one send per idempotency key, `attempts = 1` per row and operation; a redelivered whole chunk sends nothing |
| `TestPGLiveTotalsExpectedAndFinalSample` | counts follow row status changes (and a retried row moves between counts); `expected` mirrored; `execution` survives a bare-count rewrite; finalize and re-finalize each record a sample |
| `TestPGPreflightRecordsSeedTheExpectedCount` | only a completed, full-file preflight of the same source and template version seeds the count |
| `TestRecordRowChunksHistory` (Temporal dev server, 3 workers, 300 ms simulated rows) | 6,000 rows, 17 chunk activities spread **5 / 3 / 9** over the three workers; a pause cancelled **5 running chunks** through activity cancellation, no row started while paused, every row settled exactly once after the resume; `execution.workers = 3`; 281 history events; 22 s wall including the pause |
| `TestRowChunksHistoryReplays` | `testdata/ws5_row_chunks.json` replays without nondeterminism; carries the `row-chunks` marker |

## Throughput (`TestPGChunkThroughput`)

Real ledger, `job_rows` and the 0027 trigger on Postgres 16 in Docker; an
`httptest` destination that sleeps 20 ms per request (a fast real API);
no destination quota (the engine's own ceiling, which the coordinated
quota caps in production); `maxParallelRows = 16`; each "worker" is an
`Activities` instance with its own 24-connection pool running up to 8
chunks at once, as a replica with 8 chunk slots. Every row is checked
settled once (`job_rows` attempts, one send per idempotency key) and the
trigger-maintained `totals_json` counts equal the row count at the end.

| Run (idle machine) | Rows | Time | Rows/s |
|---|---|---|---|
| Destination 20 ms: sequential template, 1 chunk, 1 row in flight | 500 | 17.1 s | **29** |
| Destination 20 ms: independent rows, 1 worker, 8 chunks × 16 rows in flight | 4,000 | 70.4 s | **57** |
| Destination 20 ms: independent rows, 3 workers, 12 chunks × 16 rows (8 / 3 / 1 chunks per worker) | 6,000 | 68.9 s | **87** |
| Destination 0 ms: sequential | 500 | 16.5 s | 30 |
| Destination 0 ms: independent, 1 worker | 4,000 | 40.6 s | 99 |
| Destination 0 ms: independent, 3 workers | 6,000 | 78.1 s | 77 |

A repeat of the 20 ms run on the idle machine gave 23 / 100 / 104 rows/s
(run-to-run variance comes from the Docker disk's fsync times). The same
test on 1 November with the machine shared with other builds (load
average 15–30) gave 12 / 66 / 86 rows/s.

Reading the numbers:

- Before: ~5 rows/s with a 0 ms destination (DEF-009), because each row
  was three or more Temporal activities. Now a sequential row costs the
  destination's latency plus about 12 Postgres round trips, three of
  them commits: ~33 ms per row on this Docker disk (0 ms run), of which
  the commits' fsyncs are most. Sequential is therefore ~6× faster than
  before and, for a template that needs strict order, bound by the
  database's commit latency.
- The independent-row runs were database-bound, not destination-bound.
  Sampling `pg_stat_activity` during the parallel phase showed 15–20
  sessions at a time waiting on `Lock:tuple` / `Lock:transactionid` in the
  outcome write (`WITH prev AS (SELECT last_attempt_id FROM job_rows …)
  INSERT INTO job_rows …`): the `job_rows` trigger updates the job's
  `jobs` row for every row outcome (`outcome_revision` since 0011, now
  also the live counts), so every row's outcome commit serialises on that
  one row, and each serialised section includes a WAL fsync. That is why
  128 rows in flight on one worker gave 57–99 rows/s, three workers no
  more (77–87 rows/s: more queueing on the same row), while the
  destination could have taken hundreds. On a real SSD (fsync well under
  1 ms) the same section is several times shorter; the ceiling scales
  with commit latency, not with workers.
- A job on one worker already exceeds the default 50 rps destination
  quota, which becomes the limit in production (DEF-009 acceptance 1).
  The next thing to shorten for the P5 million-row target is that per-row
  serialised commit: keep the live counts and the outcome revision in
  slotted rows (for example 32 slots per job, slot = `row_index % 32`,
  readers sum them) so outcome writes of one job no longer queue on one
  row, and fold the two ledger transactions and the outcome write into
  fewer commits.
- Chunk distribution across workers is Temporal's matching: with eight
  chunk slots per worker and ≤ 8 chunks of one job in flight, one worker
  can take most of them (8 / 3 / 1 here; 5 / 3 / 9 on the dev server).
  Every worker took chunks in every run. Lower `ROW_CHUNKS_PER_WORKER`
  relative to `ROW_CHUNKS_MAX_ACTIVE` spreads one job wider.

## Not done

- Live-stack run (Compose or Helm, several orchestrator pods, the mock
  destination) with the 20,000-row probe from the defect record, and the
  1/2/4-pod scaling curve against the shared quota (DEF-012 acceptance 1).
- A 1,000,000-row run with measured history size and memory (P5).
- Designer control and job-page display of the row mode (DEF-009
  acceptance 2–3; the engine reports the mode in `totals_json.execution`).
- `RetryFailedRowsWorkflow` still retries rows one activity at a time.
- The per-job serialised outcome commit (hot `jobs` row) described above.
