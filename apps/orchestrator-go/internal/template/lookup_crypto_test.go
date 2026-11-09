package template

import (
	"strings"
	"testing"
)

// $lookup (R10) and $crypto (BL-005) together: a field pipeline whose input
// is a $lookup and whose last step is $crypto renders a crypto slot whose
// input is the resolved parent value; a blocked parent blocks the row before
// any slot exists; a standalone $crypto cannot take a $lookup input.
func TestLookupAsTheInputOfACryptoPipeline(t *testing.T) {
	payload := map[string]any{
		"country": map[string]any{
			"$lookup": map[string]any{"entity": "customer", "key": map[string]any{"$from": "customer"}, "field": "receipt", "path": "$.countryEnc"},
			"$steps":  []any{map[string]any{"$crypto": map[string]any{"op": "decrypt", "keyRef": "partner-wrap"}}},
		},
		"customerToken": map[string]any{
			"$lookup": map[string]any{"entity": "customer", "key": map[string]any{"$from": "customer"}},
			"$steps":  []any{map[string]any{"$crypto": map[string]any{"op": "tokenize", "keyRef": "vault"}}},
		},
	}
	ctx := NewContext(map[string]any{"customer": "C-1"})
	ctx.FieldSteps = true
	ctx.SetLookups(map[LookupRef]LookupValue{{Entity: "customer", Key: "C-1"}: {
		State: LookupConfirmed, DestinationID: "cust_1", Receipt: ParseReceipt([]byte(`{"countryEnc":"v1:abc"}`)),
	}})
	out, err := RenderPayload(payload, ctx)
	if err != nil {
		t.Fatal(err)
	}
	slots := ctx.TakeCrypto()
	if len(slots) != 2 {
		t.Fatalf("slots %+v", slots)
	}
	byLoc := map[string]CryptoSlot{}
	for _, s := range slots {
		byLoc[s.Location] = s
	}
	if s := byLoc["country"]; s.Op != "decrypt" || s.Value != "v1:abc" || out["country"] != s.Marker {
		t.Fatalf("country slot %+v, payload %v", s, out["country"])
	}
	if s := byLoc["customerToken"]; s.Op != "tokenize" || s.Value != "cust_1" || out["customerToken"] != s.Marker {
		t.Fatalf("token slot %+v, payload %v", s, out["customerToken"])
	}
	if len(ctx.Used) != 1 || ctx.Used[0].DestinationID != "cust_1" {
		t.Fatalf("links %+v", ctx.Used)
	}

	// A parent that is not available blocks the row; no slot is left behind.
	ctx = NewContext(map[string]any{"customer": "C-9"})
	ctx.FieldSteps = true
	ctx.SetLookups(map[LookupRef]LookupValue{})
	if _, err := RenderPayload(payload, ctx); !IsBlocked(err) {
		t.Fatalf("absent parent: %v", err)
	}

	// A standalone $crypto takes $from or $fromResponse only.
	standalone := map[string]any{"x": map[string]any{"$crypto": map[string]any{
		"op": "encrypt", "keyRef": "k", "$lookup": map[string]any{"entity": "customer", "key": "C-1"},
	}}}
	ctx = NewContext(map[string]any{})
	ctx.SetLookups(map[LookupRef]LookupValue{})
	if _, err := RenderPayload(standalone, ctx); err == nil || !strings.Contains(err.Error(), "$from or $fromResponse") {
		t.Fatalf("standalone $crypto with $lookup: %v", err)
	}
}
