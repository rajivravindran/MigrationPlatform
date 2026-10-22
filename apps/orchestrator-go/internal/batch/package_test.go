package batch_test

import (
	"archive/tar"
	"compress/gzip"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/batch"
)

func digest(s string) string {
	sum := sha256.Sum256([]byte(s))
	return hex.EncodeToString(sum[:])
}

// v2 builds a version 2 manifest from file entries (JSON objects).
func v2(files ...string) []byte {
	return []byte(fmt.Sprintf(`{"version": 2, "packageKey": "wave-1", "files": [%s]}`, strings.Join(files, ",")))
}

func v2File(id, file string, extra string) string {
	if extra != "" {
		extra = ", " + extra
	}
	return fmt.Sprintf(`{"id": %q, "path": %q, "sha256": %q, "template": {"key": "t-%s", "version": 3}%s}`,
		id, file, digest(id), id, extra)
}

func TestParsePackageV1KeepsSequentialOrder(t *testing.T) {
	p, err := batch.ParsePackage([]byte(`{
		"version": 1, "batchId": "legacy", "onStageFailure": "continue",
		"stages": [
			{"id": "c", "file": "c.csv", "templateKey": "tc"},
			{"id": "a", "file": "a.csv", "templateKey": "ta", "onStageFailure": "stop"},
			{"id": "b", "file": "b.csv", "templateKey": "tb"}
		]
	}`))
	require.NoError(t, err)
	require.Equal(t, 1, p.ManifestVersion)
	require.Equal(t, "legacy", p.PackageKey)
	require.False(t, p.UsesDependsOn(), "no dependsOn: array order, as before")
	var ids, onFail []string
	for _, f := range p.Files {
		ids = append(ids, f.ID)
		onFail = append(onFail, f.OnFailure)
		require.Zero(t, f.Template.Version, "v1 pins no version; admission binds the latest published")
		require.Empty(t, f.SHA256, "v1 declares no digest")
	}
	require.Equal(t, []string{"c", "a", "b"}, ids)
	require.Equal(t, []string{"continue", "stop", "continue"}, onFail)
	require.NoError(t, p.RequireSelfContained())
}

func TestParsePackageV1KeepsDAG(t *testing.T) {
	p, err := batch.ParsePackage([]byte(`{
		"version": 1,
		"stages": [
			{"id": "a", "file": "a.csv", "templateKey": "t"},
			{"id": "b", "file": "b.csv", "templateKey": "t", "dependsOn": ["a"]}
		]
	}`))
	require.NoError(t, err)
	require.True(t, p.UsesDependsOn())
	require.Equal(t, []string{"a"}, p.Files[1].DependsOn)
	require.Equal(t, "stop", p.OnFailure)
}

func TestParsePackageRejectsUnknownVersions(t *testing.T) {
	for raw, want := range map[string]string{
		`{"version": 3, "files": []}`:   "unsupported manifest version 3",
		`{"version": "2", "files": []}`: "unsupported manifest version",
		`{"version": 0, "stages": []}`:  "unsupported manifest version 0",
		`{"stages": []}`:                "version is required",
		`not json`:                      "manifest json",
	} {
		_, err := batch.ParsePackage([]byte(raw))
		require.ErrorContains(t, err, want, raw)
	}
}

func TestParsePackageV2DocumentedShape(t *testing.T) {
	// The design example from the product plan, with a customers provider.
	raw := []byte(`{
	  "version": 2,
	  "packageKey": "wave-1-subscriptions",
	  "plan": {"key": "billing-wave", "version": "1"},
	  "files": [
	    {
	      "id": "subscriptions",
	      "path": "subscriptions.csv",
	      "sha256": "SHA256:` + strings.ToUpper(digest("subs")) + `",
	      "template": {"key": "subscriptions", "version": 3, "digest": "` + digest("tpl") + `"},
	      "requires": [{"key": "customers", "version": "1"}],
	      "provides": [{"key": "subscriptions", "version": "1"}],
	      "onFailure": "stop"
	    },
	    {
	      "id": "customers",
	      "path": "in/customers.csv",
	      "sha256": "` + digest("cust") + `",
	      "template": {"key": "customers", "version": 1},
	      "provides": [{"key": "customers", "version": "1"}],
	      "onFailure": "continue"
	    }
	  ]
	}`)
	p, err := batch.ParsePackage(raw)
	require.NoError(t, err)
	require.Equal(t, 2, p.ManifestVersion)
	require.Equal(t, "wave-1-subscriptions", p.PackageKey)
	require.Equal(t, &batch.PlanRef{Key: "billing-wave", Version: "1"}, p.Plan)
	require.Equal(t, 1, p.Plan.PlanVersion())
	require.True(t, p.UsesDependsOn())
	subs := p.Files[0]
	require.Equal(t, []string{"customers"}, subs.DependsOn, "requires resolves to the in-package provider")
	require.Equal(t, digest("subs"), subs.SHA256, "digest normalized to lower-case hex")
	require.Equal(t, batch.TemplatePin{Key: "subscriptions", Version: 3, Digest: digest("tpl")}, subs.Template)
	require.Equal(t, "continue", p.Files[1].OnFailure)
	require.Empty(t, p.External)
}

func TestParsePackageV2WithoutEdgesIsSequential(t *testing.T) {
	p, err := batch.ParsePackage(v2(v2File("b", "b.csv", ""), v2File("a", "a.csv", "")))
	require.NoError(t, err)
	require.False(t, p.UsesDependsOn())
	require.Equal(t, "b", p.Files[0].ID)
	require.Equal(t, "stop", p.Files[0].OnFailure)
}

func TestParsePackageV2Rejections(t *testing.T) {
	prov := func(k, v string) string { return fmt.Sprintf(`"provides": [{"key": %q, "version": %q}]`, k, v) }
	req := func(k, v string) string { return fmt.Sprintf(`"requires": [{"key": %q, "version": %q}]`, k, v) }
	cases := map[string]struct {
		raw  []byte
		want string
	}{
		"duplicate id":   {v2(v2File("a", "a.csv", ""), v2File("a", "b.csv", "")), "duplicate file id"},
		"duplicate path": {v2(v2File("a", "x.csv", ""), v2File("b", "./x.csv", "")), "unsafe path"},
		"same path":      {v2(v2File("a", "x.csv", ""), v2File("b", "x.csv", "")), "same path"},
		"manifest path":  {v2(v2File("a", "manifest.json", "")), "cannot be manifest.json"},
		"traversal":      {v2(v2File("a", "../a.csv", "")), "unsafe path"},
		"bad digest": {[]byte(`{"version": 2, "packageKey": "k", "files": [
			{"id": "a", "path": "a.csv", "sha256": "abc", "template": {"key": "t", "version": 1}}]}`), "sha256"},
		"no template version": {[]byte(`{"version": 2, "packageKey": "k", "files": [
			{"id": "a", "path": "a.csv", "sha256": "` + digest("a") + `", "template": {"key": "t"}}]}`), "template.version"},
		"no template": {[]byte(`{"version": 2, "packageKey": "k", "files": [
			{"id": "a", "path": "a.csv", "sha256": "` + digest("a") + `"}]}`), "template.key"},
		"unknown field":    {[]byte(`{"version": 2, "packageKey": "k", "stages": [], "files": []}`), "unknown field"},
		"no package key":   {[]byte(`{"version": 2, "files": [` + v2File("a", "a.csv", "") + `]}`), "packageKey"},
		"no files":         {[]byte(`{"version": 2, "packageKey": "k", "files": []}`), "non-empty"},
		"bad plan ver":     {[]byte(`{"version": 2, "packageKey": "k", "plan": {"key": "p", "version": "v1"}, "files": [` + v2File("a", "a.csv", "") + `]}`), "plan.version"},
		"bad on failure":   {v2(v2File("a", "a.csv", `"onFailure": "retry"`)), "onFailure"},
		"dup provides":     {v2(v2File("a", "a.csv", prov("x", "1")), v2File("b", "b.csv", prov("x", "1"))), "both provide x@1"},
		"self require":     {v2(v2File("a", "a.csv", prov("x", "1")+", "+req("x", "1"))), "provides itself"},
		"version mismatch": {v2(v2File("a", "a.csv", prov("x", "2")), v2File("b", "b.csv", req("x", "1"))), "only at version 2"},
		"cycle": {v2(v2File("a", "a.csv", prov("x", "1")+", "+req("y", "1")),
			v2File("b", "b.csv", prov("y", "1")+", "+req("x", "1"))), "cycle"},
		"bad dep version": {v2(v2File("a", "a.csv", req("x", ""))), "version"},
		"twice listed": {v2(v2File("a", "a.csv",
			`"requires": [{"key": "x", "version": "1"}, {"key": "x", "version": "1"}]`)), "twice"},
	}
	for name, tc := range cases {
		_, err := batch.ParsePackage(tc.raw)
		require.ErrorContains(t, err, tc.want, name)
	}
}

func TestParsePackageV2ExternalRequirements(t *testing.T) {
	p, err := batch.ParsePackage(v2(v2File("orders", "orders.csv", `"requires": [{"key": "customers", "version": "1"}]`)))
	require.NoError(t, err, "a plan archive may rely on earlier packages")
	require.Equal(t, []batch.ExternalRequirement{{FileID: "orders", Ref: batch.DependencyRef{Key: "customers", Version: "1"}}}, p.External)
	require.False(t, p.UsesDependsOn())
	require.ErrorContains(t, p.RequireSelfContained(), "orders requires customers@1")
}

func TestVerifyFilesChecksContentAndPresence(t *testing.T) {
	dir := t.TempDir()
	write := func(name, body string) string {
		abs := filepath.Join(dir, name)
		require.NoError(t, os.WriteFile(abs, []byte(body), 0o600))
		return abs
	}
	files := map[string]string{"a.csv": write("a.csv", "a"), "b.csv": write("b.csv", "b")}

	p, err := batch.ParsePackage(v2(v2File("a", "a.csv", "")))
	require.NoError(t, err)
	p.Files[0].SHA256 = digest("a")
	require.NoError(t, p.VerifyFiles(files))

	p.Files[0].SHA256 = digest("tampered")
	require.ErrorContains(t, p.VerifyFiles(files), "manifest declares")

	missing, err := batch.ParsePackage(v2(v2File("a", "a.csv", ""), v2File("z", "z.csv", "")))
	require.NoError(t, err)
	missing.Files[0].SHA256 = digest("a")
	require.ErrorContains(t, missing.VerifyFiles(files), "missing from the archive: z.csv (z)")

	v1, err := batch.ParsePackage([]byte(`{"version": 1, "stages": [{"id": "b", "file": "b.csv", "templateKey": "t"}]}`))
	require.NoError(t, err)
	require.NoError(t, v1.VerifyFiles(files))
	require.Equal(t, digest("b"), v1.Files[0].SHA256, "v1 files are pinned to the content admitted")
}

func TestUnpackRejectsDuplicateEntries(t *testing.T) {
	dir := t.TempDir()
	archive := filepath.Join(dir, "dup.tar.gz")
	f, err := os.Create(archive)
	require.NoError(t, err)
	gz := gzip.NewWriter(f)
	tw := tar.NewWriter(gz)
	for _, e := range []struct{ name, body string }{{"a.csv", "first"}, {"./a.csv", "second"}} {
		require.NoError(t, tw.WriteHeader(&tar.Header{Name: e.name, Mode: 0o644, Size: int64(len(e.body))}))
		_, err := tw.Write([]byte(e.body))
		require.NoError(t, err)
	}
	require.NoError(t, tw.Close())
	require.NoError(t, gz.Close())
	require.NoError(t, f.Close())
	_, err = batch.UnpackArchive(archive, filepath.Join(dir, "out"), batch.DefaultUnpackLimits())
	require.ErrorContains(t, err, "duplicate archive entry")
}
