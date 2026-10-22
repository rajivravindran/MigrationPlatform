package workflows

import (
	"context"
	"sync"
	"testing"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/reconcile"
)

type reconcileStub struct {
	mu        sync.Mutex
	mode      string
	pages     []activities.ReconcilePageInput
	lastRow   int64
	pageErr   error
	finalized int
	failed    []activities.FailReconciliationInput
}

func registerReconcile(env *testsuite.TestWorkflowEnvironment, s *reconcileStub) {
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.ReconcileRunInput) (activities.StartReconciliationOutput, error) {
		return activities.StartReconciliationOutput{JobID: 9, Mode: s.mode, Revision: 1}, nil
	}, activities.RegisterOptions("StartReconciliation"))
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.ReconcilePageInput) (activities.ReconcilePageOutput, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		s.pages = append(s.pages, in)
		if s.pageErr != nil {
			return activities.ReconcilePageOutput{}, s.pageErr
		}
		next := in.After + int64(in.Limit)
		if next >= s.lastRow {
			return activities.ReconcilePageOutput{Next: s.lastRow, Rows: int(s.lastRow - in.After), Done: true}, nil
		}
		return activities.ReconcilePageOutput{Next: next, Rows: in.Limit}, nil
	}, activities.RegisterOptions("ReconcilePage"))
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.ReconcileRunInput) (activities.FinalizeReconciliationOutput, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		s.finalized++
		return activities.FinalizeReconciliationOutput{Status: "completed", Verdict: reconcile.RunClean}, nil
	}, activities.RegisterOptions("FinalizeReconciliation"))
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.FailReconciliationInput) error {
		s.mu.Lock()
		defer s.mu.Unlock()
		s.failed = append(s.failed, in)
		return nil
	}, activities.RegisterOptions("FailReconciliation"))
}

func TestReconcileJobWorkflowPagesFromRowZero(t *testing.T) {
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	s := &reconcileStub{mode: reconcile.ModeReceipt, lastRow: 1200}
	registerReconcile(env, s)
	env.ExecuteWorkflow(ReconcileJobWorkflow, ReconcileJobInput{RunID: 4})
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	var res ReconcileJobResult
	require.NoError(t, env.GetWorkflowResult(&res))
	require.Equal(t, "completed", res.Status)
	require.Len(t, s.pages, 3)
	require.Equal(t, int64(-1), s.pages[0].After, "row zero must be reconciled")
	require.Equal(t, reconcileReceiptPage, s.pages[0].Limit)
	require.Equal(t, int64(499), s.pages[1].After, "the next page starts after the last row read")
	require.Equal(t, 1, s.finalized)
	require.Empty(t, s.failed)
}

func TestReconcileJobWorkflowReadbackUsesSmallPages(t *testing.T) {
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	s := &reconcileStub{mode: reconcile.ModeReadback, lastRow: 60}
	registerReconcile(env, s)
	env.ExecuteWorkflow(ReconcileJobWorkflow, ReconcileJobInput{RunID: 4})
	require.NoError(t, env.GetWorkflowError())
	require.Len(t, s.pages, 2)
	require.Equal(t, reconcileReadbackPage, s.pages[0].Limit)
}

func TestReconcileJobWorkflowRecordsFailure(t *testing.T) {
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	s := &reconcileStub{mode: reconcile.ModeReadback, lastRow: 60,
		pageErr: temporal.NewNonRetryableApplicationError("secret missing", activities.ErrTypeSecretUnavailable, nil)}
	registerReconcile(env, s)
	env.ExecuteWorkflow(ReconcileJobWorkflow, ReconcileJobInput{RunID: 4})
	require.Error(t, env.GetWorkflowError())
	require.Len(t, s.pages, 1, "a non-retryable page error is not retried")
	require.Len(t, s.failed, 1)
	require.Contains(t, s.failed[0].Error, "secret missing")
	require.Zero(t, s.finalized)
}

func TestReconcileJobWorkflowContinuesAsNewWithCursor(t *testing.T) {
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	s := &reconcileStub{mode: reconcile.ModeReceipt, lastRow: 5000}
	registerReconcile(env, s)
	env.ExecuteWorkflow(ReconcileJobWorkflow, ReconcileJobInput{RunID: 4, Continued: true, After: 999, Mode: reconcile.ModeReceipt})
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, int64(999), s.pages[0].After, "a continued run resumes at its cursor")

	env = (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	s = &reconcileStub{mode: reconcile.ModeReceipt, lastRow: 5000}
	registerReconcile(env, s)
	env.SetContinueAsNewSuggested(true)
	env.ExecuteWorkflow(ReconcileJobWorkflow, ReconcileJobInput{RunID: 4})
	err := env.GetWorkflowError()
	require.Error(t, err)
	var can *workflow.ContinueAsNewError
	require.ErrorAs(t, err, &can)
	require.Empty(t, s.failed, "continue-as-new is not a failure")
}
