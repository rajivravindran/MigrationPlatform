package workflows

import (
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// parallelRowsVersion gates bounded within-job row parallelism. It is only
// consulted for templates that declare execution.rows = "independent", so
// histories of every other template are unchanged; a history recorded before
// the change replays the sequential loop.
const (
	parallelRowsChange  = "parallel-independent-rows"
	parallelRowsVersion = 1
)

// rowParallelism is how many rows of an ingested chunk may be in flight:
// 1 (the sequential loop) unless the template declares its rows independent
// and this execution runs at or after parallelRowsVersion.
func rowParallelism(ctx workflow.Context, tpl template.RuleTemplate) int {
	limit := tpl.RowParallelism()
	if limit <= 1 {
		return 1
	}
	if workflow.GetVersion(ctx, parallelRowsChange, workflow.DefaultVersion, parallelRowsVersion) < parallelRowsVersion {
		return 1
	}
	return limit
}

// processIndependentRows runs the step chain of each row with at most
// `limit` rows in flight.
//
//   - Each row runs in its own workflow coroutine through processOneRow, so
//     its steps stay strictly ordered and its operation identities (job,
//     row, step), idempotency keys and attempt ids are exactly those of the
//     sequential loop; redelivery is resolved by the operation ledger as
//     before.
//   - Rows are dispatched in source order. Coroutines are scheduled
//     deterministically, so the command sequence is replay-stable.
//   - beforeDispatch runs before each row is started (pause honouring).
//   - After the first error no further row is dispatched; rows already in
//     flight complete (cancelling them could leave unknown outcomes) and the
//     first error is returned. The caller advances its checkpoint only after
//     the whole chunk returns, so a resumed run never skips an unfinished
//     row.
//
// History stays bounded by the same per-chunk continue-as-new check as the
// sequential loop: a chunk records the same activities either way.
func processIndependentRows(
	ctx workflow.Context,
	jobID int64,
	tpl template.RuleTemplate,
	rows []connectors.Row,
	limit int,
	result *MigrationWorkflowResult,
	beforeDispatch func() error,
	base rowRun,
) error {
	if limit < 1 {
		limit = 1
	}
	sem := workflow.NewSemaphore(ctx, int64(limit))
	wg := workflow.NewWaitGroup(ctx)
	var firstErr error
	for _, row := range rows {
		if firstErr != nil {
			break
		}
		if beforeDispatch != nil {
			if err := beforeDispatch(); err != nil {
				firstErr = err
				break
			}
		}
		if err := sem.Acquire(ctx, 1); err != nil {
			firstErr = err
			break
		}
		if firstErr != nil {
			sem.Release(1)
			break
		}
		row := row
		wg.Add(1)
		workflow.Go(ctx, func(gctx workflow.Context) {
			defer wg.Done()
			defer sem.Release(1)
			if err := processOneRow(gctx, jobID, tpl, row, base, result); err != nil && firstErr == nil {
				firstErr = err
			}
		})
	}
	wg.Wait(ctx)
	return firstErr
}

// quotaRef forwards a destination's declared quota to CallEndpoint.
func quotaRef(q *template.Quota) *activities.QuotaRef {
	if q == nil {
		return nil
	}
	return &activities.QuotaRef{Key: q.Key, RequestsPerSecond: q.RequestsPerSecond, Burst: q.Burst}
}
