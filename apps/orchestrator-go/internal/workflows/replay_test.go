package workflows

import (
	"encoding/base64"
	"encoding/json"
	"os"
	"testing"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/worker"
)

// Histories recorded by the worker before the checkpointed-ingest change
// (harness runs on synthetic data) must replay unchanged, or in-flight jobs
// would fail with a nondeterminism error after a deploy.
func TestPreCheckpointHistoriesReplay(t *testing.T) {
	for _, f := range []string{"testdata/pre_r03_migration.json", "testdata/pre_r03_migration_python.json"} {
		replayer := worker.NewWorkflowReplayer()
		replayer.RegisterWorkflow(MigrationWorkflow)
		require.NoError(t, replayer.ReplayWorkflowHistoryFromJSONFile(nil, f), f)
	}
}

// p5_parallel_rows.json was recorded on a Temporal dev server (see
// record_history_test.go): 9 independent rows, a two-step chain, at most 3
// rows in flight, completions interleaved out of dispatch order. Replaying
// it proves the coroutine scheduling of the parallel path is deterministic
// and that the version marker gates it.
func TestParallelRowsHistoryReplays(t *testing.T) {
	const f = "testdata/p5_parallel_rows.json"
	raw, err := os.ReadFile(f)
	require.NoError(t, err)
	marker := base64.StdEncoding.EncodeToString([]byte(`"` + parallelRowsChange + `"`))
	require.Contains(t, string(raw), marker, "the recorded run must carry the parallel-rows version marker")

	replayer := worker.NewWorkflowReplayer()
	replayer.RegisterWorkflow(MigrationWorkflow)
	require.NoError(t, replayer.ReplayWorkflowHistoryFromJSONFile(nil, f), f)

	// The recording overlaps rows: some workflow task schedules CallEndpoint
	// for more than one row at once.
	var hist struct {
		Events []struct {
			EventType  string `json:"eventType"`
			Attributes *struct {
				ActivityType struct {
					Name string `json:"name"`
				} `json:"activityType"`
				WorkflowTaskCompletedEventID string `json:"workflowTaskCompletedEventId"`
			} `json:"activityTaskScheduledEventAttributes"`
		} `json:"events"`
	}
	require.NoError(t, json.Unmarshal(raw, &hist))
	perTask := map[string]int{}
	maxPerTask := 0
	for _, ev := range hist.Events {
		if ev.Attributes != nil && ev.Attributes.ActivityType.Name == "CallEndpoint" {
			perTask[ev.Attributes.WorkflowTaskCompletedEventID]++
			if n := perTask[ev.Attributes.WorkflowTaskCompletedEventID]; n > maxPerTask {
				maxPerTask = n
			}
		}
	}
	require.Greater(t, maxPerTask, 1, "the recorded history must contain overlapping row dispatch")
	require.LessOrEqual(t, maxPerTask, 3, "never more than maxParallelRows calls scheduled together")
}

// ws5_row_chunks.json was recorded on a Temporal dev server with three
// workers (record_row_chunks_test.go): 6,000 independent rows in 500-row
// chunks, up to 8 chunks in flight, a pause that cancelled running chunks
// and a resume. Replaying it proves the chunk runner's coroutines (dispatch,
// completion, re-queue after a stop, the progress publisher) are
// deterministic and that the version marker gates the path.
func TestRowChunksHistoryReplays(t *testing.T) {
	const f = "testdata/ws5_row_chunks.json"
	raw, err := os.ReadFile(f)
	require.NoError(t, err)
	marker := base64.StdEncoding.EncodeToString([]byte(`"` + rowChunksChange + `"`))
	require.Contains(t, string(raw), marker, "the recorded run must carry the row-chunks version marker")
	require.Contains(t, string(raw), "ProcessRowChunk")

	replayer := worker.NewWorkflowReplayer()
	replayer.RegisterWorkflow(MigrationWorkflow)
	require.NoError(t, replayer.ReplayWorkflowHistoryFromJSONFile(nil, f), f)
}
