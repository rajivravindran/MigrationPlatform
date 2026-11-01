//go:build integration

package activities

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/lifecycle"
	"github.com/migration-platform/orchestrator/internal/template"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

// countingDestination answers 201 and counts requests per idempotency key.
type countingDestination struct {
	mu    sync.Mutex
	byKey map[string]int
	total int
}

func newCountingDestination(t *testing.T) (*countingDestination, *httptest.Server) {
	d := &countingDestination{byKey: map[string]int{}}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.ReadAll(r.Body)
		d.mu.Lock()
		d.total++
		d.byKey[r.Header.Get("idempotency-key")]++
		n := d.total
		d.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusCreated)
		_, _ = fmt.Fprintf(w, `{"id":%d}`, n)
	}))
	t.Cleanup(srv.Close)
	return d, srv
}

// failingOutcomes loses the outcome write of some rows, as a worker that
// dies after the destination answered and before job_rows was written.
type failingOutcomes struct {
	chunkEffects
	fail func(row int64) bool
}

func (f failingOutcomes) persistOutcome(ctx context.Context, in PersistOutcomeInput) error {
	if f.fail(in.RowIndex) {
		return errors.New("worker lost")
	}
	return f.chunkEffects.persistOutcome(ctx, in)
}

func pgChunkActs(pool *pgxpool.Pool, client *http.Client) *Activities {
	a := NewActivities(Deps{DB: pool, HTTP: client, SecretsMasterKey: "0123456789abcdef0123456789abcdef"})
	a.chunkSleep = func(context.Context, time.Duration) error { return nil }
	return a
}

func pgChunkTemplate(url string) template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt", Version: 1, Name: "chunk",
		Retry:   &template.Retry{MaxAttempts: 2, Backoff: "fixed", InitialIntervalMs: 1},
		Mapping: map[string]any{"payload": map[string]any{"email": map[string]any{"$from": "email"}}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: url, IdempotencyHeader: "Idempotency-Key",
			Delivery: &template.Delivery{Mode: template.DeliveryIdempotent}},
	}
}

func pgRows(n int) []connectors.Row {
	rows := make([]connectors.Row, n)
	for i := range rows {
		rows[i] = connectors.Row{Index: int64(i), Data: map[string]any{"email": fmt.Sprintf("u%d@example.test", i)}}
	}
	return rows
}

func jobTotals(t *testing.T, pool *pgxpool.Pool, job int64) map[string]any {
	t.Helper()
	var raw []byte
	if err := pool.QueryRow(context.Background(), `SELECT totals_json FROM jobs WHERE id = $1`, job).Scan(&raw); err != nil {
		t.Fatal(err)
	}
	var m map[string]any
	if err := json.Unmarshal(raw, &m); err != nil {
		t.Fatal(err)
	}
	return m
}

// DEF-012 on the real ledger and job_rows: a chunk attempt lost after the
// destination answered (outcome never written) is retried; the retry
// counts the rows the lost attempt recorded, replays the receipts of the
// operations it sent, and sends nothing twice. A redelivery of the whole
// chunk sends nothing.
func TestPGChunkRetryAfterWorkerLossSendsNothingTwice(t *testing.T) {
	pool := testdb.New(t)
	org, tplID := testdb.Seed(t, pool)
	job := testdb.Job(t, pool, org, tplID, "running", "wf-chunk")
	dest, srv := newCountingDestination(t)
	a := pgChunkActs(pool, srv.Client())
	in := ProcessRowChunkInput{JobID: job, Template: pgChunkTemplate(srv.URL + "/v1/customers"), Rows: pgRows(10), Parallel: 10}
	ctx := context.Background()

	a.chunkFx = failingOutcomes{chunkEffects: activityChunkEffects{a}, fail: func(row int64) bool { return row >= 5 }}
	_, _, err := a.runChunk(ctx, in, chunkRun{runID: "run-A", callPrefix: "run-A:9:1"})
	if err == nil {
		t.Fatal("the lost attempt should fail")
	}
	if dest.total != 10 {
		t.Fatalf("first attempt sent %d requests, want 10", dest.total)
	}

	a.chunkFx = nil
	out, stopped, err := a.runChunk(ctx, in, chunkRun{runID: "run-A", callPrefix: "run-A:9:2"})
	if err != nil || stopped {
		t.Fatalf("retry: stopped=%v err=%v", stopped, err)
	}
	if out.Processed != 10 || out.Resumed < 5 {
		t.Fatalf("retry settled %+v, want 10 processed with the 5 recorded rows resumed", out)
	}
	if dest.total != 10 {
		t.Fatalf("destination saw %d requests after the retry, want 10 (receipts replayed)", dest.total)
	}
	for k, n := range dest.byKey {
		if n != 1 {
			t.Fatalf("idempotency key %s sent %d times", k, n)
		}
	}

	out, _, err = a.runChunk(ctx, in, chunkRun{runID: "run-A", callPrefix: "run-A:9:3"})
	if err != nil || out.Resumed != 10 || dest.total != 10 {
		t.Fatalf("redelivered chunk: out=%+v err=%v sends=%d", out, err, dest.total)
	}

	var rows, attempts int
	if err := pool.QueryRow(ctx, `SELECT count(*), COALESCE(sum(attempts), 0) FROM job_rows WHERE job_id = $1 AND status = 'succeeded'`, job).
		Scan(&rows, &attempts); err != nil {
		t.Fatal(err)
	}
	if rows != 10 || attempts != 10 {
		t.Fatalf("job_rows: %d succeeded rows, %d attempts; want 10 and 10 (one processing attempt per row)", rows, attempts)
	}
	var ops int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM operations WHERE job_id = $1 AND state = 'succeeded' AND attempts = 1`, job).Scan(&ops); err != nil {
		t.Fatal(err)
	}
	if ops != 10 {
		t.Fatalf("%d operations succeeded with one send, want 10", ops)
	}
	tot := jobTotals(t, pool, job)
	if tot["processed"] != float64(10) || tot["total"] != float64(10) || tot["failed"] != float64(0) {
		t.Fatalf("live totals %v", tot)
	}
}

// Migration 0027: live counts follow row status changes, expected mirrors
// expected_rows, execution survives a bare-count rewrite, and a terminal
// transition (and a re-finalize) records a final progress sample.
func TestPGLiveTotalsExpectedAndFinalSample(t *testing.T) {
	pool := testdb.New(t)
	org, tplID := testdb.Seed(t, pool)
	job := testdb.Job(t, pool, org, tplID, "running", "wf-live")
	a := pgActivities(pool)
	ctx := context.Background()

	put := func(row int64, status, attempt string) {
		t.Helper()
		if err := a.PersistOutcome(ctx, PersistOutcomeInput{JobID: job, RowIndex: row, Status: status, AttemptID: attempt}); err != nil {
			t.Fatal(err)
		}
	}
	for i := int64(0); i < 3; i++ {
		put(i, "succeeded", fmt.Sprintf("r:%d", i))
	}
	put(3, "failed", "r:3")
	put(4, "unresolved", "r:4")
	put(3, "failed", "r:3") // redelivery: no change
	tot := jobTotals(t, pool, job)
	if tot["processed"] != float64(3) || tot["failed"] != float64(1) || tot["unresolved"] != float64(1) || tot["total"] != float64(5) {
		t.Fatalf("live totals %v", tot)
	}
	put(3, "succeeded", "retry:3") // a retried row moves between counts
	tot = jobTotals(t, pool, job)
	if tot["processed"] != float64(4) || tot["failed"] != float64(0) || tot["total"] != float64(5) {
		t.Fatalf("after retry %v", tot)
	}

	if _, err := pool.Exec(ctx, `UPDATE jobs SET expected_rows = 12, expected_rows_basis = 'source_count' WHERE id = $1`, job); err != nil {
		t.Fatal(err)
	}
	if err := a.recordExecution(ctx, job, ExecutionProgress{Rows: "independent", MaxParallelRows: 8, Mode: ExecutionChunked,
		Chunks: ChunkProgress{Created: 1, Active: 1, Rows: 5, RowsDispatched: 5}}); err != nil {
		t.Fatal(err)
	}
	tot = jobTotals(t, pool, job)
	exec, _ := tot["execution"].(map[string]any)
	chunks, _ := exec["chunks"].(map[string]any)
	// 5 of 12 rows dispatched in 5-row chunks: 1 created + 2 to come.
	if tot["expected"] != float64(12) || exec["mode"] != "chunked" || chunks["total"] != float64(3) {
		t.Fatalf("expected/execution %v", tot)
	}
	// A writer that replaces totals with bare counts keeps both.
	if _, err := pool.Exec(ctx, `UPDATE jobs SET totals_json = '{"processed":4,"failed":0,"unresolved":1,"total":5}' WHERE id = $1`, job); err != nil {
		t.Fatal(err)
	}
	tot = jobTotals(t, pool, job)
	if tot["expected"] != float64(12) || tot["execution"] == nil {
		t.Fatalf("progress facts lost on rewrite: %v", tot)
	}

	if _, err := lifecycle.Finalize(ctx, pool, job, lifecycle.Outcome{}); err != nil {
		t.Fatal(err)
	}
	var samples int
	var committed, settled int64
	if err := pool.QueryRow(ctx, `
        SELECT count(*), max(committed_rows), max(settled_rows) FROM job_progress_samples s
        JOIN jobs j ON j.id = s.job_id AND s.sampled_at = j.finished_at WHERE s.job_id = $1`, job).
		Scan(&samples, &committed, &settled); err != nil {
		t.Fatal(err)
	}
	if samples != 1 || committed != 4 || settled != 5 {
		t.Fatalf("final sample: %d samples, committed %d, settled %d", samples, committed, settled)
	}
	tot = jobTotals(t, pool, job)
	if tot["expected"] != float64(12) || tot["execution"] == nil {
		t.Fatalf("finalize dropped progress facts: %v", tot)
	}
	// A row retry after the job finished re-finalizes it: another sample.
	put(4, "succeeded", "retry:4")
	if _, err := lifecycle.Finalize(ctx, pool, job, lifecycle.Outcome{}); err != nil {
		t.Fatal(err)
	}
	if err := pool.QueryRow(ctx, `SELECT count(*), max(committed_rows) FROM job_progress_samples WHERE job_id = $1`, job).
		Scan(&samples, &committed); err != nil {
		t.Fatal(err)
	}
	if samples != 2 || committed != 5 {
		t.Fatalf("after re-finalize: %d samples, committed %d", samples, committed)
	}
}

// The expected row count comes from a completed preflight of the same
// source version and template version when there is one.
func TestPGPreflightRecordsSeedTheExpectedCount(t *testing.T) {
	pool := testdb.New(t)
	org, tplID := testdb.Seed(t, pool)
	job := testdb.Job(t, pool, org, tplID, "running", "wf-pf")
	ctx := context.Background()
	var src int64
	if err := pool.QueryRow(ctx, `INSERT INTO sources (org_id, bucket, object_key, etag, filename, format, provenance)
        VALUES ($1, 'b', 'k', 'v1', 'f.csv', 'csv', 'upload') RETURNING id`, org).Scan(&src); err != nil {
		t.Fatal(err)
	}
	insert := func(version int, summary string) {
		t.Helper()
		if _, err := pool.Exec(ctx, `INSERT INTO preflight_runs (org_id, rule_template_id, rule_template_version, source_id, source_ref, status, summary)
            VALUES ($1, $2, $3, $4, '{}', 'completed', $5::jsonb)`, org, tplID, version, src, summary); err != nil {
			t.Fatal(err)
		}
	}
	a := pgActivities(pool)
	if _, ok := a.preflightRecords(ctx, job, src, "v1"); ok {
		t.Fatal("no preflight yet")
	}
	insert(1, `{"records": 4321, "source_version": "v0", "parse_stopped": false}`)
	if _, ok := a.preflightRecords(ctx, job, src, "v1"); ok {
		t.Fatal("a preflight of another source version must not count")
	}
	insert(2, `{"records": 999, "source_version": "v1", "parse_stopped": false}`)
	if _, ok := a.preflightRecords(ctx, job, src, "v1"); ok {
		t.Fatal("a preflight of another template version must not count")
	}
	insert(1, `{"records": 1234, "source_version": "v1", "parse_stopped": true}`)
	if _, ok := a.preflightRecords(ctx, job, src, "v1"); ok {
		t.Fatal("a preflight that stopped early must not count")
	}
	insert(1, `{"records": 1234, "source_version": "v1", "parse_stopped": false}`)
	if n, ok := a.preflightRecords(ctx, job, src, "v1"); !ok || n != 1234 {
		t.Fatalf("preflight count = %d, %v", n, ok)
	}
}
