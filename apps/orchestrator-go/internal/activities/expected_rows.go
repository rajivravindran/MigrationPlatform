package activities

import (
	"context"
	"time"

	"go.temporal.io/sdk/activity"

	"github.com/migration-platform/orchestrator/internal/connectors"
)

// The ETA denominator (BL-008). jobs.expected_rows is how many source rows a
// job will read: counted before the first batch for registered object-store
// files (basis source_count), and set exactly once the reader reaches the end
// (basis ingest_complete). Recording it is best effort: a failure is logged
// and never fails ingestion, and the API reports the ETA as unavailable
// while the value is unknown.

// countableKinds are file formats whose rows can be counted by reading the
// registered object once more. URL and Salesforce sources are not counted
// (a second remote read would duplicate external calls).
var countableKinds = map[string]bool{"csv": true, "json": true, "xml": true}

const (
	// countBudget keeps the counting pass well inside Ingest's two-minute
	// start-to-close timeout.
	countBudget = 45 * time.Second
	// countMaxRows bounds the counting pass; larger sources stay unknown
	// until ingestion completes.
	countMaxRows = 5_000_000
)

// countRows reads a fresh iterator to the end. ok is false when the budget,
// the row cap or an error stopped it.
func countRows(ctx context.Context, conn connectors.SourceConnector, budget time.Duration, max int64, heartbeat func(int64)) (int64, bool) {
	cctx, cancel := context.WithTimeout(ctx, budget)
	defer cancel()
	it, err := conn.Open(cctx, connectors.Offset{})
	if err != nil {
		return 0, false
	}
	defer it.Close()
	var n int64
	for {
		if n%1000 == 0 && heartbeat != nil {
			heartbeat(n)
		}
		_, _, more, err := it.Next(cctx)
		if err != nil {
			return 0, false
		}
		if !more {
			return n, true
		}
		n++
		if n > max {
			return 0, false
		}
	}
}

// preflightRecords returns the record count of the newest completed
// preflight of this source version under the job's template version, when
// that preflight read the whole file without a parse stop.
func (a *Activities) preflightRecords(ctx context.Context, jobID, sourceID int64, sourceVersion string) (int64, bool) {
	if sourceVersion == "" || sourceID == 0 {
		return 0, false
	}
	var n int64
	err := a.d.DB.QueryRow(ctx, `
        SELECT (p.summary->>'records')::bigint
        FROM preflight_runs p JOIN jobs j ON j.id = $1
        WHERE p.org_id = j.org_id AND p.source_id = $2 AND p.status = 'completed'
          AND p.rule_template_id = j.rule_template_id
          AND (j.rule_template_version IS NULL OR j.rule_template_version = 0
               OR p.rule_template_version = j.rule_template_version)
          AND p.summary->>'source_version' = $3
          AND p.summary ? 'records'
          AND NOT COALESCE((p.summary->>'parse_stopped')::boolean, false)
          AND COALESCE((p.summary->>'ingest_stops_at_row')::bigint, 0) = 0
        ORDER BY p.created_at DESC LIMIT 1`, jobID, sourceID, sourceVersion).Scan(&n)
	if err != nil || n < 0 {
		return 0, false
	}
	return n, true
}

// noteExpectedRows records the denominator after an Ingest batch.
func (a *Activities) noteExpectedRows(ctx context.Context, in IngestInput, kind string, conn connectors.SourceConnector, start connectors.Offset, out IngestOutput) {
	if a.d.DB == nil || in.JobID == 0 {
		return
	}
	log := activity.GetLogger(ctx)
	if out.Done {
		if _, err := a.d.DB.Exec(ctx, `
            UPDATE jobs SET expected_rows = $2, expected_rows_basis = 'ingest_complete'
            WHERE id = $1
              AND (expected_rows IS DISTINCT FROM $2 OR expected_rows_basis IS DISTINCT FROM 'ingest_complete')`,
			in.JobID, out.NewOffset.Items); err != nil {
			log.Warn("recording expected rows failed", "jobId", in.JobID, "error", err)
		}
		return
	}
	if start.Items != 0 || out.Pending || in.SourceID == 0 || !countableKinds[kind] {
		return
	}
	var known bool
	if err := a.d.DB.QueryRow(ctx, `SELECT expected_rows IS NOT NULL FROM jobs WHERE id = $1`, in.JobID).Scan(&known); err != nil || known {
		return
	}
	// A completed full-file preflight of this exact source version and
	// template version already counted the records (DEF-008).
	if n, ok := a.preflightRecords(ctx, in.JobID, in.SourceID, out.SourceVersion); ok {
		if _, err := a.d.DB.Exec(ctx, `
            UPDATE jobs SET expected_rows = $2, expected_rows_basis = 'source_count'
            WHERE id = $1 AND expected_rows IS NULL`, in.JobID, n); err != nil {
			log.Warn("recording expected rows failed", "jobId", in.JobID, "error", err)
		}
		return
	}
	n, ok := countRows(ctx, conn, countBudget, countMaxRows, func(n int64) { activity.RecordHeartbeat(ctx, n) })
	if !ok {
		log.Info("source row count unavailable; ETA waits for ingestion to finish", "jobId", in.JobID)
		return
	}
	if _, err := a.d.DB.Exec(ctx, `
        UPDATE jobs SET expected_rows = $2, expected_rows_basis = 'source_count'
        WHERE id = $1 AND expected_rows IS NULL`, in.JobID, n); err != nil {
		log.Warn("recording expected rows failed", "jobId", in.JobID, "error", err)
	}
}
