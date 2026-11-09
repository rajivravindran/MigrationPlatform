package template

import (
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

func TestGoldenFieldStepsRoundtrip(t *testing.T) {
	path := filepath.Join("..", "..", "..", "..", "packages", "rule-schema", "fixtures", "golden_field_steps.json")
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read fixture: %v", err)
	}
	var tpl RuleTemplate
	if err := json.Unmarshal(raw, &tpl); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	auth := tpl.Steps[0].Destination.Auth
	if auth == nil || auth.Type != "oauth2_client" || auth.TokenURL == "" || auth.ClientID != "migration-client" ||
		auth.Scope != "guests.write" || auth.Audience == "" || auth.SecretRef != "crs_client_secret" {
		t.Fatalf("oauth2 auth not decoded: %+v", auth)
	}
	if !HasFieldSteps(tpl.Steps[0].PayloadTemplate()) {
		t.Fatal("fixture uses field steps")
	}
	back, err := json.Marshal(tpl)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var original, again any
	_ = json.Unmarshal(raw, &original)
	_ = json.Unmarshal(back, &again)
	// Destination is a value field, so a chain template marshals an empty
	// top-level one; it carries nothing.
	delete(again.(map[string]any), "destination")
	if !reflect.DeepEqual(normalize(original), normalize(again)) {
		t.Fatalf("round-trip diverged:\n%s", back)
	}
}

func pipelinePayload() map[string]any {
	return map[string]any{
		"first": map[string]any{"$from": "first", "$steps": []any{map[string]any{"fn": "builtin.title"}}},
		"both":  map[string]any{"$from": []any{"first", "last"}, "$steps": []any{map[string]any{"fn": "builtin.join"}}},
		"id": map[string]any{"$fromResponse": "create", "path": "$.id",
			"$steps": []any{map[string]any{"fn": "builtin.coerce", "args": map[string]any{"to": "string"}}}},
		"plain": map[string]any{"$from": "last"},
		"lit":   map[string]any{"$literal": map[string]any{"$steps": "data"}},
	}
}

func TestPipelinesRenderAsPlainInputWhenDisabled(t *testing.T) {
	ctx := NewContext(map[string]any{"first": "ana", "last": "Silva"})
	ctx.AddResponse("create", []byte(`{"id": 7}`))
	out, err := RenderPayload(pipelinePayload(), ctx)
	if err != nil {
		t.Fatal(err)
	}
	if out["first"] != "ana" || out["plain"] != "Silva" {
		t.Fatalf("legacy rendering changed: %#v", out)
	}
	if out["id"] != float64(7) && out["id"] != int64(7) {
		t.Fatalf("legacy $fromResponse rendering changed: %#v", out["id"])
	}
}

func TestPipelinesResolveTheirInputForThePythonTier(t *testing.T) {
	ctx := NewContext(map[string]any{"first": "ana", "last": "Silva"})
	ctx.FieldSteps = true
	ctx.AddResponse("create", []byte(`{"id": 7}`))
	out, err := RenderPayload(pipelinePayload(), ctx)
	if err != nil {
		t.Fatal(err)
	}
	first := out["first"].(map[string]any)
	if first[ValueKey] != "ana" || first[StepsKey] == nil || first["$from"] != nil {
		t.Fatalf("pipeline not resolved: %#v", first)
	}
	both := out["both"].(map[string]any)
	if !reflect.DeepEqual(both[ValueKey], []any{"ana", "Silva"}) {
		t.Fatalf("multi-field input: %#v", both)
	}
	id := out["id"].(map[string]any)
	if id[ValueKey] == nil {
		t.Fatalf("response input: %#v", id)
	}
	if out["plain"] != "Silva" {
		t.Fatalf("plain $from changed: %#v", out["plain"])
	}
	if !HasFieldSteps(out) {
		t.Fatal("rendered payload still needs the Python tier")
	}
	if HasFieldSteps(map[string]any{"lit": map[string]any{"$literal": map[string]any{"$steps": 1}}}) {
		t.Fatal("$literal data is not a pipeline")
	}
}

func TestPipelineResponseInputFailsLikeAnyResponseRef(t *testing.T) {
	ctx := NewContext(map[string]any{})
	ctx.FieldSteps = true
	_, err := RenderPayload(map[string]any{"id": map[string]any{
		"$fromResponse": "missing", "path": "$.id", "$steps": []any{},
	}}, ctx)
	if err == nil {
		t.Fatal("expected an error for a step that has not executed")
	}
}
