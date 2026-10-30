package workflows

import (
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
)

// fieldStepsVersion gates, via workflow.GetVersion, per-field pipelines
// ({"$from": f, "$steps": [...]}, DEF-006): the renderer resolves the input
// and the Python tier applies the steps. The marker is only requested for
// mappings that contain $steps, so other histories are unchanged; histories
// recorded before pipelines existed replay rendering the plain input.
const (
	fieldStepsChange  = "field-steps"
	fieldStepsVersion = 1
)

// LoadPythonModulesWorkflow returns the sources of library module versions
// for the transform worker, which has no database access. Scope is the
// organization, or the job's organization when only JobID is known. Missing
// versions are left out; the step that needs one fails as "not available".
func LoadPythonModulesWorkflow(ctx workflow.Context, in activities.LoadPythonModulesInput) (*activities.LoadPythonModulesOutput, error) {
	ctx = workflow.WithActivityOptions(ctx, workflow.ActivityOptions{
		StartToCloseTimeout: 15 * time.Second,
		RetryPolicy:         &temporal.RetryPolicy{MaximumAttempts: 3, InitialInterval: 500 * time.Millisecond},
	})
	var out activities.LoadPythonModulesOutput
	if err := workflow.ExecuteActivity(ctx, "LoadPythonModules", in).Get(ctx, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// InspectPythonModuleInput is a library module's source to validate.
type InspectPythonModuleInput struct {
	Source string `json:"source"`
}

// InspectPythonModuleResult mirrors the transform worker's inspection:
// syntax, sandbox restrictions and import allowlist (Errors), and the step
// functions with their settings and docstrings.
type InspectPythonModuleResult struct {
	OK        bool             `json:"ok"`
	Errors    []string         `json:"errors"`
	Functions []map[string]any `json:"functions"`
	Imports   []string         `json:"imports"`
}

// InspectPythonModuleWorkflow runs the transform worker's module inspection
// for the API's POST /python-modules. Read-only and short.
func InspectPythonModuleWorkflow(ctx workflow.Context, in InspectPythonModuleInput) (*InspectPythonModuleResult, error) {
	ctx = workflow.WithActivityOptions(ctx, previewActivityOptions(30*time.Second, time.Minute))
	var out InspectPythonModuleResult
	if err := workflow.ExecuteActivity(ctx, "inspect_python_module", in).Get(ctx, &out); err != nil {
		return nil, err
	}
	return &out, nil
}
