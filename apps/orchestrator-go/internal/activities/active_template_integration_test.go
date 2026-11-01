//go:build integration

package activities

import (
	"context"
	"testing"
	"time"

	"github.com/migration-platform/orchestrator/internal/testdb"
)

// DEF-016: files a schedule picks up run the template's active version
// unless the schedule pins its version; a redelivered file keeps the binding
// its job was created with.
func TestPGScheduleJobsFollowTheActiveVersion(t *testing.T) {
	pool := testdb.New(t)
	org, v1 := testdb.Seed(t, pool)
	ctx := context.Background()
	a := pgActivities(pool)

	var v2 int64
	if err := pool.QueryRow(ctx, `
		INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
		SELECT org_id, template_key, 2, name, schema_json, true FROM rule_templates WHERE id = $1
		RETURNING id`, v1).Scan(&v2); err != nil {
		t.Fatal(err)
	}
	var active int64
	if err := pool.QueryRow(ctx, `SELECT rule_template_id FROM template_active_versions WHERE org_id = $1`, org).Scan(&active); err != nil {
		t.Fatal(err)
	}
	if active != v2 {
		t.Fatalf("publishing v2 must make it active, active = %d", active)
	}

	var connector int64
	if err := pool.QueryRow(ctx, `INSERT INTO connectors (org_id, name, connector_kind, config_json) VALUES ($1, 'landing', 'watched_prefix', '{}') RETURNING id`, org).Scan(&connector); err != nil {
		t.Fatal(err)
	}
	schedule := func(name string, follow bool) (id int64) {
		if err := pool.QueryRow(ctx, `INSERT INTO schedules (org_id, name, rule_template_id, rule_template_version, connector_id, spec_json, temporal_schedule_id, follow_active_version)
			VALUES ($1, $2, $3, 1, $4, '{}', $2, $5) RETURNING id`, org, name, v1, connector, follow).Scan(&id); err != nil {
			t.Fatal(err)
		}
		return id
	}
	following, pinned := schedule("following", true), schedule("pinned", false)
	start := func(s int64, key string) StartWatchObjectJobOutput {
		t.Helper()
		out, err := a.StartWatchObjectJob(ctx, StartWatchObjectJobInput{
			OrgID: org, ScheduleID: s, RuleTemplateID: v1, RuleTemplateVersion: 1, ConnectorID: connector,
			Bucket: "migration", Key: "orgs/1/incoming/" + key, ETag: "etag-" + key, Size: 20, ScheduledTime: time.Now(),
		})
		if err != nil {
			t.Fatal(err)
		}
		var jobTpl int64
		var jobVer int32
		if err := pool.QueryRow(ctx, `SELECT rule_template_id, rule_template_version FROM jobs WHERE id = $1`, out.JobID).Scan(&jobTpl, &jobVer); err != nil {
			t.Fatal(err)
		}
		if jobTpl != out.RuleTemplateID || jobVer != out.RuleTemplateVersion {
			t.Fatalf("output binding %d v%d differs from the job's %d v%d", out.RuleTemplateID, out.RuleTemplateVersion, jobTpl, jobVer)
		}
		return out
	}

	if got := start(following, "a.csv"); got.RuleTemplateID != v2 || got.RuleTemplateVersion != 2 {
		t.Fatalf("a following schedule must use the active v2: %+v", got)
	}
	if got := start(pinned, "a.csv"); got.RuleTemplateID != v1 || got.RuleTemplateVersion != 1 {
		t.Fatalf("a pinned schedule keeps v1: %+v", got)
	}

	// Roll back to v1: the next file uses v1, a redelivery keeps v2.
	if _, err := pool.Exec(ctx, `UPDATE template_active_versions SET rule_template_id = $1 WHERE org_id = $2`, v1, org); err != nil {
		t.Fatal(err)
	}
	if got := start(following, "b.csv"); got.RuleTemplateID != v1 {
		t.Fatalf("after the rollback the next file must use v1: %+v", got)
	}
	if again := start(following, "a.csv"); again.Created || again.RuleTemplateID != v2 {
		t.Fatalf("a redelivery keeps the job's original binding: %+v", again)
	}

	// Unpinned plan steps and package stages pick the active version first.
	var id int64
	var version int32
	if err := pool.QueryRow(ctx, `
		SELECT t.id, t.version FROM rule_templates t
		WHERE t.org_id = $1 AND t.template_key = 'customers' AND t.published
		ORDER BY `+ActiveFirstOrderSQL+` LIMIT 1`, org).Scan(&id, &version); err != nil {
		t.Fatal(err)
	}
	if id != v1 || version != 1 {
		t.Fatalf("active-first order picked %d v%d, want v1", id, version)
	}
}
