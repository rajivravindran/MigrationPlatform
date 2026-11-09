package workflows

import (
	"context"
	"fmt"
	"sort"
	"sync"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// rowRecorder is a destination double: it records every CallEndpoint and
// PersistOutcome, tracks how many rows are in flight, and the order of step
// starts/ends per row.
type rowRecorder struct {
	mu          sync.Mutex
	inFlight    map[int64]bool
	maxInFlight int
	calls       map[string]int    // "row/step" -> CallEndpoint count
	keys        map[string]string // "row/step" -> idempotency key
	quotas      map[string]*activities.QuotaRef
	events      map[int64][]string // per row: "start:step", "end:step"
	persisted   map[int64]int
	attemptIDs  map[int64]string
	callDelay   time.Duration
	failPersist int64 // row whose PersistOutcome fails (-1: none)
}

func newRowRecorder() *rowRecorder {
	return &rowRecorder{
		inFlight: map[int64]bool{}, calls: map[string]int{}, keys: map[string]string{},
		quotas: map[string]*activities.QuotaRef{}, events: map[int64][]string{},
		persisted: map[int64]int{}, attemptIDs: map[int64]string{},
		callDelay: 5 * time.Millisecond, failPersist: -1,
	}
}

func (r *rowRecorder) CallEndpoint(_ context.Context, in activities.CallEndpointInput) (activities.CallEndpointOutput, error) {
	k := fmt.Sprintf("%d/%s", in.RowIndex, in.StepName)
	r.mu.Lock()
	r.calls[k]++
	r.keys[k] = in.IdempotencyKey
	r.quotas[k] = in.Quota
	r.events[in.RowIndex] = append(r.events[in.RowIndex], "start:"+in.StepName)
	r.inFlight[in.RowIndex] = true
	if len(r.inFlight) > r.maxInFlight {
		r.maxInFlight = len(r.inFlight)
	}
	r.mu.Unlock()

	time.Sleep(r.callDelay)

	r.mu.Lock()
	r.events[in.RowIndex] = append(r.events[in.RowIndex], "end:"+in.StepName)
	if in.StepIndex == 1 { // last step of the two-step chain
		delete(r.inFlight, in.RowIndex)
	}
	r.mu.Unlock()
	return activities.CallEndpointOutput{Status: 201, Succeeded: true, Outcome: activities.CallSucceeded,
		Body: []byte(fmt.Sprintf(`{"id":"r%d"}`, in.RowIndex))}, nil
}

func (r *rowRecorder) PersistOutcome(_ context.Context, in activities.PersistOutcomeInput) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	delete(r.inFlight, in.RowIndex)
	if in.RowIndex == r.failPersist {
		return temporal.NewNonRetryableApplicationError("database unavailable", "PersistFailed", nil)
	}
	r.persisted[in.RowIndex]++
	r.attemptIDs[in.RowIndex] = in.AttemptID
	return nil
}

func twoStepTemplate(exec *template.Execution) template.RuleTemplate {
	quota := &template.Quota{Key: "crm-prod", RequestsPerSecond: 25, Burst: 5}
	return template.RuleTemplate{
		ID: "rt_par", Version: 1, Name: "par", Source: template.Source{Type: "csv"},
		Concurrency: 16, // legacy field: must not enable parallelism on its own
		Execution:   exec,
		Steps: []template.Step{
			{Name: "create", Mapping: map[string]any{"payload": map[string]any{"email": map[string]any{"$from": "email"}}},
				Destination: template.Destination{Type: "http", Method: "POST", URL: "http://crm.test/contacts", Quota: quota}},
			{Name: "update", Mapping: map[string]any{"payload": map[string]any{"id": map[string]any{"$fromResponse": "create", "path": "$.id"}}},
				Destination: template.Destination{Type: "http", Method: "PUT", URL: "http://crm.test/contacts/x", Quota: quota}},
		},
	}
}

func makeRows(n int) []connectors.Row {
	rows := make([]connectors.Row, n)
	for i := range rows {
		rows[i] = connectors.Row{Index: int64(i), Data: map[string]any{"email": fmt.Sprintf("u%d@example.test", i)}}
	}
	return rows
}

func runRows(t *testing.T, tpl template.RuleTemplate, rows []connectors.Row, rec *rowRecorder,
	setup func(env *testsuite.TestWorkflowEnvironment)) (*testsuite.TestWorkflowEnvironment, *jobFinish) {
	t.Helper()
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	env.SetTestTimeout(30 * time.Second)
	stub := &stubActivities{tpl: tpl, rows: rows}
	env.RegisterActivityWithOptions(stub.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	registerAdmitAlways(env)
	env.RegisterActivityWithOptions(stub.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
	env.RegisterActivityWithOptions(stub.Ingest, activities.RegisterOptions("Ingest"))
	env.RegisterActivityWithOptions(rec.CallEndpoint, activities.RegisterOptions("CallEndpoint"))
	env.RegisterActivityWithOptions(rec.PersistOutcome, activities.RegisterOptions("PersistOutcome"))
	env.RegisterActivityWithOptions(stub.PersistStepOutcome, activities.RegisterOptions("PersistStepOutcome"))
	env.RegisterActivityWithOptions(stub.LoadRowState, activities.RegisterOptions("LoadRowState"))
	env.RegisterActivityWithOptions(stub.PublishProgress, activities.RegisterOptions("PublishProgress"))
	finish := registerJobFinish(env)
	if setup != nil {
		setup(env)
	}
	env.ExecuteWorkflow(MigrationWorkflow, MigrationWorkflowInput{
		OrgID: 1, JobID: 9, RuleTemplateID: 3, RuleTemplateVersion: 1, SourceRef: map[string]any{"type": "csv"},
	})
	require.True(t, env.IsWorkflowCompleted())
	return env, finish
}

func TestIndependentRowsRunBoundedInParallelWithOrderedSteps(t *testing.T) {
	rec := newRowRecorder()
	rows := makeRows(12)
	env, _ := runRows(t, twoStepTemplate(&template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 3}), rows, rec, nil)
	require.NoError(t, env.GetWorkflowError())
	var result MigrationWorkflowResult
	require.NoError(t, env.GetWorkflowResult(&result))
	require.EqualValues(t, 12, result.Processed)

	require.Greater(t, rec.maxInFlight, 1, "independent rows must overlap")
	require.LessOrEqual(t, rec.maxInFlight, 3, "no more than maxParallelRows rows in flight")
	for _, row := range rows {
		for _, step := range []string{"create", "update"} {
			require.Equal(t, 1, rec.calls[fmt.Sprintf("%d/%s", row.Index, step)], "row %d step %s sent exactly once", row.Index, step)
		}
		require.Equal(t, []string{"start:create", "end:create", "start:update", "end:update"}, rec.events[row.Index],
			"steps of row %d must stay strictly ordered", row.Index)
		require.Equal(t, 1, rec.persisted[row.Index], "row %d outcome persisted once", row.Index)
	}
	q := rec.quotas["0/create"]
	require.NotNil(t, q, "the declared destination quota reaches CallEndpoint")
	require.Equal(t, activities.QuotaRef{Key: "crm-prod", RequestsPerSecond: 25, Burst: 5}, *q)
}

func TestIndependentRowsKeepSequentialOperationIdentities(t *testing.T) {
	rows := makeRows(8)
	seq := newRowRecorder()
	env, _ := runRows(t, twoStepTemplate(nil), rows, seq, nil)
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, 1, seq.maxInFlight, "without an explicit declaration rows stay sequential (legacy concurrency is ignored)")

	par := newRowRecorder()
	env, _ = runRows(t, twoStepTemplate(&template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 4}), rows, par, nil)
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, seq.keys, par.keys, "operation identities (idempotency keys) must not depend on scheduling")
	for i := range rows {
		idx := int64(i)
		require.Regexp(t, fmt.Sprintf(`:%d$`, idx), par.attemptIDs[idx], "row attempt id stays run:row")
	}
}

func TestIndependentRowsStopDispatchAfterAnError(t *testing.T) {
	rec := newRowRecorder()
	rec.failPersist = 4
	env, finish := runRows(t, twoStepTemplate(&template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 3}), makeRows(20), rec, nil)
	require.Error(t, env.GetWorkflowError())
	require.Len(t, finish.finalized, 1, "the job is still finalized")

	var started []int
	for k := range rec.calls {
		var row int
		var step string
		_, _ = fmt.Sscanf(k, "%d/%s", &row, &step)
		if step == "create" {
			started = append(started, row)
		}
	}
	sort.Ints(started)
	require.LessOrEqual(t, started[len(started)-1], 4+3, "no row is dispatched after the failure beyond those already in flight")
	for _, row := range started {
		if row == 4 {
			continue
		}
		require.Equal(t, 1, rec.persisted[int64(row)], "in-flight row %d must complete and persist, not be abandoned", row)
	}
}

// A redelivered CallEndpoint (worker loss, retryable error) carries the same
// operation identity, so the operation ledger replays the receipt rather
// than sending again; other in-flight rows are unaffected.
func TestIndependentRowsRedeliveryKeepsOperationIdentity(t *testing.T) {
	var mu sync.Mutex
	keysSeen := map[string][]string{}
	sent := map[string]int{} // effects applied by the destination double
	call := func(_ context.Context, in activities.CallEndpointInput) (activities.CallEndpointOutput, error) {
		k := fmt.Sprintf("%d/%s", in.RowIndex, in.StepName)
		mu.Lock()
		defer mu.Unlock()
		keysSeen[k] = append(keysSeen[k], in.IdempotencyKey)
		first := len(keysSeen[k]) == 1
		if in.RowIndex == 2 && in.StepName == "update" && first {
			// Applied, then the worker died before acknowledging.
			sent[in.IdempotencyKey]++
			return activities.CallEndpointOutput{}, temporal.NewApplicationError("worker lost", activities.ErrTypeOutcomeUnknown)
		}
		// Ledger semantics: an operation key already applied replays.
		if sent[in.IdempotencyKey] == 0 {
			sent[in.IdempotencyKey]++
		}
		return activities.CallEndpointOutput{Status: 201, Succeeded: true, Outcome: activities.CallSucceeded, Body: []byte(`{"id":"x"}`)}, nil
	}
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	env.SetTestTimeout(30 * time.Second)
	stub := &stubActivities{tpl: twoStepTemplate(&template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 4}), rows: makeRows(6)}
	registerStub(env, stub)
	env.RegisterActivityWithOptions(call, activities.RegisterOptions("CallEndpoint"))
	env.ExecuteWorkflow(MigrationWorkflow, MigrationWorkflowInput{OrgID: 1, JobID: 9, RuleTemplateID: 3, RuleTemplateVersion: 1,
		SourceRef: map[string]any{"type": "csv"}})
	require.NoError(t, env.GetWorkflowError())
	var result MigrationWorkflowResult
	require.NoError(t, env.GetWorkflowResult(&result))
	require.EqualValues(t, 6, result.Processed)

	require.Len(t, keysSeen["2/update"], 2, "the failed attempt was retried")
	require.Equal(t, keysSeen["2/update"][0], keysSeen["2/update"][1], "a redelivery keeps the operation key")
	for k, ks := range keysSeen {
		if k != "2/update" {
			require.Len(t, ks, 1, "%s must be sent once", k)
		}
	}
	for key, n := range sent {
		require.Equal(t, 1, n, "operation %s applied once", key)
	}
}

type gateResult struct {
	Gates     int
	Processed int64
	Err       string
	WaitedMin float64
}

// gateWorkflow drives processIndependentRows directly with a dispatch gate
// that blocks (like a pause) before the third row and fails before the
// fifth when failAt is set.
func gateWorkflow(ctx workflow.Context, rows []connectors.Row, failAt int) (gateResult, error) {
	ctx = workflow.WithActivityOptions(ctx, defaultActivityOptions(nil))
	var res gateResult
	start := workflow.Now(ctx)
	gate := func() error {
		res.Gates++
		if res.Gates == 3 {
			return workflow.Sleep(ctx, time.Minute)
		}
		if failAt > 0 && res.Gates == failAt {
			return fmt.Errorf("gate refused row %d", res.Gates-1)
		}
		return nil
	}
	result := &MigrationWorkflowResult{}
	err := processIndependentRows(ctx, 9, twoStepTemplate(nil), rows, 2, result, gate, rowRun{})
	res.Processed = result.Processed
	res.WaitedMin = workflow.Now(ctx).Sub(start).Minutes()
	if err != nil {
		res.Err = err.Error()
	}
	return res, nil
}

func runGate(t *testing.T, rec *rowRecorder, failAt int) gateResult {
	t.Helper()
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	env.RegisterWorkflow(gateWorkflow)
	env.RegisterActivityWithOptions(rec.CallEndpoint, activities.RegisterOptions("CallEndpoint"))
	env.RegisterActivityWithOptions(rec.PersistOutcome, activities.RegisterOptions("PersistOutcome"))
	env.RegisterActivityWithOptions((&stubActivities{}).PersistStepOutcome, activities.RegisterOptions("PersistStepOutcome"))
	env.ExecuteWorkflow(gateWorkflow, makeRows(6), failAt)
	require.NoError(t, env.GetWorkflowError())
	var res gateResult
	require.NoError(t, env.GetWorkflowResult(&res))
	return res
}

func TestIndependentRowsGateEveryDispatch(t *testing.T) {
	rec := newRowRecorder()
	res := runGate(t, rec, 0)
	require.Empty(t, res.Err)
	require.Equal(t, 6, res.Gates, "the pause gate runs before every row is dispatched")
	require.EqualValues(t, 6, res.Processed)
	require.GreaterOrEqual(t, res.WaitedMin, 1.0, "a blocked gate holds back dispatch")
}

func TestIndependentRowsGateErrorStopsDispatch(t *testing.T) {
	rec := newRowRecorder()
	res := runGate(t, rec, 5)
	require.Contains(t, res.Err, "gate refused row 4")
	require.EqualValues(t, 4, res.Processed, "rows dispatched before the refusal complete; none after it start")
	for row := int64(4); row < 6; row++ {
		require.Zero(t, rec.calls[fmt.Sprintf("%d/create", row)], "row %d must not be dispatched", row)
	}
}

// A run whose history predates parallelRowsVersion (GetVersion returns the
// default) must keep the sequential loop even if the template declares
// independent rows.
func TestIndependentRowsAreVersionGated(t *testing.T) {
	rec := newRowRecorder()
	env, _ := runRows(t, twoStepTemplate(&template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 4}), makeRows(6), rec,
		func(env *testsuite.TestWorkflowEnvironment) {
			env.OnGetVersion(parallelRowsChange, workflow.DefaultVersion, parallelRowsVersion).Return(workflow.DefaultVersion)
		})
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, 1, rec.maxInFlight, "pre-change histories replay the sequential loop")
}

func TestRowParallelismDefaults(t *testing.T) {
	tpl := template.RuleTemplate{Concurrency: 32}
	require.Equal(t, 1, tpl.RowParallelism())
	tpl.Execution = &template.Execution{Rows: template.RowsSequential, MaxParallelRows: 8}
	require.Equal(t, 1, tpl.RowParallelism())
	tpl.Execution = &template.Execution{Rows: template.RowsIndependent}
	require.Equal(t, template.DefaultMaxParallelRows, tpl.RowParallelism())
	tpl.Execution.MaxParallelRows = 1000
	require.Equal(t, template.MaxParallelRowsLimit, tpl.RowParallelism())
}
