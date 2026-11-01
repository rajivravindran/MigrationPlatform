package template

import (
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

func TestGoldenRoundtrip(t *testing.T) {
	path := filepath.Join("..", "..", "..", "..", "packages", "rule-schema", "fixtures", "golden.json")
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read golden: %v", err)
	}
	var tpl RuleTemplate
	if err := json.Unmarshal(raw, &tpl); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if tpl.ID != "rt_golden" {
		t.Fatalf("unexpected id %q", tpl.ID)
	}
	if tpl.Source.Type != "csv" || len(tpl.Preprocess) != 2 {
		t.Fatalf("unexpected template contents: %+v", tpl)
	}
	back, err := json.Marshal(tpl)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var original, roundtripped any
	_ = json.Unmarshal(raw, &original)
	_ = json.Unmarshal(back, &roundtripped)
	if !reflect.DeepEqual(normalize(original), normalize(roundtripped)) {
		t.Fatalf("golden round-trip diverged")
	}
}

func TestGoldenOAuth2Roundtrip(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("..", "..", "..", "..", "packages", "rule-schema", "fixtures", "golden_oauth2.json"))
	if err != nil {
		t.Fatalf("read golden: %v", err)
	}
	var tpl RuleTemplate
	if err := json.Unmarshal(raw, &tpl); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	auth := tpl.ExecutionSteps()[0].Destination.Auth
	if auth == nil || auth.Type != "oauth2_client" || auth.TokenURL != "https://login.example.com/oauth/token" ||
		auth.ClientID != "migration-platform" || auth.SecretRef != "crm_client_secret" || auth.Scope != "contacts.write" ||
		auth.Audience != "https://api.example.com" || auth.ClientAuth != "post" {
		t.Fatalf("oauth2 auth not decoded: %+v", auth)
	}
	back, err := json.Marshal(tpl)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	// The Go struct always emits the legacy top-level destination, so compare
	// the steps (where auth lives).
	var original, roundtripped map[string]any
	_ = json.Unmarshal(raw, &original)
	_ = json.Unmarshal(back, &roundtripped)
	if !reflect.DeepEqual(normalize(original["steps"]), normalize(roundtripped["steps"])) {
		t.Fatalf("golden oauth2 steps round-trip diverged:\n%s", back)
	}
}

func normalize(v any) any {
	switch t := v.(type) {
	case map[string]any:
		out := make(map[string]any, len(t))
		for k, v := range t {
			out[k] = normalize(v)
		}
		return out
	case []any:
		out := make([]any, len(t))
		for i, v := range t {
			out[i] = normalize(v)
		}
		return out
	default:
		return v
	}
}
