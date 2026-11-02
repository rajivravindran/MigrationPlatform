package reconcile

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/migration-platform/orchestrator/internal/template"
)

func TestCheckLinksComparesParentLinksWithTheMap(t *testing.T) {
	links := []template.Link{{Entity: "customer", Key: "C-1", DestinationID: "cust_1"}, {Entity: "plan", Key: "P", DestinationID: "plan_9"}}
	parents := map[template.LookupRef]template.LookupValue{
		{Entity: "customer", Key: "C-1"}: {State: template.LookupConfirmed, DestinationID: "cust_1"},
		{Entity: "plan", Key: "P"}:       {State: template.LookupConfirmed, DestinationID: "plan_9"},
	}
	row := Row{Index: 3, Status: "succeeded", Response: json.RawMessage(`{"id":"sub_3"}`), Links: links, Parents: parents}
	res := CheckLinks(FromReceipt(row, plan("$.id", nil)), row)
	if res.Verdict != VerdictMatched || res.Basis != BasisReceipt || !strings.Contains(res.Reason, "2 parent link(s) match") {
		t.Fatalf("matching links: %+v", res)
	}
	if checks := res.Detail["links"].([]map[string]any); len(checks) != 2 || checks[0]["ok"] != true {
		t.Fatalf("detail %+v", res.Detail)
	}

	// latest_wins replaced the parent after this record was written.
	moved := map[template.LookupRef]template.LookupValue{
		{Entity: "customer", Key: "C-1"}: {State: template.LookupConfirmed, DestinationID: "cust_2", JobID: 8, RowIndex: 1},
		{Entity: "plan", Key: "P"}:       {State: template.LookupFailed},
	}
	row.Parents = moved
	res = CheckLinks(FromReceipt(row, plan("$.id", nil)), row)
	if res.Verdict != VerdictMismatched || res.Basis != BasisRelationship {
		t.Fatalf("moved parent: %+v", res)
	}
	for _, want := range []string{`parent customer "C-1" links cust_1 but the confirmed parent is now cust_2 (job 8 row 1)`, `parent plan "P" is failed now`} {
		if !strings.Contains(res.Reason, want) {
			t.Fatalf("reason %q lacks %q", res.Reason, want)
		}
	}
	if res.DestinationID != "sub_3" || res.Detail["priorVerdict"] != VerdictMatched {
		t.Fatalf("keeps the record id and prior verdict: %+v", res)
	}

	// A parent missing from the map entirely.
	row.Parents = map[template.LookupRef]template.LookupValue{}
	if res := CheckLinks(FromReceipt(row, plan("$.id", nil)), row); res.Verdict != VerdictMismatched || !strings.Contains(res.Reason, "no longer in the business-key map") {
		t.Fatalf("absent parent: %+v", res)
	}

	// Rows without links and rows that did not match are left as they are.
	plain := Row{Index: 1, Status: "succeeded", Response: json.RawMessage(`{"id":"x"}`)}
	if res := CheckLinks(FromReceipt(plain, plan("$.id", nil)), plain); res.Detail != nil {
		t.Fatalf("no links: %+v", res)
	}
	failed := Row{Index: 2, Status: "failed", Error: "status 422", Links: links, Parents: moved}
	if res := CheckLinks(FromReceipt(failed, plan("$.id", nil)), failed); res.Verdict != VerdictMissing || res.Basis != BasisOutcome {
		t.Fatalf("failed row: %+v", res)
	}
}

func TestFromReceiptBusinessKeyOutcomes(t *testing.T) {
	p := plan("$.id", nil)
	blocked := FromReceipt(Row{Index: 1, Status: "blocked", Error: `parent customer "C-9" is failed: status 422`}, p)
	if blocked.Verdict != VerdictMissing || blocked.Basis != BasisOutcome || !strings.Contains(blocked.Reason, "parent record is not available") {
		t.Fatalf("blocked: %+v", blocked)
	}
	skipped := FromReceipt(Row{Index: 2, Status: "skipped", Error: template.DuplicateFirstWinsMessage + `: customer "C-1" was already migrated as destination record cust_1`}, p)
	if skipped.Verdict != VerdictMatched || skipped.Basis != BasisRelationship {
		t.Fatalf("first_wins skip: %+v", skipped)
	}
	other := FromReceipt(Row{Index: 3, Status: "skipped"}, p)
	if other.Verdict != VerdictUnverifiable {
		t.Fatalf("other skip: %+v", other)
	}
	// A refused duplicate sent nothing; a duplicate created by a race exists.
	refused := FromReceipt(Row{Index: 4, Status: "failed", Error: template.DuplicateKeyMessage + ": ...; nothing was sent"}, p)
	if refused.Verdict != VerdictMissing || !strings.HasPrefix(refused.Reason, "not sent: ") {
		t.Fatalf("refused duplicate: %+v", refused)
	}
	dup := FromReceipt(Row{Index: 5, Status: "failed", Response: json.RawMessage(`{"id":"cust_dup"}`),
		Error: template.DuplicateKeyMessage + ": ... this row created record cust_dup, " + template.DuplicateRecordMarker}, p)
	if dup.Verdict != VerdictMismatched || dup.DestinationID != "cust_dup" {
		t.Fatalf("created duplicate: %+v", dup)
	}
}

// A read-back can compare the record's parent field with the parent's
// current confirmed id through {"$lookup"} in compare.expect.
func TestReadbackComparesParentLinkThroughLookup(t *testing.T) {
	verify := &template.ReconcileVerify{
		URL: "https://billing.test/subscriptions/{id}", FoundPath: "$.id",
		PathParams: map[string]any{"id": map[string]any{"$fromResponse": "main", "path": "$.id"}},
		Compare: []template.ReconcileCompare{{Path: "$.customerId",
			Expect: map[string]any{"$lookup": map[string]any{"entity": "customer", "key": map[string]any{"$from": "customer"}}}}},
	}
	p := plan("$.id", verify)
	row := Row{Index: 0, Status: "succeeded", Source: map[string]any{"customer": "C-1"}, Response: json.RawMessage(`{"id":"sub_0"}`),
		Parents: map[template.LookupRef]template.LookupValue{{Entity: "customer", Key: "C-1"}: {State: template.LookupConfirmed, DestinationID: "cust_1"}}}
	ok := FromReadback(FromReceipt(row, p), row, p, Observation{Method: "GET", URL: "u", Status: 200, Body: []byte(`{"id":"sub_0","customerId":"cust_1"}`)})
	if ok.Verdict != VerdictMatched {
		t.Fatalf("matching parent link: %+v", ok)
	}
	bad := FromReadback(FromReceipt(row, p), row, p, Observation{Method: "GET", URL: "u", Status: 200, Body: []byte(`{"id":"sub_0","customerId":"cust_7"}`)})
	if bad.Verdict != VerdictMismatched || !strings.Contains(bad.Reason, "$.customerId") {
		t.Fatalf("wrong parent at the destination: %+v", bad)
	}
}
