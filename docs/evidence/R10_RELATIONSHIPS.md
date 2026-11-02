# R10: business-key relationships — tests and measured lookup volume

- Date: 2026-11-02
- Scope: roadmap R10 (persistent relationships across records and stages),
  with the R11 parent-link check and R12 blocked records it enables.
  Design: [ADR 0009](../adr/0009-business-key-relationships.md).
- Status: **implemented-unverified.** Measured on Postgres in Docker with an
  `httptest` destination; **not run on the live stack** (Compose/Helm,
  Temporal, real destination).

## What was built

| Area | Files |
|---|---|
| Schema | `apps/api/migrations/0032_business_key_relationships.sql` (business-key map, `job_rows.links_json`, reconciliation basis `relationship`, live `blocked` totals), `0036_row_status_blocked.sql` (row status `blocked`, alone because Postgres 11 refuses `ALTER TYPE … ADD VALUE` in a multi-statement migration) |
| Template contract | `packages/rule-schema/schema/rule-template.schema.json` (`identity`, `lookupExpr`, `keyExpr`), `src/index.ts`, `fixtures/golden_relationships.json`; `apps/api/src/rule_template_types.rs`, `routes/templates.rs` (`validate_identity`); `apps/transform-worker/migration_worker/template.py` |
| Engine | `internal/template/relationships.go` (`$lookup`, keys, identity, blocked errors, links); `internal/activities/relationships.go` (map reads, claims, `decideKeyClaim`, `ResolveLookups`, `ListResolvableBlockedRows`), `operations.go` (claim at begin, confirm at finish), `call_endpoint.go`, `chunk.go` + `chunk_relations.go` (one batched read per chunk), `activities.go` (`PersistOutcome` claims and links, retry-all lists blocked rows), `reconcile.go`; `internal/workflows/relationships.go` (batch per ingest batch, end-of-run sweep), `workflows.go`; `internal/reconcile` (`CheckLinks`); `internal/lifecycle`, `internal/plan` (blocked rows are not success) |
| API | `routes/business_keys.rs` (`GET /business-keys`, `/business-keys/entities`), `routes/exceptions.rs` / `exception_groups.rs` (kind `blocked`, retryable), `routes/jobs.rs` (filter, counts, retry-all), placeholders in `dry_run.rs`, `row_corrections.rs`, `releases/bundle.rs`, `activity/template_diff.rs` |
| Designer and pages | `apps/web/components/mapper/model.ts` (lookup input, identity), `FieldPanel.tsx` (*A migrated parent record*), `SettingsPanel.tsx` (*Record identity*), `PipelineRows.tsx`; job page and inspector (`blocked`), Exceptions, reconciliation (*Parent link*) |

## Tests executed (2026-11-02)

Disposable containers: `postgres:16-alpine` on 127.0.0.1:55434 for the Go
integration tests and the first API run; `postgres:11-alpine` on
127.0.0.1:55435 (the testcontainers default CI uses) for the full API run.

```
cd apps/orchestrator-go
gofmt -l . ; go vet ./... ; go vet -tags integration ./...          # clean
go test -count=1 ./...                                              # all ok
go test -race -count=1 ./internal/activities/ ./internal/workflows/ ./internal/template/ ./internal/reconcile/   # ok
go test -count=20 -run '<the new tests>' ./internal/template/ ./internal/activities/ ./internal/workflows/       # ok (no order dependence)
export MP_TEST_DATABASE_URL=postgres://postgres@127.0.0.1:55434/postgres
go test -tags integration -count=1 -run TestPG ./internal/...
    # every package ok except internal/activities, which hit go test's default
    # 10-minute timeout after TestPGChunkThroughput (377 s, passed) on the loaded machine
go test -tags integration -count=1 -timeout 60m -run TestPG -skip TestPGChunkThroughput ./internal/activities/
    # 22 passed, 1 failed: TestPGLoadPythonModulesIsScopedToTheOrganization (pre-existing
    # on a77c46a; fixed upstream, passes after the merge below)
cargo test --manifest-path apps/api/Cargo.toml                      # 208 lib + 3 schema tests ok
TEST_DATABASE_URL=postgres://postgres@127.0.0.1:55435/postgres \
  cargo test --manifest-path apps/api/Cargo.toml --no-fail-fast --tests -- --ignored
    # Postgres 11: all 17 files ok (relationships 4/4, integration_db 4/4) except one
    # jobs_ui assertion that pinned the counts object; updated for "blocked", re-run 6/6 ok
cd packages/rule-schema && npm test                                 # 38 ok
cd apps/transform-worker && python -m pytest -q                     # 142 ok
cd apps/web && npm run lint && npm run build && npm run test:unit && npm test   # ok, 17 + 9 tests
```

The first API run on Postgres 16 passed the new suite but stopped at
`integration_db`, which always runs on the testcontainers default
`postgres:11-alpine`: Postgres 11 refuses `ALTER TYPE … ADD VALUE` inside the
implicit transaction of a multi-statement migration. The enum value was
moved to its own migration (`0036`), and the whole API suite was then run on
Postgres 11.

| Test | What it shows |
|---|---|
| `TestDecideKeyClaimPolicies` | the duplicate table of ADR 0009 §3 for every holder state and policy, including stale claims |
| `TestChunkBatchesLookupsAndBlocksRowsWithoutAParent` | one map read for a 5-row chunk with 4 distinct parents; only rows with a confirmed parent are sent, with its id; absent / failed / unresolved parents block with the reason; blocked rows claim their own key; links recorded |
| `TestChunkResolvesASelfReferencingHierarchyInSourceOrder` | a manager earlier in the file resolves for later rows (one re-read per row, never a scan); a manager later in the file blocks; an optional lookup with no key is `null` |
| `TestChunkSkipsFirstWinsDuplicatesAndFailsKeyConflicts` | `first_wins` skips without sending; a key conflict fails the row and keeps the duplicate's receipt |
| `TestMigrationWorkflowBlocksRowsAndSweepsThemWhenTheParentResolves` | workflow path: one `ResolveLookups` per ingest batch; the blocked row is retried by the end-of-run sweep once another job confirmed its parent; counters and links |
| `TestPlainTemplatesCallNoBusinessKeyActivity` | templates without identity or `$lookup` are unchanged |
| `TestCheckLinksComparesParentLinksWithTheMap`, `TestFromReceiptBusinessKeyOutcomes`, `TestReadbackComparesParentLinkThroughLookup` | R11: parent link moved / no longer confirmed / absent → `mismatched` (basis `relationship`); blocked → `missing`; `first_wins` skip → `matched`; a read-back compares the destination's parent id via `$lookup` |
| `TestPGBusinessKeyConfirmedOnlyByALedgerSuccess` | real ledger: a 201 confirms the key with its receipt; a 422 claims `failed`; a 503 under `manual` claims `unresolved`; a receipt without the id is not a confirmation; a redelivery replays and keeps the mapping |
| `TestPGDuplicateBusinessKeyPolicies` | `fail` refuses (destination hit once, operation `failed`), `first_wins` skips, `latest_wins` re-points; a race leaves the key with the first record and returns a conflict with the second receipt recorded; a redelivery reports the conflict again; a refused duplicate cannot erase another row's `unresolved` claim |
| `TestPGBusinessKeysNeverCrossOrganizationsOrCampaigns` | the same entity/key in another campaign of the organization and in another organization are independent records; lookups and claims never cross |
| `TestPGRelationshipsSurviveReorderingAndRestart` | 50 children before their 10 parents: all blocked, nothing sent, live totals count them; parents in reverse order, 8 at a time, each key maps to its own row; the sweep lists all 50; re-run: every child carries its own customer's id and links; a redelivered parent chunk resumes and a restarted run replays — no parent sent twice, no key moved; retry-all lists blocked and failed rows |
| `TestPGReconciliationChecksParentLinks` | a full reconciliation: all children `matched` with their link checked; after `latest_wins` re-points customer C-1, its children are `mismatched` (basis `relationship`) |
| `TestPGLookupThroughput` | the measurements below |
| Rust `relationships.rs` | `/business-keys` scoped by organization and campaign (another organization's campaign is `404`); entity counts; blocked rows in the job's records page (filter and counts), in `/exceptions` with the parent reason and in `/exceptions/groups` (*Waiting for a parent record*, retryable); bulk retry starts one `RetryFailedRowsWorkflow`; retry-all counts blocked rows; templates with identity and `$lookup` validated on save (`422` with the reason) |
| Rust unit (`templates.rs`, `rule_template_types.rs`) | golden round-trip; identity defaults; malformed lookups and identities refused |
| rule-schema `relationships.test.ts`, pytest `test_template_golden.py`, web `relationships.test.mts` | the same contract in Zod, Python and the designer model (load/save fidelity, problems) |

## Measured lookup volume (`TestPGLookupThroughput`)

Postgres 16 in Docker (`postgres:16-alpine`), Go 1.24.7, 12 cores **shared
with other builds** (load average 15–29 during the run). A business-key map
of **200,000 confirmed customers** in one campaign; the destination is an
`httptest` server answering at once.

| Measurement | Result |
|---|---|
| Seed 200,000 confirmed keys (one `INSERT … SELECT`) | 20.7 s |
| `ResolveLookups`: 10,000 references, ids only | **259 ms**, 2 statements (5,000 references each) |
| `ResolveLookups`: 10,000 references with receipts | **184 ms**, 2 statements |
| 4,000 child rows through 8 chunks × 16 rows in flight, **without** identity or `$lookup` | 2 m 12 s = **30 rows/s** |
| The same 4,000 rows **with** identity (claim + confirm in the ledger) and a `$lookup` per row | 2 m 2 s = **33 rows/s** |

Query plan of one batch (separate `EXPLAIN (ANALYZE, BUFFERS)` on the same
server, 400,000 keys over two tenants, 5,000 references):

```
Nested Loop (actual time=85.0..125.9 rows=5000 loops=1)
  ->  Seq Scan on jobs j  (Filter: id = 1)
  ->  Nested Loop (rows=5000)
        ->  Function Scan on r (rows=5000)                       -- the unnest of the batch
        ->  Index Scan using business_keys_pkey on business_keys k (actual time=0.007..0.007 rows=1 loops=5000)
              Index Cond: org_id = j.org_id AND campaign_id = j.campaign_id
                          AND entity = r.entity AND business_key = r.business_key
              Buffers: shared hit=20000
Execution Time: 126.8 ms   (about 85 ms of it builds the 5,000-element test arrays)
```

## Results

- **No N+1, no scan.** A chunk reads all its rows' parents in one statement
  per 5,000 references; each reference is one primary-key probe
  (~0.007 ms). 10,000 references against a 200,000-key map take 0.18–0.26 s,
  i.e. well under a millisecond of database time per 40 child rows. Only a
  template that references its *own* entity re-reads a miss, one key per
  row (`TestChunkResolvesASelfReferencingHierarchyInSourceOrder`).
- **No measurable throughput cost.** With identity claims and a lookup per
  row the chunked run was not slower than without (33 vs 30 rows/s; the
  difference is run-to-run variance on the shared machine). Both runs are
  bound by Postgres commit latency on this Docker disk, as measured for
  DEF-009 (57–99 rows/s on the idle machine); the identity claim adds one
  locked read and one upsert inside the ledger transactions that already
  exist, not new commits.
- **Representative volume.** A chunk is one ingest batch, at most 500 rows
  (fewer for long chains). 1,000,000 subscriptions against 200,000
  customers is therefore about 2,000 batched lookups of ≤ 500 references
  each; at the measured rate (10,000 references in 0.18–0.26 s) that is
  roughly 10 ms of lookup time per 500-row chunk, about 18–26 s in total
  for the million rows.

## After merging plans-dependency-graph (fa61b13: DEF-017, BL-007, BL-005, BL-009, P4)

Re-run on the merged tree (Postgres 16 for Go, Postgres 11 for the API):
`go test -tags integration -count=1 -timeout 60m -run TestPG ./internal/...`
**41 passed, 0 failed** (every package ok; the Python-modules test that
failed before passes now that seeded organizations get unique names).
`TestPGLookupThroughput` on a quieter machine: 10,000 references in
139–147 ms; 4,000 chunked rows at **103 rows/s with** identity and
`$lookup` against **92 rows/s without**. `$lookup` combined with BL-005
`$crypto` is covered by `TestLookupAsTheInputOfACryptoPipeline` (Go), the
API's `lookup_and_crypto_combine_only_as_a_pipeline`, the Zod suite and the
designer model tests; see ADR 0009, "Interaction with `$crypto`".

## Not done

- Live-stack run (Compose or Helm, Temporal, several workers, a real
  destination) of a customers → subscriptions → invoices package.
- Preflight detection of duplicate or missing business keys inside a file
  (R09); today a duplicate is refused at send time.
- The end-of-run sweep is bounded (2 passes × 250 rows); larger blocked sets
  wait for retry-all.
- Retention of the map per campaign (R16).
