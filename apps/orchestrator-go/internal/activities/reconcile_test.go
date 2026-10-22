package activities

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/migration-platform/orchestrator/internal/reconcile"
	"github.com/migration-platform/orchestrator/internal/template"
)

// The verification call is a read: GET or HEAD, no body, no idempotency
// header, the identity step's credentials, and never the operation ledger.
func TestVerifyRecordIsReadOnly(t *testing.T) {
	type seen struct {
		method, path, query, auth, idem string
		body                            []byte
	}
	var got []seen
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		b, _ := io.ReadAll(r.Body)
		got = append(got, seen{r.Method, r.URL.Path, r.URL.RawQuery, r.Header.Get("Authorization"), r.Header.Get("Idempotency-Key"), b})
		if r.URL.Path == "/customers/404" {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		_, _ = w.Write([]byte(`{"id":"c-7","email":"a@x.test"}`))
	}))
	t.Cleanup(srv.Close)
	ledger := newMemLedger()
	a := &Activities{
		d:       Deps{HTTP: &http.Client{Timeout: 5 * time.Second}},
		ledger:  ledger,
		secrets: memSecrets{"crm_token": "s3cr3t-value"},
	}
	auth, err := a.resolveAuth(context.Background(), CallEndpointInput{JobID: 7, Auth: verifyAuth(&template.Auth{Type: "bearer", SecretRef: "crm_token"})})
	if err != nil {
		t.Fatal(err)
	}
	v := template.ReconcileVerify{
		URL:        srv.URL + "/customers/{id}",
		PathParams: map[string]any{"id": map[string]any{"$fromResponse": "main", "path": "$.id"}},
		Headers:    map[string]any{"Accept": "application/json"},
		FoundPath:  "$.id",
		Compare:    []template.ReconcileCompare{{Path: "$.email", Expect: map[string]any{"$from": "email"}}},
	}
	row := reconcile.Row{Index: 1, Status: "succeeded", Source: map[string]any{"email": "a@x.test"}, Response: json.RawMessage(`{"id":"c-7"}`)}
	p := reconcile.Plan{IdentityStep: "main", IDPath: "$.id", Verify: &v}

	obs := a.verifyRecord(context.Background(), v, row, auth)
	res := reconcile.FromReadback(reconcile.FromReceipt(row, p), row, p, obs)
	if res.Verdict != reconcile.VerdictMatched || res.Basis != reconcile.BasisReadback {
		t.Fatalf("got %+v", res)
	}

	row404 := row
	row404.Response = json.RawMessage(`{"id":"404"}`)
	if res := reconcile.FromReadback(reconcile.FromReceipt(row404, p), row404, p, a.verifyRecord(context.Background(), v, row404, auth)); res.Verdict != reconcile.VerdictMissing {
		t.Fatalf("404: got %+v", res)
	}

	head := v
	head.Method, head.FoundPath, head.Compare = "HEAD", "", nil
	if obs := a.verifyRecord(context.Background(), head, row, auth); obs.Status != 200 {
		t.Fatalf("HEAD: %+v", obs)
	}

	write := v
	write.Method = "POST"
	before := len(got)
	if obs := a.verifyRecord(context.Background(), write, row, auth); obs.RenderErr == nil {
		t.Fatal("a non-read verification method was accepted")
	}
	if len(got) != before {
		t.Fatal("a non-read verification request was sent")
	}

	if len(got) != 3 {
		t.Fatalf("requests = %d, want 3", len(got))
	}
	for _, s := range got {
		if s.method != http.MethodGet && s.method != http.MethodHead {
			t.Errorf("method %s", s.method)
		}
		if len(s.body) != 0 || s.idem != "" {
			t.Errorf("verification sent a body or idempotency key: %+v", s)
		}
		if s.auth != "Bearer s3cr3t-value" {
			t.Errorf("auth = %q", s.auth)
		}
	}
	if len(ledger.ops) != 0 {
		t.Fatalf("verification touched the operation ledger: %d operations", len(ledger.ops))
	}

	// A receipt without the id the URL needs: nothing is sent.
	noID := row
	noID.Response = json.RawMessage(`{}`)
	before = len(got)
	if obs := a.verifyRecord(context.Background(), v, noID, auth); obs.RenderErr == nil || len(got) != before {
		t.Fatalf("unrenderable verification: %+v, sent=%d", obs, len(got)-before)
	}
}

func TestVerifyRateIsBounded(t *testing.T) {
	for declared, want := range map[float64]float64{0: defaultVerifyRate, -1: defaultVerifyRate, 5: 5, 500: maxVerifyRate} {
		if got := verifyRate(declared); got != want {
			t.Errorf("verifyRate(%v) = %v, want %v", declared, got, want)
		}
	}
}
