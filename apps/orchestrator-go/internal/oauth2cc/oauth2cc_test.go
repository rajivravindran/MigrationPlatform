package oauth2cc

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

const secret = "cl1ent-s3cret-value"

type tokenServer struct {
	srv       *httptest.Server
	requests  atomic.Int32
	expiresIn string
	status    int
	lastForm  map[string]string
	lastAuth  string
	mu        sync.Mutex
}

func newTokenServer(t *testing.T) *tokenServer {
	ts := &tokenServer{expiresIn: "3600"}
	ts.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		n := ts.requests.Add(1)
		_ = r.ParseForm()
		ts.mu.Lock()
		ts.lastForm = map[string]string{}
		for k := range r.PostForm {
			ts.lastForm[k] = r.PostForm.Get(k)
		}
		ts.lastAuth = r.Header.Get("Authorization")
		status := ts.status
		ts.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		if status != 0 {
			w.WriteHeader(status)
			_, _ = fmt.Fprintf(w, `{"error":"invalid_client","error_description":"bad secret %s"}`, secret)
			return
		}
		_, _ = fmt.Fprintf(w, `{"access_token":"tok-%d","token_type":"Bearer","expires_in":%s}`, n, ts.expiresIn)
	}))
	t.Cleanup(ts.srv.Close)
	return ts
}

func (ts *tokenServer) cfg() Config {
	return Config{TokenURL: ts.srv.URL + "/oauth/token", ClientID: "svc client", ClientSecret: secret, Scope: "write", Audience: "api://crm"}
}

func newClient(now *time.Time) *Client {
	return &Client{HTTP: &http.Client{Timeout: 5 * time.Second}, AllowHTTP: true, Now: func() time.Time { return *now }}
}

func TestTokenIsCachedUntilAMinuteBeforeExpiry(t *testing.T) {
	ts := newTokenServer(t)
	now := time.Unix(1_700_000_000, 0)
	c := newClient(&now)
	ctx := context.Background()

	tok, err := c.Token(ctx, 1, ts.cfg())
	if err != nil || tok.AccessToken != "tok-1" || tok.ExpiresIn != 3600 {
		t.Fatalf("first token: %+v %v", tok, err)
	}
	now = now.Add(3539 * time.Second)
	if tok, _ = c.Token(ctx, 1, ts.cfg()); tok.AccessToken != "tok-1" {
		t.Fatalf("token reused until expires_in-60s, got %s", tok.AccessToken)
	}
	now = now.Add(time.Second)
	if tok, _ = c.Token(ctx, 1, ts.cfg()); tok.AccessToken != "tok-2" {
		t.Fatalf("token refreshed at expires_in-60s, got %s", tok.AccessToken)
	}
	if got := ts.requests.Load(); got != 2 {
		t.Fatalf("token requests = %d, want 2", got)
	}
}

func TestTokenCacheKey(t *testing.T) {
	ts := newTokenServer(t)
	now := time.Unix(1_700_000_000, 0)
	c := newClient(&now)
	ctx := context.Background()
	base := ts.cfg()
	_, _ = c.Token(ctx, 1, base)

	otherScope := base
	otherScope.Scope = "read"
	rotated := base
	rotated.ClientSecret = "rotated-secret"
	for _, tc := range []struct {
		org int64
		cfg Config
	}{{2, base}, {1, otherScope}, {1, rotated}} {
		before := ts.requests.Load()
		if _, err := c.Token(ctx, tc.org, tc.cfg); err != nil {
			t.Fatal(err)
		}
		if ts.requests.Load() != before+1 {
			t.Fatalf("org %d scope %q: expected a separate token", tc.org, tc.cfg.Scope)
		}
	}
	before := ts.requests.Load()
	_, _ = c.Token(ctx, 1, base)
	if ts.requests.Load() != before {
		t.Fatal("same key must reuse the cached token")
	}
}

func TestShortAndMissingLifetimes(t *testing.T) {
	for _, tc := range []struct {
		expiresIn string
		reuse     time.Duration
		refresh   time.Duration
	}{
		{"10", 4 * time.Second, 5 * time.Second},      // half of a short lifetime
		{`"120"`, 59 * time.Second, 60 * time.Second}, // quoted number
		{"null", 299 * time.Second, 300 * time.Second},
	} {
		ts := newTokenServer(t)
		ts.expiresIn = tc.expiresIn
		now := time.Unix(1_700_000_000, 0)
		c := newClient(&now)
		start := now
		_, _ = c.Token(context.Background(), 1, ts.cfg())
		now = start.Add(tc.reuse)
		_, _ = c.Token(context.Background(), 1, ts.cfg())
		if ts.requests.Load() != 1 {
			t.Fatalf("expires_in %s: refreshed too early", tc.expiresIn)
		}
		now = start.Add(tc.refresh)
		_, _ = c.Token(context.Background(), 1, ts.cfg())
		if ts.requests.Load() != 2 {
			t.Fatalf("expires_in %s: not refreshed at %s", tc.expiresIn, tc.refresh)
		}
	}
}

func TestConcurrentCallersShareOneRequest(t *testing.T) {
	ts := newTokenServer(t)
	now := time.Unix(1_700_000_000, 0)
	c := newClient(&now)
	var wg sync.WaitGroup
	tokens := make([]string, 32)
	for i := range tokens {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			tok, err := c.Token(context.Background(), 1, ts.cfg())
			if err != nil {
				t.Error(err)
			}
			tokens[i] = tok.AccessToken
		}(i)
	}
	wg.Wait()
	if got := ts.requests.Load(); got != 1 {
		t.Fatalf("token requests = %d, want 1", got)
	}
	for _, tok := range tokens {
		if tok != "tok-1" {
			t.Fatalf("got %q", tok)
		}
	}
}

func TestInvalidateOnlyDropsTheStaleToken(t *testing.T) {
	ts := newTokenServer(t)
	now := time.Unix(1_700_000_000, 0)
	c := newClient(&now)
	ctx := context.Background()
	first, _ := c.Token(ctx, 1, ts.cfg())
	c.Invalidate(ctx, 1, ts.cfg(), first.AccessToken)
	second, _ := c.Token(ctx, 1, ts.cfg())
	if second.AccessToken == first.AccessToken {
		t.Fatal("invalidated token must be replaced")
	}
	// A second 401 seen with the old token must not discard the new one.
	c.Invalidate(ctx, 1, ts.cfg(), first.AccessToken)
	third, _ := c.Token(ctx, 1, ts.cfg())
	if third.AccessToken != second.AccessToken || ts.requests.Load() != 2 {
		t.Fatalf("stale invalidation refreshed again: %s, %d requests", third.AccessToken, ts.requests.Load())
	}
}

func TestClientAuthentication(t *testing.T) {
	ts := newTokenServer(t)
	now := time.Unix(1_700_000_000, 0)
	c := newClient(&now)

	if _, err := c.Fetch(context.Background(), ts.cfg()); err != nil {
		t.Fatal(err)
	}
	want := "Basic " + base64.StdEncoding.EncodeToString([]byte("svc+client:"+secret))
	if ts.lastAuth != want {
		t.Fatalf("basic auth header %q, want %q", ts.lastAuth, want)
	}
	if ts.lastForm["grant_type"] != "client_credentials" || ts.lastForm["scope"] != "write" ||
		ts.lastForm["audience"] != "api://crm" || ts.lastForm["client_secret"] != "" {
		t.Fatalf("basic form: %v", ts.lastForm)
	}

	cfg := ts.cfg()
	cfg.ClientAuth = ClientAuthPost
	cfg.Scope, cfg.Audience = "", ""
	if _, err := c.Fetch(context.Background(), cfg); err != nil {
		t.Fatal(err)
	}
	if ts.lastAuth != "" || ts.lastForm["client_id"] != "svc client" || ts.lastForm["client_secret"] != secret {
		t.Fatalf("post auth: header %q form %v", ts.lastAuth, ts.lastForm)
	}
	if _, ok := ts.lastForm["scope"]; ok {
		t.Fatal("empty scope must not be sent")
	}
}

func TestFailuresAreClearAndNeverCarryTheSecret(t *testing.T) {
	ts := newTokenServer(t)
	now := time.Unix(1_700_000_000, 0)
	c := newClient(&now)

	ts.status = http.StatusUnauthorized
	_, err := c.Token(context.Background(), 1, ts.cfg())
	var oerr *Error
	if !errors.As(err, &oerr) || oerr.Retryable || oerr.Code != "invalid_client" || oerr.Status != 401 {
		t.Fatalf("401: %#v", err)
	}
	if !strings.HasPrefix(err.Error(), "OAuth2 token request failed: 401 invalid_client") {
		t.Fatalf("message %q", err.Error())
	}
	if strings.Contains(err.Error(), secret) {
		t.Fatalf("secret echoed by the server leaked: %q", err.Error())
	}

	ts.status = http.StatusServiceUnavailable
	_, err = c.Token(context.Background(), 1, ts.cfg())
	if !errors.As(err, &oerr) || !oerr.Retryable {
		t.Fatalf("503 must be retryable: %#v", err)
	}

	ts.srv.Close()
	_, err = c.Token(context.Background(), 1, ts.cfg())
	if !errors.As(err, &oerr) || !oerr.Retryable || oerr.Status != 0 {
		t.Fatalf("transport failure must be retryable: %#v", err)
	}
	if strings.Contains(err.Error(), secret) {
		t.Fatal("secret leaked into a transport error")
	}
}

func TestTokenURLRules(t *testing.T) {
	for _, tc := range []struct {
		url       string
		allowHTTP bool
		ok        bool
	}{
		{"https://idp.example.com/oauth/token", false, true},
		{"http://idp.example.com/oauth/token", false, false},
		{"http://idp.example.com/oauth/token", true, true},
		{"https://user:pw@idp.example.com/token", false, false},
		{"ftp://idp.example.com/token", true, false},
		{"/oauth/token", true, false},
	} {
		if err := CheckTokenURL(tc.url, tc.allowHTTP); (err == nil) != tc.ok {
			t.Errorf("%s allowHTTP=%v: err=%v", tc.url, tc.allowHTTP, err)
		}
	}
	c := &Client{HTTP: http.DefaultClient}
	_, err := c.Fetch(context.Background(), Config{TokenURL: "http://idp.example.com/t", ClientID: "x", ClientSecret: secret})
	if err == nil || !strings.Contains(err.Error(), "https") {
		t.Fatalf("http token URL must be refused without AllowHTTP: %v", err)
	}
}
