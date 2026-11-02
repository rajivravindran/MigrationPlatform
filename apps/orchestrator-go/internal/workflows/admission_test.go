package workflows

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"testing"
	"time"

	"github.com/stretchr/testify/mock"
	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/priority"
	"github.com/migration-platform/orchestrator/internal/template"
)

func admissionTemplate() template.RuleTemplate {
	return template.RuleTemplate{ID: "rt_t", Version: 1, Name: "t", Source: template.Source{Type: "csv"},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "http://x"}}
}

// A queued job polls the gate until admitted and does nothing before: its
// template is loaded only after admission.
func TestMigrationWorkflowWaitsForAdmission(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(20 * time.Second)
	registerStub(env, &stubActivities{tpl: admissionTemplate(), rows: []connectors.Row{{Index: 0}}})

	var mu sync.Mutex
	var events []string
	polls := 0
	env.OnActivity("AdmitJob", mock.Anything, mock.Anything).Return(
		func(_ context.Context, in activities.AdmitJobInput) (activities.AdmitJobOutput, error) {
			mu.Lock()
			defer mu.Unlock()
			polls++
			events = append(events, fmt.Sprintf("admit-%d", polls))
			if polls < 4 {
				return activities.AdmitJobOutput{Band: "P2", Position: 4 - polls, Queued: 3, Running: 2, MaxRunning: 2, PollAfter: 30 * time.Second}, nil
			}
			return activities.AdmitJobOutput{Admitted: true, Band: "P2"}, nil
		})
	env.OnActivity("LoadTemplate", mock.Anything, mock.Anything).Return(
		func(_ any, _ activities.LoadTemplateInput) (activities.LoadTemplateOutput, error) {
			mu.Lock()
			defer mu.Unlock()
			events = append(events, "load-template")
			return activities.LoadTemplateOutput{Template: admissionTemplate()}, nil
		})

	start := env.Now()
	env.ExecuteWorkflow(MigrationWorkflow, MigrationWorkflowInput{OrgID: 1, JobID: 2, RuleTemplateID: 3, RuleTemplateVersion: 1, SourceRef: map[string]any{"type": "csv"}})

	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, []string{"admit-1", "admit-2", "admit-3", "admit-4", "load-template"}, events)
	require.GreaterOrEqual(t, env.Now().Sub(start), 90*time.Second, "three 30 s waits between polls")
}

// A long wait moves to a fresh history with the same input instead of
// growing one without bound.
func TestMigrationWorkflowAdmissionWaitContinuesAsNew(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(20 * time.Second)
	registerStub(env, &stubActivities{tpl: admissionTemplate()})
	polls := 0
	env.OnActivity("AdmitJob", mock.Anything, mock.Anything).Return(
		func(_ context.Context, _ activities.AdmitJobInput) (activities.AdmitJobOutput, error) {
			polls++
			return activities.AdmitJobOutput{Band: "P1", Position: 1, PollAfter: time.Second}, nil
		})
	loaded := false
	env.OnActivity("LoadTemplate", mock.Anything, mock.Anything).Return(
		func(_ any, _ activities.LoadTemplateInput) (activities.LoadTemplateOutput, error) {
			loaded = true
			return activities.LoadTemplateOutput{}, nil
		})

	in := MigrationWorkflowInput{OrgID: 1, JobID: 2, RuleTemplateID: 3, RuleTemplateVersion: 1, SourceRef: map[string]any{"type": "csv"}}
	env.ExecuteWorkflow(MigrationWorkflow, in)

	require.True(t, env.IsWorkflowCompleted())
	var can *workflow.ContinueAsNewError
	require.True(t, errors.As(env.GetWorkflowError(), &can), "want continue-as-new, got %v", env.GetWorkflowError())
	require.Equal(t, admissionPollsPerRun, polls)
	require.False(t, loaded, "nothing runs before admission")
	require.Nil(t, in.Checkpoint, "the continued run waits again: no checkpoint is handed over")
}

// A continued run (checkpoint set) was admitted before its rows started and
// never asks again.
func TestMigrationWorkflowContinuedRunSkipsAdmission(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(20 * time.Second)
	registerStub(env, &stubActivities{tpl: admissionTemplate()})
	env.OnActivity("AdmitJob", mock.Anything, mock.Anything).Return(
		func(_ context.Context, _ activities.AdmitJobInput) (activities.AdmitJobOutput, error) {
			t.Error("a continued run asked for admission")
			return activities.AdmitJobOutput{Admitted: true}, nil
		})
	env.ExecuteWorkflow(MigrationWorkflow, MigrationWorkflowInput{OrgID: 1, JobID: 2, RuleTemplateID: 3, RuleTemplateVersion: 1,
		SourceRef: map[string]any{"type": "csv"}, Checkpoint: &Checkpoint{Version: checkpointVersion, NextRowIndex: 5, Processed: 5}})
	require.True(t, env.IsWorkflowCompleted())
}

// fakeAdmitter is the admission gate's state held in memory: the same
// priority.Drain rule AdmitJob applies to the jobs table.
type fakeAdmitter struct {
	mu        sync.Mutex
	max       int
	every     int
	band      map[int64]priority.Band
	queuedSec map[int64]int
	queue     []priority.Item
	admitted  map[int64]bool
	running   map[int64]bool
	bypasses  int
	order     []int64
	maxSeen   int
	// blocker is a job already running when the test starts; it finishes
	// once every test job is queued, so the queue is full when the first
	// slot frees.
	blocker int64
	expect  int
	early   []string
}

func (f *fakeAdmitter) AdmitJob(_ context.Context, in activities.AdmitJobInput) (activities.AdmitJobOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.admitted[in.JobID] {
		return activities.AdmitJobOutput{Admitted: true}, nil
	}
	queued := false
	for _, it := range f.queue {
		if it.ID == in.JobID {
			queued = true
		}
	}
	if !queued {
		f.queue = append(f.queue, priority.Item{ID: in.JobID, Band: f.band[in.JobID],
			QueuedAt: time.Date(2026, 11, 2, 0, 0, f.queuedSec[in.JobID], 0, time.UTC)})
	}
	if f.blocker != 0 && len(f.queue) == f.expect {
		delete(f.running, f.blocker)
		f.blocker = 0
	}
	starts, rest, by := priority.Drain(f.queue, len(f.running), f.max, f.bypasses, f.every)
	f.queue, f.bypasses = rest, by
	for _, s := range starts {
		f.admitted[s.ID] = true
		f.running[s.ID] = true
		f.order = append(f.order, s.ID)
	}
	if len(f.running) > f.maxSeen {
		f.maxSeen = len(f.running)
	}
	return activities.AdmitJobOutput{Admitted: f.admitted[in.JobID], Position: priority.Position(f.queue, in.JobID),
		Queued: len(f.queue), Running: len(f.running), MaxRunning: f.max, PollAfter: 5 * time.Second}, nil
}

func (f *fakeAdmitter) finish(jobID int64) {
	f.mu.Lock()
	defer f.mu.Unlock()
	delete(f.running, jobID)
}

// templateLoaded fails the test if a job reaches its template before it
// was admitted (the template id is the job id in this test).
func (f *fakeAdmitter) templateLoaded(jobID int64) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if !f.admitted[jobID] {
		f.early = append(f.early, fmt.Sprintf("job %d loaded its template before admission", jobID))
	}
}

// startJobsTogether starts every job's MigrationWorkflow at once and waits
// for all of them, as a burst of watched files does.
func startJobsTogether(ctx workflow.Context, jobs []int64) error {
	var futures []workflow.ChildWorkflowFuture
	for _, id := range jobs {
		cctx := workflow.WithChildOptions(ctx, workflow.ChildWorkflowOptions{WorkflowID: fmt.Sprintf("job-%d", id)})
		futures = append(futures, workflow.ExecuteChildWorkflow(cctx, MigrationWorkflow, MigrationWorkflowInput{
			OrgID: 1, JobID: id, RuleTemplateID: id, RuleTemplateVersion: 1, SourceRef: map[string]any{"type": "csv"},
		}))
	}
	for _, f := range futures {
		if err := f.Get(ctx, nil); err != nil {
			return err
		}
	}
	return nil
}

func runSaturated(t *testing.T, every int) *fakeAdmitter {
	t.Helper()
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(30 * time.Second)
	env.RegisterWorkflow(startJobsTogether)
	env.RegisterWorkflow(MigrationWorkflow)

	// Queued in id order; bands chosen so priority and arrival disagree.
	f := &fakeAdmitter{
		max: 1, every: every, blocker: 99, expect: 6,
		band:      map[int64]priority.Band{1: priority.P2, 2: priority.P1, 3: priority.P0, 4: priority.P0, 5: priority.P0, 6: priority.P2},
		queuedSec: map[int64]int{1: 1, 2: 2, 3: 3, 4: 4, 5: 5, 6: 6},
		admitted:  map[int64]bool{}, running: map[int64]bool{99: true},
	}
	// Activities with a real context parameter, so inputs arrive decoded
	// (the template id is the job id here).
	stub := &stubActivities{tpl: admissionTemplate(), rows: []connectors.Row{{Index: 0}}}
	env.RegisterActivityWithOptions(f.AdmitJob, activities.RegisterOptions("AdmitJob"))
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.LoadTemplateInput) (activities.LoadTemplateOutput, error) {
		f.templateLoaded(in.RuleTemplateID)
		return activities.LoadTemplateOutput{Template: admissionTemplate()}, nil
	}, activities.RegisterOptions("LoadTemplate"))
	env.RegisterActivityWithOptions(func(_ context.Context) error { return nil }, activities.RegisterOptions("RequireLicensed"))
	env.RegisterActivityWithOptions(stub.Ingest, activities.RegisterOptions("Ingest"))
	env.RegisterActivityWithOptions(stub.CallEndpoint, activities.RegisterOptions("CallEndpoint"))
	env.RegisterActivityWithOptions(stub.PersistOutcome, activities.RegisterOptions("PersistOutcome"))
	env.RegisterActivityWithOptions(stub.PersistStepOutcome, activities.RegisterOptions("PersistStepOutcome"))
	env.RegisterActivityWithOptions(stub.LoadRowState, activities.RegisterOptions("LoadRowState"))
	env.RegisterActivityWithOptions(stub.PublishProgress, activities.RegisterOptions("PublishProgress"))
	registerJobFinish(env)
	env.OnActivity("FinalizeJob", mock.Anything, mock.Anything).Return(
		func(_ context.Context, in activities.FinalizeJobInput) (*activities.FinalizeJobOutput, error) {
			f.finish(in.JobID)
			return stubVerdict(in), nil
		})

	env.ExecuteWorkflow(startJobsTogether, []int64{1, 2, 3, 4, 5, 6})
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	require.Empty(t, f.early)
	require.Equal(t, 1, f.maxSeen, "never more jobs running than the cap")
	return f
}

// Under saturation the gate starts the highest band first, first come
// first served within a band, and the fair-share rule lets the oldest
// lower-band job through after every two consecutive bypasses.
func TestAdmissionOrderUnderSaturation(t *testing.T) {
	f := runSaturated(t, 2)
	// P0 #3, P0 #4 (two bypasses), P2 #1 (oldest lower-band job), P0 #5,
	// P1 #2 (bypassing P2 #6), P2 #6.
	require.Equal(t, []int64{3, 4, 1, 5, 2, 6}, f.order)
}

func TestAdmissionStrictPriorityUnderSaturation(t *testing.T) {
	f := runSaturated(t, 0)
	require.Equal(t, []int64{3, 4, 5, 2, 1, 6}, f.order)
}

func watchPriorityStub() *watchStub {
	return &watchStub{
		conn: activities.LoadConnectorOutput{
			ID: 9, Kind: "watched_prefix", Name: "incoming",
			Config: map[string]any{"bucket": "migration", "prefix": "incoming/", "glob": "*", "sort": "lexical"},
		},
		objects: []connectors.ObjectInfo{
			{Key: "incoming/a-bulk.csv", ETag: "e1", Size: 1},
			{Key: "incoming/b.csv", ETag: "e2", Size: 1},
			{Key: "incoming/c.vip.csv", ETag: "e3", Size: 1},
			{Key: "incoming/d.tar.gz", ETag: "e4", Size: 1},
			{Key: "incoming/e.vip.tar.gz", ETag: "e5", Size: 1},
		},
	}
}

var watchRules = priority.ConnectorPolicy{Rules: []priority.Rule{
	{Pattern: "*.vip.*", Band: priority.P0},
	{Pattern: "*-bulk.csv", Band: priority.P2},
}}

// One fire starts its new files and packages highest band first, list
// order within a band, and hands each start the band the settings decided
// (nil: the object's metadata or the default decides in the activity).
func TestWatchPrefixStartsHighestBandFirst(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(30 * time.Second)
	stub := watchPriorityStub()
	env.RegisterWorkflow(MigrationWorkflow)
	env.RegisterWorkflow(BatchWorkflow)
	registerWatchStub(env, stub)
	env.OnActivity("LoadIntakePolicy", mock.Anything, mock.Anything).Return(
		activities.LoadIntakePolicyOutput{Policy: priority.Policy{Connector: watchRules}}, nil)

	env.ExecuteWorkflow(WatchPrefixWorkflow, WatchPrefixWorkflowInput{OrgID: 1, ScheduleID: 42, RuleTemplateID: 7, RuleTemplateVersion: 1, ConnectorID: 9})
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())

	require.Len(t, stub.jobs, 3)
	require.Equal(t, "incoming/c.vip.csv", stub.jobs[0].Key)
	require.Equal(t, "incoming/b.csv", stub.jobs[1].Key)
	require.Equal(t, "incoming/a-bulk.csv", stub.jobs[2].Key)
	require.NotNil(t, stub.jobs[0].Priority)
	require.Equal(t, priority.P0, stub.jobs[0].Priority.Band)
	require.Equal(t, priority.SourcePattern, stub.jobs[0].Priority.Source)
	require.Nil(t, stub.jobs[1].Priority, "no rule matched: metadata or the default decides")
	require.Equal(t, priority.P2, stub.jobs[2].Priority.Band)
	for _, j := range stub.jobs {
		require.True(t, j.HasObjectMetadata, "object-store files may carry a priority in their metadata")
	}

	require.Len(t, stub.batches, 2)
	require.Equal(t, "incoming/e.vip.tar.gz", stub.batches[0].Key)
	require.Equal(t, priority.P0, stub.batches[0].Priority.Band)
	require.Equal(t, "incoming/d.tar.gz", stub.batches[1].Key)
	require.Nil(t, stub.batches[1].Priority)
}

// A schedule's explicit band decides for every file it picks up, ahead of
// the connector's rules; list order is kept.
func TestWatchPrefixScheduleBandWins(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(30 * time.Second)
	stub := watchPriorityStub()
	env.RegisterWorkflow(MigrationWorkflow)
	env.RegisterWorkflow(BatchWorkflow)
	registerWatchStub(env, stub)
	p2 := priority.P2
	env.OnActivity("LoadIntakePolicy", mock.Anything, mock.Anything).Return(
		activities.LoadIntakePolicyOutput{Policy: priority.Policy{Schedule: &p2, Connector: watchRules}}, nil)

	env.ExecuteWorkflow(WatchPrefixWorkflow, WatchPrefixWorkflowInput{OrgID: 1, ScheduleID: 42, RuleTemplateID: 7, RuleTemplateVersion: 1, ConnectorID: 9})
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, "incoming/a-bulk.csv", stub.jobs[0].Key)
	require.Equal(t, "incoming/c.vip.csv", stub.jobs[2].Key)
	for _, j := range stub.jobs {
		require.Equal(t, priority.P2, j.Priority.Band)
		require.Equal(t, priority.SourceSchedule, j.Priority.Source)
	}
}

// Histories recorded before intake priorities keep list order and pass no
// band (the job is recorded at the default).
func TestWatchPrefixBeforePriorityChangeKeepsListOrder(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(30 * time.Second)
	stub := watchPriorityStub()
	env.RegisterWorkflow(MigrationWorkflow)
	env.RegisterWorkflow(BatchWorkflow)
	registerWatchStub(env, stub)
	env.OnGetVersion(watchIntakePriorityChange, workflow.DefaultVersion, 1).Return(workflow.DefaultVersion)
	env.OnActivity("LoadIntakePolicy", mock.Anything, mock.Anything).Return(
		func(_ context.Context, _ activities.LoadIntakePolicyInput) (activities.LoadIntakePolicyOutput, error) {
			t.Error("an older history loaded the intake policy")
			return activities.LoadIntakePolicyOutput{}, nil
		})

	env.ExecuteWorkflow(WatchPrefixWorkflow, WatchPrefixWorkflowInput{OrgID: 1, ScheduleID: 42, RuleTemplateID: 7, RuleTemplateVersion: 1, ConnectorID: 9})
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, []string{"incoming/a-bulk.csv", "incoming/b.csv", "incoming/c.vip.csv"},
		[]string{stub.jobs[0].Key, stub.jobs[1].Key, stub.jobs[2].Key})
	for _, j := range stub.jobs {
		require.Nil(t, j.Priority)
		require.False(t, j.HasObjectMetadata)
	}
}
