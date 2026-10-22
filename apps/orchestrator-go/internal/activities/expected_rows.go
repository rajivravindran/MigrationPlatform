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
