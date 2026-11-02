package workflows

import (
	"context"

	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/testsuite"

	"github.com/migration-platform/orchestrator/internal/activities"
)

// admitAlways stands in for the intake gate (BL-007) in tests that are not
// about it: every job is admitted at once and no intake policy applies.
type admitAlways struct{}

func (admitAlways) AdmitJob(_ context.Context, _ activities.AdmitJobInput) (activities.AdmitJobOutput, error) {
	return activities.AdmitJobOutput{Admitted: true}, nil
}

func (admitAlways) LoadIntakePolicy(_ context.Context, _ activities.LoadIntakePolicyInput) (activities.LoadIntakePolicyOutput, error) {
	return activities.LoadIntakePolicyOutput{}, nil
}

type activityRegistrar interface {
	RegisterActivityWithOptions(a interface{}, options activity.RegisterOptions)
}

// registerAdmitAlways registers the permissive gate on a test environment
// or worker.
func registerAdmitAlways(r activityRegistrar) {
	r.RegisterActivityWithOptions(admitAlways{}.AdmitJob, activities.RegisterOptions("AdmitJob"))
	r.RegisterActivityWithOptions(admitAlways{}.LoadIntakePolicy, activities.RegisterOptions("LoadIntakePolicy"))
}

var _ activityRegistrar = (*testsuite.TestWorkflowEnvironment)(nil)
