# ADR 0006: Business reconciliation, evidence and the exception queue

- Status: accepted, implemented-unverified (R11, R12 first slice; P6)
- Date: 2026-10-22

## Context

A finished job records what the platform sent and what each call returned.
It does not say what the destination holds. Retries make raw counters
unreliable as business totals, an unresolved call may or may not have
applied, and the results export (F5) is fenced by `outcome_revision` but has
no notion of "expected versus observed". Operators had no single place to
work failed and ambiguous records across jobs.

## Decision

**Reconciliation run.** `reconciliation_runs` (migration `0016`) holds one
run per request: a per-job `revision` (1, 2, ...), the job's
`outcome_revision` when requested, a `mode` (`receipt` or `readback`), status
(`pending`, `running`, `completed`, `stale`, `failed`), a run verdict
(`clean`, `discrepancies`), counts and the frozen plan (`config_json`).
`POST /jobs/{id}/reconciliations` creates it and starts
`ReconcileJobWorkflow` under the workflow id `reconcile-{org}-{job}`, so one
run per job executes at a time. The workflow is new; `MigrationWorkflow`
and its histories are unchanged, so no `GetVersion` gate is needed.

**One disposition per admitted row.** `reconciliation_rows` (hash
partitioned like `job_rows`) has one row per `(run, row_index)`, upserted, so
a redelivered page rewrites rather than adds. Verdicts:

| Row outcome | Receipt pass | Read-back pass (if declared) |
|-------------|--------------|------------------------------|
| succeeded | `matched` (basis `receipt`); `unverifiable` if `idPath` finds no id | 2xx + `foundPath` + `compare` ok → `matched`; field differs → `mismatched`; 404/410 or no `foundPath` value → `missing`; other status / transport / unrenderable → `unverifiable` |
| unresolved | `unverifiable` (basis `outcome`) | found → `matched` ("unknown outcome, record found"); absent → `missing`; unrenderable → stays `unverifiable` |
| failed, identity step succeeded | `mismatched` (record created, chain incomplete) | not read |
| failed otherwise, pending, running | `missing` (basis `outcome`) | not read |
| skipped | `unverifiable` | not read |

Finalization flags every row whose destination id is also reported by
another row as `mismatched` (equal counts with duplicated ids fail). A run is
`clean` only if every admitted row matched and the job read its whole source
(`last_error` is null).

**Identity and verification are template-declared.** A top-level
`reconciliation` block: `step` (default: last step), `idPath`, and an
optional `verify` request rendered like a destination (`$from` source fields
for a business-key lookup, `$fromResponse` receipts for a lookup by returned
id). `verify.method` is `GET` or `HEAD`; the API rejects anything else at
save time and the activity refuses again at run time. Verification reuses
the identity step's `auth` secret, sends no body and no idempotency header,
never touches the operation ledger, and is paced by a per-run limiter
(`ratePerSecond`, default 2, maximum 50) plus the worker's per-host
destination limiter.

**Revision fence.** `FinalizeReconciliation` locks the job row (the
`job_rows` trigger that bumps `outcome_revision` updates that row, so it
cannot interleave) and publishes the run as `jobs.reconciliation_revision`
only if the job's outcome revision still equals the run's and no newer
revision is published. Otherwise the run is `stale`. A run's freshness is
reported as `current`, `outdated` (outcomes changed since) or `superseded`.

**Evidence.** Built by the API from the run's stored rows. The CSV rows
section is deterministic; the first generation after completion stores its
SHA-256 (`evidence_sha256`), and later generations must reproduce it or are
refused (`409`). `GET /jobs/{id}/evidence` serves only the current published
run whose outcome revision is still the job's. Explicit revisions stay
downloadable, labelled `X-Evidence-Current: false`. The JSON bundle adds the
source inventory, counts, frozen config, exception decisions and checksums.
No signature is claimed.

**Exception queue.** Exceptions are derived, not stored: failed/unresolved
rows, plus missing/mismatched/unverifiable rows of the job's *current*
reconciliation (published and not outdated). `row_exception_states` stores
operator state only: assignee, resolved/open, reason, actor, time and a
`version`. A resolution is bound to the kind and the row's attempt count, so
a later attempt or a different discrepancy reopens it. Actions take the
`version` the operator saw (optimistic concurrency, `409` on mismatch) and
write their audit entry in the same transaction. Resolving never retries a
row, confirms an unknown outcome or calls the destination; correction stays
with the row retry API and UX-04.

## Consequences

- One reconciliation costs one paged read of `job_rows`/`job_row_steps` and
  one write per row; read-back adds one destination read per succeeded or
  unresolved row at the declared rate (about 5.8 days for 1M rows at 2/s,
  so large read-backs need a higher declared rate or sampling, not yet
  offered).
- Evidence bundles are assembled in API memory. Very large runs need
  streaming or object-storage export; not done.
- `0016` is numbered after migrations reserved for parallel work; sqlx and
  the Go test helper apply migrations by version, so gaps are harmless.

## Not decided here

Relationship (parent link) checks wait on R10. Evidence field masking and
retention, per-attempt history, source overrides (UX-04), sampling of
read-back and cutover approval (R13) are open.
