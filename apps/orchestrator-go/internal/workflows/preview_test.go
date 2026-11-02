package workflows

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/testsuite"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/preflight"
	"github.com/migration-platform/orchestrator/internal/template"
)

// fakeSandbox stands in for the Python worker's preview activities:
// "upper" uppercases the field; $py "boom" fails; any other $py evaluates to
// "py:<expr>".
type fakeSandbox struct {
	preprocessCalls, renderCalls int
}

func (f *fakeSandbox) preprocess(_ context.Context, in map[string]any) ([]map[string]any, error) {
	f.preprocessCalls++
	rows := in["rows"].([]any)
	out := make([]map[string]any, len(rows))
	for i, r := range rows {
		row := r.(map[string]any)
		if row["name"] == "explode" {
			out[i] = map[string]any{"error": "preprocess step 'p1' (python on 'name'): boom"}
			continue
		}
		cp := map[string]any{}
		for k, v := range row {
			cp[k] = v
		}
		if s, ok := cp["name"].(string); ok {
			cp["name"] = strings.ToUpper(s)
		}
		out[i] = map[string]any{"row": cp}
	}
	return out, nil
}

func (f *fakeSandbox) render(_ context.Context, in map[string]any) ([]map[string]any, error) {
	f.renderCalls++
	items := in["items"].([]any)
	out := make([]map[string]any, len(items))
	for i, it := range items {
		var errs []map[string]any
		var walk func(any, string) any
		walk = func(v any, at string) any {
			switch x := v.(type) {
			case map[string]any:
				if expr, ok := x["$py"].(string); ok {
					if expr == "boom" {
						errs = append(errs, map[string]any{"location": at, "error": "ZeroDivisionError: division by zero"})
						return nil
					}
					return "py:" + expr
				}
				cp := map[string]any{}
				for k, vv := range x {
					loc := k
					if at != "" {
						loc = at + "." + k
					}
					cp[k] = walk(vv, loc)
				}
				return cp
			}
			return v
		}
		payload := walk(it.(map[string]any)["payload"], "")
		out[i] = map[string]any{"payload": payload, "errors": errs}
	}
	return out, nil
}

func registerSandbox(env *testsuite.TestWorkflowEnvironment, f *fakeSandbox) {
	env.RegisterActivityWithOptions(f.preprocess, activity.RegisterOptions{Name: "preview_preprocess_batch"})
	env.RegisterActivityWithOptions(f.render, activity.RegisterOptions{Name: "preview_render_batch"})
}

func previewChainTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt", Version: 1, Name: "chain", Source: template.Source{Type: "csv"},
		Preprocess: []template.PreprocessStep{{ID: "p1", Field: "name", Fn: "python", Code: "result = value.upper()"}},
		Steps: []template.Step{
			{Name: "createCustomer", Mapping: map[string]any{"payload": map[string]any{
				"name":  map[string]any{"$from": "name"},
				"score": map[string]any{"$py": "row['n'] * 2"},
				"bad":   map[string]any{"$py": "boom"},
			}}, Destination: template.Destination{Type: "http", Method: "POST", URL: "https://crm.test/customers"}},
			{Name: "addAddress", Mapping: map[string]any{"payload": map[string]any{
				"customerId": map[string]any{"$fromResponse": "createCustomer", "path": "$.id"},
				"city":       map[string]any{"$from": "city"},
			}}, Destination: template.Destination{Type: "http", Method: "POST", URL: "https://crm.test/customers/{id}/address",
				PathParams: map[string]any{"id": map[string]any{"$fromResponse": "createCustomer", "path": "$.id"}}}},
			{Name: "tag", OnFailure: "", Mapping: map[string]any{"payload": map[string]any{
				"addressId": map[string]any{"$fromResponse": "addAddress", "path": "$.address.id"},
			}}, Destination: template.Destination{Type: "http", Method: "POST", URL: "https://crm.test/tags"}},
		},
	}
}

func runPreview(t *testing.T, in PreviewInput) (*PreviewResult, *fakeSandbox) {
	t.Helper()
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(10 * time.Second)
	f := &fakeSandbox{}
	registerSandbox(env, f)
	// No CallEndpoint is registered: a preview that tried to reach a
	// destination would fail here.
	env.ExecuteWorkflow(PreviewWorkflow, in)
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	var res PreviewResult
	require.NoError(t, env.GetWorkflowResult(&res))
	return &res, f
}

func TestPreviewUsesSandboxAndFixturesAndLabelsPlaceholders(t *testing.T) {
	tpl := previewChainTemplate()
	tpl.Steps[0].OnFailure = "continue" // keep later steps reachable despite "bad"
	res, f := runPreview(t, PreviewInput{
		Template: tpl,
		Rows:     []map[string]any{{"name": "ada", "n": 2, "city": "Oslo"}},
		Responses: map[string]json.RawMessage{
			"createCustomer": json.RawMessage(`{"id": "cus_42"}`),
		},
	})
	require.Equal(t, "transform-worker", res.Engine)
	require.True(t, res.PythonEvaluated)
	require.Equal(t, 1, f.preprocessCalls)
	require.Equal(t, 1, f.renderCalls, "all $py payloads go to the sandbox in one batch")

	row := res.Rows[0]
	require.Equal(t, "ADA", row.Preprocessed["name"])
	require.Len(t, row.Steps, 3)

	first := row.Steps[0]
	require.Equal(t, "ADA", first.Payload["name"])
	require.Equal(t, "py:row['n'] * 2", first.Payload["score"])
	require.Nil(t, first.Payload["bad"])
	require.Equal(t, []FieldError{{Kind: "python", Location: "bad", Error: "ZeroDivisionError: division by zero"}}, first.Errors)
	require.Equal(t, "fixture", first.ResponseSource)

	second := row.Steps[1]
	require.Equal(t, "cus_42", second.Payload["customerId"], "fixture response resolves $fromResponse")
	require.Equal(t, "https://crm.test/customers/cus_42/address", second.URL)
	require.Empty(t, second.Placeholders)
	require.Empty(t, second.NotReached)

	third := row.Steps[2]
	require.Equal(t, "none", second.ResponseSource)
	require.Equal(t, PlaceholderText("addAddress", "$.address.id"), third.Payload["addressId"])
	require.Equal(t, []Placeholder{{Location: "addressId", Step: "addAddress", Path: "$.address.id",
		Text: PlaceholderText("addAddress", "$.address.id")}}, third.Placeholders)
}

func TestPreviewReportsFixtureMismatchAndStopsTheChain(t *testing.T) {
	tpl := previewChainTemplate()
	tpl.Steps[0].Mapping = map[string]any{"payload": map[string]any{"name": map[string]any{"$from": "name"}}}
	res, _ := runPreview(t, PreviewInput{
		Template: tpl,
		Rows:     []map[string]any{{"name": "bo"}, {"name": "explode"}},
		Responses: map[string]json.RawMessage{
			"createCustomer": json.RawMessage(`{"id": "cus_1"}`),
		},
		RowResponses: []map[string]json.RawMessage{{"createCustomer": json.RawMessage(`{"other": 1}`)}},
	})
	first := res.Rows[0]
	// Row 0 overrides the fixture with a body lacking $.id: a job would fail
	// the same way, so it is an error, not a placeholder.
	require.Len(t, first.Steps[1].Errors, 2)
	require.Equal(t, "mapping", first.Steps[1].Errors[0].Kind)
	require.Contains(t, first.Steps[1].Errors[0].Error, "matched nothing")
	require.Equal(t, "destination", first.Steps[1].Errors[1].Kind)
	require.Contains(t, first.Steps[2].NotReached, `step "addAddress" fails`)

	second := res.Rows[1]
	require.Contains(t, second.Error, "boom")
	require.Empty(t, second.Steps)
}

func TestPreviewWithoutPythonSkipsSandbox(t *testing.T) {
	tpl := template.RuleTemplate{ID: "rt", Version: 1, Name: "plain", Source: template.Source{Type: "csv"},
		Mapping:     map[string]any{"payload": map[string]any{"email": map[string]any{"$from": "email"}, "src": map[string]any{"$literal": "legacy"}}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "https://x.test/c"}}
	res, f := runPreview(t, PreviewInput{Template: tpl, Rows: []map[string]any{{"email": "a@x"}}})
	require.False(t, res.PythonEvaluated)
	require.Zero(t, f.preprocessCalls+f.renderCalls)
	require.Equal(t, map[string]any{"email": "a@x", "src": "legacy"}, res.Rows[0].Steps[0].Payload)
	require.Equal(t, "main", res.Rows[0].Steps[0].Step)
}

// ---------------- PreflightWorkflow ----------------

type preflightStub struct {
	tpl     template.RuleTemplate
	scan    preflight.Summary
	rows    []connectors.Row
	records []activities.RecordPreflightInput
	ingests int
}

func (s *preflightStub) LoadTemplate(_ context.Context, _ activities.LoadTemplateInput) (activities.LoadTemplateOutput, error) {
	return activities.LoadTemplateOutput{Template: s.tpl, Version: 3}, nil
}

func (s *preflightStub) PreflightScan(_ context.Context, in activities.PreflightScanInput) (activities.PreflightScanOutput, error) {
	if in.ConnectorKind != "csv" || in.SourceID != 9 {
		return activities.PreflightScanOutput{}, fmt.Errorf("unexpected scan input %+v", in)
	}
	return activities.PreflightScanOutput{Summary: s.scan, SourceVersion: "etag-1"}, nil
}

func (s *preflightStub) Ingest(_ context.Context, in activities.IngestInput) (activities.IngestOutput, error) {
	s.ingests++
	if in.ExpectedSourceVersion != "etag-1" {
		return activities.IngestOutput{}, fmt.Errorf("expected pinned source version, got %q", in.ExpectedSourceVersion)
	}
	var off connectors.Offset
	_ = json.Unmarshal(in.Offset, &off)
	start := int(off.Items)
	end := min(start+in.BatchSize, len(s.rows))
	return activities.IngestOutput{Rows: s.rows[start:end], NewOffset: connectors.Offset{Items: int64(end)}, Done: end == len(s.rows)}, nil
}

func (s *preflightStub) RecordPreflight(_ context.Context, in activities.RecordPreflightInput) error {
	s.records = append(s.records, in)
	return nil
}

func runPreflightWF(t *testing.T, stub *preflightStub, in PreflightInput) preflight.Summary {
	t.Helper()
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(10 * time.Second)
	env.RegisterActivityWithOptions(stub.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	registerAdmitAlways(env)
	env.RegisterActivityWithOptions(stub.PreflightScan, activities.RegisterOptions("PreflightScan"))
	env.RegisterActivityWithOptions(stub.Ingest, activities.RegisterOptions("Ingest"))
	env.RegisterActivityWithOptions(stub.RecordPreflight, activities.RegisterOptions("RecordPreflight"))
	registerSandbox(env, &fakeSandbox{})
	env.ExecuteWorkflow(PreflightWorkflow, in)
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	var s preflight.Summary
	require.NoError(t, env.GetWorkflowResult(&s))
	return s
}

func preflightInput() PreflightInput {
	return PreflightInput{OrgID: 1, PreflightID: 5, RuleTemplateID: 7, RuleTemplateVersion: 3,
		SourceRef: map[string]any{"type": "minio", "source_id": float64(9), "bucket": "b", "key": "uploads/1/x.csv", "filename": "x.csv"}}
}

func TestPreflightEvaluatesRowsAndRecordsSummary(t *testing.T) {
	scan := preflight.NewSummary()
	scan.Records = 3
	scan.Coverage.Structural = "all 3 records"
	stub := &preflightStub{
		tpl:  previewChainTemplate(),
		scan: scan,
		rows: []connectors.Row{
			{Index: 0, Data: map[string]any{"name": "a", "n": 1}},
			{Index: 1, Data: map[string]any{"name": "explode"}},
			{Index: 2, Data: map[string]any{"name": "c", "n": 3}},
		},
	}
	s := runPreflightWF(t, stub, preflightInput())

	require.EqualValues(t, 3, s.Evaluated)
	require.EqualValues(t, 3, s.EvaluatedWithErrors)
	require.Equal(t, "failed", s.Verdict)
	require.EqualValues(t, 1, s.IssueCounts[preflight.KindPreprocessError])
	// Rows 1 and 3 fail the "bad" $py expression; the chain then stops, so
	// later steps (which only lack fixtures) add no issues.
	require.EqualValues(t, 2, s.IssueCounts[preflight.KindPythonError])
	require.Equal(t, "all 3 rows", s.Coverage.Evaluation)
	require.Contains(t, strings.Join(s.Coverage.Unvalidated, "\n"), `response of step "createCustomer" used placeholders`)
	require.Contains(t, s.Coverage.Unvalidated[0], "never calls the destination")

	last := stub.records[len(stub.records)-1]
	require.Equal(t, "completed", last.Status)
	require.Equal(t, "failed", last.Summary.Verdict)
	require.Equal(t, "running", stub.records[0].Status)
}

func TestPreflightStopsEvaluationAtFirstParseErrorAndLimit(t *testing.T) {
	scan := preflight.NewSummary()
	scan.Records = 10
	scan.IngestStopsAtRow = 3
	scan.ParseErrors = 1
	scan.Add(preflight.Issue{Kind: preflight.KindParseError, Severity: preflight.SeverityError, Row: 3, Line: 4, Message: "bad quote"})
	tpl := template.RuleTemplate{ID: "rt", Version: 1, Name: "plain", Source: template.Source{Type: "csv"},
		Mapping:     map[string]any{"payload": map[string]any{"email": map[string]any{"$from": "email"}}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "https://x.test/c"}}
	rows := make([]connectors.Row, 10)
	for i := range rows {
		rows[i] = connectors.Row{Index: int64(i), Data: map[string]any{"email": fmt.Sprintf("%d@x", i)}}
	}
	stub := &preflightStub{tpl: tpl, scan: scan, rows: rows}
	s := runPreflightWF(t, stub, preflightInput())
	require.EqualValues(t, 2, s.Evaluated, "rows after the first parse error are never read by a job")
	require.Equal(t, "failed", s.Verdict)
	require.Contains(t, strings.Join(s.Coverage.Unvalidated, "\n"), "stops reading at record 3")

	limited := preflightInput()
	limited.EvaluateRows = 1
	stub2 := &preflightStub{tpl: tpl, scan: preflight.NewSummary(), rows: rows}
	stub2.scan.Records = 10
	s2 := runPreflightWF(t, stub2, limited)
	require.EqualValues(t, 1, s2.Evaluated)
	require.Equal(t, "passed", s2.Verdict)
	require.Contains(t, strings.Join(s2.Coverage.Unvalidated, "\n"), "first 1 of 10 rows only")
}
