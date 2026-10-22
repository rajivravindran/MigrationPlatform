//go:build integration

package activities

import (
	"context"
	"encoding/json"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"
	"go.temporal.io/sdk/testsuite"

	"github.com/migration-platform/orchestrator/internal/testdb"
)

func reconcileEnv(a *Activities) *testsuite.TestActivityEnvironment {
	env := (&testsuite.WorkflowTestSuite{}).NewTestActivityEnvironment()
	env.RegisterActivity(a)
	return env
}

func newReconcileRun(t *testing.T, pool *pgxpool.Pool, org, job, revision int64) int64 {
	t.Helper()
	var id int64
	if err := pool.QueryRow(context.Background(), `
		INSERT INTO reconciliation_runs (org_id, job_id, revision, outcome_revision, mode)
		SELECT $1, $2, $3, outcome_revision, 'receipt' FROM jobs WHERE id = $2 RETURNING id`,
		org, job, revision).Scan(&id); err != nil {
		t.Fatal(err)
	}
	return id
}

// R11 on the real schema: one disposition per admitted row however many
// attempts it took, shared destination ids flagged, and the outcome-revision
// fence: a run that read an older revision is recorded stale and does not
// replace the published reconciliation.
func TestPGReconciliationCountsRowsOnceAndIsFenced(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	if _, err := pool.Exec(ctx, `UPDATE rule_templates SET schema_json = schema_json || '{"reconciliation":{"idPath":"$.id"}}'::jsonb WHERE id = $1`, tpl); err != nil {
		t.Fatal(err)
	}
	job := testdb.Job(t, pool, org, tpl, "failed", "wf-reconcile")
	if _, err := pool.Exec(ctx, `
		INSERT INTO job_rows (job_id, row_index, status, attempts, last_error, response_json) VALUES
		($1, 0, 'succeeded', 3, NULL, '{"id":"a"}'),
		($1, 1, 'succeeded', 1, NULL, '{"id":"a"}'),
		($1, 2, 'failed', 2, 'status 422: invalid email', '{"error":"invalid"}'),
		($1, 3, 'unresolved', 1, 'outcome unknown: timeout', NULL),
		($1, 4, 'succeeded', 1, NULL, '{"id":"b"}')`, job); err != nil {
		t.Fatal(err)
	}
	a := pgActivities(pool)
	env := reconcileEnv(a)

	run1 := newReconcileRun(t, pool, org, job, 1)
	if _, err := env.ExecuteActivity(a.StartReconciliation, ReconcileRunInput{RunID: run1}); err != nil {
		t.Fatal(err)
	}
	after := int64(-1)
	for {
		val, err := env.ExecuteActivity(a.ReconcilePage, ReconcilePageInput{RunID: run1, After: after, Limit: 2})
		if err != nil {
			t.Fatal(err)
		}
		var page ReconcilePageOutput
		_ = val.Get(&page)
		// A redelivered page rewrites the same rows.
		if _, err := env.ExecuteActivity(a.ReconcilePage, ReconcilePageInput{RunID: run1, After: after, Limit: 2}); err != nil {
			t.Fatal(err)
		}
		after = page.Next
		if page.Done {
			break
		}
	}
	val, err := env.ExecuteActivity(a.FinalizeReconciliation, ReconcileRunInput{RunID: run1})
	if err != nil {
		t.Fatal(err)
	}
	var fin FinalizeReconciliationOutput
	_ = val.Get(&fin)
	if fin.Status != "completed" || fin.Verdict != "discrepancies" {
		t.Fatalf("run 1: %+v", fin)
	}
	c := fin.Counts
	if c.Expected != 5 || c.Matched != 1 || c.Mismatched != 2 || c.Missing != 1 || c.Unverifiable != 1 || c.Duplicates != 2 {
		t.Fatalf("counts: %+v", c)
	}
	var published int64
	_ = pool.QueryRow(ctx, `SELECT reconciliation_revision FROM jobs WHERE id = $1`, job).Scan(&published)
	if published != 1 {
		t.Fatalf("published revision = %d, want 1", published)
	}
	var reason string
	var detail []byte
	_ = pool.QueryRow(ctx, `SELECT reason, detail_json FROM reconciliation_rows WHERE job_id = $1 AND run_id = $2 AND row_index = 0`, job, run1).Scan(&reason, &detail)
	var d map[string]any
	_ = json.Unmarshal(detail, &d)
	if d["duplicateRows"] == nil || reason == "" {
		t.Fatalf("duplicate not explained: %q %s", reason, detail)
	}
	// Finalize redelivered: same answer, nothing republished.
	val, err = env.ExecuteActivity(a.FinalizeReconciliation, ReconcileRunInput{RunID: run1})
	if err != nil {
		t.Fatal(err)
	}
	var again FinalizeReconciliationOutput
	_ = val.Get(&again)
	if again.Status != "completed" || again.Counts.Expected != 5 {
		t.Fatalf("redelivered finalize: %+v", again)
	}

	// Run 2 reads revision N; a row retry lands before it finishes.
	run2 := newReconcileRun(t, pool, org, job, 2)
	if _, err := env.ExecuteActivity(a.StartReconciliation, ReconcileRunInput{RunID: run2}); err != nil {
		t.Fatal(err)
	}
	if _, err := env.ExecuteActivity(a.ReconcilePage, ReconcilePageInput{RunID: run2, After: -1, Limit: 100}); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `UPDATE job_rows SET status = 'succeeded', attempts = 3, response_json = '{"id":"c"}' WHERE job_id = $1 AND row_index = 2`, job); err != nil {
		t.Fatal(err)
	}
	val, err = env.ExecuteActivity(a.FinalizeReconciliation, ReconcileRunInput{RunID: run2})
	if err != nil {
		t.Fatal(err)
	}
	_ = val.Get(&fin)
	if fin.Status != "stale" {
		t.Fatalf("run 2 should be stale: %+v", fin)
	}
	_ = pool.QueryRow(ctx, `SELECT reconciliation_revision FROM jobs WHERE id = $1`, job).Scan(&published)
	if published != 1 {
		t.Fatalf("a stale run replaced the published reconciliation: %d", published)
	}

	// A finished run cannot be restarted or paged.
	if _, err := env.ExecuteActivity(a.StartReconciliation, ReconcileRunInput{RunID: run2}); err == nil {
		t.Fatal("a stale run restarted")
	}
	if _, err := env.ExecuteActivity(a.ReconcilePage, ReconcilePageInput{RunID: run1, After: -1, Limit: 10}); err == nil {
		t.Fatal("a completed run was paged again")
	}
}
