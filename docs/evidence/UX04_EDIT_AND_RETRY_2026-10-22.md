# UX-04 / BL-004 evidence — edit and retry a failed test row (22 October 2026)

Status: **implemented-unverified**. Everything below ran locally against
module boundaries (real Postgres via throwaway containers, Temporal test
environment, mocked bridge). Nothing ran on the live stack (Temporal server +
worker + a real destination) or in the Playwright e2e suite.

## What is covered

| Acceptance (plan doc, UX-04) | Evidence |
|---|---|
| Production (non-test) editing rejected by the API | `tests/row_corrections.rs::corrections_are_refused_outside_test_executions` — save, preview and retry return `403`, nothing stored, nothing dispatched |
| Test mode fixed at submission | `submission_records_the_execution_mode` — `execution_mode: "test"` stored and returned; unknown modes `400` |
| Invalid edits cannot dispatch | `a_correction_is_a_new_audited_revision_and_retries_only_that_row` (`422` with per-field errors, nothing stored); `row_corrections::tests::render_errors_block_dispatch` (a cleared path parameter makes the plan undispatchable; the retry route returns `422`) |
| Preview uses edited input and bound template version | same route test (unsaved values preview; `template.version`); unit tests for rendering, `$fromResponse` from reused steps, URL/query escaping |
| Original evidence retained | revision 0 stored before the first correction; `job_row_retries.prior_evidence` holds the replaced row and step outcome; Go `TestPGCorrectionRevisionsAndRetryRequests` |
| Only the selected row is retried | dispatched `RetryRowWorkflow` input carries `rowIndex`, `inputRevision`, `reuseSteps`, `retryId`; Go `TestCorrectionRetryRunsTheEditedRevisionAndSettlesTheRequest` |
| Repeated submission / redelivery: no extra effects | same `request_id` returns the recorded request without a new start; reuse for a different retry `409`; decision generation `row-retry-{id}` reaches `CallEndpoint` (`TestCorrectionRestartCarriesTheRequestGeneration`), so the ledger spends a resend/confirm once (existing `TestPGLedgerConsumesDecisionGenerations`) |
| Ambiguous outcomes need an explicit decision | `unresolved_rows_need_a_recovery_decision_and_running_jobs_wait` — `409` without `recovery_decision`, `400` when not needed, `409` while the job runs, `confirmNotApplied` dispatched with it |
| Edits affecting earlier steps do not reuse their results | unit `resume_refuses_to_reuse_a_step_the_edit_changed`, `a_step_is_compared_with_the_revision_it_ran_with`, `python_steps_are_affected_by_any_change`; route `edits_that_change_earlier_steps_need_a_restart`; Go `TestCorrectionResumeDoesNotSkipStepsTheAPIDidNotClear` |
| Replay safety | `GetVersion("row-input-revisions")`; `TestRetryHistoriesBeforeInputRevisionsKeepTheirInputs`; recorded histories `TestPreCheckpointHistoriesReplay` pass |

## Commands run

```
cargo fmt -p migration-api --check
CARGO_BUILD_JOBS=3 cargo test -p migration-api --lib                       # 109 passed
DOCKER_CONTEXT=default cargo test -p migration-api --test row_corrections \
  --test operations_api --test job_lifecycle --test source_authz -- --ignored   # 5 + 2 + 7 + 4 passed
gofmt -l internal cmd; go vet ./...; go test ./... -count=1                 # all ok (incl. replay)
MP_TEST_DATABASE_URL=… go test -tags integration ./internal/activities/ ./internal/lifecycle/   # ok
npx tsc --noEmit; npm run lint                                              # clean
```

## Not verified

- A real retry end to end: worker settling `job_row_retries`, ledger
  behaviour against a destination, Attempts tab polling to a final status.
- Browser/e2e checks of the inspector panel (keyboard, screen reader).
- A retry whose workflow fails before `PersistOutcome` leaves its request
  `queued`; nothing reconciles it yet.
