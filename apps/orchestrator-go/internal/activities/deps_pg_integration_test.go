//go:build integration

package activities

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/batch"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

// Cross-package prerequisites (P4, ADR 0008) at the database boundary.

func refsJSON(t *testing.T, refs ...batch.DependencyRef) []byte {
	t.Helper()
	if refs == nil {
		refs = []batch.DependencyRef{}
	}
	b, err := json.Marshal(refs)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func dref(key, version string) batch.DependencyRef {
	return batch.DependencyRef{Key: key, Version: version}
}

type seededStage struct {
	batchID, stageID, jobID int64
}

// seedProvider records a package whose one file provides `provides`, with a
// job, and moves the stage to stageStatus (which fires the completion index).
func seedProvider(t *testing.T, pool *pgxpool.Pool, org, tpl, campaign int64, batchKey, stageKey, stageStatus string, provides ...batch.DependencyRef) seededStage {
	t.Helper()
	ctx := context.Background()
	var s seededStage
	if err := pool.QueryRow(ctx, `
		INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, campaign_id, batch_key)
		VALUES ($1, '{}', 'running', $2, $3, $4) RETURNING id`,
		org, fmt.Sprintf("wf-%s-%d", batchKey, time.Now().UnixNano()), campaign, batchKey).Scan(&s.batchID); err != nil {
		t.Fatal(err)
	}
	if err := pool.QueryRow(ctx, `
		INSERT INTO batch_stages (batch_id, stage_index, stage_key, file_path, template_key, status, provides)
		VALUES ($1, 0, $2, $2 || '.csv', 'customers', 'pending', $3) RETURNING id`,
		s.batchID, stageKey, refsJSON(t, provides...)).Scan(&s.stageID); err != nil {
		t.Fatal(err)
	}
	jobStatus := "succeeded"
	if stageStatus != "succeeded" {
		jobStatus = "failed"
	}
	if err := pool.QueryRow(ctx, `
		INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id,
			started_at, batch_id, batch_stage_id)
		VALUES ($1, $2, 1, '{}', $3::job_status, $4, now(), $5, $6) RETURNING id`,
		org, tpl, jobStatus, fmt.Sprintf("job-%d-%s", s.batchID, stageKey), s.batchID, s.stageID).Scan(&s.jobID); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `UPDATE batch_stages SET status = $2::batch_status, job_id = $3 WHERE id = $1`,
		s.stageID, stageStatus, s.jobID); err != nil {
		t.Fatal(err)
	}
	return s
}

// seedDependent records a running package whose pending file requires `requires`.
func seedDependent(t *testing.T, pool *pgxpool.Pool, org, campaign int64, batchKey, stageKey string, planID *int64, requires ...batch.DependencyRef) seededStage {
	t.Helper()
	ctx := context.Background()
	var s seededStage
	if err := pool.QueryRow(ctx, `
		INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, campaign_id, batch_key, plan_id)
		VALUES ($1, '{}', 'running', $2, $3, $4, $5) RETURNING id`,
		org, fmt.Sprintf("wf-dep-%s-%d", batchKey, time.Now().UnixNano()), campaign, batchKey, planID).Scan(&s.batchID); err != nil {
		t.Fatal(err)
	}
	if err := pool.QueryRow(ctx, `
		INSERT INTO batch_stages (batch_id, stage_index, stage_key, file_path, template_key, status, requires)
		VALUES ($1, 0, $2, $2 || '.csv', 'customers', 'pending', $3) RETURNING id`,
		s.batchID, stageKey, refsJSON(t, requires...)).Scan(&s.stageID); err != nil {
		t.Fatal(err)
	}
	return s
}

func claimStage(t *testing.T, a *Activities, org int64, s seededStage) ClaimStagePrerequisitesOutput {
	t.Helper()
	out, err := a.ClaimStagePrerequisites(context.Background(), ClaimStagePrerequisitesInput{OrgID: org, BatchID: s.batchID, StageRowID: s.stageID})
	if err != nil {
		t.Fatal(err)
	}
	return out
}

type claimRow struct {
	CompletionID, ProviderJobID, EvidenceRevision int64
	Source, State, Reason                         string
}

func claimsOf(t *testing.T, pool *pgxpool.Pool, stageID int64) []claimRow {
	t.Helper()
	rows, err := pool.Query(context.Background(), `
		SELECT completion_id, COALESCE(provider_job_id, 0), evidence_revision, source, state, COALESCE(affected_reason, '')
		FROM dependency_claims WHERE batch_stage_id = $1 ORDER BY id`, stageID)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	var out []claimRow
	for rows.Next() {
		var c claimRow
		if err := rows.Scan(&c.CompletionID, &c.ProviderJobID, &c.EvidenceRevision, &c.Source, &c.State, &c.Reason); err != nil {
			t.Fatal(err)
		}
		out = append(out, c)
	}
	return out
}

func completionOf(t *testing.T, pool *pgxpool.Pool, stageID int64) (id, revision int64) {
	t.Helper()
	if err := pool.QueryRow(context.Background(),
		`SELECT id, evidence_revision FROM dependency_completions WHERE batch_stage_id = $1`, stageID).Scan(&id, &revision); err != nil {
		t.Fatal(err)
	}
	return id, revision
}

// publishReconciliation records a completed reconciliation of job with the
// given verdict as the job's published one, as FinalizeReconciliation does.
func publishReconciliation(t *testing.T, pool *pgxpool.Pool, org, job int64, verdict string) int64 {
	t.Helper()
	ctx := context.Background()
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	var run, revision int64
	if err := tx.QueryRow(ctx, `
		INSERT INTO reconciliation_runs (org_id, job_id, revision, outcome_revision, mode, status)
		VALUES ($1, $2, (SELECT COALESCE(max(revision), 0) + 1 FROM reconciliation_runs WHERE job_id = $2), 0, 'receipt', 'running')
		RETURNING id, revision`, org, job).Scan(&run, &revision); err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec(ctx, `UPDATE jobs SET reconciliation_revision = $2 WHERE id = $1`, job, revision); err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec(ctx, `UPDATE reconciliation_runs SET status = 'completed', verdict = $2, finished_at = now() WHERE id = $1`, run, verdict); err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(ctx); err != nil {
		t.Fatal(err)
	}
	return run
}

// A requirement no file of the package provides is satisfied by a qualified
// completion of an earlier package in the same campaign and environment, and
// the selected evidence identity is persisted on the dependent.
func TestPGPriorPackageSatisfiesRequirement(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	a := pgActivities(pool)
	wave := newCampaign(t, pool, org, "wave")
	other := newCampaign(t, pool, org, "other")

	dep := seedDependent(t, pool, org, wave, "wave-2", "orders", nil, dref("customers", "1"))
	if g := claimStage(t, a, org, dep); g.Ready || g.Blocked || !strings.Contains(g.Reason, "nothing has completed customers@1") {
		t.Fatalf("before any provider: %+v", g)
	}
	var shown string
	if err := pool.QueryRow(context.Background(), `SELECT COALESCE(error_message, '') FROM batch_stages WHERE id = $1`, dep.stageID).Scan(&shown); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(shown, "customers@1") {
		t.Fatalf("the waiting reason is shown on the stage: %q", shown)
	}

	// Failed, cancelled and other-campaign providers never satisfy.
	seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "failed", dref("customers", "1"))
	seedProvider(t, pool, org, tpl, other, "wave-1", "customers", "succeeded", dref("customers", "1"))
	if g := claimStage(t, a, org, dep); g.Ready {
		t.Fatalf("a failed or out-of-scope provider satisfied the requirement: %+v", g)
	}

	good := seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))
	g := claimStage(t, a, org, dep)
	if !g.Ready {
		t.Fatalf("a qualified prior completion must satisfy: %+v", g)
	}
	cid, rev := completionOf(t, pool, good.stageID)
	claims := claimsOf(t, pool, dep.stageID)
	if len(claims) != 1 || claims[0].CompletionID != cid || claims[0].ProviderJobID != good.jobID ||
		claims[0].EvidenceRevision != rev || claims[0].Source != "history" || claims[0].State != "satisfied" {
		t.Fatalf("persisted evidence identity = %+v, want completion %d job %d revision %d", claims, cid, good.jobID, rev)
	}
	// A redelivered claim keeps the first evidence.
	if g := claimStage(t, a, org, dep); !g.Ready || len(claimsOf(t, pool, dep.stageID)) != 1 {
		t.Fatalf("redelivery: %+v", g)
	}

	// A plan run that completed under a tolerance rule with failed records is
	// partial: it never satisfies another package.
	plan := newPlan(t, pool, org, "billing", 1, &wave, "1")
	var runJob int64
	if err := pool.QueryRow(context.Background(), `
		INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id, campaign_id)
		VALUES ($1, $2, 1, '{}', 'failed', 'wf-partial', $3) RETURNING id`, org, tpl, wave).Scan(&runJob); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(context.Background(), `
		INSERT INTO plan_runs (org_id, plan_id, step_key, status, job_id, finished_at) VALUES ($1, $2, 'accounts', 'completed', $3, now())`,
		org, plan, runJob); err != nil {
		t.Fatal(err)
	}
	partial := seedDependent(t, pool, org, wave, "wave-3", "invoices", nil, dref("accounts", "1"))
	if g := claimStage(t, a, org, partial); g.Ready || !g.Blocked || !strings.Contains(g.Reason, "partial execution never satisfies another package") {
		t.Fatalf("a partial completion satisfied a cross-package requirement: %+v", g)
	}
}

// Under a plan's 'reconciled' policy a completion qualifies only with a
// clean published reconciliation; discrepancies block.
func TestPGReconciledPolicyNeedsCleanReconciliation(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	a := pgActivities(pool)
	wave := newCampaign(t, pool, org, "wave")
	plan := newPlan(t, pool, org, "billing", 1, &wave, "1")
	if _, err := pool.Exec(context.Background(), `UPDATE plans SET completion_policy = 'reconciled' WHERE id = $1`, plan); err == nil {
		t.Fatal("a published plan's completion policy must be frozen")
	}
	var reconciled int64
	if err := pool.QueryRow(context.Background(), `
		INSERT INTO plans (org_id, plan_key, version, name, status, campaign_id, completion_policy)
		VALUES ($1, 'strict-plan', 1, 'Strict', 'draft', $2, 'reconciled') RETURNING id`, org, wave).Scan(&reconciled); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(context.Background(), `UPDATE plans SET status = 'published', published_at = now() WHERE id = $1`, reconciled); err != nil {
		t.Fatal(err)
	}

	p := seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))
	dep := seedDependent(t, pool, org, wave, "wave-2", "orders", &reconciled, dref("customers", "1"))
	if g := claimStage(t, a, org, dep); g.Ready || g.Blocked || !strings.Contains(g.Reason, "awaits a clean reconciliation") {
		t.Fatalf("without reconciliation: %+v", g)
	}
	publishReconciliation(t, pool, org, p.jobID, "discrepancies")
	if g := claimStage(t, a, org, dep); g.Ready || !g.Blocked || !strings.Contains(g.Reason, "found discrepancies") {
		t.Fatalf("discrepancies must block: %+v", g)
	}
	run := publishReconciliation(t, pool, org, p.jobID, "clean")
	if g := claimStage(t, a, org, dep); !g.Ready {
		t.Fatalf("a clean reconciliation qualifies: %+v", g)
	}
	var status string
	var runID int64
	if err := pool.QueryRow(context.Background(), `SELECT reconciliation_status, reconciliation_run_id FROM dependency_completions WHERE batch_stage_id = $1`,
		p.stageID).Scan(&status, &runID); err != nil {
		t.Fatal(err)
	}
	if status != "clean" || runID != run {
		t.Fatalf("completion evidence = %s run %d, want clean run %d", status, runID, run)
	}
}

// Re-runs of one provider supersede each other (latest wins); qualified
// completions of different providers are ambiguous and refused until a
// coordinator retires one.
func TestPGMultipleProvidersAreDeterministicOrRefused(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	a := pgActivities(pool)
	wave := newCampaign(t, pool, org, "wave")

	seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))
	rerun := seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))
	dep := seedDependent(t, pool, org, wave, "wave-2", "orders", nil, dref("customers", "1"))
	if g := claimStage(t, a, org, dep); !g.Ready {
		t.Fatalf("re-runs of one provider: %+v", g)
	}
	if c := claimsOf(t, pool, dep.stageID); c[0].ProviderJobID != rerun.jobID {
		t.Fatalf("the latest re-run must be selected: claim names job %d, latest is %d", c[0].ProviderJobID, rerun.jobID)
	}

	rival := seedProvider(t, pool, org, tpl, wave, "legacy-load", "customers", "succeeded", dref("customers", "1"))
	dep2 := seedDependent(t, pool, org, wave, "wave-3", "orders", nil, dref("customers", "1"))
	g := claimStage(t, a, org, dep2)
	if g.Ready || !g.Blocked || !strings.Contains(g.Reason, "more than one qualified completion") ||
		!strings.Contains(g.Reason, "legacy-load/customers") || !strings.Contains(g.Reason, "wave-1/customers") {
		t.Fatalf("ambiguous providers must be refused with both named: %+v", g)
	}
	if len(claimsOf(t, pool, dep2.stageID)) != 0 {
		t.Fatal("nothing is chosen for an ambiguous requirement")
	}
	// The coordinator retires the rival; the requirement resolves again.
	if _, err := pool.Exec(context.Background(), `
		UPDATE dependency_completions SET execution_status = 'reopened', invalidated_at = now(),
			invalidation_reason = 'loaded into the wrong tenant', invalidated_by = 'coordinator'
		WHERE batch_stage_id = $1`, rival.stageID); err != nil {
		t.Fatal(err)
	}
	if g := claimStage(t, a, org, dep2); !g.Ready {
		t.Fatalf("after retiring the rival: %+v", g)
	}
}

// Readiness is evaluated together with recording the claim: concurrent
// claims of one stage record one evidence set; a claim racing an
// invalidation either refuses (invalidation first) or is marked affected
// (claim first) — never satisfied on withdrawn evidence.
func TestPGConcurrentClaimsAndInvalidation(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	wave := newCampaign(t, pool, org, "wave")
	p := seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))
	cid, _ := completionOf(t, pool, p.stageID)

	// 1. Eight concurrent submissions of one dependent: one evidence set, one job.
	dep := seedDependent(t, pool, org, wave, "wave-2", "orders", nil, dref("customers", "1"))
	var wg sync.WaitGroup
	errs := make(chan error, 16)
	jobs := make(chan int64, 8)
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			act := pgActivities(pool)
			g, err := act.ClaimStagePrerequisites(ctx, ClaimStagePrerequisitesInput{OrgID: org, BatchID: dep.batchID, StageRowID: dep.stageID})
			if err != nil {
				errs <- err
				return
			}
			if !g.Ready {
				errs <- fmt.Errorf("concurrent claim not ready: %+v", g)
				return
			}
			out, err := act.StartBatchStageJob(ctx, StartBatchStageJobInput{
				OrgID: org, BatchID: dep.batchID, StageRowID: dep.stageID, RuleTemplateID: tpl, RuleTemplateVersion: 1,
				Bucket: "migration", Key: fmt.Sprintf("batches/%d/stages/orders/orders.csv", dep.batchID), Filename: "orders.csv",
				Size: 1, StageKey: "orders", ETag: "e",
			})
			if err != nil {
				errs <- err
				return
			}
			jobs <- out.JobID
		}()
	}
	wg.Wait()
	close(errs)
	close(jobs)
	for err := range errs {
		t.Fatal(err)
	}
	seen := map[int64]bool{}
	for j := range jobs {
		seen[j] = true
	}
	if len(seen) != 1 || len(claimsOf(t, pool, dep.stageID)) != 1 {
		t.Fatalf("concurrent submissions created jobs %v and %d claims", seen, len(claimsOf(t, pool, dep.stageID)))
	}

	// 2. Claim first: the invalidation waits for the claim to commit and then
	// marks it affected.
	first := seedDependent(t, pool, org, wave, "wave-3", "orders", nil, dref("customers", "1"))
	act := pgActivities(pool)
	invalidated := make(chan error, 1)
	act.claimHook = func() {
		go func() {
			_, err := pool.Exec(ctx, `
				UPDATE dependency_completions SET execution_status = 'reopened', invalidated_at = now(),
					invalidation_reason = 'reopened during claim', invalidated_by = 'test' WHERE id = $1`, cid)
			invalidated <- err
		}()
		time.Sleep(300 * time.Millisecond)
		select {
		case err := <-invalidated:
			t.Errorf("the invalidation did not wait for the claim's lock (err=%v)", err)
		default:
		}
	}
	if g := claimStage(t, act, org, first); !g.Ready {
		t.Fatalf("claim that locked first: %+v", g)
	}
	if err := <-invalidated; err != nil {
		t.Fatal(err)
	}
	if c := claimsOf(t, pool, first.stageID); len(c) != 1 || c[0].State != "affected" || !strings.Contains(c[0].Reason, "reopened during claim") {
		t.Fatalf("a claim committed before the invalidation must become affected: %+v", c)
	}
	// The dependent dispatched in step 1 started on the same evidence: affected too.
	if c := claimsOf(t, pool, dep.stageID); c[0].State != "affected" {
		t.Fatalf("an already-started dependent must be marked affected: %+v", c)
	}
	// The stage claimed in this step has not started: its job is refused and the claim released.
	_, err := pgActivities(pool).StartBatchStageJob(ctx, StartBatchStageJobInput{
		OrgID: org, BatchID: first.batchID, StageRowID: first.stageID, RuleTemplateID: tpl, RuleTemplateVersion: 1,
		Bucket: "migration", Key: fmt.Sprintf("batches/%d/stages/orders/orders.csv", first.batchID), Filename: "orders.csv",
		Size: 1, StageKey: "orders", ETag: "e",
	})
	var appErr *temporal.ApplicationError
	if !errors.As(err, &appErr) || appErr.Type() != ErrTypePrerequisiteWithdrawn || !strings.Contains(err.Error(), "before this started") {
		t.Fatalf("a not-yet-started dependent must be blocked, got %v", err)
	}
	if c := claimsOf(t, pool, first.stageID); c[0].State != "released" {
		t.Fatalf("its claim is released, not left affected: %+v", c)
	}

	// 3. Invalidation first: the claim waits for it and then refuses.
	p2 := seedProvider(t, pool, org, tpl, wave, "wave-9", "products", "succeeded", dref("products", "1"))
	cid2, _ := completionOf(t, pool, p2.stageID)
	later := seedDependent(t, pool, org, wave, "wave-10", "prices", nil, dref("products", "1"))
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec(ctx, `UPDATE dependency_completions SET execution_status = 'reopened', invalidated_at = now(),
		invalidation_reason = 'reopened first' WHERE id = $1`, cid2); err != nil {
		t.Fatal(err)
	}
	result := make(chan ClaimStagePrerequisitesOutput, 1)
	go func() {
		out, err := pgActivities(pool).ClaimStagePrerequisites(ctx, ClaimStagePrerequisitesInput{OrgID: org, BatchID: later.batchID, StageRowID: later.stageID})
		if err != nil {
			t.Error(err)
		}
		result <- out
	}()
	select {
	case g := <-result:
		t.Fatalf("the claim did not wait for the uncommitted invalidation: %+v", g)
	case <-time.After(300 * time.Millisecond):
	}
	if err := tx.Commit(ctx); err != nil {
		t.Fatal(err)
	}
	if g := <-result; g.Ready || !g.Blocked || !strings.Contains(g.Reason, "reopened first") {
		t.Fatalf("a claim after the invalidation must refuse: %+v", g)
	}
	if len(claimsOf(t, pool, later.stageID)) != 0 {
		t.Fatal("no claim is recorded on withdrawn evidence")
	}
}

// A later failing reconciliation invalidates the evidence: dependents that
// have not started are blocked, started ones are marked affected; a later
// clean reconciliation restores it with a new evidence revision.
func TestPGInvalidationBlocksPendingAndMarksStarted(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	a := pgActivities(pool)
	wave := newCampaign(t, pool, org, "wave")
	p := seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))
	_, rev1 := completionOf(t, pool, p.stageID)

	started := seedDependent(t, pool, org, wave, "wave-2", "orders", nil, dref("customers", "1"))
	if g := claimStage(t, a, org, started); !g.Ready {
		t.Fatal(g)
	}
	pending := seedDependent(t, pool, org, wave, "wave-3", "invoices", nil, dref("customers", "1"))

	run := publishReconciliation(t, pool, org, p.jobID, "discrepancies")
	if c := claimsOf(t, pool, started.stageID); c[0].State != "affected" || !strings.Contains(c[0].Reason, fmt.Sprintf("reconciliation run %d", run)) {
		t.Fatalf("started dependent: %+v", c)
	}
	if g := claimStage(t, a, org, pending); g.Ready || !g.Blocked || !strings.Contains(g.Reason, "found discrepancies") {
		t.Fatalf("pending dependent must be blocked: %+v", g)
	}

	publishReconciliation(t, pool, org, p.jobID, "clean")
	_, rev3 := completionOf(t, pool, p.stageID)
	if g := claimStage(t, a, org, pending); !g.Ready {
		t.Fatalf("after a clean reconciliation: %+v", g)
	}
	c := claimsOf(t, pool, pending.stageID)
	if c[0].EvidenceRevision != rev3 || rev3 <= rev1 {
		t.Fatalf("the claim names evidence revision %d, current is %d (first was %d)", c[0].EvidenceRevision, rev3, rev1)
	}
	if c := claimsOf(t, pool, started.stageID); c[0].State != "affected" {
		t.Fatal("restoring the evidence does not clear an affected mark: a person must investigate")
	}

	// The provider's job outcome leaving 'succeeded' withdraws the evidence too.
	if _, err := pool.Exec(context.Background(), `UPDATE jobs SET status = 'running' WHERE id = $1`, p.jobID); err != nil {
		t.Fatal(err)
	}
	if c := claimsOf(t, pool, pending.stageID); c[0].State != "affected" || !strings.Contains(c[0].Reason, "no longer succeeded") {
		t.Fatalf("a job reopened for retry: %+v", c)
	}
}

// Cycles that span packages (and plans) are refused at admission; a loop
// broken by a qualified completion is admitted.
func TestPGCrossPackageCycleIsRefusedAtAdmission(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)
	wave := newCampaign(t, pool, org, "wave")

	// In flight: wave-1/customers waits for orders@1 and provides customers@1.
	inflight := seedDependent(t, pool, org, wave, "wave-1", "customers", nil, dref("orders", "1"))
	if _, err := pool.Exec(ctx, `UPDATE batch_stages SET provides = $2 WHERE id = $1`, inflight.stageID, refsJSON(t, dref("customers", "1"))); err != nil {
		t.Fatal(err)
	}
	materialize := func(key string, st StagedFile) error {
		var id int64
		if err := pool.QueryRow(ctx, `INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, campaign_id)
			VALUES ($1, '{}', 'running', $2, $3) RETURNING id`, org, "wf-"+key, wave).Scan(&id); err != nil {
			t.Fatal(err)
		}
		st.Bucket, st.Key, st.Filename, st.Size = "migration", fmt.Sprintf("batches/%d/stages/x/x.csv", id), st.File, 1
		_, err := a.MaterializeBatchStages(ctx, MaterializeBatchStagesInput{OrgID: org, BatchID: id, OnStageFailure: "stop",
			ManifestVersion: 2, BatchKey: key, Stages: []StagedFile{st}})
		return err
	}
	orders := StagedFile{StageKey: "orders", File: "orders.csv", TemplateKey: "customers",
		Requires: []batch.DependencyRef{dref("customers", "1")}, Provides: []batch.DependencyRef{dref("orders", "1")}}
	err := materialize("wave-2", orders)
	var appErr *temporal.ApplicationError
	if !errors.As(err, &appErr) || appErr.Type() != ErrTypeInvalidManifest ||
		!strings.Contains(err.Error(), "cross-package dependency cycle") ||
		!strings.Contains(err.Error(), "package wave-2/orders requires customers@1, provided by package wave-1/customers") {
		t.Fatalf("a loop across packages must be refused and explained, got %v", err)
	}

	// Through a published plan: plan step accounts requires q@1 externally.
	var plan int64
	if err := pool.QueryRow(ctx, `INSERT INTO plans (org_id, plan_key, version, name, status, campaign_id)
		VALUES ($1, 'billing', 1, 'Billing', 'draft', $2) RETURNING id`, org, wave).Scan(&plan); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO plan_steps (plan_id, step_key, ordinal, requires) VALUES ($1, 'accounts', 0, $2)`,
		plan, refsJSON(t, dref("q", "1"))); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `UPDATE plans SET status = 'published', published_at = now() WHERE id = $1`, plan); err != nil {
		t.Fatal(err)
	}
	err = materialize("wave-q", StagedFile{StageKey: "q", File: "q.csv", TemplateKey: "customers",
		Requires: []batch.DependencyRef{dref("accounts", "1")}, Provides: []batch.DependencyRef{dref("q", "1")}})
	if err == nil || !strings.Contains(err.Error(), "plan billing/accounts requires q@1, provided by package wave-q/q") {
		t.Fatalf("a loop through a plan must be refused, got %v", err)
	}

	// Once customers@1 has a qualified completion the first loop is broken:
	// orders no longer waits on the in-flight package.
	seedProvider(t, pool, org, tpl, wave, "legacy", "customers", "succeeded", dref("customers", "1"))
	if err := materialize("wave-2b", orders); err != nil {
		t.Fatalf("a requirement already met is not part of a loop: %v", err)
	}
}

// A requirement the campaign provides only at another version is refused at
// admission; one nothing provides yet is admitted and waits.
func TestPGVersionMismatchIsRefused(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)
	wave := newCampaign(t, pool, org, "wave")
	seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))

	materialize := func(key string, req batch.DependencyRef) error {
		var id int64
		if err := pool.QueryRow(ctx, `INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, campaign_id)
			VALUES ($1, '{}', 'running', $2, $3) RETURNING id`, org, "wf-"+key, wave).Scan(&id); err != nil {
			t.Fatal(err)
		}
		_, err := a.MaterializeBatchStages(ctx, MaterializeBatchStagesInput{OrgID: org, BatchID: id, OnStageFailure: "stop", ManifestVersion: 2, BatchKey: key,
			Stages: []StagedFile{{StageKey: "orders", File: "orders.csv", TemplateKey: "customers", Bucket: "migration",
				Key: fmt.Sprintf("batches/%d/stages/orders/orders.csv", id), Filename: "orders.csv", Size: 1,
				Requires: []batch.DependencyRef{req}}}})
		return err
	}
	err := materialize("wave-2", dref("customers", "2"))
	if err == nil || !strings.Contains(err.Error(), "version mismatch") || !strings.Contains(err.Error(), "provides customers only at version 1") {
		t.Fatalf("a provider at another version must be refused, got %v", err)
	}
	if err := materialize("wave-3", dref("customers", "1")); err != nil {
		t.Fatalf("matching version: %v", err)
	}
	if err := materialize("wave-4", dref("products", "1")); err != nil {
		t.Fatalf("a key nothing provides yet is admitted to wait: %v", err)
	}
	// At dispatch a version mismatch waits with the reason.
	dep := seedDependent(t, pool, org, wave, "wave-5", "orders", nil, dref("customers", "3"))
	if g := claimStage(t, a, org, dep); g.Ready || !strings.Contains(g.Reason, "complete only at version 1") {
		t.Fatalf("dispatch-time mismatch: %+v", g)
	}
}

// A published plan version is a frozen graph: edits create a new version,
// and each run claims the prerequisites of the version it was submitted to.
func TestPGGraphEditsCreateVersionsAndRunsKeepTheirs(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)
	wave := newCampaign(t, pool, org, "wave")
	v1 := newPlan(t, pool, org, "billing", 1, &wave, "1")

	if _, err := pool.Exec(ctx, `UPDATE plan_steps SET depends_on = '{}' WHERE plan_id = $1`, v1); err == nil {
		t.Fatal("a published plan's steps must not change")
	}
	if _, err := pool.Exec(ctx, `DELETE FROM plan_steps WHERE plan_id = $1`, v1); err == nil {
		t.Fatal("a published plan's steps must not be removed")
	}

	// Version 2: contacts additionally requires customers@1 from another package.
	var v2 int64
	if err := pool.QueryRow(ctx, `INSERT INTO plans (org_id, plan_key, version, name, status, campaign_id)
		VALUES ($1, 'billing', 2, 'Plan', 'draft', $2) RETURNING id`, org, wave).Scan(&v2); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO plan_steps (plan_id, step_key, ordinal, depends_on, requires) VALUES
		($1, 'accounts', 0, '{}', '[]'), ($1, 'contacts', 1, '{accounts}', $2)`, v2, refsJSON(t, dref("customers", "1"))); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `UPDATE plans SET status = 'published', published_at = now() WHERE id = $1`, v2); err != nil {
		t.Fatal(err)
	}

	newRun := func(plan int64, step string) int64 {
		var id int64
		if err := pool.QueryRow(ctx, `INSERT INTO plan_runs (org_id, plan_id, step_key, status, rule_template_id, rule_template_version, source_ref)
			VALUES ($1, $2, $3, 'waiting', $4, 1, '{"type":"minio","bucket":"b","key":"k"}') RETURNING id`, org, plan, step, tpl).Scan(&id); err != nil {
			t.Fatal(err)
		}
		return id
	}
	run1 := newRun(v1, "contacts")
	run2 := newRun(v2, "contacts")
	var accountsJob int64
	if err := pool.QueryRow(ctx, `INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id)
		VALUES ($1, $2, 1, '{}', 'succeeded', 'wf-accounts') RETURNING id`, org, tpl).Scan(&accountsJob); err != nil {
		t.Fatal(err)
	}
	var accountsRun int64
	if err := pool.QueryRow(ctx, `INSERT INTO plan_runs (org_id, plan_id, step_key, status, job_id, finished_at)
		VALUES ($1, $2, 'accounts', 'completed', $3, now()) RETURNING id`, org, v1, accountsJob).Scan(&accountsRun); err != nil {
		t.Fatal(err)
	}

	// The version 1 run needs only accounts: it starts and claims it.
	s1, err := a.StartPlanRunJob(ctx, StartPlanRunJobInput{PlanRunID: run1})
	if err != nil || s1.NotReady || s1.JobID == 0 {
		t.Fatalf("v1 run: %+v %v", s1, err)
	}
	var claimedJob int64
	var source string
	if err := pool.QueryRow(ctx, `SELECT provider_job_id, source FROM dependency_claims WHERE plan_run_id = $1 AND dependency_key = 'accounts'`,
		run1).Scan(&claimedJob, &source); err != nil {
		t.Fatal(err)
	}
	if claimedJob != accountsJob || source != "package" {
		t.Fatalf("v1 claim names job %d (%s), want the accounts run's job %d", claimedJob, source, accountsJob)
	}

	// The version 2 run also needs customers@1, which nothing provides yet.
	if g, err := a.CheckPlanRunGate(ctx, CheckPlanRunGateInput{PlanRunID: run2}); err != nil || g.Ready || !strings.Contains(g.Reason, "customers@1") {
		t.Fatalf("v2 gate: %+v %v", g, err)
	}
	if s2, err := a.StartPlanRunJob(ctx, StartPlanRunJobInput{PlanRunID: run2}); err != nil || !s2.NotReady || s2.JobID != 0 {
		t.Fatalf("v2 start must refuse without customers@1: %+v %v", s2, err)
	}
	var claims int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM dependency_claims WHERE plan_run_id = $1`, run2).Scan(&claims); err != nil || claims != 0 {
		t.Fatalf("a refused start records no claims (%d, %v)", claims, err)
	}
	p := seedProvider(t, pool, org, tpl, wave, "wave-1", "customers", "succeeded", dref("customers", "1"))
	s2, err := a.StartPlanRunJob(ctx, StartPlanRunJobInput{PlanRunID: run2})
	if err != nil || s2.NotReady || s2.JobID == 0 {
		t.Fatalf("v2 run once customers@1 completed: %+v %v", s2, err)
	}
	if err := pool.QueryRow(ctx, `SELECT provider_job_id, source FROM dependency_claims WHERE plan_run_id = $1 AND dependency_key = 'customers'`,
		run2).Scan(&claimedJob, &source); err != nil {
		t.Fatal(err)
	}
	if claimedJob != p.jobID || source != "history" {
		t.Fatalf("v2 claim names job %d (%s), want the package's job %d", claimedJob, source, p.jobID)
	}

	// Reopening the accounts completion blocks a new waiting run of the step.
	run3 := newRun(v1, "contacts")
	if _, err := pool.Exec(ctx, `UPDATE dependency_completions SET execution_status = 'reopened', invalidated_at = now(),
		invalidation_reason = 'accounts were loaded with the wrong owner' WHERE plan_run_id = $1`, accountsRun); err != nil {
		t.Fatal(err)
	}
	if g, err := a.CheckPlanRunGate(ctx, CheckPlanRunGateInput{PlanRunID: run3}); err != nil || g.Ready || !g.Blocked ||
		!strings.Contains(g.Reason, "wrong owner") {
		t.Fatalf("a reopened prerequisite must block: %+v %v", g, err)
	}
	var state string
	if err := pool.QueryRow(ctx, `SELECT state FROM dependency_claims WHERE plan_run_id = $1 AND dependency_key = 'accounts'`, run1).Scan(&state); err != nil || state != "affected" {
		t.Fatalf("the started v1 run is affected (%s, %v)", state, err)
	}
}
