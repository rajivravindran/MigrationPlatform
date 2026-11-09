package workflows

import (
	"errors"
	"sort"
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// rowChunksVersion gates processing rows in ProcessRowChunk activities
// (DEF-012, DEF-009). It is consulted only when the deployment enables row
// chunks (LoadTemplateOutput.Chunking, recorded in history) for a
// checkpointed run whose template can run in a chunk, so every history
// recorded before the change (and every run of a worker without chunks)
// replays the per-row activities.
const (
	rowChunksChange  = "row-chunks"
	rowChunksVersion = 1
)

// chunkFieldStepsVersion keeps templates with per-field pipelines ($steps)
// out of row chunks. ProcessRowChunk renders payloads in Go only, so a
// pipeline would be sent as its plain, untransformed input; such templates
// run per row in the workflow, which evaluates $steps on the Python tier.
// Histories recorded before the gate replay without the marker.
const (
	chunkFieldStepsChange  = "chunk-field-steps"
	chunkFieldStepsVersion = 1
)

// executionProgressVersion gates the execution-progress write a run that
// keeps rows in the workflow makes before its first batch (DEF-008).
const (
	executionProgressChange  = "execution-progress"
	executionProgressVersion = 1
)

const (
	// defaultMaxActiveChunks applies when the deployment does not say.
	defaultMaxActiveChunks = 8
	// maxActiveChunksLimit bounds the chunk activities of one run.
	maxActiveChunksLimit = 64
	// progressInterval is the minimum time between two execution progress
	// writes of one run (DEF-008: the page refreshes every few seconds).
	progressInterval = 2 * time.Second
	// maxWorkerNames bounds the worker names carried in the checkpoint.
	maxWorkerNames = 32
)

// chunkPlan is how a run processes its rows in chunks.
type chunkPlan struct {
	// parallel is the rows of one chunk in flight at once.
	parallel int
	// maxActive is the chunks of the run in flight at once.
	maxActive int
	rows      string
}

// rowChunkPlan returns the chunk plan for this run, or nil to keep rows in
// the workflow.
//
//   - Sequential templates (no execution block, or rows "sequential") run
//     one chunk at a time with one row in flight: rows are processed
//     strictly in source order, each finishing (outcome recorded) before
//     the next starts, as in the per-row loop. A chunk still lands on any
//     worker, but one job uses one worker at a time.
//   - Independent templates run up to maxActive chunks at once, each with up
//     to execution.maxParallelRows rows in flight, spread over every worker.
//   - Templates whose step payloads use $py or per-field pipelines ($steps)
//     stay in the workflow: they are evaluated per row on the Python task
//     queue.
func rowChunkPlan(ctx workflow.Context, tpl activities.LoadTemplateOutput, checkpointed bool) *chunkPlan {
	c := tpl.Chunking
	if c == nil || !c.Enabled || !checkpointed || !chunkEligible(tpl.Template) {
		return nil
	}
	if usesFieldSteps(tpl.Template) &&
		workflow.GetVersion(ctx, chunkFieldStepsChange, workflow.DefaultVersion, chunkFieldStepsVersion) >= chunkFieldStepsVersion {
		return nil
	}
	if workflow.GetVersion(ctx, rowChunksChange, workflow.DefaultVersion, rowChunksVersion) < rowChunksVersion {
		return nil
	}
	plan := &chunkPlan{parallel: 1, maxActive: 1, rows: template.RowsSequential}
	if n := tpl.Template.RowParallelism(); n > 1 {
		plan.parallel, plan.rows = n, template.RowsIndependent
		plan.maxActive = c.MaxActiveChunks
		if plan.maxActive <= 0 {
			plan.maxActive = defaultMaxActiveChunks
		}
		if plan.maxActive > maxActiveChunksLimit {
			plan.maxActive = maxActiveChunksLimit
		}
	}
	return plan
}

// usesFieldSteps reports whether any step's payload uses a per-field
// pipeline ($steps).
func usesFieldSteps(tpl template.RuleTemplate) bool {
	for _, s := range tpl.ExecutionSteps() {
		if template.HasFieldSteps(s.PayloadTemplate()) {
			return true
		}
	}
	return false
}

// chunkEligible reports whether every step of the template can be rendered
// in Go (no $py payload expression). Templates with $crypto values stay on
// the per-row path, where every call is a CallEndpoint activity (BL-005);
// none existed before $crypto, so no recorded run changes its plan.
func chunkEligible(tpl template.RuleTemplate) bool {
	for _, s := range tpl.ExecutionSteps() {
		if containsPy(s.PayloadTemplate()) || template.StepHasCrypto(s) {
			return false
		}
	}
	return true
}

// chunkActivityOptions: a lost worker is detected by the heartbeat timeout
// and the chunk retried on another worker; the operation ledger resolves
// what the lost attempt left in flight. A row whose outcome cannot be
// recorded (RowChunkFailed) stops the job, as it does without chunks.
func chunkActivityOptions() workflow.ActivityOptions {
	return workflow.ActivityOptions{
		TaskQueue:           activities.TaskQueueRowChunks,
		StartToCloseTimeout: 6 * time.Hour,
		HeartbeatTimeout:    activities.ChunkHeartbeatTimeout,
		WaitForCancellation: true,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        time.Second,
			BackoffCoefficient:     2,
			MaximumInterval:        time.Minute,
			MaximumAttempts:        20,
			NonRetryableErrorTypes: []string{activities.ErrTypeRowChunkFailed},
		},
	}
}

// ChunkCheckpoint carries a chunked run's counters to its continue-as-new
// successor so the reported execution stays job-wide.
type ChunkCheckpoint struct {
	Created        int64    `json:"created"`
	Done           int64    `json:"done"`
	RowsDispatched int64    `json:"rowsDispatched"`
	Workers        []string `json:"workers,omitempty"`
}

type activeChunk struct {
	id     int
	cancel workflow.CancelFunc
	// stopped is set when a pause asked the chunk to stop.
	stopped *bool
}

// queuedChunk is rows waiting for a chunk slot. A chunk stopped by a pause
// returns its unstarted rows to the front of the queue.
type queuedChunk struct {
	rows []connectors.Row
	// fresh is false for the remainder of a stopped chunk.
	fresh bool
}

// chunkRunner dispatches a run's rows as chunk activities. All of its state
// is workflow state: it is only touched from workflow coroutines, and every
// iteration over it is ordered, so the commands it issues replay.
type chunkRunner struct {
	ctx    workflow.Context
	jobID  int64
	tpl    template.RuleTemplate
	plan   chunkPlan
	result *MigrationWorkflowResult

	isPaused func() bool
	ack      func()

	queue    []queuedChunk
	active   []activeChunk
	nextID   int
	firstErr error

	stats      ChunkCheckpoint
	lastRows   int
	ingestDone bool

	// progress publishing
	dirty       bool
	publishing  bool
	closed      bool
	lastPublish time.Time
}

func newChunkRunner(ctx workflow.Context, jobID int64, tpl template.RuleTemplate, plan chunkPlan,
	result *MigrationWorkflowResult, cp *ChunkCheckpoint, isPaused func() bool, ack func()) *chunkRunner {
	c := &chunkRunner{ctx: ctx, jobID: jobID, tpl: tpl, plan: plan, result: result, isPaused: isPaused, ack: ack}
	if cp != nil {
		c.stats = *cp
		c.stats.Workers = append([]string(nil), cp.Workers...)
	}
	c.dirty = true
	workflow.Go(ctx, c.publishLoop)
	return c
}

// stopDispatch cancels every chunk in flight (pause). Each stops starting
// rows, lets the rows it started finish, and returns the rest.
func (c *chunkRunner) stopDispatch() {
	for _, a := range c.active {
		*a.stopped = true
		a.cancel()
	}
}

// abort waits for the chunks in flight to finish (they are never cut off
// mid-row) and returns err; no further chunk starts.
func (c *chunkRunner) abort(err error) error {
	c.queue = nil
	if c.firstErr == nil {
		c.firstErr = err
	}
	dctx, cancel := workflow.NewDisconnectedContext(c.ctx)
	defer cancel()
	_ = workflow.Await(dctx, func() bool { return len(c.active) == 0 })
	return err
}

// dispatch queues one ingested batch as a chunk and starts what the slots
// allow. It blocks while the run is paused or every slot is busy.
func (c *chunkRunner) dispatch(rows []connectors.Row) error {
	if len(rows) == 0 {
		return c.firstErr
	}
	c.queue = append(c.queue, queuedChunk{rows: rows, fresh: true})
	return c.pump()
}

func (c *chunkRunner) pump() error {
	for len(c.queue) > 0 {
		if err := c.pauseGate(); err != nil {
			return err
		}
		if err := workflow.Await(c.ctx, func() bool {
			return c.firstErr != nil || c.isPaused() || len(c.active) < c.plan.maxActive
		}); err != nil {
			return err
		}
		if c.firstErr != nil {
			return c.firstErr
		}
		if c.isPaused() {
			continue
		}
		next := c.queue[0]
		c.queue = c.queue[1:]
		if next.fresh {
			c.stats.Created++
			c.stats.RowsDispatched += int64(len(next.rows))
			c.lastRows = len(next.rows)
		}
		c.launch(next.rows)
	}
	return c.firstErr
}

// pauseGate holds dispatch while paused. The pause is acknowledged only
// once no chunk is in flight: from then on no row starts until a resume.
func (c *chunkRunner) pauseGate() error {
	if !c.isPaused() {
		return nil
	}
	if err := workflow.Await(c.ctx, func() bool { return !c.isPaused() || len(c.active) == 0 }); err != nil {
		return err
	}
	if !c.isPaused() {
		return nil
	}
	c.ack()
	return workflow.Await(c.ctx, func() bool { return !c.isPaused() })
}

// drain waits until every queued and running chunk has finished.
func (c *chunkRunner) drain() error {
	for {
		if err := c.pump(); err != nil {
			return err
		}
		if err := workflow.Await(c.ctx, func() bool { return len(c.active) == 0 }); err != nil {
			return err
		}
		if c.firstErr != nil {
			return c.firstErr
		}
		if len(c.queue) == 0 {
			return nil
		}
	}
}

func (c *chunkRunner) launch(rows []connectors.Row) {
	id := c.nextID
	c.nextID++
	cctx, cancel := workflow.WithCancel(c.ctx)
	stopped := new(bool)
	c.active = append(c.active, activeChunk{id: id, cancel: cancel, stopped: stopped})
	c.dirty = true
	workflow.Go(c.ctx, func(g workflow.Context) {
		defer func() {
			for i, a := range c.active {
				if a.id == id {
					c.active = append(c.active[:i], c.active[i+1:]...)
					break
				}
			}
			c.dirty = true
		}()
		var out activities.ProcessRowChunkOutput
		err := workflow.ExecuteActivity(workflow.WithActivityOptions(cctx, chunkActivityOptions()), "ProcessRowChunk",
			activities.ProcessRowChunkInput{JobID: c.jobID, Template: c.tpl, Rows: rows, Parallel: c.plan.parallel},
		).Get(g, &out)
		switch {
		case err == nil:
			c.settle(out)
			c.stats.Done++
		case *stopped && c.ctx.Err() == nil && !isAppErrorType(err, activities.ErrTypeRowChunkFailed):
			// Stopped by a pause: count what it settled and queue the rest
			// first, ahead of every chunk not yet started. Without details
			// (cancelled before it started, or timed out on a lost worker
			// after the request) every row is queued again; rows an earlier
			// attempt settled are skipped and counted by the next chunk.
			var partial activities.ProcessRowChunkOutput
			remaining := rows
			var canceled *temporal.CanceledError
			if errors.As(err, &canceled) && canceled.HasDetails() && canceled.Details(&partial) == nil {
				c.settle(partial)
				remaining = pickRows(rows, partial.Remaining)
			}
			if len(remaining) > 0 {
				c.queue = append([]queuedChunk{{rows: remaining}}, c.queue...)
			} else {
				c.stats.Done++
			}
		default:
			if c.firstErr == nil {
				c.firstErr = err
			}
		}
	})
}

func (c *chunkRunner) settle(out activities.ProcessRowChunkOutput) {
	c.result.Processed += out.Processed
	c.result.Failed += out.Failed
	c.result.Unresolved += out.Unresolved
	c.result.Blocked += out.Blocked
	c.result.Skipped += out.Skipped
	c.noteWorker(out.Worker)
	c.dirty = true
}

func (c *chunkRunner) noteWorker(name string) {
	if name == "" {
		return
	}
	i := sort.SearchStrings(c.stats.Workers, name)
	if i < len(c.stats.Workers) && c.stats.Workers[i] == name {
		return
	}
	if len(c.stats.Workers) >= maxWorkerNames {
		return
	}
	c.stats.Workers = append(c.stats.Workers, "")
	copy(c.stats.Workers[i+1:], c.stats.Workers[i:])
	c.stats.Workers[i] = name
}

func isAppErrorType(err error, typ string) bool {
	var appErr *temporal.ApplicationError
	return errors.As(err, &appErr) && appErr.Type() == typ
}

// pickRows returns the rows whose index is listed, in source order.
func pickRows(rows []connectors.Row, indexes []int64) []connectors.Row {
	want := make(map[int64]bool, len(indexes))
	for _, i := range indexes {
		want[i] = true
	}
	out := make([]connectors.Row, 0, len(indexes))
	for _, r := range rows {
		if want[r.Index] {
			out = append(out, r)
		}
	}
	return out
}

func (c *chunkRunner) checkpoint() *ChunkCheckpoint {
	cp := c.stats
	cp.Workers = append([]string(nil), c.stats.Workers...)
	return &cp
}

func (c *chunkRunner) execution() *activities.ExecutionProgress {
	return &activities.ExecutionProgress{
		Rows: c.plan.rows, MaxParallelRows: c.plan.parallel, Mode: activities.ExecutionChunked,
		MaxActiveChunks: c.plan.maxActive,
		Chunks: activities.ChunkProgress{
			Active: int64(len(c.active)), Done: c.stats.Done, Created: c.stats.Created,
			Rows: c.lastRows, RowsDispatched: c.stats.RowsDispatched,
		},
		Workers: len(c.stats.Workers), WorkerNames: append([]string(nil), c.stats.Workers...),
		IngestDone: c.ingestDone,
	}
}

func (c *chunkRunner) progressInput() activities.PublishProgressInput {
	return activities.PublishProgressInput{
		JobID: c.jobID, Processed: c.result.Processed, Failed: c.result.Failed + c.result.Unresolved,
		LastRow: c.stats.RowsDispatched, Execution: c.execution(), SkipRecount: true,
	}
}

// publishLoop writes the execution progress at most every progressInterval
// while something changed. Row counts move on their own (job_rows trigger).
func (c *chunkRunner) publishLoop(ctx workflow.Context) {
	for {
		if err := workflow.Await(ctx, func() bool { return c.dirty || c.closed }); err != nil || c.closed {
			return
		}
		if wait := c.lastPublish.Add(progressInterval).Sub(workflow.Now(ctx)); wait > 0 {
			if err := workflow.Sleep(ctx, wait); err != nil || c.closed {
				return
			}
		}
		c.dirty = false
		c.lastPublish = workflow.Now(ctx)
		c.publishing = true
		_ = workflow.ExecuteActivity(ctx, "PublishProgress", c.progressInput()).Get(ctx, nil)
		c.publishing = false
	}
}

// finish stops the publisher and records the final execution state.
func (c *chunkRunner) finish() {
	c.closed = true
	_ = workflow.Await(c.ctx, func() bool { return !c.publishing })
	_ = workflow.ExecuteActivity(c.ctx, "PublishProgress", c.progressInput()).Get(c.ctx, nil)
}
