package activities

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/jackc/pgx/v5"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/metrics"
	"github.com/migration-platform/orchestrator/internal/priority"
)

// AdmissionConfig is the intake queue's deployment setting (BL-007).
type AdmissionConfig struct {
	// MaxRunning is how many jobs may run at once across the deployment;
	// 0 or less admits every job immediately (no queue).
	MaxRunning int
	// FairShareEvery is the number of consecutive starts a higher band may
	// take while lower-band work waits before one lower-band start; 0 or
	// less is strict priority. See priority.PickNext.
	FairShareEvery int
	// PollInterval is how long a queued job waits before asking again.
	PollInterval time.Duration
}

// DefaultAdmissionPoll is the poll interval when none is configured.
const DefaultAdmissionPoll = 15 * time.Second

// ---------------- LoadIntakePolicy ----------------

type LoadIntakePolicyInput struct {
	OrgID       int64 `json:"orgId"`
	ScheduleID  int64 `json:"scheduleId"`
	ConnectorID int64 `json:"connectorId"`
}

type LoadIntakePolicyOutput struct {
	Policy priority.Policy `json:"policy"`
	// Warning says why the connector's priority settings were ignored (an
	// invalid config_json edited outside the API); intake continues at the
	// schedule's band or the default.
	Warning string `json:"warning,omitempty"`
}

// LoadIntakePolicy reads the schedule's explicit band and the connector's
// priority settings, which decide a watched object's band before its
// metadata is consulted.
func (a *Activities) LoadIntakePolicy(ctx context.Context, in LoadIntakePolicyInput) (LoadIntakePolicyOutput, error) {
	var out LoadIntakePolicyOutput
	if in.ScheduleID > 0 {
		var band *int16
		err := a.d.DB.QueryRow(ctx, `SELECT priority FROM schedules WHERE id = $1 AND org_id = $2`,
			in.ScheduleID, in.OrgID).Scan(&band)
		if err != nil && !errors.Is(err, pgx.ErrNoRows) {
			return out, fmt.Errorf("load schedule priority: %w", err)
		}
		if band != nil {
			b, err := priority.ParseBand(*band)
			if err != nil {
				return out, temporal.NewNonRetryableApplicationError(err.Error(), "InvalidPriority", nil)
			}
			out.Policy.Schedule = &b
		}
	}
	conn, err := a.LoadConnector(ctx, LoadConnectorInput{OrgID: in.OrgID, ConnectorID: in.ConnectorID})
	if err != nil {
		return out, err
	}
	policy, err := priority.ParseConnectorPolicy(conn.Config)
	if err != nil {
		out.Warning = err.Error()
		return out, nil
	}
	out.Policy.Connector = policy
	return out, nil
}

// decideIntakePriority is the band a watched object is admitted with.
// decided is what the schedule, connector and filename rules settled in
// the workflow (priority.Decide); nil means they did not (or the history
// predates priorities), so the object's metadata and tags decide when the
// source has them (hasObjectMetadata), else the default.
func decideIntakePriority(ctx context.Context, decided *priority.Decision, bucket, key string, hasObjectMetadata bool) (priority.Decision, error) {
	if decided != nil {
		if !decided.Band.Valid() {
			return priority.Decision{}, fmt.Errorf("priority band %d is not P0, P1 or P2", int(decided.Band))
		}
		return *decided, nil
	}
	if !hasObjectMetadata {
		return priority.DefaultDecision(), nil
	}
	meta, tags, err := connectors.ObjectMetadata(ctx, bucket, key)
	if err != nil {
		return priority.Decision{}, err
	}
	if d, ok := priority.FromMetadata(meta, tags); ok {
		return d, nil
	}
	return priority.DefaultDecision(), nil
}

// scheduleBand returns the schedule's explicit band, if it has one.
func scheduleBand(ctx context.Context, q interface {
	QueryRow(ctx context.Context, sql string, args ...any) pgx.Row
}, scheduleID int64) (*priority.Band, error) {
	if scheduleID <= 0 {
		return nil, nil
	}
	var band *int16
	if err := q.QueryRow(ctx, `SELECT priority FROM schedules WHERE id = $1`, scheduleID).Scan(&band); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil, nil
		}
		return nil, fmt.Errorf("load schedule priority: %w", err)
	}
	if band == nil {
		return nil, nil
	}
	b, err := priority.ParseBand(*band)
	if err != nil {
		return nil, err
	}
	return &b, nil
}

// ---------------- AdmitJob ----------------

type AdmitJobInput struct {
	JobID int64 `json:"jobId"`
}

type AdmitJobOutput struct {
	// Admitted: the job may run now. Otherwise it is queued at Position
	// (1 = next) of Queued jobs, and should ask again after PollAfter.
	Admitted   bool          `json:"admitted"`
	Band       string        `json:"band,omitempty"`
	Position   int           `json:"position,omitempty"`
	Queued     int           `json:"queued,omitempty"`
	Running    int           `json:"running,omitempty"`
	MaxRunning int           `json:"maxRunning,omitempty"`
	PollAfter  time.Duration `json:"pollAfter,omitempty"`
}

// terminalJobStatuses are the statuses a job cannot leave.
const terminalJobStatuses = "('succeeded'::job_status, 'failed'::job_status, 'cancelled'::job_status)"

// AdmitJob is the admission gate (BL-007). The first call puts the job in
// the queue; every call then starts as much queued work as the deployment's
// ADMISSION_MAX_RUNNING allows, in the order priority.PickNext defines,
// and reports whether this job is among it. Whoever polls drains the queue,
// so an admitted job is noticed by its own next poll at the latest.
//
// Running work is never preempted: capacity is what is left after every
// admitted job still pending, running or paused, plus jobs that run
// outside the gate (started before it existed).
//
// Without a configured limit the job is admitted at once and the queue
// stays empty.
func (a *Activities) AdmitJob(ctx context.Context, in AdmitJobInput) (AdmitJobOutput, error) {
	cfg := a.d.Admission
	if cfg == nil {
		cfg = &AdmissionConfig{}
	}
	poll := cfg.PollInterval
	if poll <= 0 {
		poll = DefaultAdmissionPoll
	}
	out := AdmitJobOutput{MaxRunning: cfg.MaxRunning, PollAfter: poll}

	tx, err := a.d.DB.Begin(ctx)
	if err != nil {
		return out, err
	}
	defer func() { _ = tx.Rollback(ctx) }()
	// One admission decision at a time across every worker.
	if _, err := tx.Exec(ctx, `SELECT pg_advisory_xact_lock(hashtext('bl007-admission'))`); err != nil {
		return out, fmt.Errorf("admission lock: %w", err)
	}

	var (
		status     string
		queueState *string
		band       int16
	)
	err = tx.QueryRow(ctx, `SELECT status::text, queue_state, priority FROM jobs WHERE id = $1 FOR UPDATE`, in.JobID).
		Scan(&status, &queueState, &band)
	if err != nil {
		return out, fmt.Errorf("load job %d: %w", in.JobID, err)
	}
	out.Band = priority.Band(band).String()
	switch status {
	case "succeeded", "failed", "cancelled":
		// Nothing left to gate; the workflow finishes on its own.
		out.Admitted = true
		return out, tx.Commit(ctx)
	}
	if queueState != nil && *queueState == "admitted" {
		out.Admitted = true
		return out, tx.Commit(ctx)
	}
	if queueState == nil {
		if _, err := tx.Exec(ctx, `UPDATE jobs SET queue_state = 'queued', queued_at = now(), updated_at = now() WHERE id = $1`, in.JobID); err != nil {
			return out, fmt.Errorf("queue job %d: %w", in.JobID, err)
		}
	}
	if _, err := tx.Exec(ctx, `
		UPDATE admission_state SET max_running = $1, fair_share_every = $2, updated_at = now() WHERE id = 1`,
		cfg.MaxRunning, cfg.FairShareEvery); err != nil {
		return out, fmt.Errorf("record admission settings: %w", err)
	}

	admit := func(id int64) error {
		_, err := tx.Exec(ctx, `UPDATE jobs SET queue_state = 'admitted', admitted_at = now(), updated_at = now() WHERE id = $1`, id)
		return err
	}
	if cfg.MaxRunning <= 0 {
		if err := admit(in.JobID); err != nil {
			return out, err
		}
		out.Admitted = true
		return out, tx.Commit(ctx)
	}

	var running int
	if err := tx.QueryRow(ctx, `
		SELECT count(*) FROM jobs
		WHERE (queue_state = 'admitted' AND status IN ('pending'::job_status, 'running'::job_status, 'paused'::job_status))
		   OR (queue_state IS NULL AND status IN ('running'::job_status, 'paused'::job_status))`).Scan(&running); err != nil {
		return out, fmt.Errorf("count running jobs: %w", err)
	}
	rows, err := tx.Query(ctx, `
		SELECT id, priority, queued_at FROM jobs
		WHERE queue_state = 'queued' AND status NOT IN `+terminalJobStatuses+`
		ORDER BY priority, queued_at, id`)
	if err != nil {
		return out, fmt.Errorf("list queue: %w", err)
	}
	var items []priority.Item
	for rows.Next() {
		var it priority.Item
		var b int16
		var at *time.Time
		if err := rows.Scan(&it.ID, &b, &at); err != nil {
			rows.Close()
			return out, err
		}
		it.Band = priority.Band(b)
		if at != nil {
			it.QueuedAt = *at
		}
		items = append(items, it)
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return out, err
	}
	var bypasses int
	if err := tx.QueryRow(ctx, `SELECT bypass_starts FROM admission_state WHERE id = 1`).Scan(&bypasses); err != nil {
		return out, fmt.Errorf("load fair-share counter: %w", err)
	}
	starts, items, bypasses := priority.Drain(items, running, cfg.MaxRunning, bypasses, cfg.FairShareEvery)
	for _, s := range starts {
		if err := admit(s.ID); err != nil {
			return out, err
		}
		if s.ID == in.JobID {
			out.Admitted = true
		}
	}
	if _, err := tx.Exec(ctx, `UPDATE admission_state SET bypass_starts = $1, updated_at = now() WHERE id = 1`, bypasses); err != nil {
		return out, err
	}
	out.Running = running + len(starts)
	out.Queued = len(items)
	if !out.Admitted {
		out.Position = priority.Position(items, in.JobID)
	}
	if err := tx.Commit(ctx); err != nil {
		return out, err
	}
	for _, s := range starts {
		how := "head"
		if s.FairShare {
			how = "fair_share"
		}
		metrics.IntakeAdmissions.WithLabelValues(s.Band.String(), how).Inc()
	}
	depth := map[priority.Band]int{}
	for _, it := range items {
		depth[it.Band]++
	}
	for _, b := range []priority.Band{priority.P0, priority.P1, priority.P2} {
		metrics.IntakeQueued.WithLabelValues(b.String()).Set(float64(depth[b]))
	}
	return out, nil
}
