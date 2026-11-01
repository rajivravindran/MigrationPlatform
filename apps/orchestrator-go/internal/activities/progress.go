package activities

import (
	"context"
	"encoding/json"
	"errors"

	"github.com/jackc/pgx/v5"
)

// Live job progress (DEF-008). jobs.totals_json carries:
//
//   - processed / failed / unresolved / total: maintained per row by the
//     job_rows trigger (migration 0027), so they move as rows settle;
//   - expected: the source records the job will read, mirrored from
//     jobs.expected_rows (0027) as soon as it is known;
//   - execution: how the job is being run, written here by the workflow at
//     most every few seconds.

// Execution modes reported in totals_json.execution.mode.
const (
	// ExecutionChunked: rows run in ProcessRowChunk activities that any
	// worker may execute.
	ExecutionChunked = "chunked"
	// ExecutionWorkflow: rows run one activity per call inside the job's
	// workflow (templates with $py payloads, ROW_CHUNKS=off, older runs).
	ExecutionWorkflow = "workflow"
)

// ExecutionProgress is totals_json.execution.
type ExecutionProgress struct {
	// Rows is the template's declared row ordering: sequential or independent.
	Rows string `json:"rows"`
	// MaxParallelRows is how many rows of one chunk may be in flight (1 for
	// sequential rows).
	MaxParallelRows int `json:"maxParallelRows"`
	// Mode is ExecutionChunked or ExecutionWorkflow.
	Mode string `json:"mode"`
	// MaxActiveChunks is how many chunks of the job may run at once.
	MaxActiveChunks int           `json:"maxActiveChunks,omitempty"`
	Chunks          ChunkProgress `json:"chunks"`
	// Workers is the number of distinct workers that ran this job's chunks.
	Workers int `json:"workers,omitempty"`
	// WorkerNames are those workers (host names), at most 32.
	WorkerNames []string `json:"workerNames,omitempty"`
	// IngestDone is true once the whole source has been read.
	IngestDone bool `json:"ingestDone,omitempty"`
}

// ChunkProgress counts chunks (one ingested batch each).
type ChunkProgress struct {
	// Total is Created plus, while the source is still being read and its
	// size is known, the chunks still to come at the current chunk size.
	Total  int64 `json:"total"`
	Active int64 `json:"active"`
	Done   int64 `json:"done"`
	// Created is the chunks dispatched so far.
	Created int64 `json:"created"`
	// Rows is the size of the most recent chunk.
	Rows int `json:"rows,omitempty"`
	// RowsDispatched is the source rows handed to chunks so far.
	RowsDispatched int64 `json:"rowsDispatched,omitempty"`
}

// estimateChunkTotal fills Total from the expected row count.
func estimateChunkTotal(e *ExecutionProgress, expected *int64) {
	e.Chunks.Total = e.Chunks.Created
	if e.IngestDone || expected == nil || e.Chunks.Rows <= 0 {
		return
	}
	if left := *expected - e.Chunks.RowsDispatched; left > 0 {
		e.Chunks.Total += (left + int64(e.Chunks.Rows) - 1) / int64(e.Chunks.Rows)
	}
}

// recordExecution writes totals_json.execution for a job that has not
// finished.
func (a *Activities) recordExecution(ctx context.Context, jobID int64, e ExecutionProgress) error {
	if a.d.DB == nil {
		return nil
	}
	var expected *int64
	err := a.d.DB.QueryRow(ctx, `SELECT expected_rows FROM jobs WHERE id = $1`, jobID).Scan(&expected)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil
	}
	if err != nil {
		return err
	}
	estimateChunkTotal(&e, expected)
	raw, err := json.Marshal(e)
	if err != nil {
		return err
	}
	_, err = a.d.DB.Exec(ctx, `
        UPDATE jobs SET totals_json = jsonb_set(totals_json, '{execution}', $2::jsonb, true)
        WHERE id = $1 AND status IN ('pending'::job_status, 'running'::job_status, 'paused'::job_status)`,
		jobID, raw)
	return err
}
