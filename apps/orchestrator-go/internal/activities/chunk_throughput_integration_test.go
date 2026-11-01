//go:build integration

package activities

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strconv"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
	"go.temporal.io/sdk/testsuite"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

// DEF-009 / DEF-012 throughput evidence on the real ledger, job_rows and
// the live-count trigger (migration 0027), against an HTTP destination
// that answers after MP_CHUNK_DEST_LATENCY_MS (default 20 ms, a fast real
// API). No destination quota is configured: the figures are the engine's
// own ceiling, which the coordinated quota then caps in production.
//
//   - sequential: one chunk, one row in flight (templates without
//     execution.rows = "independent"), what a default template gets;
//   - parallel, 1 worker: 8 chunks of 500 rows at once, 16 rows each;
//   - parallel, 3 workers: 12 chunks over three Activities instances with
//     their own connection pools, as three replicas polling the chunk
//     queue; every worker must take chunks.
//
// Every row is settled exactly once (job_rows attempts, one send per
// idempotency key) and the trigger-maintained totals_json counts equal the
// row count at the end, under full concurrency.
func TestPGChunkThroughput(t *testing.T) {
	pool := testdb.New(t)
	org, tplID := testdb.Seed(t, pool)
	ctx := context.Background()

	latency := 20 * time.Millisecond
	if v := os.Getenv("MP_CHUNK_DEST_LATENCY_MS"); v != "" {
		ms, err := strconv.Atoi(v)
		if err != nil {
			t.Fatal(err)
		}
		latency = time.Duration(ms) * time.Millisecond
	}
	dest := &countingDestination{byKey: map[string]int{}}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		time.Sleep(latency)
		dest.mu.Lock()
		dest.total++
		dest.byKey[r.Header.Get("idempotency-key")]++
		n := dest.total
		dest.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusCreated)
		_, _ = fmt.Fprintf(w, `{"id":%d}`, n)
	}))
	t.Cleanup(srv.Close)
	client := srv.Client()
	client.Transport.(*http.Transport).MaxConnsPerHost = 0
	client.Transport.(*http.Transport).MaxIdleConnsPerHost = 128

	newWorker := func(name string) *Activities {
		cfg := pool.Config().Copy()
		// Three workers must fit Postgres's default 100 connections.
		cfg.MaxConns = 24
		p, err := pgxpool.NewWithConfig(ctx, cfg)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(p.Close)
		a := pgChunkActs(p, client)
		a.rowSlots = make(chan struct{}, 256)
		return a
	}
	tpl := pgChunkTemplate(srv.URL + "/v1/customers")
	chunkOf := func(from, n int) []connectors.Row {
		rows := make([]connectors.Row, n)
		for i := range rows {
			rows[i] = connectors.Row{Index: int64(from + i), Data: map[string]any{"email": fmt.Sprintf("u%d@example.test", from+i)}}
		}
		return rows
	}
	verify := func(t *testing.T, job int64, total int, before int) {
		t.Helper()
		var rows, attempts int
		if err := pool.QueryRow(ctx, `SELECT count(*), COALESCE(sum(attempts), 0) FROM job_rows WHERE job_id = $1 AND status = 'succeeded'`, job).
			Scan(&rows, &attempts); err != nil {
			t.Fatal(err)
		}
		if rows != total || attempts != total {
			t.Fatalf("job_rows: %d succeeded, %d attempts; want %d and %d", rows, attempts, total, total)
		}
		dest.mu.Lock()
		sent := dest.total - before
		dest.mu.Unlock()
		if sent != total {
			t.Fatalf("destination saw %d requests, want %d", sent, total)
		}
		tot := jobTotals(t, pool, job)
		if tot["processed"] != float64(total) || tot["total"] != float64(total) || tot["failed"] != float64(0) {
			t.Fatalf("live totals %v, want %d processed of %d", tot, total, total)
		}
	}

	type result struct {
		rows    int
		elapsed time.Duration
	}
	run := func(t *testing.T, job int64, workers []*Activities, chunks [][]connectors.Row, parallel int) result {
		t.Helper()
		dest.mu.Lock()
		before := dest.total
		dest.mu.Unlock()
		queue := make(chan []connectors.Row, len(chunks))
		for _, c := range chunks {
			queue <- c
		}
		close(queue)
		var wg sync.WaitGroup
		errs := make(chan error, len(chunks))
		took := make([]int, len(workers))
		started := time.Now()
		for w, a := range workers {
			w, a := w, a
			// Each worker polls the shared queue with its own slots, like
			// a replica on the chunk task queue (8 chunk slots here). Each
			// slot runs the real activity entry point under an activity
			// context (heartbeats, logger, attempt identity).
			for slot := 0; slot < 8; slot++ {
				wg.Add(1)
				go func() {
					defer wg.Done()
					for rows := range queue {
						env := (&testsuite.WorkflowTestSuite{}).NewTestActivityEnvironment()
						env.RegisterActivityWithOptions(a.ProcessRowChunk, RegisterOptions("ProcessRowChunk"))
						val, err := env.ExecuteActivity("ProcessRowChunk",
							ProcessRowChunkInput{JobID: job, Template: tpl, Rows: rows, Parallel: parallel})
						var out ProcessRowChunkOutput
						if err == nil {
							err = val.Get(&out)
						}
						if err != nil || int(out.Processed) != len(rows) {
							errs <- fmt.Errorf("worker %d: out=%+v err=%v", w, out, err)
							return
						}
						took[w]++
					}
				}()
			}
		}
		wg.Wait()
		elapsed := time.Since(started)
		close(errs)
		for err := range errs {
			t.Fatal(err)
		}
		total := 0
		for _, c := range chunks {
			total += len(c)
		}
		verify(t, job, total, before)
		if len(workers) > 1 {
			for w, n := range took {
				if n == 0 {
					t.Fatalf("worker %d ran no chunk: %v", w, took)
				}
			}
			t.Logf("chunks per worker: %v", took)
		}
		return result{rows: total, elapsed: elapsed}
	}
	rps := func(r result) float64 { return float64(r.rows) / r.elapsed.Seconds() }

	w1 := newWorker("w1")
	seq := run(t, testdb.Job(t, pool, org, tplID, "running", "wf-tp-seq"), []*Activities{w1}, [][]connectors.Row{chunkOf(0, 500)}, 1)
	par1 := run(t, testdb.Job(t, pool, org, tplID, "running", "wf-tp-par1"), []*Activities{w1},
		[][]connectors.Row{chunkOf(0, 500), chunkOf(500, 500), chunkOf(1000, 500), chunkOf(1500, 500),
			chunkOf(2000, 500), chunkOf(2500, 500), chunkOf(3000, 500), chunkOf(3500, 500)}, 16)
	w2, w3 := newWorker("w2"), newWorker("w3")
	var twelve [][]connectors.Row
	for i := 0; i < 12; i++ {
		twelve = append(twelve, chunkOf(i*500, 500))
	}
	par3 := run(t, testdb.Job(t, pool, org, tplID, "running", "wf-tp-par3"), []*Activities{w1, w2, w3}, twelve, 16)

	t.Logf("destination latency %s", latency)
	t.Logf("sequential (1 chunk, 1 row in flight):        %d rows in %s = %.0f rows/s", seq.rows, seq.elapsed.Round(time.Millisecond), rps(seq))
	t.Logf("parallel, 1 worker (8 chunks x 16 rows):      %d rows in %s = %.0f rows/s", par1.rows, par1.elapsed.Round(time.Millisecond), rps(par1))
	t.Logf("parallel, 3 workers (12 chunks x 16 rows):    %d rows in %s = %.0f rows/s", par3.rows, par3.elapsed.Round(time.Millisecond), rps(par3))
	if rps(seq) < 5 {
		t.Fatalf("sequential chunk slower than the per-row activity path it replaces: %.1f rows/s", rps(seq))
	}
	// Rows of one job serialise on the jobs row (the job_rows trigger
	// updates it per row, 0011/0027), one fsync-bound commit each, so the
	// parallel gain is bounded by the database, not by the chunking: a
	// floor, not a target (the figures are the evidence).
	if rps(par1) < 1.5*rps(seq) {
		t.Fatalf("parallel chunks on one worker (%.0f rows/s) are not faster than sequential (%.0f rows/s)", rps(par1), rps(seq))
	}
}
