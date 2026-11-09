//go:build recordhistory

package workflows

import (
	"context"
	"math/rand"
	"os"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/api/enums/v1"
	historypb "go.temporal.io/api/history/v1"
	"go.temporal.io/api/temporalproto"
	"go.temporal.io/sdk/client"
	"go.temporal.io/sdk/worker"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/template"
)

// TestRecordParallelRowsHistory records testdata/p5_parallel_rows.json from
// a real Temporal server so TestParallelRowsHistoryReplays can prove the
// bounded-parallel path is replay-deterministic. Run against a disposable
// dev server only:
//
//	docker run -d --rm --name temporal-dev --entrypoint temporal -p 127.0.0.1:57233:7233 \
//	  temporalio/auto-setup:1.25.2 server start-dev --ip 0.0.0.0 --headless
//	RECORD_TEMPORAL_ADDRESS=127.0.0.1:57233 go test -tags recordhistory -run TestRecordParallelRowsHistory ./internal/workflows/
func TestRecordParallelRowsHistory(t *testing.T) {
	addr := os.Getenv("RECORD_TEMPORAL_ADDRESS")
	if addr == "" {
		t.Skip("RECORD_TEMPORAL_ADDRESS not set")
	}
	c, err := client.Dial(client.Options{HostPort: addr})
	require.NoError(t, err)
	defer c.Close()

	const queue = "p5-record-parallel-rows"
	tpl := twoStepTemplate(&template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 3})
	stub := &stubActivities{tpl: tpl, rows: makeRows(9)}
	rec := newRowRecorder()
	rng := rand.New(rand.NewSource(7))
	rec.callDelay = 0
	call := func(ctx context.Context, in activities.CallEndpointInput) (activities.CallEndpointOutput, error) {
		// Uneven latencies so completions interleave out of dispatch order.
		time.Sleep(time.Duration(5+rng.Intn(40)) * time.Millisecond)
		return rec.CallEndpoint(ctx, in)
	}

	w := worker.New(c, queue, worker.Options{})
	w.RegisterWorkflow(MigrationWorkflow)
	w.RegisterActivityWithOptions(stub.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	registerAdmitAlways(w)
	w.RegisterActivityWithOptions(stub.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
	w.RegisterActivityWithOptions(stub.Ingest, activities.RegisterOptions("Ingest"))
	w.RegisterActivityWithOptions(call, activities.RegisterOptions("CallEndpoint"))
	w.RegisterActivityWithOptions(rec.PersistOutcome, activities.RegisterOptions("PersistOutcome"))
	w.RegisterActivityWithOptions(stub.PersistStepOutcome, activities.RegisterOptions("PersistStepOutcome"))
	w.RegisterActivityWithOptions(stub.PublishProgress, activities.RegisterOptions("PublishProgress"))
	w.RegisterActivityWithOptions(stub.FinalizeJob, activities.RegisterOptions("FinalizeJob"))
	w.RegisterActivityWithOptions(func(context.Context, activities.ExportJobResultsInput) error { return nil },
		activities.RegisterOptions("RecordExportStarted"))
	w.RegisterActivityWithOptions(stub.ExportJobResults, activities.RegisterOptions("ExportJobResults"))
	w.RegisterActivityWithOptions(func(context.Context, activities.RecordExportFailureInput) error { return nil },
		activities.RegisterOptions("RecordExportFailure"))
	require.NoError(t, w.Start())
	defer w.Stop()

	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	run, err := c.ExecuteWorkflow(ctx, client.StartWorkflowOptions{
		ID: "p5-parallel-rows-" + time.Now().Format("150405.000"), TaskQueue: queue,
	}, MigrationWorkflow, MigrationWorkflowInput{
		OrgID: 1, JobID: 9, RuleTemplateID: 3, RuleTemplateVersion: 1, SourceRef: map[string]any{"type": "csv"},
	})
	require.NoError(t, err)
	var result MigrationWorkflowResult
	require.NoError(t, run.Get(ctx, &result))
	require.EqualValues(t, 9, result.Processed)
	require.Greater(t, rec.maxInFlight, 1, "the recorded run must actually overlap rows")

	hist := &historypb.History{}
	it := c.GetWorkflowHistory(ctx, run.GetID(), run.GetRunID(), false, enums.HISTORY_EVENT_FILTER_TYPE_ALL_EVENT)
	for it.HasNext() {
		ev, err := it.Next()
		require.NoError(t, err)
		hist.Events = append(hist.Events, ev)
	}
	raw, err := temporalproto.CustomJSONMarshalOptions{Indent: "  "}.Marshal(hist)
	require.NoError(t, err)
	require.NoError(t, os.WriteFile("testdata/p5_parallel_rows.json", raw, 0o644))
	t.Logf("recorded %d events, max rows in flight %d", len(hist.Events), rec.maxInFlight)
}
