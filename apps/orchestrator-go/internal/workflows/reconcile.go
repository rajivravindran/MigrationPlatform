package workflows

import (
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/reconcile"
)

// Reconciliation pages: receipt classification is a database read, so pages
// are large; a read-back page is bounded so one activity at the default
// verification rate finishes well inside its timeout.
const (
	reconcileReceiptPage  = 500
	reconcileReadbackPage = 50
	// reconcilePagesPerRun bounds the history of one run (about five events
	// per page); the workflow continues as new with its cursor after it.
	reconcilePagesPerRun = 400
)

// ReconcileJobInput drives ReconcileJobWorkflow. A continued run carries the
// cursor and skips StartReconciliation.
type ReconcileJobInput struct {
	RunID     int64  `json:"runId"`
	Continued bool   `json:"continued,omitempty"`
	After     int64  `json:"after,omitempty"`
	Mode      string `json:"mode,omitempty"`
}

// ReconcileJobResult is the recorded outcome of the run.
type ReconcileJobResult struct {
	Status  string `json:"status"`
	Verdict string `json:"verdict,omitempty"`
	Error   string `json:"error,omitempty"`
}

func reconcilePageOptions(mode string) workflow.ActivityOptions {
	timeout := 5 * time.Minute
	if mode == reconcile.ModeReadback {
		timeout = 15 * time.Minute
	}
	return workflow.ActivityOptions{
		StartToCloseTimeout: timeout,
		HeartbeatTimeout:    2 * time.Minute,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        2 * time.Second,
			BackoffCoefficient:     2,
			MaximumInterval:        time.Minute,
			MaximumAttempts:        5,
			NonRetryableErrorTypes: []string{activities.ErrTypeReconcileInvalid, activities.ErrTypeSecretUnavailable},
		},
	}
}

// ReconcileJobWorkflow reconciles one finished job (roadmap R11, ADR 0006).
// It is a separate workflow from MigrationWorkflow, started on request, so
// existing migration histories are unaffected. It reads job outcomes, sends
// at most read-only verification requests, and writes only reconciliation
// records: running it any number of times cannot change the destination.
func ReconcileJobWorkflow(ctx workflow.Context, in ReconcileJobInput) (ReconcileJobResult, error) {
	if in.RunID <= 0 {
		return ReconcileJobResult{}, temporal.NewNonRetryableApplicationError("runId is required", "InvalidInput", nil)
	}
	res, err := runReconciliation(ctx, in)
	if err == nil || workflow.IsContinueAsNewError(err) {
		return res, err
	}
	dctx, cancel := workflow.NewDisconnectedContext(ctx)
	defer cancel()
	fctx := workflow.WithActivityOptions(dctx, finishActivityOptions())
	if ferr := workflow.ExecuteActivity(fctx, "FailReconciliation", activities.FailReconciliationInput{
		RunID: in.RunID, Error: failureMessage(err),
	}).Get(fctx, nil); ferr != nil {
		workflow.GetLogger(ctx).Error("FailReconciliation failed", "runId", in.RunID, "err", ferr)
	}
	return ReconcileJobResult{Status: "failed", Error: failureMessage(err)}, err
}

func runReconciliation(ctx workflow.Context, in ReconcileJobInput) (ReconcileJobResult, error) {
	fctx := workflow.WithActivityOptions(ctx, finishActivityOptions())
	mode, after := in.Mode, in.After
	if !in.Continued {
		var started activities.StartReconciliationOutput
		sctx := workflow.WithActivityOptions(ctx, workflow.ActivityOptions{
			StartToCloseTimeout:    time.Minute,
			ScheduleToCloseTimeout: 10 * time.Minute,
			RetryPolicy: &temporal.RetryPolicy{
				InitialInterval:        time.Second,
				BackoffCoefficient:     2,
				MaximumInterval:        30 * time.Second,
				NonRetryableErrorTypes: []string{activities.ErrTypeReconcileInvalid},
			},
		})
		if err := workflow.ExecuteActivity(sctx, "StartReconciliation", activities.ReconcileRunInput{RunID: in.RunID}).Get(sctx, &started); err != nil {
			return ReconcileJobResult{}, err
		}
		mode, after = started.Mode, -1
	}
	limit := reconcileReceiptPage
	if mode == reconcile.ModeReadback {
		limit = reconcileReadbackPage
	}
	pctx := workflow.WithActivityOptions(ctx, reconcilePageOptions(mode))
	for pages := 0; ; pages++ {
		if pages >= reconcilePagesPerRun || workflow.GetInfo(ctx).GetContinueAsNewSuggested() {
			return ReconcileJobResult{}, workflow.NewContinueAsNewError(ctx, ReconcileJobWorkflow, ReconcileJobInput{
				RunID: in.RunID, Continued: true, After: after, Mode: mode,
			})
		}
		var page activities.ReconcilePageOutput
		if err := workflow.ExecuteActivity(pctx, "ReconcilePage", activities.ReconcilePageInput{
			RunID: in.RunID, After: after, Limit: limit,
		}).Get(pctx, &page); err != nil {
			return ReconcileJobResult{}, err
		}
		after = page.Next
		if page.Done {
			break
		}
	}
	var fin activities.FinalizeReconciliationOutput
	if err := workflow.ExecuteActivity(fctx, "FinalizeReconciliation", activities.ReconcileRunInput{RunID: in.RunID}).Get(fctx, &fin); err != nil {
		return ReconcileJobResult{}, err
	}
	return ReconcileJobResult{Status: fin.Status, Verdict: fin.Verdict, Error: fin.Error}, nil
}
