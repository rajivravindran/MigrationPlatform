package template

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

func TestGoldenStepsDeclaresScaling(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("..", "..", "..", "..", "packages", "rule-schema", "fixtures", "golden_steps.json"))
	if err != nil {
		t.Fatalf("read golden: %v", err)
	}
	var tpl RuleTemplate
	if err := json.Unmarshal(raw, &tpl); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if got := tpl.RowParallelism(); got != 8 {
		t.Fatalf("RowParallelism=%d, want 8", got)
	}
	q := tpl.Steps[0].Destination.Quota
	if q == nil || q.Key != "crm-prod" || q.RequestsPerSecond != 12.5 || q.Burst != 25 {
		t.Fatalf("quota %+v", q)
	}
	if tpl.Steps[1].Destination.Quota != nil {
		t.Fatal("an undeclared quota stays nil (deployment default)")
	}
}
