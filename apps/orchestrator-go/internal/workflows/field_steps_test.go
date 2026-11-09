package workflows

import (
	"context"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/testsuite"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// applyFakeSteps stands in for the Python tier: builtin.uppercase and
// builtin.trim work; any other step fails.
func applyFakeSteps(node map[string]any) (any, []map[string]any, string) {
	value := node[template.ValueKey]
	var trace []map[string]any
	for i, s := range node[template.StepsKey].([]any) {
		fn, _ := s.(map[string]any)["fn"].(string)
		str := fmt.Sprint(value)
		switch fn {
		case "builtin.uppercase":
			value = strings.ToUpper(str)
		case "builtin.trim":
			value = strings.TrimSpace(str)
		default:
			trace = append(trace, map[string]any{"error": "unknown step " + fn})
			return nil, trace, fmt.Sprintf("step %d (%s): unknown", i+1, fn)
		}
		trace = append(trace, map[string]any{"value": value})
	}
	return value, trace, ""
}

func fieldStepsTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_fs", Version: 1, Name: "fs", Source: template.Source{Type: "csv"},
		Mapping: map[string]any{"payload": map[string]any{
			"name": map[string]any{"$from": "name", "$steps": []any{
				map[string]any{"fn": "builtin.trim"}, map[string]any{"fn": "builtin.uppercase"},
			}},
			"bad":   map[string]any{"$from": "name", "$steps": []any{map[string]any{"fn": "builtin.nope"}}},
			"email": map[string]any{"$from": "email"},
		}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "https://x.test/c"},
	}
}

func TestPreviewEvaluatesFieldStepsWithTraces(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(10 * time.Second)
	var gotOrg any
	render := func(_ context.Context, in map[string]any) ([]map[string]any, error) {
		gotOrg = in["orgId"]
		items := in["items"].([]any)
		out := make([]map[string]any, len(items))
		for i, it := range items {
			payload := it.(map[string]any)["payload"].(map[string]any)
			rendered := map[string]any{}
			var errs, traces []map[string]any
			for k, v := range payload {
				node, ok := v.(map[string]any)
				if !ok || node[template.StepsKey] == nil {
					rendered[k] = v
					continue
				}
				value, steps, errMsg := applyFakeSteps(node)
				rendered[k] = value
				traces = append(traces, map[string]any{"location": k, "input": node[template.ValueKey], "steps": steps, "output": value, "error": errMsg})
				if errMsg != "" {
					errs = append(errs, map[string]any{"location": k, "error": errMsg})
				}
			}
			out[i] = map[string]any{"payload": rendered, "errors": errs, "traces": traces}
		}
		return out, nil
	}
	env.RegisterActivityWithOptions(render, activity.RegisterOptions{Name: "preview_render_batch"})
	env.ExecuteWorkflow(PreviewWorkflow, PreviewInput{OrgID: 5, Template: fieldStepsTemplate(),
		Rows: []map[string]any{{"name": " ana ", "email": "a@x"}}})
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	var res PreviewResult
	require.NoError(t, env.GetWorkflowResult(&res))

	require.EqualValues(t, 5, gotOrg)
	require.True(t, res.PythonEvaluated)
	sp := res.Rows[0].Steps[0]
	require.Equal(t, "ANA", sp.Payload["name"])
	require.Equal(t, "a@x", sp.Payload["email"])
	require.Len(t, sp.Traces, 2)
	byLoc := map[string]FieldTrace{}
	for _, tr := range sp.Traces {
		byLoc[tr.Location] = tr
	}
	require.Equal(t, " ana ", byLoc["name"].Input)
	require.Equal(t, []StepTraceItem{{Value: "ana"}, {Value: "ANA"}}, byLoc["name"].Steps)
	require.NotEmpty(t, byLoc["bad"].Error)
	require.Len(t, sp.Errors, 1)
	require.Equal(t, "python", sp.Errors[0].Kind)
}

func TestMigrationWorkflowRoutesFieldStepsToThePythonTier(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(10 * time.Second)

	tpl := fieldStepsTemplate()
	delete(tpl.Mapping["payload"].(map[string]any), "bad")
	stub := &stubActivities{tpl: tpl, rows: []connectors.Row{
		{Index: 0, Data: map[string]any{"name": " ana ", "email": "a@x"}},
		{Index: 1, Data: map[string]any{"name": "kenji", "email": "k@x"}},
	}}
	var jobIDs []any
	render := func(_ context.Context, in map[string]any) ([]map[string]any, error) {
		jobIDs = append(jobIDs, in["jobId"])
		payload := in["payload"].(map[string]any)
		out := map[string]any{}
		for k, v := range payload {
			if node, ok := v.(map[string]any); ok && node[template.StepsKey] != nil {
				value, _, errMsg := applyFakeSteps(node)
				if errMsg != "" {
					return nil, fmt.Errorf("%s", errMsg)
				}
				out[k] = value
				continue
			}
			out[k] = v
		}
		return []map[string]any{out}, nil
	}
	var bodies []map[string]any
	call := func(_ context.Context, in activities.CallEndpointInput) (activities.CallEndpointOutput, error) {
		bodies = append(bodies, in.Payload)
		return activities.CallEndpointOutput{Status: 200, Succeeded: true}, nil
	}
	env.RegisterActivityWithOptions(stub.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	registerAdmitAlways(env)
	env.RegisterActivityWithOptions(stub.Ingest, activities.RegisterOptions("Ingest"))
	env.RegisterActivityWithOptions(call, activities.RegisterOptions("CallEndpoint"))
	env.RegisterActivityWithOptions(stub.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
	env.RegisterActivityWithOptions(stub.PersistOutcome, activities.RegisterOptions("PersistOutcome"))
	env.RegisterActivityWithOptions(stub.PublishProgress, activities.RegisterOptions("PublishProgress"))
	env.RegisterActivityWithOptions(render, activity.RegisterOptions{Name: "render_payload_batch"})
	registerJobFinish(env)

	env.ExecuteWorkflow(MigrationWorkflow, MigrationWorkflowInput{
		OrgID: 1, JobID: 42, RuleTemplateID: 3, RuleTemplateVersion: 1,
		SourceRef: map[string]any{"type": "csv"},
	})
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	require.Len(t, bodies, 2)
	require.Equal(t, map[string]any{"name": "ANA", "email": "a@x"}, bodies[0])
	require.Equal(t, map[string]any{"name": "KENJI", "email": "k@x"}, bodies[1])
	require.Equal(t, []any{float64(42), float64(42)}, jobIDs)
}
