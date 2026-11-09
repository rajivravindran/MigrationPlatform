package activities

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"os"
	"sync"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/metrics"
	"github.com/migration-platform/orchestrator/internal/template"
)

// Row chunks (DEF-012, DEF-009). A chunk is one ingested batch of rows that
// a single ProcessRowChunk activity takes through the template's step chain.
// The activity runs on whichever worker polls it from the shared task queue,
// so the chunks of one job spread over every worker, and the per-row
// Temporal round trips (one activity per call and per outcome) become plain
// function calls inside the activity.
//
// The row semantics are those of the workflow's processOneRow/executeStep
// for a first run, and the identities are the same:
//
//   - operations keep (job, row, step) and the idempotency key
//     ComputeIdempotencyKey(job, row, step, payload);
//   - job_rows.last_attempt_id stays "{run}:{row}" and
//     job_row_steps.last_attempt_id "{run}:{row}:{step}", so a redelivered
//     chunk does not count a row twice;
//   - each call attempt opens its own ledger attempt
//     "{run}:{activity}:{activity attempt}:r{row}:s{step}:{call attempt}".
//
// A chunk retried after worker loss skips the rows an earlier attempt
// settled (job_rows carries this run's attempt id) and sends the rest
// through the operation ledger, which replays receipts and resolves
// operations left "sending" (ADR 0003). Rows already in flight are never
// cancelled: the HTTP call and its ledger writes run on a context detached
// from the activity's cancellation. A cancellation (the workflow pausing, or
// the worker stopping) only stops new rows from starting; the activity then
// returns the rows it did not start as the details of a cancelled error.

// ErrTypeRowChunkFailed: a row's outcome could not be recorded after the
// row-level retry budget; the job stops as it would without chunks.
const ErrTypeRowChunkFailed = "RowChunkFailed"

// TaskQueueRowChunks is the task queue ProcessRowChunk runs on. Every
// worker polls it with its own slots (ROW_CHUNKS_PER_WORKER), so chunks,
// which run for seconds to minutes, never take the slots the job's
// control-plane activities (ingest, progress, finalize) use on the
// workflow's queue, and a job's chunks go to whichever worker has a free
// slot rather than back to the worker that holds the workflow.
const TaskQueueRowChunks = "migration-row-chunks"

// ProcessRowChunkInput is one chunk of ingested (and preprocessed) rows.
type ProcessRowChunkInput struct {
	JobID    int64                 `json:"jobId"`
	Template template.RuleTemplate `json:"template"`
	Rows     []connectors.Row      `json:"rows"`
	// Parallel is how many rows of the chunk may be in flight at once. 1
	// processes them strictly one after another, in source order.
	Parallel int `json:"parallel"`
}

// ProcessRowChunkOutput is what a chunk settled. It is also the details of
// the cancelled error a stopped chunk returns.
type ProcessRowChunkOutput struct {
	Processed  int64 `json:"processed"`
	Failed     int64 `json:"failed"`
	Unresolved int64 `json:"unresolved"`
	// Blocked rows wait for a parent record ($lookup, ADR 0009); Skipped
	// rows were already migrated (identity onDuplicate first_wins).
	Blocked int64 `json:"blocked,omitempty"`
	Skipped int64 `json:"skipped,omitempty"`
	// Resumed rows had been settled by an earlier attempt of the same run
	// and are counted from job_rows without being processed again.
	Resumed int64 `json:"resumed,omitempty"`
	// Remaining are the row indexes not started because the chunk was asked
	// to stop; the workflow dispatches them again.
	Remaining []int64 `json:"remaining,omitempty"`
	// Worker names the process that ran the chunk (its host name).
	Worker string `json:"worker,omitempty"`
}

func (o *ProcessRowChunkOutput) count(status string) {
	switch status {
	case "succeeded":
		o.Processed++
	case "unresolved":
		o.Unresolved++
	case "blocked":
		o.Blocked++
	case "skipped":
		o.Skipped++
	default:
		o.Failed++
	}
}

// chunkEffects are the side effects of processing a row in a chunk. The
// production implementation is the Activities' own ledger, HTTP client and
// database; tests substitute them.
type chunkEffects interface {
	call(ctx context.Context, in CallEndpointInput, attemptID string) (CallEndpointOutput, error)
	persistStep(ctx context.Context, in PersistStepOutcomeInput) error
	persistOutcome(ctx context.Context, in PersistOutcomeInput) error
	// settledRows returns the status of the given rows that already carry
	// this run's row attempt id ("{run}:{row}").
	settledRows(ctx context.Context, jobID int64, runID string, rows []int64) (map[int64]string, error)
	// lookups reads the business-key map for parent references (ADR 0009).
	lookups(ctx context.Context, jobID int64, refs []template.LookupRef, withReceipts bool) ([]ResolvedLookup, error)
}

type activityChunkEffects struct{ a *Activities }

func (e activityChunkEffects) call(ctx context.Context, in CallEndpointInput, attemptID string) (CallEndpointOutput, error) {
	return e.a.callEndpoint(ctx, in, attemptID)
}

func (e activityChunkEffects) persistStep(ctx context.Context, in PersistStepOutcomeInput) error {
	return e.a.PersistStepOutcome(ctx, in)
}

func (e activityChunkEffects) persistOutcome(ctx context.Context, in PersistOutcomeInput) error {
	return e.a.PersistOutcome(ctx, in)
}

func (e activityChunkEffects) settledRows(ctx context.Context, jobID int64, runID string, rows []int64) (map[int64]string, error) {
	return settledRowsPG(ctx, e.a.d.DB, jobID, runID, rows)
}

func (e activityChunkEffects) lookups(ctx context.Context, jobID int64, refs []template.LookupRef, withReceipts bool) ([]ResolvedLookup, error) {
	return e.a.keys.lookup(ctx, jobID, refs, withReceipts)
}

func settledRowsPG(ctx context.Context, db *pgxpool.Pool, jobID int64, runID string, rows []int64) (map[int64]string, error) {
	out := map[int64]string{}
	if db == nil || len(rows) == 0 {
		return out, nil
	}
	res, err := db.Query(ctx, `
        SELECT row_index, status::text FROM job_rows
        WHERE job_id = $1 AND row_index = ANY($2::bigint[])
          AND last_attempt_id = $3 || ':' || row_index::text`,
		jobID, rows, runID)
	if err != nil {
		return nil, err
	}
	defer res.Close()
	for res.Next() {
		var idx int64
		var status string
		if err := res.Scan(&idx, &status); err != nil {
			return nil, err
		}
		out[idx] = status
	}
	return out, res.Err()
}

var (
	workerNameOnce sync.Once
	workerName     string
)

// chunkWorkerName is the host name of this process (the pod name on
// Kubernetes, the container id under Compose).
func chunkWorkerName() string {
	workerNameOnce.Do(func() {
		workerName, _ = os.Hostname()
		if workerName == "" {
			workerName = fmt.Sprintf("pid-%d", os.Getpid())
		}
	})
	return workerName
}

// ChunkHeartbeatTimeout is the heartbeat timeout the workflow sets for
// ProcessRowChunk. A lost worker's chunk is retried elsewhere after it; a
// pause reaches a running chunk within about 80% of it.
const ChunkHeartbeatTimeout = 10 * time.Second

const chunkHeartbeatEvery = 2 * time.Second

// ProcessRowChunk runs the template's step chain for every row of the
// chunk, at most in.Parallel rows at a time.
func (a *Activities) ProcessRowChunk(ctx context.Context, in ProcessRowChunkInput) (ProcessRowChunkOutput, error) {
	started := time.Now()
	info := activity.GetInfo(ctx)
	run := chunkRun{
		runID:      info.WorkflowExecution.RunID,
		callPrefix: fmt.Sprintf("%s:%s:%d", info.WorkflowExecution.RunID, info.ActivityID, info.Attempt),
		heartbeat:  func(done int64) { activity.RecordHeartbeat(ctx, done) },
	}
	out, stopped, err := a.runChunk(ctx, in, run)

	log := activity.GetLogger(ctx)
	logArgs := []any{"jobId", in.JobID, "rows", len(in.Rows), "processed", out.Processed, "failed", out.Failed,
		"unresolved", out.Unresolved, "resumed", out.Resumed, "worker", out.Worker, "activityAttempt", info.Attempt,
		"parallel", in.Parallel, "durationMs", time.Since(started).Milliseconds()}
	switch {
	case err != nil:
		metrics.ChunkActivities.WithLabelValues("failed").Inc()
		log.Warn("row chunk failed", append(logArgs, "error", err)...)
		return out, err
	case stopped:
		metrics.ChunkActivities.WithLabelValues("stopped").Inc()
		log.Info("row chunk stopped", append(logArgs, "remaining", len(out.Remaining))...)
		if errors.Is(ctx.Err(), context.Canceled) {
			return out, temporal.NewCanceledError(out)
		}
		return out, ctx.Err()
	}
	metrics.ChunkActivities.WithLabelValues("completed").Inc()
	log.Info("row chunk finished", logArgs...)
	return out, nil
}

// chunkRun identifies one attempt of a chunk activity.
type chunkRun struct {
	runID string
	// callPrefix starts every ledger attempt id of this chunk attempt.
	callPrefix string
	heartbeat  func(done int64)
}

// runChunk processes the chunk. stopped reports that ctx was cancelled
// before every row started; out.Remaining then lists the rows not started.
// A returned error is a row whose outcome could not be recorded.
func (a *Activities) runChunk(ctx context.Context, in ProcessRowChunkInput, run chunkRun) (ProcessRowChunkOutput, bool, error) {
	runID, callPrefix := run.runID, run.callPrefix
	fx := a.chunkFx
	if fx == nil {
		fx = activityChunkEffects{a}
	}
	out := ProcessRowChunkOutput{Worker: chunkWorkerName()}

	indexes := make([]int64, len(in.Rows))
	for i, r := range in.Rows {
		indexes[i] = r.Index
	}
	settled, err := fx.settledRows(ctx, in.JobID, runID, indexes)
	if err != nil {
		// Retryable: the next attempt reads them again.
		return out, false, fmt.Errorf("read settled rows: %w", err)
	}

	parallel := in.Parallel
	if parallel < 1 {
		parallel = 1
	}
	policy := chunkRetryPolicy(in.Template.Retry)
	if a.chunkSleep != nil {
		policy.sleep = a.chunkSleep
	}
	steps := in.Template.ExecutionSteps()
	// Rows already started finish even when the activity is cancelled. The
	// heartbeat goroutine below is the chunk's only heartbeat (DEF-023).
	work := withChunkHeartbeat(context.WithoutCancel(ctx))

	// Parent references of every row still to run are read in one batch
	// (ADR 0009); rows only re-read a miss of the template's own entity.
	rel, err := newChunkRelations(ctx, fx, in, settled)
	if err != nil {
		return out, false, err
	}

	var (
		mu       sync.Mutex
		firstErr error
		done     int64
		wg       sync.WaitGroup
	)
	beat := make(chan struct{})
	go func() {
		t := time.NewTicker(chunkHeartbeatEvery)
		defer t.Stop()
		for {
			select {
			case <-beat:
				return
			case <-t.C:
				mu.Lock()
				n := done
				mu.Unlock()
				if run.heartbeat != nil {
					run.heartbeat(n)
				}
			}
		}
	}()

	sem := make(chan struct{}, parallel)
	stopped := false
	for i, row := range in.Rows {
		if status, ok := settled[row.Index]; ok {
			mu.Lock()
			out.count(status)
			out.Resumed++
			done++
			mu.Unlock()
			continue
		}
		mu.Lock()
		failed := firstErr != nil
		mu.Unlock()
		if failed {
			break
		}
		if !a.acquireChunkSlot(ctx, sem) {
			stopped = true
			out.Remaining = remainingRows(in.Rows[i:], settled)
			break
		}
		// The slot may have been freed by a row that failed.
		mu.Lock()
		failed = firstErr != nil
		mu.Unlock()
		if failed {
			a.releaseChunkSlot(sem)
			break
		}
		row := row
		wg.Add(1)
		metrics.ChunkRowsInFlight.Inc()
		go func() {
			defer wg.Done()
			defer metrics.ChunkRowsInFlight.Dec()
			defer a.releaseChunkSlot(sem)
			status, err := processChunkRow(work, fx, in.JobID, &in.Template, steps, row, runID, callPrefix, policy, rel)
			mu.Lock()
			defer mu.Unlock()
			if err != nil {
				if firstErr == nil {
					firstErr = err
				}
				return
			}
			out.count(status)
			done++
		}()
	}
	wg.Wait()
	close(beat)

	processed := out.Processed + out.Failed + out.Unresolved
	metrics.ChunkRows.WithLabelValues("resumed").Add(float64(out.Resumed))
	metrics.ChunkRows.WithLabelValues("processed").Add(float64(processed - out.Resumed))
	if firstErr != nil {
		return out, false, temporal.NewNonRetryableApplicationError(firstErr.Error(), ErrTypeRowChunkFailed, firstErr)
	}
	return out, stopped, nil
}

// acquireChunkSlot takes a row slot of the chunk and, when configured, of
// the worker. It returns false once the activity is cancelled.
func (a *Activities) acquireChunkSlot(ctx context.Context, sem chan struct{}) bool {
	if ctx.Err() != nil {
		return false
	}
	select {
	case sem <- struct{}{}:
	case <-ctx.Done():
		return false
	}
	if a.rowSlots != nil {
		select {
		case a.rowSlots <- struct{}{}:
		case <-ctx.Done():
			<-sem
			return false
		}
	}
	if ctx.Err() != nil {
		a.releaseChunkSlot(sem)
		return false
	}
	return true
}

func (a *Activities) releaseChunkSlot(sem chan struct{}) {
	if a.rowSlots != nil {
		<-a.rowSlots
	}
	<-sem
}

func remainingRows(rows []connectors.Row, settled map[int64]string) []int64 {
	out := make([]int64, 0, len(rows))
	for _, r := range rows {
		if _, ok := settled[r.Index]; !ok {
			out = append(out, r.Index)
		}
	}
	return out
}

// chunkRetry mirrors the activity options the workflow gives its per-row
// activities (workflows.defaultActivityOptions): the template's retry
// policy, a two-minute timeout per attempt and a ten-minute budget.
type chunkRetry struct {
	maxAttempts    int
	initial        time.Duration
	backoff        float64
	maxInterval    time.Duration
	attemptTimeout time.Duration
	budget         time.Duration
	// sleep waits between attempts (replaced in tests).
	sleep func(context.Context, time.Duration) error
}

func chunkRetryPolicy(r *template.Retry) chunkRetry {
	p := chunkRetry{maxAttempts: 5, initial: time.Second, backoff: 2, maxInterval: 30 * time.Second,
		attemptTimeout: 2 * time.Minute, budget: 10 * time.Minute, sleep: sleepCtx}
	if r != nil {
		if r.MaxAttempts > 0 {
			p.maxAttempts = r.MaxAttempts
		}
		if r.InitialIntervalMs > 0 {
			p.initial = time.Duration(r.InitialIntervalMs) * time.Millisecond
		}
		if r.Backoff == "fixed" {
			p.backoff = 1
		}
	}
	return p
}

func sleepCtx(ctx context.Context, d time.Duration) error {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-t.C:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// interval is the wait after failed attempt n (1-based), as Temporal
// computes it, unless the error asks for a specific delay.
func (p chunkRetry) interval(n int, err error) time.Duration {
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) && appErr.NextRetryDelay() > 0 {
		return appErr.NextRetryDelay()
	}
	d := time.Duration(float64(p.initial) * math.Pow(p.backoff, float64(n-1)))
	if d > p.maxInterval || d <= 0 {
		d = p.maxInterval
	}
	return d
}

// errAttemptTimedOut marks an attempt that ran out of its start-to-close
// time; like an activity timeout, the effect of a call may exist.
var errAttemptTimedOut = errors.New("attempt timed out")

func retryable(err error) bool {
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) {
		return !appErr.NonRetryable()
	}
	return true
}

// run retries fn under the policy. fn gets a context bounded by the attempt
// timeout and the remaining budget; the attempt number starts at 1.
func (p chunkRetry) run(ctx context.Context, fn func(ctx context.Context, attempt int) error) error {
	deadline := time.Now().Add(p.budget)
	var err error
	for attempt := 1; ; attempt++ {
		timeout := p.attemptTimeout
		if left := time.Until(deadline); left < timeout {
			timeout = left
		}
		actx, cancel := context.WithTimeout(ctx, timeout)
		err = fn(actx, attempt)
		timedOut := errors.Is(actx.Err(), context.DeadlineExceeded)
		cancel()
		if err == nil {
			return nil
		}
		if timedOut {
			err = fmt.Errorf("%w: %w", errAttemptTimedOut, err)
		}
		if !retryable(err) || (p.maxAttempts > 0 && attempt >= p.maxAttempts) {
			return err
		}
		wait := p.interval(attempt, err)
		if time.Now().Add(wait).After(deadline) {
			return err
		}
		if serr := p.sleep(ctx, wait); serr != nil {
			return err
		}
	}
}

// chunkEffectMayExist is effectMayExist (workflows) for errors returned
// inside a chunk: an unknown outcome, a busy operation or a timed-out
// attempt may have been applied by the destination.
func chunkEffectMayExist(err error) bool {
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) {
		switch appErr.Type() {
		case ErrTypeOutcomeUnknown, ErrTypeOperationBusy:
			return true
		}
		return errors.Is(err, errAttemptTimedOut)
	}
	return errors.Is(err, errAttemptTimedOut)
}

type chunkStepOutcome struct {
	failed     bool
	unresolved bool
	// blocked: a parent record is not available; nothing was sent.
	blocked bool
	// skipped: the record was already migrated (first_wins); nothing sent.
	skipped  bool
	err      string
	payload  map[string]any
	response json.RawMessage
}

// processChunkRow is processOneRow (workflows) for a first run of a row.
// It returns the row status, or an error when an outcome could not be
// recorded (the chunk then stops, like the workflow would).
func processChunkRow(
	ctx context.Context,
	fx chunkEffects,
	jobID int64,
	tpl *template.RuleTemplate,
	steps []template.Step,
	row connectors.Row,
	runID, callPrefix string,
	policy chunkRetry,
	rel *chunkRelations,
) (string, error) {
	multiStep := len(steps) > 1
	rctx := template.NewContext(row.Data)
	attemptID := fmt.Sprintf("%s:%d", runID, row.Index)
	identity := rel.identityFor(row.Data)
	if rel.enabled() {
		values, err := rel.forRow(ctx, jobID, tpl, row.Data)
		if err != nil {
			return "", fmt.Errorf("resolve parent records of row %d: %w", row.Index, err)
		}
		rctx.SetLookups(values)
	}

	var last chunkStepOutcome
	anyFailed, unresolved, blocked, skipped := false, false, false, false
	for i, step := range steps {
		var err error
		var stepIdentity *RowIdentity
		if rel.isIdentityStep(i) {
			stepIdentity = identity
		}
		last, err = executeChunkStep(ctx, fx, jobID, row, i, step, multiStep, rctx, attemptID, callPrefix, policy, stepIdentity)
		if err != nil {
			return "", err
		}
		if last.unresolved {
			unresolved = true
			break
		}
		if last.blocked {
			blocked = true
			break
		}
		if last.skipped {
			skipped = true
			break
		}
		if last.failed {
			anyFailed = true
			if !step.ContinuesOnFailure() {
				break
			}
		}
	}

	status := rowStatusOf(unresolved, blocked, anyFailed, skipped)
	persistIn := PersistOutcomeInput{
		JobID: jobID, RowIndex: row.Index, Status: status,
		IdempotencyKey: ComputeIdempotencyKey(jobID, row.Index, "row", row.Data),
		AttemptID:      attemptID,
		Row:            row.Data,
		Payload:        last.payload,
		Response:       last.response,
		LastError:      last.err,
		Identity:       identity,
		Links:          template.SortLinks(rctx.Used),
	}
	if err := policy.run(ctx, func(actx context.Context, _ int) error { return fx.persistOutcome(actx, persistIn) }); err != nil {
		return "", fmt.Errorf("persist row %d outcome: %w", row.Index, err)
	}
	return status, nil
}

// executeChunkStep is executeStep (workflows) inside a chunk.
func executeChunkStep(
	ctx context.Context,
	fx chunkEffects,
	jobID int64,
	row connectors.Row,
	stepIndex int,
	step template.Step,
	multiStep bool,
	rctx *template.Context,
	rowAttemptID, callPrefix string,
	policy chunkRetry,
	identity *RowIdentity,
) (chunkStepOutcome, error) {
	out := chunkStepOutcome{}
	persistStep := func(status, requestURL string, payload map[string]any, respStatus int, respBody json.RawMessage, msg string) error {
		if !multiStep {
			return nil
		}
		in := PersistStepOutcomeInput{
			JobID: jobID, RowIndex: row.Index, StepIndex: stepIndex, StepName: step.Name,
			Status: status, RequestURL: requestURL, Request: payload,
			ResponseStatus: respStatus, Response: respBody, LastError: msg,
			AttemptID: fmt.Sprintf("%s:%d", rowAttemptID, stepIndex),
		}
		if err := policy.run(ctx, func(actx context.Context, _ int) error { return fx.persistStep(actx, in) }); err != nil {
			return fmt.Errorf("persist step %q outcome for row %d: %w", step.Name, row.Index, err)
		}
		return nil
	}
	stop := func(status, msg, requestURL string, payload map[string]any, respStatus int, respBody json.RawMessage) (chunkStepOutcome, error) {
		out.failed = status == "failed"
		out.unresolved = status == "unresolved"
		out.blocked = status == "blocked"
		out.skipped = status == "skipped"
		if multiStep {
			out.err = fmt.Sprintf("step %q: %s", step.Name, msg)
		} else {
			out.err = msg
		}
		out.payload = payload
		out.response = respBody
		return out, persistStep(status, requestURL, payload, respStatus, respBody, msg)
	}

	payload := map[string]any{}
	if tplPayload := step.PayloadTemplate(); tplPayload != nil {
		partial, err := template.RenderPayload(tplPayload, rctx)
		if err != nil {
			return stop(renderFailureStatus(err), err.Error(), "", nil, 0, nil)
		}
		if ContainsPy(partial) {
			// Templates with $py payloads never run in chunks; a $py object
			// can only appear here when the source data carries one.
			return stop("failed", "payload contains a $py expression that is not part of the template; source values are never evaluated as Python", "", nil, 0, nil)
		}
		payload = partial
	}

	rendered, err := template.RenderDestination(step.Destination, rctx)
	if slots := rctx.TakeCrypto(); len(slots) > 0 {
		// Never reached: templates with $crypto are not chunk-eligible.
		return stop("failed", "$crypto values are not processed in row chunks", "", template.DisplayPayload(payload, slots), 0, nil)
	}
	if err != nil {
		return stop(renderFailureStatus(err), err.Error(), "", payload, 0, nil)
	}

	in := CallEndpointInput{
		JobID:             jobID,
		RowIndex:          row.Index,
		StepIndex:         stepIndex,
		StepName:          step.Name,
		Method:            step.Destination.Method,
		URL:               rendered.URL,
		Headers:           rendered.Headers,
		Payload:           payload,
		HasBody:           step.PayloadTemplate() != nil,
		IdempotencyKey:    ComputeIdempotencyKey(jobID, row.Index, step.Name, payload),
		IdempotencyHeader: step.Destination.IdempotencyHeader,
		DeliveryMode:      step.Destination.EffectiveDeliveryMode(),
		Identity:          identity,
	}
	if d := step.Destination.Delivery; d != nil {
		in.RetentionHours = d.RetentionHours()
		if d.Lookup != nil {
			lookup, err := template.RenderLookup(*d.Lookup, rctx)
			if err != nil {
				return stop(renderFailureStatus(err), "delivery.lookup: "+err.Error(), rendered.URL, payload, 0, nil)
			}
			in.Lookup = &RenderedLookup{
				Method: d.Lookup.Method, URL: lookup.URL, Headers: lookup.Headers, FoundPath: d.Lookup.FoundPath,
			}
		}
	}
	in.Auth = AuthFromTemplate(step.Destination.Auth)
	if q := step.Destination.Quota; q != nil {
		in.Quota = &QuotaRef{Key: q.Key, RequestsPerSecond: q.RequestsPerSecond, Burst: q.Burst}
	}

	var call CallEndpointOutput
	callErr := policy.run(ctx, func(actx context.Context, attempt int) error {
		var err error
		call, err = fx.call(actx, in, fmt.Sprintf("%s:r%d:s%d:%d", callPrefix, row.Index, stepIndex, attempt))
		return err
	})
	if callErr != nil {
		// As in the workflow, a failed call reports no response.
		msg := callErr.Error()
		if chunkEffectMayExist(callErr) {
			return stop("unresolved", msg, rendered.URL, payload, 0, nil)
		}
		return stop("failed", msg, rendered.URL, payload, 0, nil)
	}
	switch {
	case call.Outcome == CallUnresolved:
		return stop("unresolved", call.Error, rendered.URL, payload, call.Status, call.Body)
	case call.Outcome == CallSkipped:
		return stop("skipped", call.Error, rendered.URL, payload, 0, nil)
	case !call.Succeeded:
		msg := call.Error
		if msg == "" {
			msg = fmt.Sprintf("status %d", call.Status)
		}
		return stop("failed", msg, rendered.URL, payload, call.Status, call.Body)
	}

	if err := persistStep("succeeded", rendered.URL, payload, call.Status, call.Body, ""); err != nil {
		return out, err
	}
	rctx.AddResponse(step.Name, []byte(call.Body))
	out.payload = payload
	out.response = call.Body
	if call.KeyConflict != "" {
		// The record exists (the step succeeded and its receipt is kept),
		// but it duplicates another row's record: the row fails.
		out.failed = true
		out.err = call.KeyConflict
		if multiStep {
			out.err = fmt.Sprintf("step %q: %s", step.Name, call.KeyConflict)
		}
	}
	return out, nil
}

// renderFailureStatus is "blocked" for a $lookup whose parent record is not
// available, "failed" for every other render error.
func renderFailureStatus(err error) string {
	if template.IsBlocked(err) {
		return "blocked"
	}
	return "failed"
}

// rowStatusOf is a row's status from its steps' outcomes.
func rowStatusOf(unresolved, blocked, failed, skipped bool) string {
	switch {
	case unresolved:
		return "unresolved"
	case blocked:
		return "blocked"
	case failed:
		return "failed"
	case skipped:
		return "skipped"
	}
	return "succeeded"
}

// ContainsPy reports whether a rendered or template value holds a $py
// expression, which only the Python sandbox can evaluate.
func ContainsPy(v any) bool {
	switch x := v.(type) {
	case map[string]any:
		if _, ok := x["$py"]; ok {
			return true
		}
		for _, vv := range x {
			if ContainsPy(vv) {
				return true
			}
		}
	case []any:
		for _, vv := range x {
			if ContainsPy(vv) {
				return true
			}
		}
	}
	return false
}
