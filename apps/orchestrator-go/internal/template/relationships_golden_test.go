package template

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

// The shared golden template (packages/rule-schema/fixtures) parses in Go
// with a usable identity and every $lookup valid.
func TestGoldenRelationshipsTemplate(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("..", "..", "..", "..", "packages", "rule-schema", "fixtures", "golden_relationships.json"))
	if err != nil {
		t.Fatal(err)
	}
	var tpl RuleTemplate
	if err := json.Unmarshal(raw, &tpl); err != nil {
		t.Fatal(err)
	}
	id, err := tpl.ResolveIdentity()
	if err != nil || id.Entity != "subscription" || id.StepName != "createSubscription" || id.IDPath != "$.data.id" {
		t.Fatalf("identity %+v %v", id, err)
	}
	specs, err := tpl.LookupSpecs()
	if err != nil || len(specs) != 4 {
		t.Fatalf("lookups %d %v", len(specs), err)
	}
	row := map[string]any{"subscription_number": "S-1", "customer_number": "42", "region": "eu", "reseller_code": ""}
	refs := tpl.CollectLookupRefs(row)
	if len(refs) != 1 || refs[0] != (LookupRef{Entity: "customer", Key: "eu|42"}) {
		t.Fatalf("refs %+v (the optional reseller has no key)", refs)
	}
	ctx := NewContext(row)
	ctx.FieldSteps = true
	ctx.SetLookups(map[LookupRef]LookupValue{{Entity: "customer", Key: "eu|42"}: {
		State: LookupConfirmed, DestinationID: "cus_9", Receipt: ParseReceipt([]byte(`{"data":{"id":"cus_9","country":"ie"}}`)),
	}})
	step := tpl.ExecutionSteps()[0]
	payload, err := RenderPayload(step.PayloadTemplate(), ctx)
	if err != nil {
		t.Fatal(err)
	}
	if payload["customerId"] != "cus_9" || payload["resellerId"] != nil || payload["billingCountry"].(map[string]any)[ValueKey] != "ie" {
		t.Fatalf("payload %v", payload)
	}
	rendered, err := RenderDestination(step.Destination, ctx)
	if err != nil || rendered.URL != "https://billing.example.com/v1/customers/cus_9/subscriptions" {
		t.Fatalf("url %q %v", rendered.URL, err)
	}
	if verify := CollectLookupRefsIn(row, map[string]any{"compare": []any{map[string]any{"expect": map[string]any{"$lookup": map[string]any{"entity": "customer", "key": []any{map[string]any{"$from": "region"}, map[string]any{"$from": "customer_number"}}}}}}}); len(verify) != 1 {
		t.Fatalf("verify refs %+v", verify)
	}
}
