package activities

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"

	"github.com/jackc/pgx/v5"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/temporal"
	"golang.org/x/time/rate"

	"github.com/migration-platform/orchestrator/internal/reconcile"
	"github.com/migration-platform/orchestrator/internal/template"
)

// Reconciliation activities (roadmap R11, ADR 0006). They read job_rows and
// job_row_steps and write only reconciliation_runs / reconciliation_rows and,
// on completion, jobs.reconciliation_revision. The optional read-back pass
// sends read-only requests (GET or HEAD, no body, no idempotency header) and
// never goes through the operation ledger: it cannot create or repeat a
// destination effect.

// ErrTypeReconcileInvalid marks a run that cannot proceed (finished run,
// template without the declared verification, unresolvable step).
const ErrTypeReconcileInvalid = "ReconcileInvalid"

const (
	// defaultVerifyRate is the read-back rate when the template declares none.
	defaultVerifyRate = 2.0
	maxVerifyRate     = 50.0
	maxVerifyBody     = 1 << 20
)

type ReconcileRunInput struct {
	RunID int64 `json:"runId"`
}

type StartReconciliationOutput struct {
	JobID    int64  `json:"jobId"`
	Mode     string `json:"mode"`
	Revision int64  `json:"revision"`
}

// StartReconciliation moves the run to running and freezes the plan derived
// from the job's template version in config_json.
func (a *Activities) StartReconciliation(ctx context.Context, in ReconcileRunInput) (StartReconciliationOutput, error) {
	var out StartReconciliationOutput
	var orgID, tplID int64
	var tplVer int32
	var status string
	err := a.d.DB.QueryRow(ctx, `
		SELECT r.job_id, r.mode, r.revision, r.status, j.org_id, j.rule_template_id, j.rule_template_version
		FROM reconciliation_runs r JOIN jobs j ON j.id = r.job_id
		WHERE r.id = $1`, in.RunID,
	).Scan(&out.JobID, &out.Mode, &out.Revision, &status, &orgID, &tplID, &tplVer)
	if errors.Is(err, pgx.ErrNoRows) {
		return out, temporal.NewNonRetryableApplicationError(fmt.Sprintf("reconciliation run %d not found", in.RunID), ErrTypeReconcileInvalid, nil)
	}
	if err != nil {
		return out, fmt.Errorf("load reconciliation run: %w", err)
	}
	if status != "pending" && status != "running" {
		return out, temporal.NewNonRetryableApplicationError(fmt.Sprintf("reconciliation run %d is %s", in.RunID, status), ErrTypeReconcileInvalid, nil)
	}
	tpl, err := a.LoadTemplate(ctx, LoadTemplateInput{OrgID: orgID, RuleTemplateID: tplID, TemplateVersion: tplVer})
	if err != nil {
		return out, err
	}
	plan, err := reconcile.PlanFor(&tpl.Template)
	if err != nil {
		return out, temporal.NewNonRetryableApplicationError(err.Error(), ErrTypeReconcileInvalid, nil)
	}
	if out.Mode == reconcile.ModeReadback && plan.Verify == nil {
		return out, temporal.NewNonRetryableApplicationError("template declares no reconciliation.verify; run a receipt reconciliation", ErrTypeReconcileInvalid, nil)
	}
	cfg, err := json.Marshal(plan)
	if err != nil {
		return out, err
	}
	info := activity.GetInfo(ctx)
	if _, err := a.d.DB.Exec(ctx, `
		UPDATE reconciliation_runs
		SET status = 'running', started_at = COALESCE(started_at, now()), config_json = $2,
		    temporal_workflow_id = $3
		WHERE id = $1 AND status IN ('pending', 'running')`,
		in.RunID, cfg, info.WorkflowExecution.ID); err != nil {
		return out, fmt.Errorf("mark reconciliation running: %w", err)
	}
	return out, nil
}

type ReconcilePageInput struct {
	RunID int64 `json:"runId"`
	// After is the last row_index already reconciled (-1 to start).
	After int64 `json:"after"`
	Limit int   `json:"limit"`
}

type ReconcilePageOutput struct {
	Next int64 `json:"next"`
	Rows int   `json:"rows"`
	Done bool  `json:"done"`
}

// ReconcilePage classifies the next page of rows and upserts their results.
// Re-running a page (activity retry) rewrites the same rows: one result per
// (run, row), never an extra record.
func (a *Activities) ReconcilePage(ctx context.Context, in ReconcilePageInput) (ReconcilePageOutput, error) {
	out := ReconcilePageOutput{Next: in.After}
	var jobID int64
	var mode, status string
	var cfg []byte
	if err := a.d.DB.QueryRow(ctx,
		`SELECT job_id, mode, status, config_json FROM reconciliation_runs WHERE id = $1`, in.RunID,
	).Scan(&jobID, &mode, &status, &cfg); err != nil {
		return out, fmt.Errorf("load reconciliation run: %w", err)
	}
	if status != "running" {
		return out, temporal.NewNonRetryableApplicationError(fmt.Sprintf("reconciliation run %d is %s", in.RunID, status), ErrTypeReconcileInvalid, nil)
	}
	var plan reconcile.Plan
	if err := json.Unmarshal(cfg, &plan); err != nil {
		return out, temporal.NewNonRetryableApplicationError("reconciliation plan is unreadable: "+err.Error(), ErrTypeReconcileInvalid, nil)
	}
	limit := in.Limit
	if limit <= 0 || limit > exportPageSize {
		limit = exportPageSize
	}
	rows, err := a.loadReconcileRows(ctx, jobID, in.After, limit)
	if err != nil {
		return out, err
	}
	if err := a.attachParents(ctx, jobID, rows, plan); err != nil {
		return out, err
	}

	readback := mode == reconcile.ModeReadback && plan.Verify != nil
	var authHeaders map[string]string
	var limiter *rate.Limiter
	if readback {
		authHeaders, err = a.resolveAuth(ctx, CallEndpointInput{JobID: jobID, Auth: verifyAuth(plan.Auth)})
		if err != nil {
			return out, err
		}
		limiter = rate.NewLimiter(rate.Limit(verifyRate(plan.Verify.RatePerSecond)), 1)
	}

	results := make([]reconcile.Result, 0, len(rows))
	for _, row := range rows {
		res := reconcile.FromReceipt(row, plan)
		if readback && reconcile.WantsReadback(row) {
			if err := limiter.Wait(ctx); err != nil {
				return out, err
			}
			res = reconcile.FromReadback(res, row, plan, a.verifyRecord(ctx, *plan.Verify, row, authHeaders))
		}
		// Parent links the record was written with, against the map now.
		res = reconcile.CheckLinks(res, row)
		results = append(results, res)
		activity.RecordHeartbeat(ctx, row.Index)
	}
	if err := a.saveReconcileRows(ctx, jobID, in.RunID, results); err != nil {
		return out, err
	}
	out.Rows = len(rows)
	if len(rows) > 0 {
		out.Next = rows[len(rows)-1].Index
	}
	out.Done = len(rows) < limit
	return out, nil
}

func verifyAuth(a *template.Auth) *DestinationAuth {
	return AuthFromTemplate(a)
}

// verifyRate bounds the declared read-back rate.
func verifyRate(declared float64) float64 {
	switch {
	case declared <= 0:
		return defaultVerifyRate
	case declared > maxVerifyRate:
		return maxVerifyRate
	}
	return declared
}

// verifyRecord renders and sends one read-only verification request.
func (a *Activities) verifyRecord(ctx context.Context, v template.ReconcileVerify, row reconcile.Row, authHeaders map[string]string) reconcile.Observation {
	method := v.EffectiveMethod()
	obs := reconcile.Observation{Method: method}
	if method != http.MethodGet && method != http.MethodHead {
		obs.RenderErr = fmt.Errorf("verify.method %s is not a read", method)
		return obs
	}
	rendered, err := template.RenderVerify(v, row.Context())
	if err != nil {
		obs.RenderErr = err
		return obs
	}
	obs.URL = rendered.URL
	req, err := http.NewRequestWithContext(ctx, method, rendered.URL, nil)
	if err != nil {
		obs.RenderErr = err
		return obs
	}
	for k, val := range rendered.Headers {
		req.Header.Set(k, val)
	}
	for k, val := range authHeaders {
		req.Header.Set(k, val)
	}
	if a.d.RateLimiter != nil {
		// Read-backs share the destination budget with writes.
		if err := a.d.RateLimiter.Wait(ctx, req.URL.Host); err != nil {
			obs.Err = err
			return obs
		}
	}
	resp, err := a.d.HTTP.Do(req)
	if err != nil {
		obs.Err = err
		return obs
	}
	defer resp.Body.Close()
	obs.Status = resp.StatusCode
	obs.Body, _ = io.ReadAll(io.LimitReader(resp.Body, maxVerifyBody))
	return obs
}

func (a *Activities) loadReconcileRows(ctx context.Context, jobID, after int64, limit int) ([]reconcile.Row, error) {
	rs, err := a.d.DB.Query(ctx, `
		SELECT row_index, status::text, COALESCE(last_error, ''), row_json, response_json, links_json
		FROM job_rows WHERE job_id = $1 AND row_index > $2
		ORDER BY row_index ASC LIMIT $3`, jobID, after, limit)
	if err != nil {
		return nil, fmt.Errorf("load rows: %w", err)
	}
	defer rs.Close()
	var rows []reconcile.Row
	for rs.Next() {
		var r reconcile.Row
		var source, response, links []byte
		if err := rs.Scan(&r.Index, &r.Status, &r.Error, &source, &response, &links); err != nil {
			return nil, err
		}
		if len(source) > 0 {
			_ = json.Unmarshal(source, &r.Source)
		}
		if len(links) > 0 {
			_ = json.Unmarshal(links, &r.Links)
		}
		r.Response = response
		rows = append(rows, r)
	}
	if err := rs.Err(); err != nil {
		return nil, err
	}
	if len(rows) == 0 {
		return rows, nil
	}
	byIndex := make(map[int64]*reconcile.Row, len(rows))
	for i := range rows {
		byIndex[rows[i].Index] = &rows[i]
	}
	steps, err := a.d.DB.Query(ctx, `
		SELECT row_index, step_name, status::text, response_json
		FROM job_row_steps WHERE job_id = $1 AND row_index >= $2 AND row_index <= $3`,
		jobID, rows[0].Index, rows[len(rows)-1].Index)
	if err != nil {
		return nil, fmt.Errorf("load row steps: %w", err)
	}
	defer steps.Close()
	for steps.Next() {
		var idx int64
		var name, status string
		var body []byte
		if err := steps.Scan(&idx, &name, &status, &body); err != nil {
			return nil, err
		}
		r, ok := byIndex[idx]
		if !ok {
			continue
		}
		if r.Steps == nil {
			r.Steps = map[string]reconcile.StepOutcome{}
		}
		r.Steps[name] = reconcile.StepOutcome{Status: status, Response: body}
	}
	return rows, steps.Err()
}

// attachParents reads, in one batched lookup per page, the business-key map
// entries the page's rows were linked to and those the verification call's
// $lookup expressions name (ADR 0009).
func (a *Activities) attachParents(ctx context.Context, jobID int64, rows []reconcile.Row, plan reconcile.Plan) error {
	var verify any
	if plan.Verify != nil {
		raw, err := json.Marshal(plan.Verify)
		if err != nil {
			return err
		}
		_ = json.Unmarshal(raw, &verify)
	}
	seen := map[template.LookupRef]bool{}
	var refs []template.LookupRef
	add := func(r template.LookupRef) {
		if !seen[r] {
			seen[r] = true
			refs = append(refs, r)
		}
	}
	for _, row := range rows {
		for _, l := range row.Links {
			add(template.LookupRef{Entity: l.Entity, Key: l.Key})
		}
		if verify != nil {
			for _, r := range template.CollectLookupRefsIn(row.Source, verify) {
				add(r)
			}
		}
	}
	if len(refs) == 0 {
		return nil
	}
	template.SortRefs(refs)
	values, err := a.keys.lookup(ctx, jobID, refs, false)
	if err != nil {
		return fmt.Errorf("read business keys: %w", err)
	}
	parents := lookupMap(values)
	for i := range rows {
		rows[i].Parents = parents
	}
	return nil
}

func (a *Activities) saveReconcileRows(ctx context.Context, jobID, runID int64, results []reconcile.Result) error {
	if len(results) == 0 {
		return nil
	}
	batch := &pgx.Batch{}
	for _, r := range results {
		var detail []byte
		if len(r.Detail) > 0 {
			b, err := json.Marshal(r.Detail)
			if err != nil {
				return err
			}
			detail = b
		}
		batch.Queue(`
			INSERT INTO reconciliation_rows
			  (job_id, run_id, row_index, row_status, verdict, basis, destination_id, http_status, reason, detail_json, checked_at)
			VALUES ($1, $2, $3, $4, $5, $6, NULLIF($7, ''), NULLIF($8, 0), $9, $10, now())
			ON CONFLICT (job_id, run_id, row_index) DO UPDATE SET
			  row_status = EXCLUDED.row_status, verdict = EXCLUDED.verdict, basis = EXCLUDED.basis,
			  destination_id = EXCLUDED.destination_id, http_status = EXCLUDED.http_status,
			  reason = EXCLUDED.reason, detail_json = EXCLUDED.detail_json, checked_at = EXCLUDED.checked_at`,
			jobID, runID, r.RowIndex, r.RowStatus, r.Verdict, r.Basis, r.DestinationID, r.HTTPStatus, r.Reason, detail)
	}
	br := a.d.DB.SendBatch(ctx, batch)
	defer br.Close()
	for range results {
		if _, err := br.Exec(); err != nil {
			return fmt.Errorf("save reconciliation rows: %w", err)
		}
	}
	return nil
}

type FinalizeReconciliationOutput struct {
	Status  string           `json:"status"`
	Verdict string           `json:"verdict,omitempty"`
	Counts  reconcile.Counts `json:"counts"`
	Error   string           `json:"error,omitempty"`
}

// FinalizeReconciliation flags rows that share a destination id, counts the
// run and publishes it as the job's current reconciliation only while the
// job's outcome revision is the one the run read and no newer run has been
// published (the F5 fence). Otherwise the run is recorded as stale.
func (a *Activities) FinalizeReconciliation(ctx context.Context, in ReconcileRunInput) (FinalizeReconciliationOutput, error) {
	var out FinalizeReconciliationOutput
	tx, err := a.d.DB.Begin(ctx)
	if err != nil {
		return out, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var jobID, revision, snapshot int64
	var status string
	var countsRaw []byte
	var verdict, runErr *string
	if err := tx.QueryRow(ctx, `
		SELECT job_id, revision, outcome_revision, status, verdict, counts_json, error
		FROM reconciliation_runs WHERE id = $1 FOR UPDATE`, in.RunID,
	).Scan(&jobID, &revision, &snapshot, &status, &verdict, &countsRaw, &runErr); err != nil {
		return out, fmt.Errorf("load reconciliation run: %w", err)
	}
	if status != "running" {
		// Already finalized (a redelivered activity): report what was recorded.
		out.Status = status
		if verdict != nil {
			out.Verdict = *verdict
		}
		if runErr != nil {
			out.Error = *runErr
		}
		_ = json.Unmarshal(countsRaw, &out.Counts)
		return out, nil
	}

	// Lock the job: a row write bumps outcome_revision through a trigger that
	// updates this row, so the fence below cannot interleave with one.
	var current, published int64
	var lastError *string
	if err := tx.QueryRow(ctx, `
		SELECT outcome_revision, reconciliation_revision, last_error FROM jobs WHERE id = $1 FOR UPDATE`, jobID,
	).Scan(&current, &published, &lastError); err != nil {
		return out, fmt.Errorf("load job: %w", err)
	}

	// Two rows reporting the same destination id: at least one of them is
	// not the record it claims. Both are flagged.
	if _, err := tx.Exec(ctx, `
		WITH d AS (
		  SELECT row_index, destination_id,
		         array_agg(row_index) OVER (PARTITION BY destination_id) AS rows_with_id,
		         count(*) OVER (PARTITION BY destination_id) AS n
		  FROM reconciliation_rows
		  WHERE job_id = $1 AND run_id = $2 AND destination_id IS NOT NULL
		)
		UPDATE reconciliation_rows rr
		SET verdict = 'mismatched',
		    reason = 'destination id ' || d.destination_id || ' is also reported for rows ' ||
		             array_to_string(array_remove(d.rows_with_id, rr.row_index), ', '),
		    detail_json = COALESCE(rr.detail_json, '{}'::jsonb) ||
		                  jsonb_build_object('duplicateRows', to_jsonb(d.rows_with_id), 'priorVerdict', rr.verdict)
		FROM d
		WHERE rr.job_id = $1 AND rr.run_id = $2 AND rr.row_index = d.row_index AND d.n > 1
		  AND NOT (COALESCE(rr.detail_json, '{}'::jsonb) ? 'duplicateRows')`, jobID, in.RunID); err != nil {
		return out, fmt.Errorf("flag duplicate destination ids: %w", err)
	}

	c := reconcile.Counts{ByBasis: map[string]int64{}, SourceComplete: lastError == nil}
	if lastError != nil {
		c.SourceNote = "the job stopped before reading every source record: " + *lastError
	}
	rs, err := tx.Query(ctx, `
		SELECT verdict, basis, count(*), count(*) FILTER (WHERE detail_json ? 'duplicateRows')
		FROM reconciliation_rows WHERE job_id = $1 AND run_id = $2 GROUP BY verdict, basis`, jobID, in.RunID)
	if err != nil {
		return out, fmt.Errorf("count reconciliation rows: %w", err)
	}
	for rs.Next() {
		var v, b string
		var n, dup int64
		if err := rs.Scan(&v, &b, &n, &dup); err != nil {
			rs.Close()
			return out, err
		}
		c.Expected += n
		c.ByBasis[b] += n
		c.Duplicates += dup
		switch v {
		case reconcile.VerdictMatched:
			c.Matched += n
		case reconcile.VerdictMissing:
			c.Missing += n
		case reconcile.VerdictMismatched:
			c.Mismatched += n
		default:
			c.Unverifiable += n
		}
	}
	rs.Close()
	if err := rs.Err(); err != nil {
		return out, err
	}
	var admitted int64
	if err := tx.QueryRow(ctx, `SELECT count(*) FROM job_rows WHERE job_id = $1`, jobID).Scan(&admitted); err != nil {
		return out, err
	}
	if admitted != c.Expected {
		// Rows were admitted after the pages were read: the run is
		// incomplete, and the fence below will also mark it stale.
		c.SourceComplete = false
		c.SourceNote = fmt.Sprintf("%d rows admitted, %d reconciled", admitted, c.Expected)
	}
	out.Counts = c
	out.Verdict = reconcile.RunVerdict(c)
	out.Status = "completed"
	switch {
	case current != snapshot:
		out.Status = "stale"
		out.Error = fmt.Sprintf("row outcomes changed while reconciling (outcome revision %d, now %d); reconcile again", snapshot, current)
	case published >= revision:
		out.Status = "stale"
		out.Error = fmt.Sprintf("reconciliation revision %d is already published", published)
	default:
		if _, err := tx.Exec(ctx, `UPDATE jobs SET reconciliation_revision = $2 WHERE id = $1`, jobID, revision); err != nil {
			return out, fmt.Errorf("publish reconciliation: %w", err)
		}
	}
	countsJSON, err := json.Marshal(c)
	if err != nil {
		return out, err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE reconciliation_runs
		SET status = $2, verdict = $3, counts_json = $4, error = NULLIF($5, ''), finished_at = now()
		WHERE id = $1`, in.RunID, out.Status, out.Verdict, countsJSON, out.Error); err != nil {
		return out, fmt.Errorf("record reconciliation: %w", err)
	}
	return out, tx.Commit(ctx)
}

type FailReconciliationInput struct {
	RunID int64  `json:"runId"`
	Error string `json:"error"`
}

// FailReconciliation records a run that could not finish. Published evidence
// of earlier runs is untouched.
func (a *Activities) FailReconciliation(ctx context.Context, in FailReconciliationInput) error {
	_, err := a.d.DB.Exec(ctx, `
		UPDATE reconciliation_runs SET status = 'failed', error = $2, finished_at = now()
		WHERE id = $1 AND status IN ('pending', 'running')`, in.RunID, in.Error)
	return err
}
