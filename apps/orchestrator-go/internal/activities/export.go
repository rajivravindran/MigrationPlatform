package activities

import (
	"context"
	"encoding/csv"
	"encoding/json"
	"fmt"
	"os"

	"github.com/jackc/pgx/v5"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/export"
	"github.com/migration-platform/orchestrator/internal/template"
)

const exportPageSize = 1000

type ExportJobResultsInput struct {
	JobID int64 `json:"jobId"`
}

// ErrTypeExportStale is returned when row outcomes changed while an export
// was being written: the files describe an older revision and are not
// published (principal review F5). Non-retryable; a new export reads the
// current revision.
const ErrTypeExportStale = "ExportStale"

// ExportJobResults streams job_rows into CSV objects on MinIO and publishes
// results_ref on the job. Every export is fenced by the job's outcome
// revision (bumped by every job_rows write, see migration 0011): the files
// are written under a revision-specific prefix and results_ref is replaced
// only if the revision is still current and not older than the one already
// published. Two exports racing a row retry can therefore never leave stale
// evidence labelled as current, whichever finishes last.
//
// The revision and every row in both files are read from one repeatable-read
// snapshot, so the files under exports/<revision>/ describe exactly that
// revision. Without it an export racing a retry wrote rows read after the
// revision moved under the old revision's key, replacing evidence that had
// already been published for it (found by the live export-race harness).
func (a *Activities) ExportJobResults(ctx context.Context, in ExportJobResultsInput) error {
	bucket := os.Getenv("MINIO_BUCKET")
	if bucket == "" {
		bucket = "migration"
	}

	var orgID, tplID int64
	var tplVer int32
	if err := a.d.DB.QueryRow(ctx,
		`SELECT org_id, rule_template_id, rule_template_version FROM jobs WHERE id = $1`,
		in.JobID,
	).Scan(&orgID, &tplID, &tplVer); err != nil {
		return fmt.Errorf("load job for export: %w", err)
	}

	var cols []template.ExportColumn
	if tplOut, err := a.LoadTemplate(ctx, LoadTemplateInput{
		OrgID: orgID, RuleTemplateID: tplID, TemplateVersion: tplVer,
	}); err == nil && tplOut.Template.Export != nil {
		cols = tplOut.Template.Export.Columns
	}

	snap, err := a.snapshotResults(ctx, in.JobID, cols)
	if err != nil {
		return err
	}
	defer snap.remove()
	revision := snap.Revision

	allKey := fmt.Sprintf("jobs/%d/exports/%d/results.csv", in.JobID, revision)
	failedKey := fmt.Sprintf("jobs/%d/exports/%d/results-failed.csv", in.JobID, revision)
	if _, err := connectors.PutObject(ctx, bucket, allKey, snap.AllPath, "text/csv"); err != nil {
		return fmt.Errorf("put results %s: %w", allKey, err)
	}
	if _, err := connectors.PutObject(ctx, bucket, failedKey, snap.FailedPath, "text/csv"); err != nil {
		return fmt.Errorf("put results %s: %w", failedKey, err)
	}

	ref, err := json.Marshal(map[string]any{
		"type":        "minio",
		"bucket":      bucket,
		"key":         allKey,
		"failed_key":  failedKey,
		"rows":        snap.AllRows,
		"failed_rows": snap.FailedRows,
		"revision":    revision,
	})
	if err != nil {
		return err
	}
	tag, err := a.d.DB.Exec(ctx, `
		UPDATE jobs SET results_ref = $1, export_status = 'succeeded', export_error = NULL, updated_at = now()
		WHERE id = $2
		  AND outcome_revision = $3
		  AND COALESCE((results_ref->>'revision')::bigint, -1) <= $3`, ref, in.JobID, revision)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		var current int64
		_ = a.d.DB.QueryRow(ctx, `SELECT outcome_revision FROM jobs WHERE id = $1`, in.JobID).Scan(&current)
		msg := fmt.Sprintf("row outcomes changed while exporting (revision %d, now %d); the files were not published, export again", revision, current)
		return temporal.NewNonRetryableApplicationError(msg, ErrTypeExportStale, nil)
	}
	return nil
}

// resultsSnapshot is one revision of a job's results, written to local CSV
// files from a single database snapshot.
type resultsSnapshot struct {
	Revision            int64
	AllPath, FailedPath string
	AllRows, FailedRows int64
}

func (s resultsSnapshot) remove() {
	for _, p := range []string{s.AllPath, s.FailedPath} {
		if p != "" {
			_ = os.Remove(p)
		}
	}
}

// afterExportRevisionRead runs inside the export snapshot right after the
// revision is read. Tests use it to change rows mid-export.
var afterExportRevisionRead = func(context.Context) {}

// snapshotResults reads the job's outcome revision and renders both results
// files inside one read-only repeatable-read transaction, so the files and
// the revision they are published under always agree.
func (a *Activities) snapshotResults(ctx context.Context, jobID int64, cols []template.ExportColumn) (resultsSnapshot, error) {
	var snap resultsSnapshot
	tx, err := a.d.DB.BeginTx(ctx, pgx.TxOptions{IsoLevel: pgx.RepeatableRead, AccessMode: pgx.ReadOnly})
	if err != nil {
		return snap, fmt.Errorf("begin export snapshot: %w", err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	if err := tx.QueryRow(ctx, `SELECT outcome_revision FROM jobs WHERE id = $1`, jobID).Scan(&snap.Revision); err != nil {
		return snap, fmt.Errorf("load export revision: %w", err)
	}
	afterExportRevisionRead(ctx)
	if snap.AllPath, snap.AllRows, err = writeResultsCSV(ctx, tx, jobID, cols, false); err != nil {
		return snap, err
	}
	if snap.FailedPath, snap.FailedRows, err = writeResultsCSV(ctx, tx, jobID, cols, true); err != nil {
		snap.remove()
		return resultsSnapshot{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		snap.remove()
		return resultsSnapshot{}, err
	}
	return snap, nil
}

// RecordExportStarted marks the export in progress. The export workflow owns
// export_status, so its own ordering keeps pending before the outcome.
func (a *Activities) RecordExportStarted(ctx context.Context, in ExportJobResultsInput) error {
	_, err := a.d.DB.Exec(ctx, `
		UPDATE jobs SET export_status = 'pending', export_error = NULL, updated_at = now() WHERE id = $1`,
		in.JobID)
	return err
}

type RecordExportFailureInput struct {
	JobID int64  `json:"jobId"`
	Error string `json:"error"`
}

// RecordExportFailure makes a failed export visible without changing the
// migration outcome. A previous results_ref stays but may be stale until an
// export succeeds.
//
// When the published results_ref already describes the current revision
// (another export finished first), this export's failure says nothing about
// the evidence on record: the status stays succeeded. A fenced (stale)
// export finishing after the current one therefore cannot mark a current
// export as failed (found by the live export-race harness).
func (a *Activities) RecordExportFailure(ctx context.Context, in RecordExportFailureInput) error {
	_, err := a.d.DB.Exec(ctx, `
		UPDATE jobs SET
			export_status = CASE WHEN `+publishedIsCurrent+` THEN 'succeeded' ELSE 'failed' END,
			export_error = CASE WHEN `+publishedIsCurrent+` THEN NULL ELSE $1 END,
			updated_at = now()
		WHERE id = $2`,
		in.Error, in.JobID)
	return err
}

// publishedIsCurrent is true when the job's published results describe its
// current outcome revision.
const publishedIsCurrent = `(results_ref IS NOT NULL AND COALESCE((results_ref->>'revision')::bigint, -1) = outcome_revision)`

// exportQuerier is a transaction or pool the results are read from.
type exportQuerier interface {
	Query(ctx context.Context, sql string, args ...any) (pgx.Rows, error)
}

// writeResultsCSV renders the job's rows (or only failed/unresolved ones) to
// a local temporary CSV and returns its path and row count.
func writeResultsCSV(ctx context.Context, q exportQuerier, jobID int64, cols []template.ExportColumn, failedOnly bool) (string, int64, error) {
	tmp, err := os.CreateTemp("", "job-results-*.csv")
	if err != nil {
		return "", 0, err
	}
	tmpPath := tmp.Name()
	fail := func(err error) (string, int64, error) {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return "", 0, err
	}

	w := csv.NewWriter(tmp)
	if err := w.Write(export.Headers(cols)); err != nil {
		return fail(err)
	}

	var written int64
	var after int64 = -1
	for {
		page, err := loadExportPage(ctx, q, jobID, after, failedOnly)
		if err != nil {
			return fail(err)
		}
		if len(page) == 0 {
			break
		}
		for _, row := range page {
			if err := w.Write(export.Project(row, cols)); err != nil {
				return fail(err)
			}
			written++
			after = row.Index
		}
		if len(page) < exportPageSize {
			break
		}
	}
	w.Flush()
	if err := w.Error(); err != nil {
		return fail(err)
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return "", 0, err
	}
	return tmpPath, written, nil
}

type exportRowScan struct {
	Index    int64
	Status   string
	Error    *string
	Source   []byte
	Response []byte
}

func loadExportPage(ctx context.Context, q exportQuerier, jobID, after int64, failedOnly bool) ([]export.Row, error) {
	query := `
		SELECT row_index, status::text, last_error, row_json, response_json
		FROM job_rows
		WHERE job_id = $1 AND row_index > $2`
	if failedOnly {
		query += ` AND status IN ('failed'::row_status, 'unresolved'::row_status)`
	}
	query += ` ORDER BY row_index ASC LIMIT $3`

	rows, err := q.Query(ctx, query, jobID, after, exportPageSize)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var page []export.Row
	var minIdx, maxIdx int64
	for rows.Next() {
		var s exportRowScan
		if err := rows.Scan(&s.Index, &s.Status, &s.Error, &s.Source, &s.Response); err != nil {
			return nil, err
		}
		row := export.Row{Index: s.Index, Status: s.Status, Responses: map[string]json.RawMessage{}}
		if s.Error != nil {
			row.Error = *s.Error
		}
		if len(s.Source) > 0 {
			_ = json.Unmarshal(s.Source, &row.Source)
		}
		if len(s.Response) > 0 {
			row.Responses["main"] = json.RawMessage(s.Response)
		}
		if len(page) == 0 {
			minIdx = s.Index
		}
		maxIdx = s.Index
		page = append(page, row)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if len(page) == 0 {
		return page, nil
	}

	stepRows, err := q.Query(ctx, `
		SELECT row_index, step_name, response_json
		FROM job_row_steps
		WHERE job_id = $1 AND row_index >= $2 AND row_index <= $3`,
		jobID, minIdx, maxIdx)
	if err != nil {
		return nil, err
	}
	defer stepRows.Close()
	byIndex := make(map[int64]*export.Row, len(page))
	for i := range page {
		byIndex[page[i].Index] = &page[i]
	}
	for stepRows.Next() {
		var idx int64
		var name string
		var body []byte
		if err := stepRows.Scan(&idx, &name, &body); err != nil {
			return nil, err
		}
		row, ok := byIndex[idx]
		if !ok || len(body) == 0 {
			continue
		}
		row.Responses[name] = json.RawMessage(body)
	}
	return page, stepRows.Err()
}
