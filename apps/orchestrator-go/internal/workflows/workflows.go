// Package workflows contains the Temporal workflow definitions that drive
// every migration job.
package workflows

import (
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/control"
	"github.com/migration-platform/orchestrator/internal/template"
)

const (
	SignalPause  = control.SignalPause
	SignalResume = control.SignalResume
	// QueryPauseState returns PauseState: whether the workflow has
	// acknowledged a pause and which control command it last applied, so the
	// API and the reconciler can converge jobs.status with workflow state
	// instead of trusting a status written before the signal was confirmed
	// (architecture review A3).
	QueryPauseState = control.QueryPauseState

	// TaskQueueTransforms hosts the Python preprocess/$py sandbox activities.
	TaskQueueTransforms = "transforms"
)

// ControlCommand is the payload of pause/resume signals (control.Command).
type ControlCommand = control.Command

// PauseState answers QueryPauseState (control.PauseState).
type PauseState = control.PauseState

// rowLevelPauseVersion gates, via workflow.GetVersion, honouring a pause
// between rows rather than only between ingest batches. Histories recorded
// before it replay the batch-boundary behaviour.
const (
	rowLevelPauseChange  = "row-level-pause"
	rowLevelPauseVersion = 1
)

// rowInputRevisionsVersion gates, via workflow.GetVersion, retrying a row
// from a stored input revision (UX-04): selecting the revision, labelling
// outcomes with it, settling the retry request and using the request's
// decision generation. The change adds no commands besides the marker.
const (
	rowInputRevisionsChange  = "row-input-revisions"
	rowInputRevisionsVersion = 1
)

// MigrationWorkflowInput is the single input shape for the top-level workflow.
// `RetryRow` is set when the workflow is just a single-row retry harness.
type MigrationWorkflowInput struct {
	OrgID               int64          `json:"orgId"`
	JobID               int64          `json:"jobId"`
	RuleTemplateID      int64          `json:"ruleTemplateId"`
	RuleTemplateVersion int32          `json:"ruleTemplateVersion"`
	SourceRef           map[string]any `json:"sourceRef"`
	ScheduleID          int64          `json:"scheduleId,omitempty"`
	ScheduledTime       time.Time      `json:"scheduledTime,omitempty"`
	RetryRow            *RetryRowRef   `json:"retryRow,omitempty"`
	Shards              int            `json:"shards,omitempty"`
	// Checkpoint is set by continue-as-new; nil starts at the first row.
	Checkpoint *Checkpoint `json:"checkpoint,omitempty"`
}

type RetryRowRef struct {
	JobID    int64 `json:"jobId"`
	RowIndex int64 `json:"rowIndex"`
	// FromStart forces the whole chain to re-run even when earlier steps
	// succeeded previously. Default (false) resumes at the first failed step
	// so non-idempotent creates are not repeated.
	FromStart bool `json:"fromStart,omitempty"`
	// ConfirmNotApplied records that an operator checked the destination and
	// found no effect from an unresolved operation, so it may be sent again.
	ConfirmNotApplied bool `json:"confirmNotApplied,omitempty"`

	// The fields below are set only by a test-execution correction (UX-04).
	// Older inputs leave them empty and retry exactly as before.

	// InputRevision re-runs the row from this stored input revision.
	InputRevision *int `json:"inputRevision,omitempty"`
	// ReuseSteps names the previously succeeded steps the API found
	// compatible with the edited input. On a resume only these are skipped;
	// any other step is rendered and sent again, where the operation ledger
	// replays an unchanged payload and refuses a changed one.
	ReuseSteps []string `json:"reuseSteps,omitempty"`
	// RetryID is the job_row_retries request this run answers.
	RetryID int64 `json:"retryId,omitempty"`
	// Generation names the operator decision. A repeated submission of the
	// same request starts a run with the same generation, so the ledger
	// spends its resend/confirm permission once (ADR 0003 amendment).
	Generation string `json:"generation,omitempty"`
}

// Result summarises the workflow outcome.
//
// Processed/Failed/Unresolved are this run's counters and are informational.
// Status and Reason are the verdict FinalizeJob persisted on the job
// (lifecycle.Verdict); they are the authority a parent workflow consults.
// Status is empty only when this run did not record a verdict (legacy
// history path, or a FinalizeJob worker predating verdicts); a parent must
// then treat the outcome as not established rather than infer success.
type MigrationWorkflowResult struct {
	Processed int64 `json:"processed"`
	Failed    int64 `json:"failed"`
	// Unresolved rows stopped at an operation whose effect is unknown.
	Unresolved int64 `json:"unresolved,omitempty"`
	// Blocked rows wait for a parent record; Skipped rows were already
	// migrated under identity onDuplicate first_wins (ADR 0009).
	Blocked   int64 `json:"blocked,omitempty"`
	Skipped   int64 `json:"skipped,omitempty"`
	Cancelled bool  `json:"cancelled"`
	// Status is the persisted terminal job status: succeeded, failed or
	// cancelled. See lifecycle.TerminalStatus.
	Status string `json:"status,omitempty"`
	// Reason says why Status was reached, in operator-facing words.
	Reason string `json:"reason,omitempty"`
}

// MigrationWorkflow is the entrypoint workflow for a migration job. It loads
// the rule template, ingests rows in batches (continue-as-new every N batches
// to keep history bounded), applies preprocessing (Python sandbox tier),
// renders + executes every step of the template chain per row, and writes
// row/step outcomes back to Postgres.
func MigrationWorkflow(ctx workflow.Context, in MigrationWorkflowInput) (*MigrationWorkflowResult, error) {
	log := workflow.GetLogger(ctx)
	log.Info("MigrationWorkflow start", "jobId", in.JobID, "orgId", in.OrgID)

	ao := defaultActivityOptions(nil)
	ctx = workflow.WithActivityOptions(ctx, ao)
	if in.RetryRow != nil {
		if err := requireLicensed(ctx); err != nil {
			return nil, err
		}
		return runSingleRowRetry(ctx, in)
	}

	result, err := runMigration(ctx, in)
	var continued *workflow.ContinueAsNewError
	if errors.As(err, &continued) {
		return nil, err
	}
	verdict, finishErr := finishJob(ctx, in.JobID, err)
	if result == nil && (verdict != nil || finishErr == nil) {
		result = &MigrationWorkflowResult{}
	}
	applyVerdict(result, verdict)
	if finishErr == nil {
		log.Info("MigrationWorkflow done", "processed", result.Processed, "failed", result.Failed,
			"unresolved", result.Unresolved, "status", result.Status, "reason", result.Reason)
	}
	return result, finishErr
}

// runMigration does the work of one run. It returns a ContinueAsNewError to
// hand over, or the error that stopped the job; MigrationWorkflow records the
// outcome either way.
func runMigration(ctx workflow.Context, in MigrationWorkflowInput) (*MigrationWorkflowResult, error) {
	log := workflow.GetLogger(ctx)
	if err := requireLicensed(ctx); err != nil {
		return nil, err
	}
	// Intake admission (BL-007): wait for a running-job slot, highest
	// priority band first. Work already running is never preempted.
	if err := awaitAdmission(ctx, in); err != nil {
		return nil, err
	}

	var tplOut activities.LoadTemplateOutput
	if err := workflow.ExecuteActivity(ctx, "LoadTemplate", activities.LoadTemplateInput{
		OrgID: in.OrgID, RuleTemplateID: in.RuleTemplateID, TemplateVersion: in.RuleTemplateVersion,
	}).Get(ctx, &tplOut); err != nil {
		return nil, fmt.Errorf("load template: %w", err)
	}
	// Honor template.retry for subsequent activities (CallEndpoint, Persist*, …).
	ctx = workflow.WithActivityOptions(ctx, defaultActivityOptions(tplOut.Template.Retry))
	// Business-key identity and $lookup parents (ADR 0009).
	rel, err := relationsFor(ctx, tplOut.Template)
	if err != nil {
		return nil, err
	}

	paused := false
	pauseState := PauseState{}
	pauseCh := workflow.GetSignalChannel(ctx, SignalPause)
	resumeCh := workflow.GetSignalChannel(ctx, SignalResume)
	if err := workflow.SetQueryHandler(ctx, QueryPauseState, func() (PauseState, error) {
		return pauseState, nil
	}); err != nil {
		return nil, fmt.Errorf("register pause query: %w", err)
	}

	// onPause stops work already handed out (row chunks); nil otherwise.
	var onPause func()

	// Background goroutine listening for pause/resume.
	workflow.Go(ctx, func(gCtx workflow.Context) {
		for gCtx.Err() == nil {
			sel := workflow.NewSelector(gCtx)
			sel.AddReceive(pauseCh, func(c workflow.ReceiveChannel, _ bool) {
				var cmd ControlCommand
				c.Receive(gCtx, &cmd)
				paused = true
				pauseState = PauseState{Paused: true, LastCommandID: cmd.CommandID}
				log.Info("workflow paused", "commandId", cmd.CommandID)
				if onPause != nil {
					onPause()
				}
			})
			sel.AddReceive(resumeCh, func(c workflow.ReceiveChannel, _ bool) {
				var cmd ControlCommand
				c.Receive(gCtx, &cmd)
				paused = false
				pauseState = PauseState{Paused: false, LastCommandID: cmd.CommandID}
				log.Info("workflow resumed", "commandId", cmd.CommandID)
			})
			sel.Select(gCtx)
		}
	})
	// waitWhilePaused blocks between units of work while paused and marks the
	// pause acknowledged: from here no new row is dispatched until a resume.
	waitWhilePaused := func() error {
		for paused {
			if !pauseState.Acknowledged {
				pauseState.Acknowledged = true
			}
			if err := workflow.Sleep(ctx, 2*time.Second); err != nil {
				return err
			}
		}
		return nil
	}

	cp, err := startingCheckpoint(in)
	if err != nil {
		return nil, err
	}
	result := &MigrationWorkflowResult{Processed: cp.Processed, Failed: cp.Failed, Unresolved: cp.Unresolved,
		Blocked: cp.Blocked, Skipped: cp.Skipped}
	// Batch size adapts to the template's history cost: a 10-step chain
	// schedules ~21 activities per row, so a fixed 500-row batch could add
	// tens of thousands of events before the first continuation check
	// (principal review F4). The first batch is sized from the step count;
	// later batches from the measured cost of the previous one.
	batchSize := initialBatchSize(len(tplOut.Template.ExecutionSteps()))
	batchIdx := 0
	pendingPolls := 0
	checkpointed := workflow.GetVersion(ctx, checkpointedIngestChange, workflow.DefaultVersion,
		checkpointedIngestVersion) >= checkpointedIngestVersion
	rowLevelPause := workflow.GetVersion(ctx, rowLevelPauseChange, workflow.DefaultVersion,
		rowLevelPauseVersion) >= rowLevelPauseVersion
	info := workflow.GetInfo(ctx)
	source := extractConnector(in.SourceRef)
	applyFileOptions(&source, tplOut.Template.Source)
	// Consulted only for templates that declare independent rows.
	parallelRows := rowParallelism(ctx, tplOut.Template)
	// Row chunks (DEF-012): consulted only when the deployment enables them.
	var chunks *chunkRunner
	if plan := rowChunkPlan(ctx, tplOut, checkpointed); plan != nil {
		chunks = newChunkRunner(ctx, in.JobID, tplOut.Template, *plan, result, cp.Chunks,
			func() bool { return paused }, func() { pauseState.Acknowledged = true })
		onPause = chunks.stopDispatch
	} else if workflow.GetVersion(ctx, executionProgressChange, workflow.DefaultVersion, executionProgressVersion) >= executionProgressVersion {
		// Say how the job runs before its first batch finishes (DEF-008).
		var batches int64
		if cp.Chunks != nil {
			batches = cp.Chunks.Done
		}
		_ = workflow.ExecuteActivity(ctx, "PublishProgress", activities.PublishProgressInput{
			JobID: in.JobID, Processed: result.Processed, Failed: result.Failed + result.Unresolved,
			LastRow: cp.NextRowIndex, SkipRecount: true,
			Execution: workflowExecution(tplOut.Template, parallelRows, batches, 0, cp.NextRowIndex, false),
		}).Get(ctx, nil)
	}
	// fail stops the run; chunks in flight finish their rows first.
	fail := func(err error) (*MigrationWorkflowResult, error) {
		if chunks != nil {
			return result, chunks.abort(err)
		}
		return result, err
	}

	for {
		// Cooperative pause: spin with a short sleep while paused.
		if chunks != nil {
			if err := chunks.pauseGate(); err != nil {
				return fail(err)
			}
		} else if err := waitWhilePaused(); err != nil {
			return result, err
		}
		startEvents, startBytes := info.GetCurrentHistoryLength(), info.GetCurrentHistorySize()
		rowsThisBatch := 0
		continueAsNew := func() error {
			if !checkpointed {
				return nil
			}
			events, bytes := info.GetCurrentHistoryLength(), info.GetCurrentHistorySize()
			plan := planNextBatch(batchPlanInput{
				Events: events, Bytes: bytes,
				LastEvents: events - startEvents, LastBytes: bytes - startBytes,
				LastRows: rowsThisBatch, Suggested: info.GetContinueAsNewSuggested(),
			})
			if plan.ContinueAsNew {
				if chunks != nil {
					// Hand over only settled rows: every chunk dispatched by
					// this run finishes before the checkpoint moves on.
					if err := chunks.drain(); err != nil {
						return chunks.abort(err)
					}
					cp.Processed, cp.Failed, cp.Unresolved = result.Processed, result.Failed, result.Unresolved
					cp.Blocked, cp.Skipped = result.Blocked, result.Skipped
					cp.Chunks = chunks.checkpoint()
				}
				return continueMigrationAsNew(ctx, in, cp, tplOut.Version)
			}
			batchSize = plan.BatchSize
			return nil
		}

		offsetRaw, err := json.Marshal(cp.Offset)
		if err != nil {
			return result, err
		}
		var ingest activities.IngestOutput
		err = workflow.ExecuteActivity(ctx, "Ingest", activities.IngestInput{
			JobID:                 in.JobID,
			OrgID:                 in.OrgID,
			ConnectorKind:         source.Kind,
			ConnectorConfig:       source.Config,
			SourceID:              source.SourceID,
			ConnectorID:           source.ConnectorID,
			Offset:                offsetRaw,
			BatchSize:             batchSize,
			ExpectedSourceVersion: cp.SourceVersion,
		}).Get(ctx, &ingest)
		if err != nil {
			return fail(fmt.Errorf("ingest: %w", err))
		}

		if ingest.Pending {
			pendingPolls++
			cp.Offset = ingest.NewOffset
			if err := workflow.Sleep(ctx, pendingBackoff(pendingPolls)); err != nil {
				return fail(err)
			}
			if err := continueAsNew(); err != nil {
				return nil, err
			}
			continue
		}
		pendingPolls = 0
		if checkpointed {
			if err := checkRowContinuity(cp.NextRowIndex, ingest.Rows, ingest.NewOffset, ingest.Done); err != nil {
				return fail(err)
			}
		}

		rows, err := preprocessRows(ctx, tplOut.Template, ingest.Rows)
		if err != nil {
			return fail(fmt.Errorf("preprocess: %w", err))
		}
		rowsThisBatch = len(rows)
		// Rows kept in the workflow read their parents in one batch; chunks
		// read theirs inside the chunk activity.
		base := rowRun{rel: rel}
		if chunks == nil && rel.usesLookups() {
			if base.lookups, err = rel.resolveBatch(ctx, in.JobID, tplOut.Template, rows); err != nil {
				return result, err
			}
		}

		if chunks != nil {
			// The rows run in a chunk activity on any worker; the next
			// batch is read while it runs.
			if ingest.Done {
				chunks.ingestDone = true
			}
			if err := chunks.dispatch(rows); err != nil {
				return fail(err)
			}
		} else if parallelRows > 1 {
			// The pause gate runs before every row is dispatched; rows
			// already in flight finish.
			if err := processIndependentRows(ctx, in.JobID, tplOut.Template, rows, parallelRows, result,
				waitWhilePaused, base); err != nil {
				return result, err
			}
		} else {
			for _, row := range rows {
				if rowLevelPause {
					if err := waitWhilePaused(); err != nil {
						return result, err
					}
				}
				if err := processOneRow(ctx, in.JobID, tplOut.Template, row, base, result); err != nil {
					return result, err
				}
			}
		}

		cp.Offset, cp.NextRowIndex = ingest.NewOffset, ingest.NewOffset.Items
		cp.Processed, cp.Failed, cp.Unresolved = result.Processed, result.Failed, result.Unresolved
		cp.Blocked, cp.Skipped = result.Blocked, result.Skipped
		if cp.SourceVersion == "" {
			cp.SourceVersion = ingest.SourceVersion
		}

		batchIdx++
		if chunks == nil {
			// Publish aggregate progress once per batch.
			batches := batchesSoFar(&cp)
			_ = workflow.ExecuteActivity(ctx, "PublishProgress", activities.PublishProgressInput{
				JobID: in.JobID, Processed: result.Processed, Failed: result.Failed + result.Unresolved,
				Pending: 0, LastRow: cp.NextRowIndex,
				Execution: workflowExecution(tplOut.Template, parallelRows, batches, len(rows), cp.NextRowIndex, ingest.Done),
			}).Get(ctx, nil)
		}

		if ingest.Done {
			break
		}
		if checkpointed {
			if err := continueAsNew(); err != nil {
				return nil, err
			}
		} else if batchIdx%100 == 0 {
			return nil, continueMigrationAsNew(ctx, in, cp, tplOut.Version)
		}
	}

	if chunks != nil {
		if err := chunks.drain(); err != nil {
			return fail(err)
		}
		chunks.finish()
	}
	// Rows blocked on a parent that has been confirmed since are retried
	// once more before the job's verdict (ADR 0009).
	if err := sweepBlockedRows(ctx, in.JobID, tplOut.Template, rel, result); err != nil {
		return result, err
	}
	return result, nil
}

// batchesSoFar counts, across runs, the batches a run that keeps rows in
// the workflow has processed (reported as chunks, DEF-008).
func batchesSoFar(cp *Checkpoint) int64 {
	if cp.Chunks == nil {
		cp.Chunks = &ChunkCheckpoint{}
	}
	cp.Chunks.Created++
	cp.Chunks.Done++
	cp.Chunks.RowsDispatched = cp.NextRowIndex
	return cp.Chunks.Done
}

// workflowExecution is totals_json.execution for a run whose rows are
// processed by the workflow itself.
func workflowExecution(tpl template.RuleTemplate, parallel int, batches int64, lastRows int, rowsRead int64, done bool) *activities.ExecutionProgress {
	rows := template.RowsSequential
	if tpl.RowParallelism() > 1 {
		rows = template.RowsIndependent
	}
	active := int64(1)
	if done {
		active = 0
	}
	return &activities.ExecutionProgress{
		Rows: rows, MaxParallelRows: parallel, Mode: activities.ExecutionWorkflow, MaxActiveChunks: 1,
		Chunks:     activities.ChunkProgress{Created: batches, Done: batches, Active: active, Rows: lastRows, RowsDispatched: rowsRead},
		IngestDone: done,
	}
}

// continueMigrationAsNew hands the checkpoint to a fresh run. The template
// version is pinned so a run started on "latest" keeps the same rules.
func continueMigrationAsNew(ctx workflow.Context, in MigrationWorkflowInput, cp Checkpoint, templateVersion int32) error {
	next := in
	next.Checkpoint = &cp
	next.SourceRef = make(map[string]any, len(in.SourceRef))
	for k, v := range in.SourceRef {
		if k != legacyOffsetKey {
			next.SourceRef[k] = v
		}
	}
	if next.RuleTemplateVersion == 0 && templateVersion > 0 {
		next.RuleTemplateVersion = templateVersion
	}
	return workflow.NewContinueAsNewError(ctx, MigrationWorkflow, next)
}

// preprocessRows runs the template's preprocess steps on the Python sandbox
// tier (task queue "transforms"). Rows pass through untouched when the
// template has no preprocess steps.
func preprocessRows(ctx workflow.Context, tpl template.RuleTemplate, rows []connectors.Row) ([]connectors.Row, error) {
	if len(tpl.Preprocess) == 0 || len(rows) == 0 {
		return rows, nil
	}
	data := make([]map[string]any, len(rows))
	for i, r := range rows {
		data[i] = r.Data
	}
	pyCtx := workflow.WithTaskQueue(ctx, TaskQueueTransforms)
	var out []map[string]any
	if err := workflow.ExecuteActivity(pyCtx, "preprocess_batch", map[string]any{
		"rows":  data,
		"steps": tpl.Preprocess,
	}).Get(ctx, &out); err != nil {
		return nil, err
	}
	if len(out) != len(rows) {
		return nil, fmt.Errorf("preprocess returned %d rows for %d inputs", len(out), len(rows))
	}
	result := make([]connectors.Row, len(rows))
	for i, r := range rows {
		result[i] = connectors.Row{Index: r.Index, Data: out[i]}
	}
	return result, nil
}

// stepOutcome captures what happened to one step for row-level reporting.
type stepOutcome struct {
	failed bool
	// unresolved: the step may have been applied; the chain stops (ADR 0003).
	unresolved bool
	// blocked: a $lookup parent is not available; skipped: the record was
	// already migrated (first_wins). Nothing was sent either way.
	blocked  bool
	skipped  bool
	err      string
	payload  map[string]any
	response json.RawMessage
}

// rowRun says how a row is (re-)processed.
//
// resume, when non-nil, maps step names to persisted responses of previously
// succeeded steps: those steps are skipped and their responses seeded into the
// render context so `$fromResponse` bindings still resolve. This is how a
// retry avoids re-firing non-idempotent earlier calls. resend re-applies
// operations that already succeeded (a from-start retry); confirmNotApplied
// lets an unresolved operation be sent.
type rowRun struct {
	resume            map[string]json.RawMessage
	resend            bool
	confirmNotApplied bool
	// generation identifies the operator decision behind resend /
	// confirmNotApplied: the retry workflow's first run id, stable across
	// continue-as-new and activity redelivery (principal review F1).
	generation string
	// inputRevision is the input revision row data came from (nil: as read).
	inputRevision *int
	// rowRetryID is the row retry request this processing settles, if any.
	rowRetryID int64
	// rel carries the template's identity and $lookup state (nil: none);
	// lookups is the batch of parent references read for the row's ingest
	// batch (nil: the row reads its own).
	rel     *rowRelations
	lookups map[template.LookupRef]template.LookupValue
}

// processOneRow executes the template's step chain for one row.
func processOneRow(
	ctx workflow.Context,
	jobID int64,
	tpl template.RuleTemplate,
	row connectors.Row,
	run rowRun,
	result *MigrationWorkflowResult,
) error {
	steps := tpl.ExecutionSteps()
	multiStep := len(steps) > 1
	rctx := template.NewContext(row.Data)
	attemptID := fmt.Sprintf("%s:%d", workflow.GetInfo(ctx).WorkflowExecution.RunID, row.Index)
	identity := run.rel.identityFor(row.Data)
	if run.rel.usesLookups() {
		values, err := run.rel.forRow(ctx, jobID, tpl, row.Data, run.lookups)
		if err != nil {
			return err
		}
		rctx.SetLookups(values)
	}

	var last stepOutcome
	anyFailed, unresolved, blocked, skipped := false, false, false, false
	for i, step := range steps {
		if run.resume != nil {
			if resp, ok := run.resume[step.Name]; ok {
				rctx.AddResponseJSON(step.Name, resp)
				continue
			}
		}
		var stepIdentity *activities.RowIdentity
		if run.rel.isIdentityStep(i) {
			stepIdentity = identity
		}
		var err error
		last, err = executeStep(ctx, jobID, row, i, step, multiStep, rctx, run, attemptID, stepIdentity)
		if err != nil {
			return err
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

	status := "succeeded"
	switch {
	case unresolved:
		status = "unresolved"
		result.Unresolved++
	case blocked:
		status = "blocked"
		result.Blocked++
	case anyFailed:
		status = "failed"
		result.Failed++
	case skipped:
		status = "skipped"
		result.Skipped++
	default:
		result.Processed++
	}

	persistIn := activities.PersistOutcomeInput{
		JobID: jobID, RowIndex: row.Index, Status: status,
		IdempotencyKey: activities.ComputeIdempotencyKey(jobID, row.Index, "row", row.Data),
		AttemptID:      attemptID,
		Row:            row.Data,
		Payload:        last.payload,
		Response:       last.response,
		LastError:      last.err,
		InputRevision:  run.inputRevision,
		RowRetryID:     run.rowRetryID,
		Identity:       identity,
		Links:          template.SortLinks(rctx.Used),
	}
	if err := workflow.ExecuteActivity(ctx, "PersistOutcome", persistIn).Get(ctx, nil); err != nil {
		return fmt.Errorf("persist row %d outcome: %w", row.Index, err)
	}
	return nil
}

// executeStep renders and fires one HTTP call of the chain, persisting the
// step outcome when the template is multi-step. A returned error means the
// outcome could not be recorded; the row must not continue.
func executeStep(
	ctx workflow.Context,
	jobID int64,
	row connectors.Row,
	stepIndex int,
	step template.Step,
	multiStep bool,
	rctx *template.Context,
	run rowRun,
	rowAttemptID string,
	identity *activities.RowIdentity,
) (stepOutcome, error) {
	out := stepOutcome{}
	persistStep := func(status, requestURL string, payload map[string]any, respStatus int, respBody json.RawMessage, msg string) error {
		if !multiStep {
			return nil
		}
		err := workflow.ExecuteActivity(ctx, "PersistStepOutcome", activities.PersistStepOutcomeInput{
			JobID: jobID, RowIndex: row.Index, StepIndex: stepIndex, StepName: step.Name,
			Status: status, RequestURL: requestURL, Request: payload,
			ResponseStatus: respStatus, Response: respBody, LastError: msg,
			AttemptID:     fmt.Sprintf("%s:%d", rowAttemptID, stepIndex),
			InputRevision: run.inputRevision,
		}).Get(ctx, nil)
		if err != nil {
			return fmt.Errorf("persist step %q outcome for row %d: %w", step.Name, row.Index, err)
		}
		return nil
	}
	stop := func(status, msg, requestURL string, payload map[string]any, respStatus int, respBody json.RawMessage) (stepOutcome, error) {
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

	// $crypto values render as slots (BL-005): the request carries markers,
	// CallEndpoint computes the results, and what is recorded here shows
	// placeholders. Nothing below ever holds a key or a decrypted value.
	rctx.TakeCrypto()
	payload, err := renderStepPayload(ctx, jobID, step, rctx)
	if err != nil {
		rctx.TakeCrypto()
		// Render failures are deterministic for the row: no retry budget
		// spent. A $lookup parent that is not available blocks the row.
		return stop(renderStatus(err), err.Error(), "", nil, 0, nil)
	}
	if err := rctx.SealCrypto(payload); err != nil {
		return stop("failed", err.Error(), "", template.DisplayPayload(payload, rctx.TakeCrypto()), 0, nil)
	}

	rendered, err := template.RenderDestination(step.Destination, rctx)
	if err != nil {
		return stop(renderStatus(err), err.Error(), "", template.DisplayPayload(payload, rctx.TakeCrypto()), 0, nil)
	}
	slots := rctx.TakeCrypto()
	recorded := template.DisplayPayload(payload, slots)
	recordedURL := template.DisplayString(rendered.URL, slots)
	if err := template.CheckCryptoMarkers(payload, rendered.URL, rendered.Headers, slots); err != nil {
		return stop("failed", err.Error(), recordedURL, recorded, 0, nil)
	}

	in := activities.CallEndpointInput{
		JobID:             jobID,
		RowIndex:          row.Index,
		StepIndex:         stepIndex,
		StepName:          step.Name,
		Method:            step.Destination.Method,
		URL:               rendered.URL,
		Headers:           rendered.Headers,
		Payload:           payload,
		HasBody:           step.PayloadTemplate() != nil,
		IdempotencyKey:    activities.ComputeIdempotencyKey(jobID, row.Index, step.Name, payload),
		IdempotencyHeader: step.Destination.IdempotencyHeader,
		DeliveryMode:      step.Destination.EffectiveDeliveryMode(),
		Resend:            run.resend,
		ConfirmNotApplied: run.confirmNotApplied,
		Identity:          identity,
		Crypto:            slots,
	}
	if run.resend || run.confirmNotApplied {
		in.DecisionGeneration = run.generation
	}
	if d := step.Destination.Delivery; d != nil {
		in.RetentionHours = d.RetentionHours()
		if d.Lookup != nil {
			lookup, err := template.RenderLookup(*d.Lookup, rctx)
			if err != nil {
				return stop(renderStatus(err), "delivery.lookup: "+err.Error(), recordedURL, recorded, 0, nil)
			}
			in.Lookup = &activities.RenderedLookup{
				Method: d.Lookup.Method, URL: lookup.URL, Headers: lookup.Headers, FoundPath: d.Lookup.FoundPath,
			}
		}
	}
	if a := step.Destination.Auth; a != nil {
		// Replay-safe without a version gate: only the activity input gains
		// fields, and only for oauth2_client templates (refused on save
		// before this change, so no history carries one).
		in.Auth = activities.AuthFromTemplate(a)
	}
	in.Quota = quotaRef(step.Destination.Quota)

	var call activities.CallEndpointOutput
	callErr := workflow.ExecuteActivity(ctx, "CallEndpoint", in).Get(ctx, &call)
	if callErr != nil {
		msg := call.Error
		if msg == "" {
			msg = callErr.Error()
		}
		if effectMayExist(callErr) {
			return stop("unresolved", msg, recordedURL, recorded, call.Status, call.Body)
		}
		return stop("failed", msg, recordedURL, recorded, call.Status, call.Body)
	}
	switch {
	case call.Outcome == activities.CallUnresolved:
		return stop("unresolved", call.Error, recordedURL, recorded, call.Status, call.Body)
	case call.Outcome == activities.CallSkipped:
		return stop("skipped", call.Error, recordedURL, recorded, 0, nil)
	case !call.Succeeded:
		msg := call.Error
		if msg == "" {
			msg = fmt.Sprintf("status %d", call.Status)
		}
		return stop("failed", msg, recordedURL, recorded, call.Status, call.Body)
	}

	if err := persistStep("succeeded", recordedURL, recorded, call.Status, call.Body, ""); err != nil {
		return out, err
	}
	rctx.AddResponse(step.Name, []byte(call.Body))
	out.payload = recorded
	out.response = call.Body
	if call.KeyConflict != "" {
		// The record exists, but duplicates another row's record under the
		// identity's duplicate policy: the row fails (ADR 0009).
		out.failed = true
		out.err = call.KeyConflict
		if multiStep {
			out.err = fmt.Sprintf("step %q: %s", step.Name, call.KeyConflict)
		}
	}
	return out, nil
}

// renderStatus is "blocked" for a $lookup whose parent record is not
// available, "failed" for every other render error.
func renderStatus(err error) string {
	if template.IsBlocked(err) {
		return "blocked"
	}
	return "failed"
}

// effectMayExist reports whether a failed CallEndpoint may still have been
// applied by the destination: its last attempt saw an unknown outcome, could
// not take the operation's lease, or timed out while possibly sending.
func effectMayExist(err error) bool {
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) {
		switch appErr.Type() {
		case activities.ErrTypeOutcomeUnknown, activities.ErrTypeOperationBusy:
			return true
		}
		return false
	}
	var timeoutErr *temporal.TimeoutError
	return errors.As(err, &timeoutErr)
}

// renderStepPayload renders a step's payload template: $from/$fromResponse/
// $literal resolve in Go; any remaining $py expressions and $steps field
// pipelines are evaluated on the Python sandbox tier with the row in scope.
func renderStepPayload(ctx workflow.Context, jobID int64, step template.Step, rctx *template.Context) (map[string]any, error) {
	tplPayload := step.PayloadTemplate()
	if tplPayload == nil {
		return map[string]any{}, nil
	}
	enableFieldSteps(ctx, tplPayload, rctx)
	partial, err := template.RenderPayload(tplPayload, rctx)
	if err != nil {
		return nil, err
	}
	if !needsPythonTier(partial, rctx.FieldSteps) {
		return partial, nil
	}
	pyCtx := workflow.WithTaskQueue(ctx, TaskQueueTransforms)
	input := map[string]any{
		"rows":    []map[string]any{rctx.Row},
		"payload": partial,
	}
	if rctx.FieldSteps {
		// Library steps load their module through the job's organization.
		input["jobId"] = jobID
	}
	var out []map[string]any
	if err := workflow.ExecuteActivity(pyCtx, "render_payload_batch", input).Get(ctx, &out); err != nil {
		return nil, fmt.Errorf("python payload eval: %w", err)
	}
	if len(out) != 1 {
		return nil, fmt.Errorf("python payload eval returned %d results", len(out))
	}
	return out[0], nil
}

// enableFieldSteps turns on $steps rendering for a mapping that uses field
// pipelines. Workflows recorded before pipelines existed replay without the
// version marker and keep rendering a pipeline as its plain input.
func enableFieldSteps(ctx workflow.Context, payload map[string]any, rctx *template.Context) {
	if rctx.FieldSteps || !template.HasFieldSteps(payload) {
		return
	}
	if workflow.GetVersion(ctx, fieldStepsChange, workflow.DefaultVersion, fieldStepsVersion) >= fieldStepsVersion {
		rctx.FieldSteps = true
	}
}

// needsPythonTier reports whether a rendered payload still holds $py
// expressions or (with field pipelines on) $steps nodes.
func needsPythonTier(v any, fieldSteps bool) bool {
	if containsPy(v) {
		return true
	}
	return fieldSteps && template.HasFieldSteps(v)
}

func containsPy(v any) bool {
	switch x := v.(type) {
	case map[string]any:
		if _, ok := x["$py"]; ok {
			return true
		}
		for _, vv := range x {
			if containsPy(vv) {
				return true
			}
		}
	case []any:
		for _, vv := range x {
			if containsPy(vv) {
				return true
			}
		}
	}
	return false
}

// runSingleRowRetry re-processes exactly one row using its persisted state:
// the preprocessed row data saved on job_rows plus (unless FromStart) the
// responses of previously-succeeded steps so the chain resumes at the first
// failed step.
func runSingleRowRetry(ctx workflow.Context, in MigrationWorkflowInput) (*MigrationWorkflowResult, error) {
	if in.RetryRow == nil {
		return nil, errors.New("retry row spec missing")
	}
	var tplOut activities.LoadTemplateOutput
	if err := workflow.ExecuteActivity(ctx, "LoadTemplate", activities.LoadTemplateInput{
		OrgID: in.OrgID, RuleTemplateID: in.RuleTemplateID, TemplateVersion: in.RuleTemplateVersion,
	}).Get(ctx, &tplOut); err != nil {
		return nil, err
	}
	ctx = workflow.WithActivityOptions(ctx, defaultActivityOptions(tplOut.Template.Retry))
	rel, err := relationsFor(ctx, tplOut.Template)
	if err != nil {
		return nil, err
	}

	result := &MigrationWorkflowResult{}
	r := in.RetryRow
	if err := retryPersistedRow(ctx, r.JobID, tplOut.Template, rowRetry{
		rowIndex: r.RowIndex, fromStart: r.FromStart, confirmNotApplied: r.ConfirmNotApplied,
		inputRevision: r.InputRevision, reuseSteps: r.ReuseSteps, retryID: r.RetryID, generation: r.Generation,
	}, rel, result); err != nil {
		return result, err
	}
	_ = workflow.ExecuteActivity(ctx, "PublishProgress", activities.PublishProgressInput{
		JobID: in.RetryRow.JobID, Processed: result.Processed, Failed: result.Failed + result.Unresolved,
	}).Get(ctx, nil)
	verdict, err := finishJob(ctx, in.RetryRow.JobID, nil)
	applyVerdict(result, verdict)
	return result, err
}

// RetryFailedRowsInput drives RetryFailedRowsWorkflow.
type RetryFailedRowsInput struct {
	OrgID               int64 `json:"orgId"`
	JobID               int64 `json:"jobId"`
	RuleTemplateID      int64 `json:"ruleTemplateId"`
	RuleTemplateVersion int32 `json:"ruleTemplateVersion"`
	// After is the exclusive row_index cursor carried across continue-as-new.
	// nil means "start before the first row"; row indexes are zero-based, so a
	// zero value cannot double as the initial cursor.
	After     *int64 `json:"after,omitempty"`
	FromStart bool   `json:"fromStart,omitempty"`
}

// RetryFailedRowsWorkflow re-processes every currently-failed row of a job
// using persisted row state (resume-at-failed-step semantics, same as a
// single-row retry). Pages through failed rows and continue-as-news every few
// thousand to keep history bounded.
func RetryFailedRowsWorkflow(ctx workflow.Context, in RetryFailedRowsInput) (*MigrationWorkflowResult, error) {
	ctx = workflow.WithActivityOptions(ctx, defaultActivityOptions(nil))
	if err := requireLicensed(ctx); err != nil {
		return nil, err
	}
	ao := defaultActivityOptions(nil)
	ctx = workflow.WithActivityOptions(ctx, ao)

	var tplOut activities.LoadTemplateOutput
	if err := workflow.ExecuteActivity(ctx, "LoadTemplate", activities.LoadTemplateInput{
		OrgID: in.OrgID, RuleTemplateID: in.RuleTemplateID, TemplateVersion: in.RuleTemplateVersion,
	}).Get(ctx, &tplOut); err != nil {
		return nil, fmt.Errorf("load template: %w", err)
	}
	ctx = workflow.WithActivityOptions(ctx, defaultActivityOptions(tplOut.Template.Retry))
	rel, err := relationsFor(ctx, tplOut.Template)
	if err != nil {
		return nil, err
	}

	result := &MigrationWorkflowResult{}
	const rowsPerRun = 2000
	processedThisRun := 0
	// Send an explicit -1 rather than omitting the cursor: activity workers
	// built before MP-09 decode a missing cursor as 0 and would skip row zero.
	cursor := in.After
	if cursor == nil {
		start := int64(-1)
		cursor = &start
	}

	for {
		var page activities.ListFailedRowsOutput
		if err := workflow.ExecuteActivity(ctx, "ListFailedRows", activities.ListFailedRowsInput{
			JobID: in.JobID, After: cursor, Limit: 200,
		}).Get(ctx, &page); err != nil {
			return result, fmt.Errorf("list failed rows: %w", err)
		}
		if len(page.RowIndexes) == 0 {
			break
		}
		for _, rowIndex := range page.RowIndexes {
			cursor = &rowIndex
			if err := retryPersistedRow(ctx, in.JobID, tplOut.Template, rowRetry{rowIndex: rowIndex, fromStart: in.FromStart}, rel, result); err != nil {
				return result, err
			}
			processedThisRun++
		}
		_ = workflow.ExecuteActivity(ctx, "PublishProgress", activities.PublishProgressInput{
			JobID: in.JobID, Processed: result.Processed, Failed: result.Failed + result.Unresolved,
		}).Get(ctx, nil)

		if page.Done {
			break
		}
		if processedThisRun >= rowsPerRun {
			next := in
			next.After = cursor
			return nil, workflow.NewContinueAsNewError(ctx, RetryFailedRowsWorkflow, next)
		}
	}
	verdict, err := finishJob(ctx, in.JobID, nil)
	applyVerdict(result, verdict)
	return result, err
}

// rowRetry says how one row is retried.
type rowRetry struct {
	rowIndex          int64
	fromStart         bool
	confirmNotApplied bool
	// inputRevision, reuseSteps, retryID and generation come from a
	// test-execution correction (RetryRowRef); zero values keep the
	// pre-UX-04 behaviour.
	inputRevision *int
	reuseSteps    []string
	retryID       int64
	generation    string
}

// retryPersistedRow re-runs one row from its persisted state (shared by the
// single-row retry and the retry-all-failed fan-out).
func retryPersistedRow(
	ctx workflow.Context,
	jobID int64,
	tpl template.RuleTemplate,
	req rowRetry,
	rel *rowRelations,
	result *MigrationWorkflowResult,
) error {
	// Histories recorded before input revisions replay the original retry:
	// no revision selection, labelling, request settlement or request
	// generation (the inputs that carry them cannot exist there either).
	revisions := workflow.GetVersion(ctx, rowInputRevisionsChange, workflow.DefaultVersion, rowInputRevisionsVersion)
	if revisions == workflow.DefaultVersion {
		req = rowRetry{rowIndex: req.rowIndex, fromStart: req.fromStart, confirmNotApplied: req.confirmNotApplied}
	}
	var state activities.LoadRowStateOutput
	if err := workflow.ExecuteActivity(ctx, "LoadRowState", activities.LoadRowStateInput{
		JobID: jobID, RowIndex: req.rowIndex, InputRevision: req.inputRevision,
	}).Get(ctx, &state); err != nil {
		return err
	}
	if !state.Found || state.Row == nil {
		msg := fmt.Sprintf("cannot retry row %d: no persisted row data found", req.rowIndex)
		if req.inputRevision != nil {
			msg = fmt.Sprintf("cannot retry row %d: input revision %d not found", req.rowIndex, *req.inputRevision)
		}
		if err := workflow.ExecuteActivity(ctx, "PersistOutcome", activities.PersistOutcomeInput{
			JobID: jobID, RowIndex: req.rowIndex, Status: "failed", LastError: msg, RowRetryID: req.retryID,
		}).Get(ctx, nil); err != nil {
			return err
		}
		result.Failed++
		return nil
	}
	generation := req.generation
	if generation == "" {
		generation = decisionGeneration(ctx)
	}
	run := rowRun{
		resend: req.fromStart, confirmNotApplied: req.confirmNotApplied, generation: generation,
		rowRetryID: req.retryID, rel: rel,
	}
	if revisions != workflow.DefaultVersion {
		run.inputRevision = state.InputRevision
	}
	if !req.fromStart {
		run.resume = map[string]json.RawMessage{}
		for _, s := range state.Steps {
			if s.Status == "succeeded" && (req.inputRevision == nil || containsString(req.reuseSteps, s.StepName)) {
				run.resume[s.StepName] = s.Response
			}
		}
	}
	row := connectors.Row{Index: req.rowIndex, Data: state.Row}
	return processOneRow(ctx, jobID, tpl, row, run, result)
}

func containsString(list []string, s string) bool {
	for _, v := range list {
		if v == s {
			return true
		}
	}
	return false
}

// decisionGeneration names the operator decision a retry workflow carries:
// its first run id, which continue-as-new preserves and every activity
// redelivery shares. Histories recorded by SDKs without FirstRunID fall back
// to the run id.
func decisionGeneration(ctx workflow.Context) string {
	info := workflow.GetInfo(ctx)
	if info.FirstRunID != "" {
		return info.FirstRunID
	}
	return info.WorkflowExecution.RunID
}

// ProcessShardWorkflow lets large jobs run several MigrationWorkflow shards in
// parallel (each scoped to a hash range over the row index).
func ProcessShardWorkflow(ctx workflow.Context, in MigrationWorkflowInput) (*MigrationWorkflowResult, error) {
	return MigrationWorkflow(ctx, in)
}

// RetryRowWorkflow is a thin wrapper that just delegates to MigrationWorkflow
// with a RetryRow input set. Kept as a distinct workflow type so the API can
// dispatch unambiguously.
func RetryRowWorkflow(ctx workflow.Context, in MigrationWorkflowInput) (*MigrationWorkflowResult, error) {
	ctx = workflow.WithActivityOptions(ctx, defaultActivityOptions(nil))
	if err := requireLicensed(ctx); err != nil {
		return nil, err
	}
	return MigrationWorkflow(ctx, in)
}

func requireLicensed(ctx workflow.Context) error {
	if err := workflow.ExecuteActivity(ctx, "RequireLicensed").Get(ctx, nil); err != nil {
		return fmt.Errorf("runtime license gate: %w", err)
	}
	return nil
}

// --------- helpers ---------

// defaultActivityOptions builds Temporal activity options. When retry is nil,
// uses platform defaults (5 attempts, exponential from 1s). Template retry
// overrides maxAttempts / initial interval / backoff coefficient.
func defaultActivityOptions(r *template.Retry) workflow.ActivityOptions {
	maxAttempts := int32(5)
	initial := time.Second
	backoff := 2.0
	if r != nil {
		if r.MaxAttempts > 0 {
			maxAttempts = int32(r.MaxAttempts)
		}
		if r.InitialIntervalMs > 0 {
			initial = time.Duration(r.InitialIntervalMs) * time.Millisecond
		}
		if r.Backoff == "fixed" {
			backoff = 1.0
		}
	}
	return workflow.ActivityOptions{
		StartToCloseTimeout:    2 * time.Minute,
		HeartbeatTimeout:       30 * time.Second,
		ScheduleToCloseTimeout: 10 * time.Minute,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:    initial,
			MaximumInterval:    30 * time.Second,
			BackoffCoefficient: backoff,
			MaximumAttempts:    maxAttempts,
		},
	}
}

// ingestSource is what the workflow forwards to Ingest. It names a source;
// the activity re-authorizes it and loads any credentials (ADR 0001).
type ingestSource struct {
	Kind        string
	Config      map[string]any
	SourceID    int64
	ConnectorID int64
}

func extractConnector(sourceRef map[string]any) ingestSource {
	src := ingestSource{Kind: "csv", Config: map[string]any{}}
	if sourceRef == nil {
		return src
	}
	kind, _ := sourceRef["type"].(string)
	src.SourceID = int64Field(sourceRef, "source_id")
	switch kind {
	case "minio":
		bucket, _ := sourceRef["bucket"].(string)
		key, _ := sourceRef["key"].(string)
		filename, _ := sourceRef["filename"].(string)
		src.Kind = connectors.FormatFromFilename(filename)
		src.Config["s3_bucket"] = bucket
		src.Config["s3_key"] = key
		if src.Kind == "csv" {
			src.Config["header"] = true
			src.Config["delimiter"] = ","
		}
		return src
	case "connector", "salesforce":
		src.Kind = "salesforce"
		src.ConnectorID = int64Field(sourceRef, "connector_id")
		if src.ConnectorID == 0 {
			src.ConnectorID = int64Field(sourceRef, "connectorId")
		}
	default:
		// Legacy shapes are passed through so Ingest can refuse them with a
		// clear, non-retryable error instead of the workflow guessing.
		if kind != "" {
			src.Kind = kind
		}
		for _, k := range []string{"url", "path"} {
			if v, ok := sourceRef[k].(string); ok {
				src.Config[k] = v
			}
		}
	}
	if extra, ok := sourceRef["extra"].(map[string]any); ok {
		for k, v := range extra {
			src.Config[k] = v
		}
	}
	return src
}

// fileOptionKeys are the template source options that shape how an uploaded
// file is parsed, per format. Anything else in options is ignored here so a
// template cannot redirect where the file is read from.
var fileOptionKeys = map[string][]string{
	"csv": {"header", "delimiter"},
	"xml": {"recordTag"},
}

// applyFileOptions lets a template's source options (e.g. the XML element
// that holds one record) shape the parsing of an uploaded file.
func applyFileOptions(src *ingestSource, tplSource template.Source) {
	if _, isObject := src.Config["s3_key"]; !isObject {
		return
	}
	for _, k := range fileOptionKeys[src.Kind] {
		switch v := tplSource.Options[k].(type) {
		case string:
			if v != "" {
				src.Config[k] = v
			}
		case bool:
			src.Config[k] = v
		}
	}
}

// int64Field reads a JSON number that may have decoded as float64.
func int64Field(m map[string]any, key string) int64 {
	switch v := m[key].(type) {
	case float64:
		return int64(v)
	case int64:
		return v
	case int:
		return int64(v)
	case json.Number:
		n, _ := v.Int64()
		return n
	}
	return 0
}
