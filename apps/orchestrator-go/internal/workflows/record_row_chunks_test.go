//go:build recordhistory

package workflows

import (
	"context"
	"fmt"
	"os"
	"sync"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/api/enums/v1"
	historypb "go.temporal.io/api/history/v1"
	"go.temporal.io/api/temporalproto"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/client"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/worker"

	"github.com/migration-platform/orchestrator/internal/activities"
)

// TestRecordRowChunksHistory runs a chunked job on a real Temporal server
// with three workers (DEF-012) and records testdata/ws5_row_chunks.json
// for TestRowChunksHistoryReplays. It proves, on the real matching
// service, that one job's chunks land on every worker, that a pause
// reaches running chunks through activity cancellation (the stopped chunk
// reports what it settled and the rest, which run first after the
// resume), that every row is settled exactly once, and that the chunk
// runner's coroutines replay deterministically.
//
//	docker run -d --rm --name temporal-dev --entrypoint temporal -p 127.0.0.1:57233:7233 \
//	  temporalio/auto-setup:1.25.2 server start-dev --ip 0.0.0.0 --headless
//	RECORD_TEMPORAL_ADDRESS=127.0.0.1:57233 go test -tags recordhistory -run TestRecordRowChunksHistory ./internal/workflows/
func TestRecordRowChunksHistory(t *testing.T) {
	addr := os.Getenv("RECORD_TEMPORAL_ADDRESS")
	if addr == "" {
		t.Skip("RECORD_TEMPORAL_ADDRESS not set")
	}
	c, err := client.Dial(client.Options{HostPort: addr})
	require.NoError(t, err)
	defer c.Close()

	const (
		queue   = "ws5-record-row-chunks"
		total   = 6000
		workers = 3
		// A chunk must outlive the heartbeat interval (the SDK sends a
		// heartbeat at most every 80% of the 10 s timeout, and the
		// cancellation rides on its response) for the pause to reach it
		// while it runs: 500 rows / 16 in flight x 300 ms = 9.4 s.
		rowCost = 300 * time.Millisecond
	)
	s := newChunkSource(independentTemplate(16), total, 8)
	stub := &s.stubActivities

	// One chunk activity per worker, with the real activity's contract:
	// heartbeats (cancellation arrives through them), rows in flight
	// finish, a cancelled chunk returns a CanceledError whose details say
	// what it settled and which rows it did not start.
	var (
		mu       sync.Mutex
		seen     = map[int64]int{}
		perWork  = make([]int, workers)
		stops    int
		firstRun = make(chan struct{})
		once     sync.Once
	)
	chunkOn := func(w int) func(ctx context.Context, in activities.ProcessRowChunkInput) (activities.ProcessRowChunkOutput, error) {
		return func(ctx context.Context, in activities.ProcessRowChunkInput) (activities.ProcessRowChunkOutput, error) {
			once.Do(func() { close(firstRun) })
			mu.Lock()
			perWork[w]++
			mu.Unlock()
			out := activities.ProcessRowChunkOutput{Worker: fmt.Sprintf("worker-%d", w)}
			beat := time.NewTicker(500 * time.Millisecond)
			defer beat.Stop()
			sem := make(chan struct{}, in.Parallel)
			var wg sync.WaitGroup
			var omu sync.Mutex
			stopped := false
			for i, r := range in.Rows {
				select {
				case <-beat.C:
					activity.RecordHeartbeat(ctx, i)
				default:
				}
				if ctx.Err() != nil {
					stopped = true
					for _, rest := range in.Rows[i:] {
						out.Remaining = append(out.Remaining, rest.Index)
					}
					break
				}
				sem <- struct{}{}
				wg.Add(1)
				go func(idx int64) {
					defer wg.Done()
					defer func() { <-sem }()
					time.Sleep(rowCost)
					mu.Lock()
					seen[idx]++
					mu.Unlock()
					omu.Lock()
					out.Processed++
					omu.Unlock()
				}(r.Index)
			}
			wg.Wait()
			if stopped {
				mu.Lock()
				stops++
				mu.Unlock()
				return out, temporal.NewCanceledError(out)
			}
			return out, nil
		}
	}

	var ws []worker.Worker
	for w := 0; w < workers; w++ {
		mw := worker.New(c, queue, worker.Options{Identity: fmt.Sprintf("worker-%d", w), DisableEagerActivities: true})
		mw.RegisterWorkflow(MigrationWorkflow)
		mw.RegisterActivityWithOptions(s.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
		registerAdmitAlways(mw)
		mw.RegisterActivityWithOptions(stub.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
		mw.RegisterActivityWithOptions(s.Ingest, activities.RegisterOptions("Ingest"))
		mw.RegisterActivityWithOptions(s.PublishProgress, activities.RegisterOptions("PublishProgress"))
		mw.RegisterActivityWithOptions(stub.FinalizeJob, activities.RegisterOptions("FinalizeJob"))
		mw.RegisterActivityWithOptions(func(context.Context, activities.ExportJobResultsInput) error { return nil },
			activities.RegisterOptions("RecordExportStarted"))
		mw.RegisterActivityWithOptions(stub.ExportJobResults, activities.RegisterOptions("ExportJobResults"))
		mw.RegisterActivityWithOptions(func(context.Context, activities.RecordExportFailureInput) error { return nil },
			activities.RegisterOptions("RecordExportFailure"))
		require.NoError(t, mw.Start())
		defer mw.Stop()
		cw := worker.New(c, activities.TaskQueueRowChunks, worker.Options{
			Identity: fmt.Sprintf("chunk-worker-%d", w), DisableWorkflowWorker: true,
			MaxConcurrentActivityExecutionSize: 4,
		})
		cw.RegisterActivityWithOptions(chunkOn(w), activities.RegisterOptions("ProcessRowChunk"))
		require.NoError(t, cw.Start())
		defer cw.Stop()
		ws = append(ws, mw, cw)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	started := time.Now()
	run, err := c.ExecuteWorkflow(ctx, client.StartWorkflowOptions{
		ID: "ws5-row-chunks-" + time.Now().Format("150405.000"), TaskQueue: queue,
	}, MigrationWorkflow, chunkInput())
	require.NoError(t, err)

	// Pause once chunks are running; resume once the pause is acknowledged
	// (every running chunk stopped).
	<-firstRun
	time.Sleep(300 * time.Millisecond)
	require.NoError(t, c.SignalWorkflow(ctx, run.GetID(), run.GetRunID(), SignalPause, ControlCommand{CommandID: "p1"}))
	var state PauseState
	require.Eventually(t, func() bool {
		v, err := c.QueryWorkflow(ctx, run.GetID(), run.GetRunID(), QueryPauseState)
		if err != nil || v.Get(&state) != nil {
			return false
		}
		return state.Paused && state.Acknowledged
	}, 30*time.Second, 100*time.Millisecond, "pause acknowledged once running chunks stopped")
	mu.Lock()
	stoppedChunks, seenAtPause := stops, len(seen)
	mu.Unlock()
	time.Sleep(time.Second)
	mu.Lock()
	seenDuringPause := len(seen)
	mu.Unlock()
	require.Equal(t, seenAtPause, seenDuringPause, "no row starts while paused")
	require.NoError(t, c.SignalWorkflow(ctx, run.GetID(), run.GetRunID(), SignalResume, ControlCommand{CommandID: "r1"}))

	var result MigrationWorkflowResult
	require.NoError(t, run.Get(ctx, &result))
	elapsed := time.Since(started)
	require.EqualValues(t, total, result.Processed)
	require.Len(t, seen, total)
	for i := int64(0); i < total; i++ {
		require.Equal(t, 1, seen[i], "row %d settled exactly once", i)
	}
	for w, n := range perWork {
		require.Greater(t, n, 0, "worker %d ran no chunk: %v", w, perWork)
	}
	require.Greater(t, stoppedChunks, 0, "the pause stopped a running chunk")
	last := s.progress[len(s.progress)-1].Execution
	require.NotNil(t, last)
	require.Equal(t, workers, last.Workers)
	require.EqualValues(t, total, last.Chunks.RowsDispatched)

	hist := &historypb.History{}
	it := c.GetWorkflowHistory(ctx, run.GetID(), run.GetRunID(), false, enums.HISTORY_EVENT_FILTER_TYPE_ALL_EVENT)
	for it.HasNext() {
		ev, err := it.Next()
		require.NoError(t, err)
		hist.Events = append(hist.Events, ev)
	}
	raw, err := temporalproto.CustomJSONMarshalOptions{Indent: "  "}.Marshal(hist)
	require.NoError(t, err)
	require.NoError(t, os.WriteFile("testdata/ws5_row_chunks.json", raw, 0o644))
	t.Logf("recorded %d events; %d rows on %d workers, chunks per worker %v, %d chunk(s) stopped by the pause, %s wall (incl. pause)",
		len(hist.Events), total, workers, perWork, stoppedChunks, elapsed.Round(time.Millisecond))
}
