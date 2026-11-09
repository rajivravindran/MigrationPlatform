package main

import (
	"encoding/json"
	"net/http"
	"net/url"
	"strings"
	"testing"
)

func tokenRequest(t *testing.T, base string, form url.Values, basicID, basicSecret string) (int, map[string]any) {
	t.Helper()
	req, _ := http.NewRequest(http.MethodPost, base+"/oauth/token", strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	if basicID != "" {
		req.SetBasicAuth(url.QueryEscape(basicID), url.QueryEscape(basicSecret))
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	var body map[string]any
	_ = json.NewDecoder(resp.Body).Decode(&body)
	return resp.StatusCode, body
}

func postWithToken(t *testing.T, base, token, externalID string) int {
	t.Helper()
	req, _ := http.NewRequest(http.MethodPost, base+"/v1/customers", strings.NewReader(`{"external_id":"`+externalID+`"}`))
	req.Header.Set("Content-Type", "application/json")
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	return resp.StatusCode
}

func oauthState(t *testing.T, base string) (reqs []TokenRequest, issued []string) {
	t.Helper()
	resp, err := http.Get(base + "/_admin/oauth")
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	var body struct {
		TokenRequests []TokenRequest `json:"token_requests"`
		IssuedTokens  []string       `json:"issued_tokens"`
	}
	_ = json.NewDecoder(resp.Body).Decode(&body)
	return body.TokenRequests, body.IssuedTokens
}

func TestOAuthTokenEndpointAndProtectedRoutes(t *testing.T) {
	_, ts, _ := newTestServer(t, Config{OAuthClientID: "svc client", OAuthClientSecret: "cs&1", OAuthExpiresIn: 120})
	grant := url.Values{"grant_type": {"client_credentials"}, "scope": {"customers.write"}}

	status, body := tokenRequest(t, ts.URL, grant, "svc client", "cs&1")
	if status != http.StatusOK || body["token_type"] != "Bearer" || body["expires_in"] != float64(120) || body["scope"] != "customers.write" {
		t.Fatalf("basic: %d %v", status, body)
	}
	basicTok := body["access_token"].(string)

	post := url.Values{"grant_type": {"client_credentials"}, "client_id": {"svc client"}, "client_secret": {"cs&1"}}
	status, body = tokenRequest(t, ts.URL, post, "", "")
	if status != http.StatusOK || body["access_token"] == basicTok {
		t.Fatalf("post: %d %v", status, body)
	}

	status, body = tokenRequest(t, ts.URL, grant, "svc client", "wrong")
	if status != http.StatusUnauthorized || body["error"] != "invalid_client" {
		t.Fatalf("invalid client: %d %v", status, body)
	}
	status, body = tokenRequest(t, ts.URL, url.Values{"grant_type": {"password"}}, "svc client", "cs&1")
	if status != http.StatusBadRequest || body["error"] != "unsupported_grant_type" {
		t.Fatalf("grant type: %d %v", status, body)
	}

	if got := postWithToken(t, ts.URL, basicTok, "C-1"); got != http.StatusCreated {
		t.Fatalf("issued token: %d", got)
	}
	for _, tok := range []string{"", "fx-forged", "s3cret"} {
		if got := postWithToken(t, ts.URL, tok, "C-2"); got != http.StatusUnauthorized {
			t.Fatalf("token %q: %d", tok, got)
		}
	}
	reqs, issued := oauthState(t, ts.URL)
	if len(reqs) != 4 || len(issued) != 2 || reqs[0].ClientAuth != "basic" || reqs[1].ClientAuth != "post" ||
		reqs[2].Outcome != "invalid_client" || reqs[3].Outcome != "unsupported_grant_type" {
		t.Fatalf("token requests %+v issued %v", reqs, issued)
	}

	// The admin config never shows the client secret.
	resp, _ := http.Get(ts.URL + "/_admin/config")
	var cfg Config
	_ = json.NewDecoder(resp.Body).Decode(&cfg)
	resp.Body.Close()
	if cfg.OAuthClientSecret != "set" {
		t.Fatalf("config leaked the client secret: %+v", cfg)
	}
}

func TestOAuthTokenMaxUsesAndRevoke(t *testing.T) {
	_, ts, _ := newTestServer(t, Config{OAuthClientID: "svc", OAuthClientSecret: "cs", OAuthTokenMaxUses: 2})
	grant := url.Values{"grant_type": {"client_credentials"}}
	_, body := tokenRequest(t, ts.URL, grant, "svc", "cs")
	tok := body["access_token"].(string)
	for i, want := range []int{http.StatusCreated, http.StatusCreated, http.StatusUnauthorized} {
		if got := postWithToken(t, ts.URL, tok, "C-"+string(rune('a'+i))); got != want {
			t.Fatalf("use %d: %d, want %d", i+1, got, want)
		}
	}
	_, body = tokenRequest(t, ts.URL, grant, "svc", "cs")
	fresh := body["access_token"].(string)
	resp, _ := http.Post(ts.URL+"/_admin/oauth/revoke", "application/json", nil)
	resp.Body.Close()
	if got := postWithToken(t, ts.URL, fresh, "C-z"); got != http.StatusUnauthorized {
		t.Fatalf("revoked token accepted: %d", got)
	}
	resp, _ = http.Post(ts.URL+"/_admin/reset", "application/json", nil)
	resp.Body.Close()
	if reqs, issued := oauthState(t, ts.URL); len(reqs) != 0 || len(issued) != 0 {
		t.Fatal("reset must clear OAuth state")
	}
}

func TestHeadProbeOnProtectedRoute(t *testing.T) {
	_, ts, _ := newTestServer(t, Config{RequiredToken: "s3cret"})
	for _, tc := range []struct {
		token string
		want  int
	}{{"", http.StatusUnauthorized}, {"s3cret", http.StatusOK}} {
		req, _ := http.NewRequest(http.MethodHead, ts.URL+"/v1/customers", nil)
		if tc.token != "" {
			req.Header.Set("Authorization", "Bearer "+tc.token)
		}
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		resp.Body.Close()
		if resp.StatusCode != tc.want {
			t.Fatalf("HEAD with %q: %d, want %d", tc.token, resp.StatusCode, tc.want)
		}
	}
	if n := len(receipts(t, ts.URL)); n != 0 {
		t.Fatalf("a probe must not write, got %d receipts", n)
	}
}
