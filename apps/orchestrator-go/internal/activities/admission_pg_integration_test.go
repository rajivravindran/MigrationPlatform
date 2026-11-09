//go:build integration

package activities

import (
	"context"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/migration-platform/orchestrator/internal/priority"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

func admissionActivities(pool *pgxpool.Pool, cfg AdmissionConfig) *Activities {
	return NewActivities(Deps{DB: pool, SecretsMasterKey: "0123456789abcdef0123456789abcdef", Admission: &cfg})
}

func pgJobAt(t *testing.T, pool *pgxpool.Pool, org, tpl int64, band priority.Band, status, wf string) int64 {
	t.Helper()
	var id int64
	if err := pool.QueryRow(context.Background(), `
		INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id, priority, priority_source, priority_reason)
		VALUES ($1, $2, 1, '{"type":"minio","bucket":"b","key":"k"}', $3::job_status, $4, $5, 'request', 'test')
		RETURNING id`, org, tpl, status, wf, int16(band)).Scan(&id); err != nil {
		t.Fatalf("seed job: %v", err)
	}
	return id
}

func setStatus(t *testing.T, pool *pgxpool.Pool, id int64, status string) {
	t.Helper()
	if _, err := pool.Exec(context.Background(), `UPDATE jobs SET status = $2::job_status WHERE id = $1`, id, status); err != nil {
		t.Fatal(err)
	}
}

func queueState(t *testing.T, pool *pgxpool.Pool, id int64) string {
	t.Helper()
	var s *string
	if err := pool.QueryRow(context.Background(), `SELECT queue_state FROM jobs WHERE id = $1`, id).Scan(&s); err != nil {
		t.Fatal(err)
	}
	if s == nil {
		return ""
	}
	return *s
}

// The gate on the real jobs table: capacity counts admitted work and work
// that runs outside the gate, queued jobs start highest band first, the
// fair-share counter survives between decisions (it lives in
// admission_state), and running jobs are never touched.
func TestPGAdmitJobOrdersTheQueueAndCapsRunning(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	a := admissionActivities(pool, AdmissionConfig{MaxRunning: 2, FairShareEvery: 1, PollInterval: time.Second})

	// Two jobs started before the gate existed fill the deployment.
	outside1 := pgJobAt(t, pool, org, tpl, priority.P2, "running", "wf-outside-1")
	outside2 := pgJobAt(t, pool, org, tpl, priority.P2, "running", "wf-outside-2")
	j1 := pgJobAt(t, pool, org, tpl, priority.P2, "pending", "wf-1")
	j2 := pgJobAt(t, pool, org, tpl, priority.P1, "pending", "wf-2")
	j3 := pgJobAt(t, pool, org, tpl, priority.P0, "pending", "wf-3")
	j4 := pgJobAt(t, pool, org, tpl, priority.P0, "pending", "wf-4")

	admit := func(id int64) AdmitJobOutput {
		t.Helper()
		out, err := a.AdmitJob(ctx, AdmitJobInput{JobID: id})
		if err != nil {
			t.Fatal(err)
		}
		return out
	}
	for _, id := range []int64{j1, j2, j3, j4} {
		if out := admit(id); out.Admitted {
			t.Fatalf("job %d admitted while the deployment is full", id)
		}
	}
	out := admit(j1)
	if out.Position != 4 || out.Queued != 4 || out.Running != 2 || out.MaxRunning != 2 || out.Band != "P2" {
		t.Fatalf("P2 #%d should be last of four queued behind two running: %+v", j1, out)
	}
	if out := admit(j3); out.Position != 1 {
		t.Fatalf("the oldest P0 is next: %+v", out)
	}

	// A slot frees: the oldest P0 starts, whoever polls.
	setStatus(t, pool, outside1, "succeeded")
	if out := admit(j1); out.Admitted || out.Position != 3 {
		t.Fatalf("j1 after one start: %+v", out)
	}
	if queueState(t, pool, j3) != "admitted" {
		t.Fatal("the oldest P0 was not admitted first")
	}
	if out := admit(j3); !out.Admitted {
		t.Fatal("an admitted job is told so on its next poll")
	}
	// Running work is never preempted: the other outside job still runs
	// and still counts.
	if queueState(t, pool, outside2) != "" {
		t.Fatal("a job outside the gate was queued")
	}

	// One bypass of lower-band work has been counted; the next start goes
	// to the longest-waiting lower-band job (P2 #1), not the second P0.
	setStatus(t, pool, j3, "succeeded")
	if out := admit(j4); out.Admitted {
		t.Fatalf("P0 #%d should have been passed over once by the fair-share rule: %+v", j4, out)
	}
	if queueState(t, pool, j1) != "admitted" {
		t.Fatal("fair share: the oldest lower-band job should start after one bypass")
	}
	var bypasses int
	if err := pool.QueryRow(ctx, `SELECT bypass_starts FROM admission_state`).Scan(&bypasses); err != nil || bypasses != 0 {
		t.Fatalf("fair-share counter %d (%v), want reset to 0", bypasses, err)
	}

	setStatus(t, pool, j1, "failed")
	if out := admit(j2); out.Admitted {
		t.Fatalf("P1 #%d must wait for the remaining P0: %+v", j2, out)
	}
	if queueState(t, pool, j4) != "admitted" {
		t.Fatal("the remaining P0 is next")
	}
	setStatus(t, pool, j4, "succeeded")
	if out := admit(j2); !out.Admitted {
		t.Fatalf("the last queued job starts once a slot frees: %+v", out)
	}

	var settings struct{ max, every int }
	if err := pool.QueryRow(ctx, `SELECT max_running, fair_share_every FROM admission_state`).Scan(&settings.max, &settings.every); err != nil {
		t.Fatal(err)
	}
	if settings.max != 2 || settings.every != 1 {
		t.Fatalf("recorded settings %+v", settings)
	}
	var waited int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM jobs WHERE queued_at IS NOT NULL AND admitted_at >= queued_at`).Scan(&waited); err != nil || waited != 4 {
		t.Fatalf("queued/admitted timestamps on %d jobs (%v), want 4", waited, err)
	}
}

// Without a cap the gate admits at once and nothing waits.
func TestPGAdmitJobWithoutCapAdmitsImmediately(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	a := admissionActivities(pool, AdmissionConfig{})
	pgJobAt(t, pool, org, tpl, priority.P1, "running", "wf-busy")
	id := pgJobAt(t, pool, org, tpl, priority.P2, "pending", "wf-free")
	out, err := a.AdmitJob(context.Background(), AdmitJobInput{JobID: id})
	if err != nil || !out.Admitted {
		t.Fatalf("uncapped admission: %+v %v", out, err)
	}
	if queueState(t, pool, id) != "admitted" {
		t.Fatal("not recorded as admitted")
	}
	// A job that already finished is never queued.
	done := pgJobAt(t, pool, org, tpl, priority.P1, "cancelled", "wf-done")
	capped := admissionActivities(pool, AdmissionConfig{MaxRunning: 1})
	if out, err := capped.AdmitJob(context.Background(), AdmitJobInput{JobID: done}); err != nil || !out.Admitted {
		t.Fatalf("finished job: %+v %v", out, err)
	}
	if queueState(t, pool, done) != "" {
		t.Fatal("a finished job was queued")
	}
}

// The band is recorded at admission and cannot be changed afterwards; the
// job's other columns still update.
func TestPGPriorityIsImmutable(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	id := pgJobAt(t, pool, org, tpl, priority.P2, "pending", "wf-imm")
	for _, sql := range []string{
		`UPDATE jobs SET priority = 0 WHERE id = $1`,
		`UPDATE jobs SET priority_reason = 'changed' WHERE id = $1`,
		`UPDATE jobs SET priority_source = 'schedule' WHERE id = $1`,
	} {
		_, err := pool.Exec(ctx, sql, id)
		if err == nil || !strings.Contains(err.Error(), "immutable") {
			t.Fatalf("%s: %v", sql, err)
		}
	}
	if _, err := pool.Exec(ctx, `UPDATE jobs SET status = 'running', queue_state = 'admitted' WHERE id = $1`, id); err != nil {
		t.Fatalf("other columns must still update: %v", err)
	}
	var batch int64
	if err := pool.QueryRow(ctx, `INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, priority) VALUES ($1, '{}', 'pending', 'b-imm', 0) RETURNING id`, org).Scan(&batch); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `UPDATE batches SET priority = 2 WHERE id = $1`, batch); err == nil {
		t.Fatal("a package's band changed")
	}
	if _, err := pool.Exec(ctx, `UPDATE jobs SET priority = 3 WHERE id = $1`, id); err == nil {
		t.Fatal("band 3 accepted")
	}
}

// Watched files and packages record the band the workflow decided, or the
// default; a redelivery keeps the band the first start recorded; stage
// jobs inherit their package's band; a failed metadata lookup admits
// nothing rather than a silent P1.
func TestPGWatchStartsRecordPriority(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)

	var connector, schedule int64
	if err := pool.QueryRow(ctx, `INSERT INTO connectors (org_id, name, connector_kind, config_json) VALUES ($1, 'landing', 'watched_prefix',
		'{"priority_rules":[{"pattern":"*.vip.csv","priority":"P0"}]}') RETURNING id`, org).Scan(&connector); err != nil {
		t.Fatal(err)
	}
	if err := pool.QueryRow(ctx, `INSERT INTO schedules (org_id, name, rule_template_id, rule_template_version, connector_id, spec_json, temporal_schedule_id)
		VALUES ($1, 's', $2, 1, $3, '{}', 's') RETURNING id`, org, tpl, connector).Scan(&schedule); err != nil {
		t.Fatal(err)
	}

	// The policy the workflow loads.
	pol, err := a.LoadIntakePolicy(ctx, LoadIntakePolicyInput{OrgID: org, ScheduleID: schedule, ConnectorID: connector})
	if err != nil || pol.Warning != "" || pol.Policy.Schedule != nil || len(pol.Policy.Connector.Rules) != 1 {
		t.Fatalf("policy %+v %v", pol, err)
	}
	if _, err := pool.Exec(ctx, `UPDATE schedules SET priority = 2 WHERE id = $1`, schedule); err != nil {
		t.Fatal(err)
	}
	if pol, _ = a.LoadIntakePolicy(ctx, LoadIntakePolicyInput{OrgID: org, ScheduleID: schedule, ConnectorID: connector}); pol.Policy.Schedule == nil || *pol.Policy.Schedule != priority.P2 {
		t.Fatalf("schedule band not loaded: %+v", pol)
	}
	if _, err := pool.Exec(ctx, `UPDATE connectors SET config_json = '{"priority":"urgent"}' WHERE id = $1`, connector); err != nil {
		t.Fatal(err)
	}
	if pol, _ = a.LoadIntakePolicy(ctx, LoadIntakePolicyInput{OrgID: org, ScheduleID: schedule, ConnectorID: connector}); pol.Warning == "" {
		t.Fatal("an invalid connector setting must be reported")
	}

	d, _ := priority.Decide(priority.Policy{Connector: priority.ConnectorPolicy{Rules: []priority.Rule{{Pattern: "*.vip.csv", Band: priority.P0}}}}, "a.vip.csv", "orgs/1/in/a.vip.csv")
	in := StartWatchObjectJobInput{OrgID: org, ScheduleID: schedule, RuleTemplateID: tpl, RuleTemplateVersion: 1, ConnectorID: connector,
		Bucket: "migration", Key: "orgs/1/in/a.vip.csv", ETag: "e1", Size: 3, ScheduledTime: time.Now(), Priority: &d}
	out, err := a.StartWatchObjectJob(ctx, in)
	if err != nil {
		t.Fatal(err)
	}
	var band int16
	var src, reason string
	if err := pool.QueryRow(ctx, `SELECT priority, priority_source, priority_reason FROM jobs WHERE id = $1`, out.JobID).Scan(&band, &src, &reason); err != nil {
		t.Fatal(err)
	}
	if band != 0 || src != "pattern" || !strings.Contains(reason, "*.vip.csv") || out.Priority.Band != priority.P0 {
		t.Fatalf("recorded %d %s %q, output %+v", band, src, reason, out.Priority)
	}
	// Redelivery with a different decision keeps the recorded one.
	p2 := priority.Decision{Band: priority.P2, Source: "schedule", Reason: "later"}
	in.Priority = &p2
	again, err := a.StartWatchObjectJob(ctx, in)
	if err != nil || again.JobID != out.JobID || again.Created || again.Priority.Band != priority.P0 || again.Priority.Source != "pattern" {
		t.Fatalf("redelivery %+v %v", again, err)
	}

	// Undecided, no metadata: the default.
	plain, err := a.StartWatchObjectJob(ctx, StartWatchObjectJobInput{OrgID: org, ScheduleID: schedule, RuleTemplateID: tpl, RuleTemplateVersion: 1,
		ConnectorID: connector, Bucket: "migration", Key: "orgs/1/in/b.csv", ETag: "e2", Size: 3, ScheduledTime: time.Now()})
	if err != nil || plain.Priority.Band != priority.P1 || plain.Priority.Source != "default" {
		t.Fatalf("default %+v %v", plain, err)
	}
	// Undecided with metadata to read, and no object store: an error, no job.
	before := 0
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM jobs`).Scan(&before)
	if _, err := a.StartWatchObjectJob(ctx, StartWatchObjectJobInput{OrgID: org, ScheduleID: schedule, RuleTemplateID: tpl, RuleTemplateVersion: 1,
		ConnectorID: connector, Bucket: "migration", Key: "orgs/1/in/c.csv", ETag: "e3", Size: 3, ScheduledTime: time.Now(), HasObjectMetadata: true}); err == nil {
		t.Fatal("a failed metadata lookup must not admit the file at the default band")
	}
	after := 0
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM jobs`).Scan(&after)
	if after != before {
		t.Fatal("a job was recorded although its band could not be decided")
	}

	// A package records its band; its stage jobs inherit it.
	p0 := priority.Decision{Band: priority.P0, Source: "connector", Reason: "the connector sets P0"}
	b, err := a.StartBatch(ctx, StartBatchInput{OrgID: org, ScheduleID: schedule, ConnectorID: connector, Bucket: "migration",
		Key: "orgs/1/in/pack.tar.gz", ETag: "e4", Size: 9, ScheduledTime: time.Now(), Priority: &p0})
	if err != nil || b.Priority.Band != priority.P0 {
		t.Fatalf("batch %+v %v", b, err)
	}
	var stageRow int64
	if err := pool.QueryRow(ctx, `INSERT INTO batch_stages (batch_id, stage_index, stage_key, file_path, template_key, status)
		VALUES ($1, 0, 'customers', 'customers.csv', 'customers', 'pending') RETURNING id`, b.BatchID).Scan(&stageRow); err != nil {
		t.Fatal(err)
	}
	stage, err := a.StartBatchStageJob(ctx, StartBatchStageJobInput{OrgID: org, BatchID: b.BatchID, StageRowID: stageRow, ScheduleID: schedule,
		RuleTemplateID: tpl, RuleTemplateVersion: 1, Bucket: "migration", Key: "batches/" + strconv.FormatInt(b.BatchID, 10) + "/stages/customers/customers.csv",
		Filename: "customers.csv", Size: 3, StageKey: "customers"})
	if err != nil {
		t.Fatal(err)
	}
	if err := pool.QueryRow(ctx, `SELECT priority, priority_source FROM jobs WHERE id = $1`, stage.JobID).Scan(&band, &src); err != nil {
		t.Fatal(err)
	}
	if band != 0 || src != "package" {
		t.Fatalf("stage job band %d from %s, want P0 from its package", band, src)
	}
}
