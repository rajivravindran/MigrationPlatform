//go:build integration

package activities

import (
	"context"
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/migration-platform/orchestrator/internal/batch"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

// installUAT records the installation environment as the API does at startup.
func installUAT(t *testing.T, pool *pgxpool.Pool) {
	t.Helper()
	if _, err := pool.Exec(context.Background(),
		`INSERT INTO installation (installation_id, environment) VALUES (gen_random_uuid(), 'uat')`); err != nil {
		t.Fatal(err)
	}
}

func newCampaign(t *testing.T, pool *pgxpool.Pool, org int64, key string) int64 {
	t.Helper()
	var id int64
	if err := pool.QueryRow(context.Background(),
		`INSERT INTO campaigns (org_id, campaign_key, name) VALUES ($1, $2, $2) RETURNING id`, org, key).Scan(&id); err != nil {
		t.Fatal(err)
	}
	return id
}

// newPlan inserts a published plan version whose step "contacts" depends on
// "accounts", with accounts providing dependency version accountsVersion.
func newPlan(t *testing.T, pool *pgxpool.Pool, org int64, key string, version int, campaign *int64, accountsVersion string) int64 {
	t.Helper()
	ctx := context.Background()
	var id int64
	if err := pool.QueryRow(ctx, `
		INSERT INTO plans (org_id, plan_key, version, name, status, campaign_id)
		VALUES ($1, $2, $3, 'Plan', 'draft', $4) RETURNING id`, org, key, version, campaign).Scan(&id); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO plan_steps (plan_id, step_key, ordinal, depends_on, dependency_version) VALUES
		  ($1, 'accounts', 0, '{}', $2), ($1, 'contacts', 1, '{accounts}', '1')`, id, accountsVersion); err != nil {
		t.Fatal(err)
	}
	// Steps are written while the plan is a draft; publishing freezes them.
	if _, err := pool.Exec(ctx, `UPDATE plans SET status = 'published', published_at = now() WHERE id = $1`, id); err != nil {
		t.Fatal(err)
	}
	return id
}

func newPlanRun(t *testing.T, pool *pgxpool.Pool, org, plan int64, step, status string) int64 {
	t.Helper()
	var id int64
	if err := pool.QueryRow(context.Background(), `
		INSERT INTO plan_runs (org_id, plan_id, step_key, status, finished_at)
		VALUES ($1, $2, $3, $4, CASE WHEN $4 IN ('completed', 'failed') THEN now() END) RETURNING id`,
		org, plan, step, status).Scan(&id); err != nil {
		t.Fatal(err)
	}
	return id
}

// Dependency completion is scoped to campaign + environment + dependency
// version (product plan, confirmed decisions).
func TestPGPlanGateScopesCompletion(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, _ := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)
	gate := func(run int64) CheckPlanRunGateOutput {
		t.Helper()
		out, err := a.CheckPlanRunGate(ctx, CheckPlanRunGateInput{PlanRunID: run})
		if err != nil {
			t.Fatal(err)
		}
		return out
	}

	// Same campaign, environment and version: the completion counts.
	v1 := newPlan(t, pool, org, "billing", 1, nil, "1")
	waiting := newPlanRun(t, pool, org, v1, "contacts", "waiting")
	if g := gate(waiting); g.Ready || g.Reason != "waiting for accounts to complete" {
		t.Fatalf("before any completion: %+v", g)
	}
	newPlanRun(t, pool, org, v1, "accounts", "completed")
	if g := gate(waiting); !g.Ready {
		t.Fatalf("completion in scope must satisfy: %+v", g)
	}

	// Plan version 2 requires accounts at dependency version 2: the version 1
	// completion does not count, and the reason says so.
	v2 := newPlan(t, pool, org, "billing", 2, nil, "2")
	waiting2 := newPlanRun(t, pool, org, v2, "contacts", "waiting")
	if g := gate(waiting2); g.Ready || !strings.Contains(g.Reason, "accounts version 2 (completed only at version 1)") {
		t.Fatalf("an older dependency version must not satisfy: %+v", g)
	}
	newPlanRun(t, pool, org, v2, "accounts", "completed")
	if g := gate(waiting2); !g.Ready {
		t.Fatalf("completion at the required version must satisfy: %+v", g)
	}

	// Another campaign or another environment never satisfies. The schema
	// cannot produce such rows for this plan (its runs take the plan's
	// campaign; the installation stamps the environment), so they are written
	// with triggers disabled to prove the gate scopes on its own.
	other := newCampaign(t, pool, org, "other-wave")
	scoped := newPlan(t, pool, org, "scoped", 1, nil, "1")
	waiting3 := newPlanRun(t, pool, org, scoped, "contacts", "waiting")
	conn, err := pool.Acquire(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Exec(ctx, `SET session_replication_role = replica`); err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Exec(ctx, `
		INSERT INTO plan_runs (org_id, plan_id, step_key, status, finished_at, campaign_id, environment) VALUES
		  ($1, $2, 'accounts', 'completed', now(), $3, 'uat'),
		  ($1, $2, 'accounts', 'completed', now(), (SELECT campaign_id FROM plans WHERE id = $2), 'production')`,
		org, scoped, other); err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Exec(ctx, `SET session_replication_role = origin`); err != nil {
		t.Fatal(err)
	}
	conn.Release()
	if g := gate(waiting3); g.Ready {
		t.Fatalf("a completion in another campaign or environment satisfied the gate: %+v", g)
	}
	newPlanRun(t, pool, org, scoped, "accounts", "completed")
	if g := gate(waiting3); !g.Ready {
		t.Fatalf("an in-scope completion must satisfy: %+v", g)
	}
}

// Execution rows take their scope from the database, not the inserting code:
// a plan run takes the plan's campaign, a stage job its batch's, every row the
// installation environment; and neither can change afterwards.
func TestPGExecutionScopeIsStampedAndImmutable(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	wave := newCampaign(t, pool, org, "wave-1")
	other := newCampaign(t, pool, org, "wave-2")

	plan := newPlan(t, pool, org, "p", 1, &wave, "1")
	var runCampaign int64
	var runEnv string
	if err := pool.QueryRow(ctx, `
		INSERT INTO plan_runs (org_id, plan_id, step_key, campaign_id, environment)
		VALUES ($1, $2, 'accounts', $3, 'production') RETURNING campaign_id, environment`,
		org, plan, other).Scan(&runCampaign, &runEnv); err != nil {
		t.Fatal(err)
	}
	if runCampaign != wave || runEnv != "uat" {
		t.Fatalf("plan run scope = %d/%s, want the plan's campaign %d and the installation's uat", runCampaign, runEnv, wave)
	}

	var batchID int64
	if err := pool.QueryRow(ctx, `INSERT INTO batches (org_id, source_ref, campaign_id) VALUES ($1, '{}', $2) RETURNING id`,
		org, wave).Scan(&batchID); err != nil {
		t.Fatal(err)
	}
	var jobCampaign int64
	if err := pool.QueryRow(ctx, `
		INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, temporal_workflow_id, batch_id, campaign_id)
		VALUES ($1, $2, 1, '{}', 'wf-scope', $3, $4) RETURNING campaign_id`, org, tpl, batchID, other).Scan(&jobCampaign); err != nil {
		t.Fatal(err)
	}
	if jobCampaign != wave {
		t.Fatalf("stage job campaign = %d, want its batch's %d", jobCampaign, wave)
	}
	var defaultCampaign, jobDefault int64
	if err := pool.QueryRow(ctx, `SELECT org_default_campaign($1)`, org).Scan(&defaultCampaign); err != nil {
		t.Fatal(err)
	}
	jobDefaultID := testdb.Job(t, pool, org, tpl, "pending", "wf-default")
	if err := pool.QueryRow(ctx, `SELECT campaign_id FROM jobs WHERE id = $1`, jobDefaultID).Scan(&jobDefault); err != nil {
		t.Fatal(err)
	}
	if jobDefault != defaultCampaign {
		t.Fatalf("a job submitted without a campaign must be in the default campaign")
	}

	if _, err := pool.Exec(ctx, `UPDATE jobs SET campaign_id = $2 WHERE id = $1`, jobDefaultID, other); err == nil {
		t.Fatal("a job's campaign must not change")
	}
	if _, err := pool.Exec(ctx, `UPDATE batches SET environment = 'production' WHERE id = $1`, batchID); err == nil {
		t.Fatal("a batch's environment must not change")
	}
	// Another organization's campaign is refused by the composite key.
	var org2 int64
	if err := pool.QueryRow(ctx, `INSERT INTO organizations (name) VALUES ('second') RETURNING id`).Scan(&org2); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO batches (org_id, source_ref, campaign_id) VALUES ($1, '{}', $2)`, org2, wave); err == nil {
		t.Fatal("a batch must not reference another organization's campaign")
	}
}

// P1 binding: a v2 package pins the template version and digest it names and
// the content digest verified at unpack; the binding is persisted once and a
// redelivery cannot move it.
func TestPGMaterializeBindsPinnedPackage(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)
	if _, err := pool.Exec(ctx, `INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
		VALUES ($1, 'customers', 2, 'Customers', '{"v": 2}', true)`, org); err != nil {
		t.Fatal(err)
	}
	var v1Digest string
	if err := pool.QueryRow(ctx, `SELECT `+TemplateDigestSQL+` FROM rule_templates WHERE id = $1`, tpl).Scan(&v1Digest); err != nil {
		t.Fatal(err)
	}
	newBatch := func(campaign *int64) int64 {
		var id int64
		if err := pool.QueryRow(ctx, `INSERT INTO batches (org_id, source_ref, status, campaign_id) VALUES ($1, '{}', 'running', $2) RETURNING id`,
			org, campaign).Scan(&id); err != nil {
			t.Fatal(err)
		}
		return id
	}
	sha := strings.Repeat("ab", 32)
	stage := StagedFile{
		StageKey: "customers", File: "customers.csv", TemplateKey: "customers", OnFailure: "stop",
		Bucket: "migration", Key: "batches/x/customers.csv", Filename: "customers.csv", Size: 3,
		SHA256: sha, TemplateVersion: 1, TemplateDigest: v1Digest,
		Provides: []batch.DependencyRef{{Key: "customers", Version: "1"}},
	}
	input := func(batchID int64, st StagedFile, plan *batch.PlanRef) MaterializeBatchStagesInput {
		return MaterializeBatchStagesInput{OrgID: org, BatchID: batchID, OnStageFailure: "stop", Stages: []StagedFile{st},
			ManifestVersion: 2, BatchKey: "wave-1", Plan: plan}
	}

	b := newBatch(nil)
	first, err := a.MaterializeBatchStages(ctx, input(b, stage, nil))
	if err != nil {
		t.Fatal(err)
	}
	got := first.Stages[0]
	if got.RuleTemplateID != tpl || got.RuleTemplateVersion != 1 || got.TemplateDigest != v1Digest {
		t.Fatalf("pinned version 1 must be bound, not the latest: %+v", got)
	}
	var raw []byte
	var mv int
	if err := pool.QueryRow(ctx, `SELECT binding_json, manifest_version FROM batches WHERE id = $1`, b).Scan(&raw, &mv); err != nil {
		t.Fatal(err)
	}
	var binding packageBinding
	if err := json.Unmarshal(raw, &binding); err != nil {
		t.Fatal(err)
	}
	if mv != 2 || binding.Environment == nil || *binding.Environment != "uat" || len(binding.Files) != 1 ||
		binding.Files[0].SHA256 != sha || binding.Files[0].Template.Version != 1 || binding.Files[0].Template.Digest != v1Digest ||
		len(binding.Files[0].Provides) != 1 {
		t.Fatalf("persisted binding = %s (manifest version %d)", raw, mv)
	}

	// Redelivery: same binding, binding_json untouched.
	if again, err := a.MaterializeBatchStages(ctx, input(b, stage, nil)); err != nil || !reflect.DeepEqual(again.Stages[0], first.Stages[0]) {
		t.Fatalf("redelivery changed the binding: %+v %v", again, err)
	}
	var raw2 []byte
	if err := pool.QueryRow(ctx, `SELECT binding_json FROM batches WHERE id = $1`, b).Scan(&raw2); err != nil {
		t.Fatal(err)
	}
	if string(raw2) != string(raw) {
		t.Fatalf("binding_json rewritten on redelivery")
	}
	// Different content under the same admission is a conflict.
	changed := stage
	changed.SHA256 = strings.Repeat("cd", 32)
	if _, err := a.MaterializeBatchStages(ctx, input(b, changed, nil)); err == nil || !strings.Contains(err.Error(), "admitted with content") {
		t.Fatalf("changed content must conflict: %v", err)
	}

	// A digest that does not match the pinned version is refused.
	wrong := stage
	wrong.TemplateDigest = strings.Repeat("0", 64)
	if _, err := a.MaterializeBatchStages(ctx, input(newBatch(nil), wrong, nil)); err == nil || !strings.Contains(err.Error(), "digest") {
		t.Fatalf("digest mismatch must be refused: %v", err)
	}
	// A pinned version that is not published is refused, not replaced.
	unpublished := stage
	unpublished.TemplateVersion, unpublished.TemplateDigest = 9, ""
	if _, err := a.MaterializeBatchStages(ctx, input(newBatch(nil), unpublished, nil)); err == nil || !strings.Contains(err.Error(), "version 9") {
		t.Fatalf("unpublished pin must be refused: %v", err)
	}

	// Plan reference: must be a published plan in the batch's campaign.
	wave := newCampaign(t, pool, org, "wave-1")
	newPlan(t, pool, org, "billing-wave", 1, &wave, "1")
	ref := &batch.PlanRef{Key: "billing-wave", Version: "1"}
	if _, err := a.MaterializeBatchStages(ctx, input(newBatch(nil), stage, ref)); err == nil || !strings.Contains(err.Error(), "another campaign") {
		t.Fatalf("a plan in another campaign must be refused: %v", err)
	}
	if _, err := a.MaterializeBatchStages(ctx, input(newBatch(&wave), stage, &batch.PlanRef{Key: "billing-wave", Version: "2"})); err == nil || !strings.Contains(err.Error(), "does not exist") {
		t.Fatalf("a missing plan version must be refused: %v", err)
	}
	inWave := newBatch(&wave)
	if _, err := a.MaterializeBatchStages(ctx, input(inWave, stage, ref)); err != nil {
		t.Fatal(err)
	}
	var planID *int64
	if err := pool.QueryRow(ctx, `SELECT plan_id FROM batches WHERE id = $1`, inWave).Scan(&planID); err != nil || planID == nil {
		t.Fatalf("plan binding not recorded: %v", err)
	}
}

// A plan archive's v2 template pin binds that version, not the latest; a pin
// that does not resolve records a failed run saying why.
func TestPGPlanIntakeHonoursTemplatePin(t *testing.T) {
	pool := testdb.New(t)
	installUAT(t, pool)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)
	if _, err := pool.Exec(ctx, `INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
		VALUES ($1, 'customers', 2, 'Customers', '{"source": {"type": "csv"}}', true)`, org); err != nil {
		t.Fatal(err)
	}
	plan := newPlan(t, pool, org, "intake", 1, nil, "1")
	var intake int64
	if err := pool.QueryRow(ctx, `INSERT INTO plan_intakes (org_id, plan_id, filename) VALUES ($1, $2, 'w.zip') RETURNING id`,
		org, plan).Scan(&intake); err != nil {
		t.Fatal(err)
	}
	file := func(stage string, version int32) StagedFile {
		return StagedFile{StageKey: stage, File: stage + ".csv", TemplateKey: "customers", TemplateVersion: version,
			Bucket: "migration", Key: planIntakePrefix(intake) + "/" + stage + "/" + stage + ".csv", Filename: stage + ".csv", Size: 3, ETag: "e"}
	}
	out, err := a.CreatePlanIntakeRuns(ctx, CreatePlanIntakeRunsInput{OrgID: org, IntakeID: intake,
		Files: []StagedFile{file("accounts", 1), file("contacts", 7)}})
	if err != nil {
		t.Fatal(err)
	}
	if len(out.Runs) != 1 {
		t.Fatalf("runs = %+v", out)
	}
	var tid int64
	var ver int32
	var campaign, planCampaign int64
	if err := pool.QueryRow(ctx, `SELECT r.rule_template_id, r.rule_template_version, r.campaign_id, p.campaign_id
		FROM plan_runs r JOIN plans p ON p.id = r.plan_id WHERE r.id = $1`, out.Runs[0].PlanRunID).Scan(&tid, &ver, &campaign, &planCampaign); err != nil {
		t.Fatal(err)
	}
	if tid != tpl || ver != 1 || campaign != planCampaign {
		t.Fatalf("accounts bound to template %d v%d in campaign %d, want %d v1 in %d", tid, ver, campaign, tpl, planCampaign)
	}
	var reason string
	if err := pool.QueryRow(ctx, `SELECT reason FROM plan_runs WHERE intake_id = $1 AND step_key = 'contacts' AND status = 'failed'`,
		intake).Scan(&reason); err != nil || !strings.Contains(reason, "version 7 is not a published version") {
		t.Fatalf("unresolvable pin: %q %v", reason, err)
	}
}
