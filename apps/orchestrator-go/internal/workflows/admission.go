package workflows

import (
	"fmt"
	"time"

	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
)

// admissionQueueChange gates, via workflow.GetVersion, the intake admission
// gate (BL-007): a new job asks AdmitJob before it loads its template and
// waits, polling, while the deployment's running-job cap is reached.
// Histories recorded before it never asked and replay unchanged.
const (
	admissionQueueChange  = "admission-queue"
	admissionQueueVersion = 1
)

// admissionPollsPerRun bounds the history a long wait builds: after this
// many polls the run continues as new with the same input and keeps
// waiting (its place in the queue is in the database, not the history).
const admissionPollsPerRun = 120

// awaitAdmission is the gate. It returns nil once the job may run, a
// ContinueAsNewError when the wait should move to a fresh history, or the
// error that stopped the wait (cancellation, a failing activity).
//
// Only the first run of a job waits: a continued run (in.Checkpoint set)
// was admitted before it started its rows.
func awaitAdmission(ctx workflow.Context, in MigrationWorkflowInput) error {
	if in.Checkpoint != nil {
		return nil
	}
	if workflow.GetVersion(ctx, admissionQueueChange, workflow.DefaultVersion, admissionQueueVersion) < admissionQueueVersion {
		return nil
	}
	log := workflow.GetLogger(ctx)
	polls := 0
	for {
		var out activities.AdmitJobOutput
		if err := workflow.ExecuteActivity(ctx, "AdmitJob", activities.AdmitJobInput{JobID: in.JobID}).Get(ctx, &out); err != nil {
			return fmt.Errorf("admission: %w", err)
		}
		if out.Admitted {
			if polls > 0 {
				log.Info("job admitted from the intake queue", "jobId", in.JobID, "band", out.Band, "polls", polls)
			}
			return nil
		}
		if polls == 0 {
			log.Info("job queued: running-job cap reached", "jobId", in.JobID, "band", out.Band,
				"position", out.Position, "queued", out.Queued, "running", out.Running, "maxRunning", out.MaxRunning)
		}
		polls++
		if polls >= admissionPollsPerRun {
			return workflow.NewContinueAsNewError(ctx, MigrationWorkflow, in)
		}
		wait := out.PollAfter
		if wait <= 0 {
			wait = activities.DefaultAdmissionPoll
		}
		if wait > 10*time.Minute {
			wait = 10 * time.Minute
		}
		if err := workflow.Sleep(ctx, wait); err != nil {
			return err
		}
	}
}
