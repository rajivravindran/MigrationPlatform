package reconcile

import (
	"encoding/json"
	"errors"
	"strings"
	"testing"

	"github.com/migration-platform/orchestrator/internal/template"
)

func plan(idPath string, verify *template.ReconcileVerify) Plan {
	return Plan{IdentityStep: "main", IDPath: idPath, Verify: verify}
}

func TestFromReceiptOneDispositionPerRow(t *testing.T) {
	cases := []struct {
		name    string
		row     Row
		plan    Plan
		verdict string
		basis   string
		id      string
	}{
		{"succeeded receipt only", Row{Status: "succeeded", Response: json.RawMessage(`{"id":7}`)}, plan("", nil), VerdictMatched, BasisReceipt, ""},
		{"succeeded with id", Row{Status: "succeeded", Response: json.RawMessage(`{"id":7}`)}, plan("$.id", nil), VerdictMatched, BasisReceipt, "7"},
		{"succeeded receipt lacks id", Row{Status: "succeeded", Response: json.RawMessage(`{}`)}, plan("$.id", nil), VerdictUnverifiable, BasisReceipt, ""},
		{"succeeded no receipt", Row{Status: "succeeded"}, plan("$.id", nil), VerdictUnverifiable, BasisReceipt, ""},
		{"rejected", Row{Status: "failed", Error: "status 422: bad email"}, plan("$.id", nil), VerdictMissing, BasisOutcome, ""},
		{"unknown outcome", Row{Status: "unresolved", Error: "outcome unknown"}, plan("$.id", nil), VerdictUnverifiable, BasisOutcome, ""},
		{"never processed", Row{Status: "pending"}, plan("", nil), VerdictMissing, BasisOutcome, ""},
		{"skipped", Row{Status: "skipped"}, plan("", nil), VerdictUnverifiable, BasisOutcome, ""},
	}
	for _, c := range cases {
		got := FromReceipt(c.row, c.plan)
		if got.Verdict != c.verdict || got.Basis != c.basis || got.DestinationID != c.id {
			t.Errorf("%s: got %s/%s id=%q (%s), want %s/%s id=%q", c.name, got.Verdict, got.Basis, got.DestinationID, got.Reason, c.verdict, c.basis, c.id)
		}
		if got.Reason == "" {
			t.Errorf("%s: no reason", c.name)
		}
	}
}

// A chain whose identity step created the record but whose later step failed
// is a discrepancy, not a missing record.
func TestFromReceiptPartialChainIsMismatched(t *testing.T) {
	row := Row{Status: "failed", Error: "status 400: bad address", Steps: map[string]StepOutcome{
		"create":  {Status: "succeeded", Response: json.RawMessage(`{"data":{"id":"c-1"}}`)},
		"address": {Status: "failed", Response: json.RawMessage(`{"error":"bad"}`)},
	}}
	got := FromReceipt(row, Plan{IdentityStep: "create", IDPath: "$.data.id"})
	if got.Verdict != VerdictMismatched || got.DestinationID != "c-1" {
		t.Fatalf("got %+v", got)
	}
	// The identity step itself failed: nothing was created.
	row.Steps["create"] = StepOutcome{Status: "failed"}
	if got := FromReceipt(row, Plan{IdentityStep: "create", IDPath: "$.data.id"}); got.Verdict != VerdictMissing {
		t.Fatalf("identity step failed: got %+v", got)
	}
}

func verifyByID() *template.ReconcileVerify {
	return &template.ReconcileVerify{
		URL:        "https://dest.test/customers/{id}",
		PathParams: map[string]any{"id": map[string]any{"$fromResponse": "main", "path": "$.id"}},
		FoundPath:  "$.id",
		Compare: []template.ReconcileCompare{
			{Path: "$.email", Expect: map[string]any{"$from": "email"}},
			{Path: "$.age", Expect: map[string]any{"$from": "age"}},
		},
	}
}

func TestFromReadback(t *testing.T) {
	row := Row{Status: "succeeded", Source: map[string]any{"email": "a@x.test", "age": float64(42)}, Response: json.RawMessage(`{"id":7}`)}
	p := plan("$.id", verifyByID())
	prior := FromReceipt(row, p)
	cases := []struct {
		name    string
		obs     Observation
		verdict string
		basis   string
		reason  string
	}{
		{"matches", Observation{Status: 200, Body: []byte(`{"id":7,"email":"a@x.test","age":42}`)}, VerdictMatched, BasisReadback, "verified"},
		{"field differs", Observation{Status: 200, Body: []byte(`{"id":7,"email":"other@x.test","age":42}`)}, VerdictMismatched, BasisReadback, "$.email"},
		{"field absent", Observation{Status: 200, Body: []byte(`{"id":7,"email":"a@x.test"}`)}, VerdictMismatched, BasisReadback, "$.age"},
		{"not found", Observation{Status: 404}, VerdictMissing, BasisReadback, "HTTP 404"},
		{"found path empty", Observation{Status: 200, Body: []byte(`{"items":[]}`)}, VerdictMissing, BasisReadback, "no value"},
		{"throttled", Observation{Status: 429}, VerdictUnverifiable, BasisReadback, "HTTP 429"},
		{"transport", Observation{Err: errors.New("reset")}, VerdictUnverifiable, BasisReadback, "reset"},
		{"not json", Observation{Status: 200, Body: []byte(`<html>`)}, VerdictUnverifiable, BasisReadback, "not JSON"},
		{"cannot render", Observation{RenderErr: errors.New("no id")}, VerdictUnverifiable, BasisReadback, "could not be built"},
	}
	for _, c := range cases {
		got := FromReadback(prior, row, p, c.obs)
		if got.Verdict != c.verdict || got.Basis != c.basis || !strings.Contains(got.Reason, c.reason) {
			t.Errorf("%s: got %s/%s %q", c.name, got.Verdict, got.Basis, got.Reason)
		}
		if got.Detail["receiptVerdict"] != VerdictMatched {
			t.Errorf("%s: receipt verdict not retained: %v", c.name, got.Detail)
		}
	}
}

// An unknown outcome is settled as evidence only: found means applied,
// absent means not applied, unbuildable keeps the unknown outcome.
func TestFromReadbackUnknownOutcome(t *testing.T) {
	v := &template.ReconcileVerify{
		URL:         "https://dest.test/customers",
		QueryParams: map[string]any{"email": map[string]any{"$from": "email"}},
		FoundPath:   "$.items[0].id",
	}
	row := Row{Status: "unresolved", Error: "outcome unknown: timeout", Source: map[string]any{"email": "a@x.test"}}
	p := plan("$.id", v)
	prior := FromReceipt(row, p)

	found := FromReadback(prior, row, p, Observation{Status: 200, Body: []byte(`{"items":[{"id":"c-9"}]}`)})
	if found.Verdict != VerdictMatched || found.DestinationID != "c-9" || !strings.Contains(found.Reason, "unknown") {
		t.Fatalf("found: %+v", found)
	}
	absent := FromReadback(prior, row, p, Observation{Status: 200, Body: []byte(`{"items":[]}`)})
	if absent.Verdict != VerdictMissing || !strings.Contains(absent.Reason, "not applied") {
		t.Fatalf("absent: %+v", absent)
	}
	unbuilt := FromReadback(prior, row, p, Observation{RenderErr: errors.New("no email")})
	if unbuilt.Verdict != VerdictUnverifiable || unbuilt.Basis != BasisOutcome {
		t.Fatalf("unbuilt: %+v", unbuilt)
	}
}

func TestWantsReadback(t *testing.T) {
	for status, want := range map[string]bool{"succeeded": true, "unresolved": true, "failed": false, "pending": false} {
		if WantsReadback(Row{Status: status}) != want {
			t.Errorf("%s: want %v", status, want)
		}
	}
}

func TestRunVerdict(t *testing.T) {
	clean := Counts{Expected: 3, Matched: 3, SourceComplete: true}
	if RunVerdict(clean) != RunClean {
		t.Fatal("all matched should be clean")
	}
	for name, c := range map[string]Counts{
		"empty":        {SourceComplete: true},
		"unverifiable": {Expected: 3, Matched: 2, Unverifiable: 1, SourceComplete: true},
		"missing":      {Expected: 3, Matched: 2, Missing: 1, SourceComplete: true},
		"incomplete":   {Expected: 3, Matched: 3, SourceComplete: false},
	} {
		if RunVerdict(c) != RunDiscrepancies {
			t.Errorf("%s should not be clean", name)
		}
	}
}

func TestPlanFor(t *testing.T) {
	tpl := template.RuleTemplate{Steps: []template.Step{
		{Name: "create", Destination: template.Destination{Auth: &template.Auth{Type: "bearer", SecretRef: "crm"}}},
		{Name: "attach"},
	}}
	p, err := PlanFor(&tpl)
	if err != nil || p.IdentityStep != "attach" || p.Auth != nil {
		t.Fatalf("default identity step: %+v %v", p, err)
	}
	tpl.Reconciliation = &template.Reconciliation{Step: "create", IDPath: "$.id"}
	p, err = PlanFor(&tpl)
	if err != nil || p.IdentityStep != "create" || p.Auth == nil || p.Auth.SecretRef != "crm" {
		t.Fatalf("declared identity step: %+v %v", p, err)
	}
	tpl.Reconciliation.Step = "missing"
	if _, err := PlanFor(&tpl); err == nil {
		t.Fatal("unknown step accepted")
	}
}
