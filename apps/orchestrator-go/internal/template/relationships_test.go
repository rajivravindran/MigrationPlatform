package template

import (
	"encoding/json"
	"strings"
	"testing"
)

func childTemplate(t *testing.T) RuleTemplate {
	t.Helper()
	raw := `{
	  "id": "rt_subs", "version": 1, "name": "Subscriptions",
	  "source": {"type": "csv"}, "preprocess": [],
	  "identity": {"entity": "subscription", "key": {"$from": "sub_id"}, "idPath": "$.id"},
	  "steps": [{
	    "name": "create",
	    "mapping": {"payload": {
	      "customerId": {"$lookup": {"entity": "customer", "key": {"$from": "customer_number"}}},
	      "plan": {"$from": "plan"},
	      "region": {"$lookup": {"entity": "customer", "key": {"$from": "customer_number"}, "field": "receipt", "path": "$.region"}},
	      "account": {"$lookup": {"entity": "account", "key": [{"$literal": "acct"}, {"$from": "account_no"}]}, "$steps": [{"fn": "builtin.trim"}]}
	    }},
	    "destination": {"type": "http", "method": "POST", "url": "https://billing.test/customers/{cid}/subscriptions",
	      "pathParams": {"cid": {"$lookup": {"entity": "customer", "key": {"$from": "customer_number"}}}},
	      "headers": {"X-Parent": {"$lookup": {"entity": "customer", "key": {"$from": "customer_number"}}}}}
	  }]
	}`
	var tpl RuleTemplate
	if err := json.Unmarshal([]byte(raw), &tpl); err != nil {
		t.Fatal(err)
	}
	return tpl
}

func TestResolveIdentityDefaultsAndErrors(t *testing.T) {
	tpl := childTemplate(t)
	id, err := tpl.ResolveIdentity()
	if err != nil || id == nil {
		t.Fatalf("identity: %v %+v", err, id)
	}
	if id.Entity != "subscription" || id.StepName != "create" || id.StepIndex != 0 || id.IDPath != "$.id" || id.Policy != DuplicateFail {
		t.Fatalf("resolved %+v", id)
	}
	key, ok, err := id.IdentityKey(map[string]any{"sub_id": "S-1"})
	if err != nil || !ok || key != "S-1" {
		t.Fatalf("key %q %v %v", key, ok, err)
	}
	if _, ok, _ := id.IdentityKey(map[string]any{"sub_id": "  "}); ok {
		t.Fatal("blank key must not count as a key")
	}

	// Defaults from the reconciliation block.
	tpl.Identity = &Identity{Entity: "sub", Key: map[string]any{"$from": "sub_id"}, OnDuplicate: "latest_wins"}
	tpl.Reconciliation = &Reconciliation{Step: "create", IDPath: "$.data.id"}
	id, err = tpl.ResolveIdentity()
	if err != nil || id.IDPath != "$.data.id" || id.Policy != DuplicateLatestWins {
		t.Fatalf("defaults from reconciliation: %v %+v", err, id)
	}

	bad := []Identity{
		{Entity: "", Key: "x"},
		{Entity: "customer", Key: map[string]any{"$fromResponse": "create", "path": "$.id"}, IDPath: "$.id"},
		{Entity: "customer", Key: map[string]any{"$from": "k"}, IDPath: "$.id", Step: "nope"},
		{Entity: "customer", Key: map[string]any{"$from": "k"}, IDPath: "$.id", OnDuplicate: "random"},
		{Entity: "customer", Key: map[string]any{"$from": "k"}},
	}
	for i, b := range bad {
		tpl.Identity = &b
		tpl.Reconciliation = nil
		if _, err := tpl.ResolveIdentity(); err == nil {
			t.Fatalf("case %d accepted: %+v", i, b)
		}
	}
	none := RuleTemplate{}
	if id, err := none.ResolveIdentity(); err != nil || id != nil {
		t.Fatalf("no identity: %v %+v", err, id)
	}
}

func TestLookupSpecsAndRefs(t *testing.T) {
	tpl := childTemplate(t)
	if !tpl.UsesLookups() || !tpl.WantsReceipts() {
		t.Fatal("template uses lookups and wants receipts")
	}
	specs, err := tpl.LookupSpecs()
	if err != nil {
		t.Fatal(err)
	}
	if len(specs) != 5 {
		t.Fatalf("specs %d: %+v", len(specs), specs)
	}
	row := map[string]any{"customer_number": "C-7", "account_no": 42, "plan": "pro", "sub_id": "S-1"}
	refs := tpl.CollectLookupRefs(row)
	want := []LookupRef{{"account", "acct|42"}, {"customer", "C-7"}}
	if len(refs) != 2 || refs[0] != want[0] || refs[1] != want[1] {
		t.Fatalf("refs %+v", refs)
	}
	// A row without the key yields no reference; rendering reports it.
	if refs := tpl.CollectLookupRefs(map[string]any{"account_no": 1}); len(refs) != 1 || refs[0].Entity != "account" {
		t.Fatalf("refs without customer key: %+v", refs)
	}
	batch := tpl.CollectLookupRefsForRows([]map[string]any{{"customer_number": "C-8"}, row, {"customer_number": "C-7"}})
	if len(batch) != 3 || batch[0] != (LookupRef{"account", "acct|42"}) || batch[1] != (LookupRef{"customer", "C-7"}) || batch[2] != (LookupRef{"customer", "C-8"}) {
		t.Fatalf("batch refs must be de-duplicated and sorted: %+v", batch)
	}
	plain := RuleTemplate{Mapping: map[string]any{"payload": map[string]any{"a": map[string]any{"$from": "a"}}}, Destination: Destination{URL: "http://x"}}
	if plain.UsesLookups() || plain.CollectLookupRefsForRows([]map[string]any{row}) != nil {
		t.Fatal("plain template has no lookups")
	}

	bad := map[string]any{"payload": map[string]any{"x": map[string]any{"$lookup": map[string]any{"entity": "customer", "key": map[string]any{"$from": "k"}, "field": "name"}}}}
	broken := RuleTemplate{Mapping: bad, Destination: Destination{URL: "http://x"}}
	if _, err := broken.LookupSpecs(); err == nil || !strings.Contains(err.Error(), "field") {
		t.Fatalf("bad field accepted: %v", err)
	}
	for _, body := range []map[string]any{
		{"entity": "customer"},
		{"entity": "customer", "key": map[string]any{"$from": "k"}, "path": "$.x"},
		{"entity": "customer", "key": map[string]any{"$from": "k"}, "field": "receipt", "path": "x"},
		{"entity": "customer", "key": map[string]any{"$from": "k"}, "extra": 1},
		{"entity": "customer", "key": map[string]any{"$fromResponse": "a", "path": "$.id"}},
	} {
		if _, err := ParseLookup(body); err == nil {
			t.Fatalf("accepted %v", body)
		}
	}
}

func TestRenderLookupResolvesBlocksAndRecordsLinks(t *testing.T) {
	tpl := childTemplate(t)
	row := map[string]any{"customer_number": "C-7", "account_no": 42, "plan": "pro", "sub_id": "S-1"}
	step := tpl.ExecutionSteps()[0]

	ctx := NewContext(row)
	// Without resolved lookups a job path that skipped resolution fails loudly.
	if _, err := RenderPayload(step.PayloadTemplate(), ctx); err == nil || !strings.Contains(err.Error(), "not resolved") {
		t.Fatalf("unresolved context: %v", err)
	}

	ctx.SetLookups(map[LookupRef]LookupValue{
		{"customer", "C-7"}:    {State: LookupConfirmed, DestinationID: "cust_99", Receipt: ParseReceipt([]byte(`{"id":"cust_99","region":"eu"}`)), JobID: 3, RowIndex: 9},
		{"account", "acct|42"}: {State: LookupConfirmed, DestinationID: "acc_1", JobID: 4, RowIndex: 0},
	})
	ctx.FieldSteps = true
	payload, err := RenderPayload(step.PayloadTemplate(), ctx)
	if err != nil {
		t.Fatal(err)
	}
	if payload["customerId"] != "cust_99" || payload["region"] != "eu" || payload["plan"] != "pro" {
		t.Fatalf("payload %v", payload)
	}
	pipeline := payload["account"].(map[string]any)
	if pipeline[ValueKey] != "acc_1" {
		t.Fatalf("pipeline input %v", pipeline)
	}
	rendered, err := RenderDestination(step.Destination, ctx)
	if err != nil {
		t.Fatal(err)
	}
	if rendered.URL != "https://billing.test/customers/cust_99/subscriptions" || rendered.Headers["X-Parent"] != "cust_99" {
		t.Fatalf("rendered %+v", rendered)
	}
	if used := SortLinks(ctx.Used); len(used) != 2 || used[1] != (Link{Entity: "customer", Key: "C-7", DestinationID: "cust_99", ParentJobID: 3, ParentRowIndex: 9}) {
		t.Fatalf("links %+v", ctx.Used)
	}

	// Absent, failed, unresolved and blocked parents block the row.
	for _, tc := range []struct {
		val  LookupValue
		want string
	}{
		{LookupValue{}, "absent"},
		{LookupValue{State: LookupFailed, Reason: "status 422"}, "is failed: status 422"},
		{LookupValue{State: LookupUnresolved}, "is unresolved"},
		{LookupValue{State: LookupBlocked, Reason: "parent account \"x\" is failed"}, "is blocked"},
	} {
		ctx := NewContext(row)
		values := map[LookupRef]LookupValue{{"account", "acct|42"}: {State: LookupConfirmed, DestinationID: "acc_1"}}
		if tc.val.State != "" {
			values[LookupRef{"customer", "C-7"}] = tc.val
		}
		ctx.SetLookups(values)
		_, err := RenderPayload(step.PayloadTemplate(), ctx)
		b := AsBlocked(err)
		if b == nil || b.Entity != "customer" || b.Key != "C-7" || !strings.Contains(err.Error(), tc.want) {
			t.Fatalf("%+v: err %v", tc.val, err)
		}
		for _, l := range ctx.Used {
			if l.Entity == "customer" {
				t.Fatalf("a blocked parent must not be recorded as a link: %+v", ctx.Used)
			}
		}
	}

	// A row with no key for the parent is a data error, not a blocked row.
	ctx = NewContext(map[string]any{"account_no": 42, "plan": "pro"})
	ctx.SetLookups(map[LookupRef]LookupValue{{"account", "acct|42"}: {State: LookupConfirmed, DestinationID: "acc_1"}})
	_, err = RenderPayload(step.PayloadTemplate(), ctx)
	if err == nil || IsBlocked(err) || !strings.Contains(err.Error(), "no value for the parent key (customer_number)") {
		t.Fatalf("missing key: %v", err)
	}

	// An optional lookup without a key is no parent: null in a body,
	// omitted in a header.
	opt := map[string]any{"$lookup": map[string]any{"entity": "employee", "key": map[string]any{"$from": "manager_id"}, "optional": true}}
	octx := NewContext(map[string]any{"name": "root"})
	octx.SetLookups(map[LookupRef]LookupValue{})
	body, err := RenderPayload(map[string]any{"managerId": opt}, octx)
	if err != nil || body["managerId"] != nil {
		t.Fatalf("optional lookup without key: %v %v", body, err)
	}
	hdr, err := RenderDestination(Destination{URL: "http://x/y", Headers: map[string]any{"X-Manager": opt}}, octx)
	if err != nil || len(hdr.Headers) != 0 {
		t.Fatalf("optional header: %+v %v", hdr, err)
	}
	// With a key it must resolve: an absent parent still blocks.
	octx = NewContext(map[string]any{"manager_id": "E1"})
	octx.SetLookups(map[LookupRef]LookupValue{})
	if _, err := RenderPayload(map[string]any{"managerId": opt}, octx); !IsBlocked(err) {
		t.Fatalf("optional lookup with an absent parent must block: %v", err)
	}
	if _, err := ParseLookup(map[string]any{"entity": "e", "key": "k", "optional": "yes"}); err == nil {
		t.Fatal("optional must be a boolean")
	}

	// Receipt paths that match nothing are hard errors, like $fromResponse.
	ctx = NewContext(row)
	ctx.SetLookups(map[LookupRef]LookupValue{
		{"customer", "C-7"}:    {State: LookupConfirmed, DestinationID: "cust_99", Receipt: ParseReceipt([]byte(`{"id":"cust_99"}`))},
		{"account", "acct|42"}: {State: LookupConfirmed, DestinationID: "acc_1"},
	})
	if _, err := RenderPayload(step.PayloadTemplate(), ctx); err == nil || IsBlocked(err) || !strings.Contains(err.Error(), "matched nothing") {
		t.Fatalf("receipt path: %v", err)
	}
}

func TestRenderKeyShapes(t *testing.T) {
	row := map[string]any{"a": "x", "n": 7, "empty": ""}
	cases := []struct {
		expr any
		want string
		ok   bool
	}{
		{"lit", "lit", true},
		{map[string]any{"$from": "a"}, "x", true},
		{map[string]any{"$literal": "L"}, "L", true},
		{[]any{map[string]any{"$from": "a"}, map[string]any{"$from": "n"}}, "x|7", true},
		{map[string]any{"$from": "missing"}, "", false},
		{map[string]any{"$from": "empty"}, "", false},
		{[]any{map[string]any{"$from": "a"}, map[string]any{"$from": "missing"}}, "", false},
	}
	for _, c := range cases {
		got, ok, err := RenderKey(c.expr, row)
		if err != nil || ok != c.ok || got != c.want {
			t.Fatalf("%v: got %q ok=%v err=%v", c.expr, got, ok, err)
		}
	}
	if _, _, err := RenderKey(map[string]any{"$py": "row"}, row); err == nil {
		t.Fatal("python keys are not batchable")
	}
	if fields := KeyFields([]any{map[string]any{"$from": "a"}, "lit", map[string]any{"$from": "b"}}); len(fields) != 2 || fields[1] != "b" {
		t.Fatalf("fields %v", fields)
	}
}
