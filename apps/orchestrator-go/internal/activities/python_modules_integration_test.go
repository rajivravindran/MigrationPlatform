//go:build integration

package activities

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"testing"

	"github.com/migration-platform/orchestrator/internal/testdb"
)

// LoadPythonModules reads library module versions scoped to an organization
// (DEF-006): a job's organization when only the job is known, never another
// organization's modules, and missing versions are left out.
func TestPGLoadPythonModulesIsScopedToTheOrganization(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	job := testdb.Job(t, pool, org, tpl, "running", "wf-pymod")
	other, _ := testdb.Seed(t, pool)
	ctx := context.Background()

	source := "def f(value, row):\n    return value\n"
	sum := sha256.Sum256([]byte(source))
	insert := func(orgID int64, name, version, src string) {
		t.Helper()
		var id int64
		if err := pool.QueryRow(ctx, `INSERT INTO python_modules (org_id, name) VALUES ($1, $2) RETURNING id`, orgID, name).Scan(&id); err != nil {
			t.Fatal(err)
		}
		s := sha256.Sum256([]byte(src))
		if _, err := pool.Exec(ctx, `INSERT INTO python_module_versions (module_id, version, source, sha256) VALUES ($1, $2, $3, $4)`,
			id, version, src, hex.EncodeToString(s[:])); err != nil {
			t.Fatal(err)
		}
	}
	insert(org, "helpers", "1.2.0", source)
	insert(other, "secret_helpers", "1", "def g(value, row):\n    return 'other org'\n")

	a := pgActivities(pool)
	refs := []PythonModuleRef{{Module: "helpers", Version: "1.2.0"}, {Module: "helpers", Version: "9"}, {Module: "secret_helpers", Version: "1"}}

	byOrg, err := a.LoadPythonModules(ctx, LoadPythonModulesInput{OrgID: org, Modules: refs})
	if err != nil {
		t.Fatal(err)
	}
	if len(byOrg.Modules) != 1 || byOrg.Modules[0].Module != "helpers" || byOrg.Modules[0].Version != "1.2.0" {
		t.Fatalf("by org: %+v", byOrg.Modules)
	}
	if byOrg.Modules[0].Source != source || byOrg.Modules[0].SHA256 != hex.EncodeToString(sum[:]) {
		t.Fatalf("source/checksum: %+v", byOrg.Modules[0])
	}

	byJob, err := a.LoadPythonModules(ctx, LoadPythonModulesInput{JobID: job, Modules: refs})
	if err != nil {
		t.Fatal(err)
	}
	if len(byJob.Modules) != 1 || byJob.Modules[0].Module != "helpers" {
		t.Fatalf("by job: %+v", byJob.Modules)
	}

	if _, err := a.LoadPythonModules(ctx, LoadPythonModulesInput{Modules: refs}); err == nil {
		t.Fatal("expected an error without orgId or jobId")
	}
	if _, err := a.LoadPythonModules(ctx, LoadPythonModulesInput{JobID: 999999, Modules: refs}); err == nil {
		t.Fatal("expected an error for an unknown job")
	}

	// Versions are immutable at the database level too.
	if _, err := pool.Exec(ctx, `UPDATE python_module_versions SET source = 'x' WHERE version = '1.2.0'`); err == nil {
		t.Fatal("expected the immutability trigger to refuse the update")
	}
}
