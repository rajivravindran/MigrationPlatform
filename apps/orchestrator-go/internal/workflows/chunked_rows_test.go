package workflows

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/converter"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// chunkSource serves [0, total) like a file connector and runs chunks
// instead of row activities.
type chunkSource struct {
	pagedSource
	chunking *activities.RowChunking

	cmu         sync.Mutex
	chunks      [][]int64 // row indexes of every ProcessRowChunk call, in start order
	parallels   []int
	active      int
	maxActive   int
	seen        map[int64]int // row -> times settled
	delay       time.Duration
	failChunk   int // 1-based chunk call that fails non-retryably (0: none)
	flakyChunk  int // 1-based chunk call whose first attempt fails retryably
	flakyCalls  int
	stopAt      int // rows a cancelled chunk settles before stopping
	cancelled   int // chunk calls that observed cancellation
	progress    []activities.PublishProgressInput
	finalizedAt []string // order of "chunk-done:<n>" and "finalize"
	// onChunkStart runs when a chunk call starts (outside the lock).
	onChunkStart  func(call int)
	stopRequested bool
}

func newChunkSource(tpl template.RuleTemplate, total int64, maxActive int) *chunkSource {
	return &chunkSource{
		pagedSource: pagedSource{stubActivities: stubActivities{tpl: tpl}, total: total, version: "etag-1"},
		chunking:    &activities.RowChunking{Enabled: true, MaxActiveChunks: maxActive},
		seen:        map[int64]int{}, delay: 20 * time.Millisecond,
	}
}

func (s *chunkSource) LoadTemplate(ctx context.Context, in activities.LoadTemplateInput) (activities.LoadTemplateOutput, error) {
	out, err := s.pagedSource.LoadTemplate(ctx, in)
	out.Chunking = s.chunking
	return out, err
}

func rowStatus(i int64) string {
	switch i % 10 {
	case 3:
		return "failed"
	case 7:
		return "unresolved"
	}
	return "succeeded"
}

func (s *chunkSource) ProcessRowChunk(ctx context.Context, in activities.ProcessRowChunkInput) (activities.ProcessRowChunkOutput, error) {
	s.cmu.Lock()
	idx := make([]int64, len(in.Rows))
	for i, r := range in.Rows {
		idx[i] = r.Index
	}
	s.chunks = append(s.chunks, idx)
	call := len(s.chunks)
	s.parallels = append(s.parallels, in.Parallel)
	s.active++
	if s.active > s.maxActive {
		s.maxActive = s.active
	}
	flaky := call == s.flakyChunk && s.flakyCalls == 0
	if flaky {
		s.flakyCalls++
	}
	onStart := s.onChunkStart
	s.cmu.Unlock()
	if onStart != nil {
		onStart(call)
	}
	defer func() {
		s.cmu.Lock()
		s.active--
		s.finalizedAt = append(s.finalizedAt, fmt.Sprintf("chunk-done:%d", call))
		s.cmu.Unlock()
	}()

	if call == s.failChunk {
		return activities.ProcessRowChunkOutput{}, temporal.NewNonRetryableApplicationError("persist row outcome: database unavailable",
			activities.ErrTypeRowChunkFailed, nil)
	}
	if flaky {
		// The worker running this attempt is lost before it reports.
		return activities.ProcessRowChunkOutput{}, errors.New("worker lost")
	}
	out := activities.ProcessRowChunkOutput{Worker: fmt.Sprintf("worker-%d", call%2)}
	s.cmu.Lock()
	stopping := s.stopRequested
	s.cmu.Unlock()
	if stopping && call == 1 {
		// The activity saw the cancellation: it settles the rows it had
		// started and reports the rest (the test environment resolves a
		// cancelled activity at once, without these details).
		s.cmu.Lock()
		s.cancelled++
		s.cmu.Unlock()
		for i, r := range in.Rows {
			if i < s.stopAt {
				s.settle(r.Index, &out)
			} else {
				out.Remaining = append(out.Remaining, r.Index)
			}
		}
		return out, temporal.NewCanceledError(out)
	}
	select {
	case <-time.After(s.delay):
	case <-ctx.Done():
		return out, ctx.Err()
	}
	for _, r := range in.Rows {
		s.settle(r.Index, &out)
	}
	return out, nil
}

// settle processes a row unless an earlier attempt settled it, which the
// real activity finds in job_rows and reports as resumed.
func (s *chunkSource) settle(i int64, out *activities.ProcessRowChunkOutput) {
	s.cmu.Lock()
	again := s.seen[i] > 0
	if !again {
		s.seen[i]++
	}
	s.cmu.Unlock()
	if again {
		out.Resumed++
	}
	switch rowStatus(i) {
	case "failed":
		out.Failed++
	case "unresolved":
		out.Unresolved++
	default:
		out.Processed++
	}
}

func (s *chunkSource) PublishProgress(_ context.Context, in activities.PublishProgressInput) error {
	s.cmu.Lock()
	defer s.cmu.Unlock()
	s.progress = append(s.progress, in)
	return nil
}

func newChunkEnv(t *testing.T, s *chunkSource) (*testsuite.TestWorkflowEnvironment, *jobFinish) {
	t.Helper()
	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	env.SetTestTimeout(60 * time.Second)
	env.RegisterWorkflow(MigrationWorkflow)
	stub := &s.stubActivities
	env.RegisterActivityWithOptions(s.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	registerAdmitAlways(env)
	env.RegisterActivityWithOptions(s.Ingest, activities.RegisterOptions("Ingest"))
	env.RegisterActivityWithOptions(s.ProcessRowChunk, activities.RegisterOptions("ProcessRowChunk"))
	env.RegisterActivityWithOptions(stub.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
	env.RegisterActivityWithOptions(s.PublishProgress, activities.RegisterOptions("PublishProgress"))
	finish := registerJobFinish(env)
	return env, finish
}

func independentTemplate(parallel int) template.RuleTemplate {
	tpl := pagedTemplate()
	tpl.Execution = &template.Execution{Rows: template.RowsIndependent, MaxParallelRows: parallel}
	return tpl
}

func chunkInput() MigrationWorkflowInput {
	return MigrationWorkflowInput{OrgID: 1, JobID: 2, RuleTemplateID: 3,
		SourceRef: map[string]any{"type": "minio", "source_id": 9.0, "bucket": "b", "key": "k", "filename": "f.csv"}}
}

func wantTotals(total int64) MigrationWorkflowResult {
	var r MigrationWorkflowResult
	for i := int64(0); i < total; i++ {
		switch rowStatus(i) {
		case "failed":
			r.Failed++
		case "unresolved":
			r.Unresolved++
		default:
			r.Processed++
		}
	}
	return r
}

func requireEveryRowOnce(t *testing.T, s *chunkSource, total int64) {
	t.Helper()
	require.Len(t, s.seen, int(total))
	for i := int64(0); i < total; i++ {
		require.Equal(t, 1, s.seen[i], "row %d settled exactly once", i)
	}
}

// One job's rows are split into chunks that run concurrently (any worker
// may take each), and the chunk results merge into the job totals.
func TestChunkedIndependentRowsSplitAndMergeTotals(t *testing.T) {
	s := newChunkSource(independentTemplate(16), 2600, 3)
	s.delay = 150 * time.Millisecond
	env, finish := newChunkEnv(t, s)
	env.ExecuteWorkflow(MigrationWorkflow, chunkInput())
	require.NoError(t, env.GetWorkflowError())
	var res MigrationWorkflowResult
	require.NoError(t, env.GetWorkflowResult(&res))
	want := wantTotals(2600)
	require.Equal(t, want.Processed, res.Processed)
	require.Equal(t, want.Failed, res.Failed)
	require.Equal(t, want.Unresolved, res.Unresolved)
	requireEveryRowOnce(t, s, 2600)

	require.Len(t, s.chunks, 6, "500-row chunks: 5 full and one of 100")
	require.Greater(t, s.maxActive, 1, "chunks of one job run concurrently")
	require.LessOrEqual(t, s.maxActive, 3, "never more than maxActiveChunks")
	for _, p := range s.parallels {
		require.Equal(t, 16, p, "each chunk runs maxParallelRows rows at once")
	}
	require.Empty(t, s.called, "no per-row CallEndpoint activities")
	require.Equal(t, "", finish.last(t).Error)

	last := s.progress[len(s.progress)-1]
	require.NotNil(t, last.Execution)
	require.True(t, last.SkipRecount)
	e := *last.Execution
	require.Equal(t, activities.ExecutionChunked, e.Mode)
	require.Equal(t, template.RowsIndependent, e.Rows)
	require.Equal(t, 16, e.MaxParallelRows)
	require.Equal(t, 3, e.MaxActiveChunks)
	require.Equal(t, activities.ChunkProgress{Created: 6, Done: 6, Active: 0, Rows: 100, RowsDispatched: 2600}, e.Chunks)
	require.True(t, e.IngestDone)
	require.Equal(t, 2, e.Workers)
	require.Equal(t, []string{"worker-0", "worker-1"}, e.WorkerNames)
	// The first write says how the job runs before any chunk finished.
	require.NotNil(t, s.progress[0].Execution)
	require.EqualValues(t, 0, s.progress[0].Execution.Chunks.Done)
}

// Templates without independent rows keep strict row order: one chunk at a
// time, chunks in source order, one row in flight.
func TestChunkedSequentialRowsRunOneChunkAtATimeInOrder(t *testing.T) {
	s := newChunkSource(pagedTemplate(), 1250, 8)
	env, _ := newChunkEnv(t, s)
	env.ExecuteWorkflow(MigrationWorkflow, chunkInput())
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, 1, s.maxActive)
	var next int64
	for _, c := range s.chunks {
		for _, i := range c {
			require.Equal(t, next, i, "rows are dispatched strictly in source order")
			next++
		}
	}
	for _, p := range s.parallels {
		require.Equal(t, 1, p)
	}
	requireEveryRowOnce(t, s, 1250)
	e := s.progress[len(s.progress)-1].Execution
	require.Equal(t, template.RowsSequential, e.Rows)
	require.Equal(t, 1, e.MaxParallelRows)
	require.Equal(t, 1, e.MaxActiveChunks)
}

// The history of a chunked run stays bounded: when the run must hand over,
// every dispatched chunk finishes first and the checkpoint carries the
// merged totals, so the next run neither repeats nor skips rows.
func TestChunkedRunDrainsBeforeContinuingAsNew(t *testing.T) {
	s := newChunkSource(independentTemplate(8), 1250, 4)
	env, _ := newChunkEnv(t, s)
	env.SetContinueAsNewSuggested(true)
	env.ExecuteWorkflow(MigrationWorkflow, chunkInput())
	next := continuedInput(t, env)
	require.NotNil(t, next.Checkpoint)
	want := wantTotals(500)
	require.Equal(t, Checkpoint{Version: 1, SourceVersion: "etag-1", Offset: connectors.Offset{Items: 500}, NextRowIndex: 500,
		Processed: want.Processed, Failed: want.Failed, Unresolved: want.Unresolved,
		Chunks: &ChunkCheckpoint{Created: 1, Done: 1, RowsDispatched: 500, Workers: []string{"worker-1"}}}, *next.Checkpoint)
	require.Equal(t, 0, s.active, "no chunk is left running across the hand-over")

	env2, _ := newChunkEnv(t, s)
	env2.ExecuteWorkflow(MigrationWorkflow, next)
	require.NoError(t, env2.GetWorkflowError())
	var res MigrationWorkflowResult
	require.NoError(t, env2.GetWorkflowResult(&res))
	all := wantTotals(1250)
	require.Equal(t, all.Processed, res.Processed, "totals carry across runs")
	require.Equal(t, all.Failed, res.Failed)
	requireEveryRowOnce(t, s, 1250)
	e := s.progress[len(s.progress)-1].Execution
	require.EqualValues(t, 3, e.Chunks.Done, "chunk counters are job-wide")
	require.Equal(t, 2, e.Workers)
}

// A chunk whose worker is lost is retried (on any worker); its rows are
// counted once, from the attempt that reports.
func TestChunkedLostWorkerChunkIsRetried(t *testing.T) {
	s := newChunkSource(independentTemplate(8), 1250, 2)
	s.flakyChunk = 2
	env, _ := newChunkEnv(t, s)
	env.ExecuteWorkflow(MigrationWorkflow, chunkInput())
	require.NoError(t, env.GetWorkflowError())
	var res MigrationWorkflowResult
	require.NoError(t, env.GetWorkflowResult(&res))
	want := wantTotals(1250)
	require.Equal(t, want.Processed, res.Processed)
	require.Equal(t, want.Failed+want.Unresolved, res.Failed+res.Unresolved)
	requireEveryRowOnce(t, s, 1250)
	require.Equal(t, 1, s.flakyCalls)
}

// A row outcome that cannot be recorded fails the job; chunks already
// running finish their rows before the job is finalized.
func TestChunkedChunkFailureStopsTheJobAfterRunningChunksFinish(t *testing.T) {
	s := newChunkSource(independentTemplate(8), 2600, 3)
	s.failChunk = 2
	s.delay = 100 * time.Millisecond
	env, finish := newChunkEnv(t, s)
	env.ExecuteWorkflow(MigrationWorkflow, chunkInput())
	require.Error(t, env.GetWorkflowError(), "the workflow still reports the failure")
	require.Contains(t, finish.last(t).Error, "database unavailable", "and records it on the job")
	require.Equal(t, 0, s.active, "no chunk was still running when the job was finalized")
	require.LessOrEqual(t, len(s.chunks), 4, "no chunk starts after the failure")
}

// A pause stops the running chunks (no new row starts), is acknowledged
// only once they have stopped, and after resume the rows they did not
// start run before anything later.
//
// The test environment resolves a cancelled activity at once and drops
// what it reports, so this covers the path without details: the whole
// chunk is queued again and the rows the stopped attempt settled are
// counted once, as resumed (TestRecordRowChunksHistory covers the details
// path on a real server).
func TestChunkedPauseStopsChunksAndResumesTheirRemainder(t *testing.T) {
	s := newChunkSource(pagedTemplate(), 1250, 1)
	s.stopAt = 200
	env, _ := newChunkEnv(t, s)
	var during PauseState
	var chunksWhilePaused int
	// The test clock stands still while activities run, so the pause is
	// sent from inside the first chunk.
	s.onChunkStart = func(call int) {
		if call == 1 {
			s.cmu.Lock()
			s.stopRequested = true
			s.cmu.Unlock()
			env.SignalWorkflow(SignalPause, ControlCommand{CommandID: "p1"})
			time.Sleep(50 * time.Millisecond)
		}
	}
	env.RegisterDelayedCallback(func() {
		v, err := env.QueryWorkflow(QueryPauseState)
		require.NoError(t, err)
		require.NoError(t, v.Get(&during))
		s.cmu.Lock()
		chunksWhilePaused = len(s.chunks)
		s.cmu.Unlock()
		env.SignalWorkflow(SignalResume, ControlCommand{CommandID: "r1"})
	}, time.Minute)
	env.ExecuteWorkflow(MigrationWorkflow, chunkInput())
	require.NoError(t, env.GetWorkflowError())
	var res MigrationWorkflowResult
	require.NoError(t, env.GetWorkflowResult(&res))

	require.True(t, during.Paused)
	require.True(t, during.Acknowledged, "acknowledged once the running chunk stopped")
	require.Equal(t, 1, chunksWhilePaused, "no chunk starts while paused")
	require.Equal(t, 1, s.cancelled)
	require.Equal(t, s.chunks[0], s.chunks[1], "the stopped chunk runs again first after the resume")
	var after []int64
	for _, c := range s.chunks[1:] {
		after = append(after, c...)
	}
	for i, idx := range after {
		require.Equal(t, int64(i), idx, "strict source order after the resume")
	}
	requireEveryRowOnce(t, s, 1250)
	want := wantTotals(1250)
	require.Equal(t, want.Processed, res.Processed, "rows settled before the stop are counted once")
	require.Equal(t, want.Failed, res.Failed)
	require.Equal(t, want.Unresolved, res.Unresolved)
}

// Without the deployment setting, or for $py payloads or field pipelines,
// rows stay in the workflow (and every recorded history replays unchanged).
func TestRowChunksOnlyWhenEnabledAndEligible(t *testing.T) {
	py := pagedTemplate()
	py.Mapping = map[string]any{"payload": map[string]any{"x": map[string]any{"$py": "row['a']"}}}
	require.False(t, chunkEligible(py))
	require.True(t, chunkEligible(pagedTemplate()))
	steps := pagedTemplate()
	steps.Mapping = map[string]any{"payload": map[string]any{"x": map[string]any{"$from": "a", "$steps": []any{map[string]any{"builtin": "trim"}}}}}
	require.True(t, usesFieldSteps(steps))
	require.False(t, usesFieldSteps(pagedTemplate()))

	env := (&testsuite.WorkflowTestSuite{}).NewTestWorkflowEnvironment()
	var got []bool
	env.RegisterWorkflowWithOptions(func(ctx workflow.Context) error {
		for _, c := range []*activities.RowChunking{nil, {Enabled: false}, {Enabled: true}} {
			got = append(got, rowChunkPlan(ctx, activities.LoadTemplateOutput{Template: pagedTemplate(), Chunking: c}, true) != nil)
		}
		got = append(got, rowChunkPlan(ctx, activities.LoadTemplateOutput{Template: py, Chunking: &activities.RowChunking{Enabled: true}}, true) != nil)
		got = append(got, rowChunkPlan(ctx, activities.LoadTemplateOutput{Template: pagedTemplate(), Chunking: &activities.RowChunking{Enabled: true}}, false) != nil)
		// Field pipelines are evaluated on the Python tier, never in a chunk.
		got = append(got, rowChunkPlan(ctx, activities.LoadTemplateOutput{Template: steps, Chunking: &activities.RowChunking{Enabled: true}}, true) != nil)
		return nil
	}, workflow.RegisterOptions{Name: "plan"})
	env.ExecuteWorkflow("plan")
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, []bool{false, false, true, false, false, false}, got)
}

// The checkpoint field is optional: checkpoints written before chunks
// decode without it.
func TestCheckpointWithoutChunksDecodes(t *testing.T) {
	payloads, err := converter.GetDefaultDataConverter().ToPayloads(map[string]any{
		"v": 1, "offset": map[string]any{"items": 10}, "nextRowIndex": 10, "processed": 10})
	require.NoError(t, err)
	var cp Checkpoint
	require.NoError(t, converter.GetDefaultDataConverter().FromPayloads(payloads, &cp))
	require.Nil(t, cp.Chunks)
	require.NoError(t, cp.validate())
}
