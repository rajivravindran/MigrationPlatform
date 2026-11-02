package template

import (
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

func TestGoldenCryptoRoundTrips(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("..", "..", "..", "..", "packages", "rule-schema", "fixtures", "golden_crypto.json"))
	if err != nil {
		t.Fatal(err)
	}
	var tpl RuleTemplate
	if err := json.Unmarshal(raw, &tpl); err != nil {
		t.Fatal(err)
	}
	// The Go struct always writes an (empty) top-level destination, so
	// compare the steps, which carry every $crypto node.
	back, _ := json.Marshal(tpl)
	var a, b map[string]any
	_ = json.Unmarshal(raw, &a)
	_ = json.Unmarshal(back, &b)
	if !reflect.DeepEqual(a["steps"], b["steps"]) {
		t.Fatalf("round-trip diverged:\n%s", back)
	}
	steps := tpl.ExecutionSteps()
	if !StepHasCrypto(steps[0]) || !StepHasCrypto(steps[1]) {
		t.Fatal("both steps use $crypto")
	}
}

func cryptoNode(op, key string, input map[string]any) map[string]any {
	spec := map[string]any{"op": op, "keyRef": key}
	for k, v := range input {
		spec[k] = v
	}
	return map[string]any{"$crypto": spec}
}

// A standalone $crypto value renders as a marker; the slot carries the
// input, never a result.
func TestRenderPayloadMakesSlotsNotResults(t *testing.T) {
	ctx := NewContext(map[string]any{"aadhaar": "1234-5678-9012", "id": "p1"})
	ctx.AddResponse("stepA", []byte(`{"encryptedId":"mpenc1:1:abc"}`))
	payload, err := RenderPayload(map[string]any{
		"id":      map[string]any{"$from": "id"},
		"aadhaar": cryptoNode("encrypt", "pii", map[string]any{"$from": "aadhaar"}),
		"nested": map[string]any{"list": []any{
			cryptoNode("decrypt", "partner", map[string]any{"$fromResponse": "stepA", "path": "$.encryptedId", "persistDecrypted": true}),
		}},
		"absent": cryptoNode("tokenize", "vault", map[string]any{"$from": "nope"}),
	}, ctx)
	if err != nil {
		t.Fatal(err)
	}
	slots := ctx.TakeCrypto()
	if len(slots) != 3 {
		t.Fatalf("slots %+v", slots)
	}
	// Keys render in sorted order: aadhaar, absent, nested.
	want := []CryptoSlot{
		{Marker: "__mpcrypto_0__", Target: TargetBody, Location: "aadhaar", Op: "encrypt", KeyRef: "pii", Value: "1234-5678-9012"},
		{Marker: "__mpcrypto_1__", Target: TargetBody, Location: "absent", Op: "tokenize", KeyRef: "vault", Value: nil},
		{Marker: "__mpcrypto_2__", Target: TargetBody, Location: "nested.list[0]", Op: "decrypt", KeyRef: "partner", PersistDecrypted: true, Value: "mpenc1:1:abc"},
	}
	for i := range want {
		got := slots[i]
		got.path, got.pending = nil, false
		if !reflect.DeepEqual(got, want[i]) {
			t.Fatalf("slot %d:\n got %+v\nwant %+v", i, got, want[i])
		}
	}
	if payload["aadhaar"] != "__mpcrypto_0__" || payload["nested"].(map[string]any)["list"].([]any)[0] != "__mpcrypto_2__" {
		t.Fatalf("payload %v", payload)
	}
	if err := CheckCryptoMarkers(payload, "https://x/y", nil, slots); err != nil {
		t.Fatal(err)
	}
	display := DisplayPayload(payload, slots)
	if display["aadhaar"] != "<encrypted with pii>" || display["id"] != "p1" {
		t.Fatalf("display %v", display)
	}
	if payload["aadhaar"] != "__mpcrypto_0__" {
		t.Fatal("DisplayPayload must not change the payload it copies")
	}
	if len(ctx.TakeCrypto()) != 0 {
		t.Fatal("TakeCrypto clears")
	}
}

// A pipeline ending in $crypto: earlier steps go to the Python tier, the
// slot waits for their result.
func TestPipelineCryptoStepWaitsForPython(t *testing.T) {
	ctx := NewContext(map[string]any{"mrn": " m-1 "})
	ctx.FieldSteps = true
	steps := []any{map[string]any{"fn": "builtin.trim"}, map[string]any{"$crypto": map[string]any{"op": "tokenize", "keyRef": "vault"}}}
	payload, err := RenderPayload(map[string]any{"mrn": map[string]any{"$from": "mrn", "$steps": steps}}, ctx)
	if err != nil {
		t.Fatal(err)
	}
	node := payload["mrn"].(map[string]any)
	if node[ValueKey] != " m-1 " || len(node[StepsKey].([]any)) != 1 {
		t.Fatalf("python node %v", node)
	}
	if HasCrypto(payload) {
		t.Fatal("the Python tier must never receive a $crypto step")
	}
	if len(PendingCrypto(ctx.crypto)) != 1 {
		t.Fatal("slot is pending")
	}
	// The Python tier evaluated the pipeline.
	evaluated := map[string]any{"mrn": "m-1"}
	if err := ctx.SealCrypto(evaluated); err != nil {
		t.Fatal(err)
	}
	slots := ctx.TakeCrypto()
	if evaluated["mrn"] != "__mpcrypto_0__" || slots[0].Value != "m-1" || slots[0].pending {
		t.Fatalf("%v %+v", evaluated, slots)
	}

	// Only a crypto step: no Python needed.
	payload, err = RenderPayload(map[string]any{"mrn": map[string]any{"$from": "mrn", "$steps": steps[1:]}}, ctx)
	if err != nil || payload["mrn"] != "__mpcrypto_0__" {
		t.Fatalf("%v %v", payload, err)
	}
	if s := ctx.TakeCrypto(); s[0].Value != " m-1 " || s[0].pending {
		t.Fatalf("%+v", s)
	}

	// Without pipeline rendering the step would be skipped: refuse.
	off := NewContext(map[string]any{"mrn": "m-1"})
	if _, err := RenderPayload(map[string]any{"mrn": map[string]any{"$from": "mrn", "$steps": steps}}, off); err == nil {
		t.Fatal("a crypto pipeline must not render as its plain input")
	}
	// Not last: refused.
	bad := []any{steps[1], steps[0]}
	if _, err := RenderPayload(map[string]any{"mrn": map[string]any{"$from": "mrn", "$steps": bad}}, ctx); err == nil || !strings.Contains(err.Error(), "last step") {
		t.Fatalf("%v", err)
	}
}

func TestRenderDestinationCryptoParams(t *testing.T) {
	ctx := NewContext(map[string]any{"mrn": "M 1", "tenant": "acme"})
	ctx.AddResponse("register", []byte(`{"encryptedId":"mpenc1:2:zz"}`))
	r, err := RenderDestination(Destination{
		URL: "https://p.example.com/v1/accounts/{accountId}",
		PathParams: map[string]any{
			"accountId": cryptoNode("decrypt", "partner", map[string]any{"$fromResponse": "register", "path": "$.encryptedId"}),
		},
		QueryParams: map[string]any{"subject": cryptoNode("tokenize", "vault", map[string]any{"$from": "mrn"}), "absent": cryptoNode("tokenize", "vault", map[string]any{"$from": "nope"})},
		Headers:     map[string]any{"X-Subject": cryptoNode("tokenize", "vault", map[string]any{"$from": "mrn"}), "X-Tenant": map[string]any{"$from": "tenant"}},
	}, ctx)
	if err != nil {
		t.Fatal(err)
	}
	slots := ctx.TakeCrypto()
	if len(slots) != 3 {
		t.Fatalf("%+v", slots)
	}
	if r.URL != "https://p.example.com/v1/accounts/__mpcrypto_0__?subject=__mpcrypto_1__" {
		t.Fatalf("url %s", r.URL)
	}
	if r.Headers["X-Subject"] != "__mpcrypto_2__" || r.Headers["X-Tenant"] != "acme" {
		t.Fatalf("headers %v", r.Headers)
	}
	if slots[0].Target != TargetPath || slots[0].Name != "accountId" || slots[0].Location != "pathParams.accountId" || slots[0].Value != "mpenc1:2:zz" {
		t.Fatalf("%+v", slots[0])
	}
	if slots[1].Target != TargetQuery || slots[2].Target != TargetHeader || slots[2].Value != "M 1" {
		t.Fatalf("%+v", slots)
	}
	if err := CheckCryptoMarkers(nil, r.URL, r.Headers, slots); err != nil {
		t.Fatal(err)
	}
	if got := DisplayString(r.URL, slots); got != "https://p.example.com/v1/accounts/<decrypted with partner>?subject=<tokenized with vault>" {
		t.Fatalf("display %s", got)
	}

	// A missing path value fails the row, like $from.
	_, err = RenderDestination(Destination{URL: "https://x/{id}", PathParams: map[string]any{"id": cryptoNode("encrypt", "k", map[string]any{"$from": "nope"})}}, NewContext(nil))
	if err == nil || !strings.Contains(err.Error(), "has no value") {
		t.Fatalf("%v", err)
	}
}

func TestLookupAndVerifyRefuseCrypto(t *testing.T) {
	ctx := NewContext(map[string]any{"id": "1"})
	node := cryptoNode("encrypt", "k", map[string]any{"$from": "id"})
	if _, err := RenderLookup(Lookup{URL: "https://x/{id}", PathParams: map[string]any{"id": node}, FoundPath: "$.id"}, ctx); err == nil || !strings.Contains(err.Error(), "delivery.lookup") {
		t.Fatalf("%v", err)
	}
	if _, err := RenderVerify(ReconcileVerify{URL: "https://x", Headers: map[string]any{"X": node}}, ctx); err == nil || !strings.Contains(err.Error(), "reconciliation.verify") {
		t.Fatalf("%v", err)
	}
	if len(ctx.TakeCrypto()) != 0 {
		t.Fatal("refused renders leave no slots")
	}
	if _, _, err := ResolveValue(node, ctx); err == nil {
		t.Fatal("ResolveValue has no crypto tier")
	}
}

// Source data that carries the reserved marker text cannot move a crypto
// result to another place in the request.
func TestForgedMarkersAreRefused(t *testing.T) {
	ctx := NewContext(map[string]any{"a": "x", "evil": "__mpcrypto_0__"})
	payload, err := RenderPayload(map[string]any{
		"secret": cryptoNode("decrypt", "k", map[string]any{"$from": "a"}),
		"echo":   map[string]any{"$from": "evil"},
	}, ctx)
	if err != nil {
		t.Fatal(err)
	}
	slots := ctx.TakeCrypto()
	if err := CheckCryptoMarkers(payload, "https://x", nil, slots); err == nil {
		t.Fatal("a duplicated marker must be refused")
	}
	if err := CheckCryptoMarkers(map[string]any{"a": "__mpcrypto_0__"}, "https://x/__mpcrypto_7__", nil, slots); err == nil {
		t.Fatal("a stray marker must be refused")
	}
	if err := CheckCryptoMarkers(map[string]any{"a": "plain"}, "https://x", nil, nil); err != nil {
		t.Fatal("no slots, nothing to check")
	}
}

func TestHasCryptoIgnoresLiterals(t *testing.T) {
	if HasCrypto(map[string]any{"a": map[string]any{"$literal": map[string]any{"$crypto": "data"}}}) {
		t.Fatal("$literal is data")
	}
	if !HasCrypto(map[string]any{"a": []any{map[string]any{"$steps": []any{map[string]any{"$crypto": map[string]any{}}}}}}) {
		t.Fatal("pipeline step")
	}
}
