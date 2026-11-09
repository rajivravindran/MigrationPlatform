package activities

import (
	"context"
	"errors"
	"fmt"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// fakeChunkFx records what a chunk does instead of calling destinations and
// the database.
type fakeChunkFx struct {
	mu          sync.Mutex
	calls       []CallEndpointInput
	attemptIDs  []string
	steps       []PersistStepOutcomeInput
	outcomes    map[int64]PersistOutcomeInput
	events      []string // "call:row/step", "outcome:row"
	settled     map[int64]string
	inFlight    map[int64]bool
	maxInFlight int
	callCtxErrs []error

	callFn     func(ctx context.Context, in CallEndpointInput, attempt string) (CallEndpointOutput, error)
	persistErr func(in PersistOutcomeInput) error
	// keys is the business-key map the fake serves; lookupCalls records
	// each read (refs per call).
	keys        map[template.LookupRef]ResolvedLookup
	lookupCalls [][]template.LookupRef
}

func newFakeChunkFx() *fakeChunkFx {
	return &fakeChunkFx{outcomes: map[int64]PersistOutcomeInput{}, settled: map[int64]string{}, inFlight: map[int64]bool{}}
}

func (f *fakeChunkFx) call(ctx context.Context, in CallEndpointInput, attempt string) (CallEndpointOutput, error) {
	f.mu.Lock()
	f.calls = append(f.calls, in)
	f.attemptIDs = append(f.attemptIDs, attempt)
	f.events = append(f.events, fmt.Sprintf("call:%d/%s", in.RowIndex, in.StepName))
	f.inFlight[in.RowIndex] = true
	if len(f.inFlight) > f.maxInFlight {
		f.maxInFlight = len(f.inFlight)
	}
	fn := f.callFn
	f.mu.Unlock()
	if fn != nil {
		out, err := fn(ctx, in, attempt)
		f.mu.Lock()
		f.callCtxErrs = append(f.callCtxErrs, ctx.Err())
		f.mu.Unlock()
		return out, err
	}
	time.Sleep(2 * time.Millisecond)
	return CallEndpointOutput{Status: 201, Succeeded: true, Outcome: CallSucceeded,
		Body: []byte(fmt.Sprintf(`{"id":"r%d-%s"}`, in.RowIndex, in.StepName))}, nil
}

func (f *fakeChunkFx) persistStep(_ context.Context, in PersistStepOutcomeInput) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.steps = append(f.steps, in)
	return nil
}

func (f *fakeChunkFx) persistOutcome(_ context.Context, in PersistOutcomeInput) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.persistErr != nil {
		if err := f.persistErr(in); err != nil {
			return err
		}
	}
	delete(f.inFlight, in.RowIndex)
	f.outcomes[in.RowIndex] = in
	f.events = append(f.events, fmt.Sprintf("outcome:%d", in.RowIndex))
	return nil
}

func (f *fakeChunkFx) settledRows(_ context.Context, _ int64, _ string, rows []int64) (map[int64]string, error) {
	out := map[int64]string{}
	for _, r := range rows {
		if s, ok := f.settled[r]; ok {
			out[r] = s
		}
	}
	return out, nil
}

func (f *fakeChunkFx) lookups(_ context.Context, _ int64, refs []template.LookupRef, _ bool) ([]ResolvedLookup, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.lookupCalls = append(f.lookupCalls, append([]template.LookupRef(nil), refs...))
	var out []ResolvedLookup
	for _, r := range refs {
		if v, ok := f.keys[r]; ok {
			out = append(out, v)
		}
	}
	return out, nil
}

func chunkActs(fx chunkEffects) *Activities {
	return &Activities{chunkFx: fx, chunkSleep: func(context.Context, time.Duration) error { return nil }}
}

func chunkRows(n int) []connectors.Row {
	rows := make([]connectors.Row, n)
	for i := range rows {
		rows[i] = connectors.Row{Index: int64(100 + i), Data: map[string]any{"email": fmt.Sprintf("u%d@example.test", i)}}
	}
	return rows
}

func chainTemplate(exec *template.Execution) template.RuleTemplate {
	quota := &template.Quota{Key: "crm", RequestsPerSecond: 25, Burst: 5}
	return template.RuleTemplate{
		ID: "rt_chunk", Version: 1, Name: "chunk", Execution: exec,
		Retry: &template.Retry{MaxAttempts: 3, Backoff: "fixed", InitialIntervalMs: 1},
		Steps: []template.Step{
			{Name: "create", Mapping: map[string]any{"payload": map[string]any{"email": map[string]any{"$from": "email"}}},
				Destination: template.Destination{Type: "http", Method: "POST", URL: "http://crm.test/contacts",
					IdempotencyHeader: "Idempotency-Key", Quota: quota,
					Auth:     &template.Auth{Type: "bearer", SecretRef: "crm-token"},
					Delivery: &template.Delivery{Mode: template.DeliveryIdempotent}}},
			{Name: "update", Mapping: map[string]any{"payload": map[string]any{"id": map[string]any{"$fromResponse": "create", "path": "$.id"}}},
				Destination: template.Destination{Type: "http", Method: "PUT", URL: "http://crm.test/contacts/x", Quota: quota}},
		},
	}
}

func singleStepTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_one", Version: 1, Name: "one",
		Retry:       &template.Retry{MaxAttempts: 3, Backoff: "fixed", InitialIntervalMs: 1},
		Mapping:     map[string]any{"payload": map[string]any{"email": map[string]any{"$from": "email"}}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "http://crm.test/contacts"},
	}
}

var testRun = chunkRun{runID: "run-1", callPrefix: "run-1:7:1"}

// The identities a chunk uses are the workflow's: operation (job, row, step)
// with the payload-derived idempotency key, row attempt "{run}:{row}", step
// attempt "{run}:{row}:{step}"; each call attempt has its own ledger id.
func TestChunkKeepsRowAndOperationIdentities(t *testing.T) {
	fx := newFakeChunkFx()
	rows := chunkRows(3)
	out, stopped, err := chunkActs(fx).runChunk(context.Background(),
		ProcessRowChunkInput{JobID: 9, Template: chainTemplate(nil), Rows: rows, Parallel: 1}, testRun)
	require.NoError(t, err)
	require.False(t, stopped)
	require.EqualValues(t, 3, out.Processed)
	require.Len(t, fx.calls, 6)

	seen := map[string]bool{}
	for i, c := range fx.calls {
		require.Equal(t, ComputeIdempotencyKey(9, c.RowIndex, c.StepName, c.Payload), c.IdempotencyKey)
		require.False(t, seen[fx.attemptIDs[i]], "ledger attempt ids are unique")
		seen[fx.attemptIDs[i]] = true
		require.True(t, strings.HasPrefix(fx.attemptIDs[i], "run-1:7:1:"), fx.attemptIDs[i])
		require.Equal(t, &QuotaRef{Key: "crm", RequestsPerSecond: 25, Burst: 5}, c.Quota)
		if c.StepName == "create" {
			require.Equal(t, &DestinationAuth{Type: "bearer", SecretRef: "crm-token"}, c.Auth)
			require.Equal(t, "Idempotency-Key", c.IdempotencyHeader)
			require.Equal(t, template.DeliveryIdempotent, c.DeliveryMode)
			require.True(t, c.HasBody)
		} else {
			// $fromResponse resolves against the row's own earlier step.
			require.Equal(t, map[string]any{"id": fmt.Sprintf("r%d-create", c.RowIndex)}, c.Payload)
			require.Equal(t, template.DeliveryIdempotent, c.DeliveryMode, "PUT defaults to idempotent")
		}
		require.False(t, c.Resend || c.ConfirmNotApplied, "a first run never carries an operator decision")
	}
	for _, r := range rows {
		o := fx.outcomes[r.Index]
		require.Equal(t, "succeeded", o.Status)
		require.Equal(t, fmt.Sprintf("run-1:%d", r.Index), o.AttemptID)
		require.Equal(t, ComputeIdempotencyKey(9, r.Index, "row", r.Data), o.IdempotencyKey)
		require.Equal(t, r.Data, o.Row)
		require.JSONEq(t, fmt.Sprintf(`{"id":"r%d-update"}`, r.Index), string(o.Response))
	}
	for _, s := range fx.steps {
		require.Equal(t, fmt.Sprintf("run-1:%d:%d", s.RowIndex, s.StepIndex), s.AttemptID)
	}
	require.Len(t, fx.steps, 6, "multi-step chains record every step")
}

// Sequential templates: one row at a time, in source order, each row's
// outcome recorded before the next row's first call.
func TestChunkSequentialKeepsStrictRowOrder(t *testing.T) {
	fx := newFakeChunkFx()
	rows := chunkRows(8)
	_, _, err := chunkActs(fx).runChunk(context.Background(),
		ProcessRowChunkInput{JobID: 9, Template: chainTemplate(nil), Rows: rows, Parallel: 1}, testRun)
	require.NoError(t, err)
	require.Equal(t, 1, fx.maxInFlight)
	var want []string
	for _, r := range rows {
		want = append(want, fmt.Sprintf("call:%d/create", r.Index), fmt.Sprintf("call:%d/update", r.Index),
			fmt.Sprintf("outcome:%d", r.Index))
	}
	require.Equal(t, want, fx.events)
}

func TestChunkIndependentRowsBoundedInParallel(t *testing.T) {
	fx := newFakeChunkFx()
	_, _, err := chunkActs(fx).runChunk(context.Background(),
		ProcessRowChunkInput{JobID: 9, Template: chainTemplate(&template.Execution{Rows: template.RowsIndependent}),
			Rows: chunkRows(24), Parallel: 4}, testRun)
	require.NoError(t, err)
	require.Greater(t, fx.maxInFlight, 1)
	require.LessOrEqual(t, fx.maxInFlight, 4)
	// Steps of one row stay ordered.
	pos := map[string]int{}
	for i, e := range fx.events {
		pos[e] = i
	}
	for _, r := range chunkRows(24) {
		require.Less(t, pos[fmt.Sprintf("call:%d/create", r.Index)], pos[fmt.Sprintf("call:%d/update", r.Index)])
		require.Less(t, pos[fmt.Sprintf("call:%d/update", r.Index)], pos[fmt.Sprintf("outcome:%d", r.Index)])
	}
}

// The worker-wide row slots bound rows across concurrent chunks.
func TestChunkWorkerRowSlotsBoundConcurrentChunks(t *testing.T) {
	fx := newFakeChunkFx()
	a := chunkActs(fx)
	a.rowSlots = make(chan struct{}, 3)
	var wg sync.WaitGroup
	for c := 0; c < 3; c++ {
		rows := chunkRows(10)
		for i := range rows {
			rows[i].Index += int64(c * 1000)
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _, err := a.runChunk(context.Background(), ProcessRowChunkInput{JobID: 9, Template: singleStepTemplate(),
				Rows: rows, Parallel: 8}, testRun)
			require.NoError(t, err)
		}()
	}
	wg.Wait()
	require.LessOrEqual(t, fx.maxInFlight, 3)
	require.Len(t, fx.outcomes, 30)
}

// Calls are retried under the template's retry policy, like the per-row
// activity: transient errors retry, Retry-After is honoured, non-retryable
// errors fail at once, and an exhausted unknown outcome is unresolved.
func TestChunkRetriesCallsLikeTheActivityRetryPolicy(t *testing.T) {
	fx := newFakeChunkFx()
	attempts := map[int64]int{}
	var mu sync.Mutex
	fx.callFn = func(_ context.Context, in CallEndpointInput, _ string) (CallEndpointOutput, error) {
		mu.Lock()
		attempts[in.RowIndex]++
		n := attempts[in.RowIndex]
		mu.Unlock()
		ok := CallEndpointOutput{Status: 201, Succeeded: true, Outcome: CallSucceeded, Body: []byte(`{}`)}
		switch in.RowIndex {
		case 100: // transient, then fine
			if n < 3 {
				return CallEndpointOutput{}, errors.New("connection refused")
			}
			return ok, nil
		case 101: // unknown outcome every time
			return CallEndpointOutput{}, temporal.NewApplicationError("outcome unknown: status 503", ErrTypeOutcomeUnknown)
		case 102: // nothing can be sent
			return CallEndpointOutput{}, temporal.NewNonRetryableApplicationError("secret missing", ErrTypeSecretUnavailable, nil)
		case 103: // throttled once
			if n == 1 {
				return CallEndpointOutput{}, temporal.NewApplicationErrorWithOptions("429", ErrTypeDestinationThrottled,
					temporal.ApplicationErrorOptions{NextRetryDelay: 7 * time.Second})
			}
			return ok, nil
		case 104: // 4xx answered: failed, no retry
			return CallEndpointOutput{Status: 422, Outcome: CallFailed, Error: "status 422: bad"}, nil
		}
		return ok, nil
	}
	a := chunkActs(fx)
	var slept []time.Duration
	a.chunkSleep = func(_ context.Context, d time.Duration) error {
		mu.Lock()
		slept = append(slept, d)
		mu.Unlock()
		return nil
	}
	out, _, err := a.runChunk(context.Background(), ProcessRowChunkInput{JobID: 9, Template: singleStepTemplate(),
		Rows: chunkRows(5), Parallel: 1}, testRun)
	require.NoError(t, err)
	require.Equal(t, map[int64]int{100: 3, 101: 3, 102: 1, 103: 2, 104: 1}, attempts)
	require.Equal(t, "succeeded", fx.outcomes[100].Status)
	require.Equal(t, "unresolved", fx.outcomes[101].Status)
	require.Equal(t, "failed", fx.outcomes[102].Status)
	require.Equal(t, "succeeded", fx.outcomes[103].Status)
	require.Equal(t, "failed", fx.outcomes[104].Status)
	require.Equal(t, "status 422: bad", fx.outcomes[104].LastError)
	require.EqualValues(t, 2, out.Processed)
	require.EqualValues(t, 2, out.Failed)
	require.EqualValues(t, 1, out.Unresolved)
	require.Contains(t, slept, 7*time.Second, "Retry-After is honoured")
	require.Contains(t, slept, time.Millisecond, "the template's fixed interval otherwise")
	// Every attempt has its own ledger attempt id.
	ids := map[string]bool{}
	for _, id := range fx.attemptIDs {
		require.False(t, ids[id], id)
		ids[id] = true
	}
}

// A timed-out attempt may have reached the destination: once retries are
// exhausted the row is unresolved, as with an activity timeout.
func TestChunkAttemptTimeoutIsUnresolved(t *testing.T) {
	p := chunkRetryPolicy(&template.Retry{MaxAttempts: 2, Backoff: "fixed", InitialIntervalMs: 1})
	p.attemptTimeout = 20 * time.Millisecond
	p.sleep = func(context.Context, time.Duration) error { return nil }
	err := p.run(context.Background(), func(ctx context.Context, _ int) error {
		<-ctx.Done()
		return ctx.Err()
	})
	require.Error(t, err)
	require.True(t, chunkEffectMayExist(err))
	require.False(t, chunkEffectMayExist(errors.New("connection refused")))
	require.True(t, chunkEffectMayExist(temporal.NewApplicationError("busy", ErrTypeOperationBusy)))
}

// A chunk retried after worker loss counts the rows the lost attempt
// settled (job_rows carries this run's attempt id) without touching them.
func TestChunkResumesRowsSettledByAnEarlierAttempt(t *testing.T) {
	fx := newFakeChunkFx()
	fx.settled = map[int64]string{100: "succeeded", 101: "failed", 102: "unresolved"}
	out, _, err := chunkActs(fx).runChunk(context.Background(), ProcessRowChunkInput{JobID: 9,
		Template: singleStepTemplate(), Rows: chunkRows(6), Parallel: 2}, testRun)
	require.NoError(t, err)
	var called []int64
	for _, c := range fx.calls {
		called = append(called, c.RowIndex)
	}
	sort.Slice(called, func(i, j int) bool { return called[i] < called[j] })
	require.Equal(t, []int64{103, 104, 105}, called)
	require.EqualValues(t, 3, out.Resumed)
	require.EqualValues(t, 4, out.Processed)
	require.EqualValues(t, 1, out.Failed)
	require.EqualValues(t, 1, out.Unresolved)
}

// A cancelled chunk (pause, worker stop) starts no further row, lets the
// rows in flight finish on an uncancelled context, and reports the rest.
func TestChunkStopStartsNoRowAndFinishesRowsInFlight(t *testing.T) {
	fx := newFakeChunkFx()
	release := make(chan struct{})
	started := make(chan int64, 10)
	fx.callFn = func(ctx context.Context, in CallEndpointInput, _ string) (CallEndpointOutput, error) {
		started <- in.RowIndex
		<-release
		return CallEndpointOutput{Status: 201, Succeeded: true, Outcome: CallSucceeded, Body: []byte(`{}`)}, nil
	}
	ctx, cancel := context.WithCancel(context.Background())
	type result struct {
		out     ProcessRowChunkOutput
		stopped bool
		err     error
	}
	done := make(chan result)
	go func() {
		out, stopped, err := chunkActs(fx).runChunk(ctx, ProcessRowChunkInput{JobID: 9, Template: singleStepTemplate(),
			Rows: chunkRows(10), Parallel: 2}, testRun)
		done <- result{out, stopped, err}
	}()
	<-started
	<-started
	cancel()
	time.Sleep(20 * time.Millisecond)
	close(release)
	r := <-done
	require.NoError(t, r.err)
	require.True(t, r.stopped)
	require.EqualValues(t, 2, r.out.Processed)
	require.Equal(t, []int64{102, 103, 104, 105, 106, 107, 108, 109}, r.out.Remaining)
	require.Len(t, fx.calls, 2, "no row starts after the stop")
	for _, e := range fx.callCtxErrs {
		require.NoError(t, e, "rows in flight are never cancelled")
	}
	require.Len(t, fx.outcomes, 2)
}

// A row whose outcome cannot be recorded stops the chunk with a
// non-retryable error, as the workflow stops the job.
func TestChunkStopsWhenAnOutcomeCannotBeRecorded(t *testing.T) {
	fx := newFakeChunkFx()
	fx.persistErr = func(in PersistOutcomeInput) error {
		if in.RowIndex == 103 {
			return errors.New("database unavailable")
		}
		return nil
	}
	_, _, err := chunkActs(fx).runChunk(context.Background(), ProcessRowChunkInput{JobID: 9,
		Template: singleStepTemplate(), Rows: chunkRows(8), Parallel: 1}, testRun)
	require.Error(t, err)
	var appErr *temporal.ApplicationError
	require.True(t, errors.As(err, &appErr))
	require.Equal(t, ErrTypeRowChunkFailed, appErr.Type())
	require.True(t, appErr.NonRetryable())
	require.Contains(t, err.Error(), "persist row 103 outcome")
	require.Len(t, fx.outcomes, 3, "rows after the failed one are not started")
}

// Render errors fail the row without a call, as in the workflow.
func TestChunkRenderFailureFailsTheRow(t *testing.T) {
	fx := newFakeChunkFx()
	tpl := singleStepTemplate()
	tpl.Destination.URL = "http://crm.test/contacts/{missing}"
	tpl.Destination.PathParams = map[string]any{"missing": map[string]any{"$from": "nope"}}
	out, _, err := chunkActs(fx).runChunk(context.Background(), ProcessRowChunkInput{JobID: 9, Template: tpl,
		Rows: chunkRows(2), Parallel: 1}, testRun)
	require.NoError(t, err)
	require.Empty(t, fx.calls)
	require.EqualValues(t, 2, out.Failed)
	require.Contains(t, fx.outcomes[100].LastError, "pathParam")
}

func TestEstimateChunkTotal(t *testing.T) {
	expected := int64(20_000)
	e := ExecutionProgress{Chunks: ChunkProgress{Created: 4, Rows: 500, RowsDispatched: 2_000}}
	estimateChunkTotal(&e, &expected)
	require.EqualValues(t, 40, e.Chunks.Total)
	e.IngestDone = true
	estimateChunkTotal(&e, &expected)
	require.EqualValues(t, 4, e.Chunks.Total, "exact once the source is read")
	e = ExecutionProgress{Chunks: ChunkProgress{Created: 3, Rows: 500, RowsDispatched: 1_500}}
	estimateChunkTotal(&e, nil)
	require.EqualValues(t, 3, e.Chunks.Total, "unknown size: chunks so far")
}

// DEF-023: every row call of a chunk runs on a context marked as the chunk's,
// so code under it (the destination quota wait) never records heartbeats with
// a row's short-lived context.
func TestChunkRowsLeaveHeartbeatsToTheChunk(t *testing.T) {
	fx := newFakeChunkFx()
	var mu sync.Mutex
	marked := 0
	fx.callFn = func(ctx context.Context, in CallEndpointInput, _ string) (CallEndpointOutput, error) {
		if chunkOwnsHeartbeat(ctx) {
			mu.Lock()
			marked++
			mu.Unlock()
		}
		return CallEndpointOutput{Status: 201, Succeeded: true, Outcome: CallSucceeded,
			Body: []byte(fmt.Sprintf(`{"id":"r%d-%s"}`, in.RowIndex, in.StepName))}, nil
	}
	rows := chunkRows(6)
	in := ProcessRowChunkInput{JobID: 9, Template: chainTemplate(&template.Execution{Rows: "independent", MaxParallelRows: 3}),
		Rows: rows, Parallel: 3}
	_, stopped, err := chunkActs(fx).runChunk(context.Background(), in, testRun)
	require.NoError(t, err)
	require.False(t, stopped)
	require.Len(t, fx.calls, len(rows)*2)
	require.Equal(t, len(rows)*2, marked, "every row call carries the chunk heartbeat marker")
}
