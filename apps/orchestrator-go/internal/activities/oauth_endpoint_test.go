package activities

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"go.temporal.io/sdk/log"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
)

const oauthClientSecret = "oauth-cl1ent-s3cret"

// oauthWorld is an OAuth2 token endpoint plus a destination that accepts
// only tokens it issued and has not revoked.
type oauthWorld struct {
	t           *testing.T
	tokenSrv    *httptest.Server
	destSrv     *httptest.Server
	tokenReqs   atomic.Int32
	destHits    atomic.Int32
	mu          sync.Mutex
	valid       map[string]bool
	issued      []string
	tokenStatus int // non-zero: token endpoint fails with this status
	destStatus  int // non-zero: destination always answers this status
	a           *Activities
	logs        bytes.Buffer
}

func newOAuthWorld(t *testing.T) *oauthWorld {
	w := &oauthWorld{t: t, valid: map[string]bool{}}
	w.tokenSrv = httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		n := w.tokenReqs.Add(1)
		_ = r.ParseForm()
		id, secret, _ := r.BasicAuth()
		w.mu.Lock()
		status := w.tokenStatus
		w.mu.Unlock()
		rw.Header().Set("Content-Type", "application/json")
		if status == 0 && (id != "svc" || secret != oauthClientSecret || r.PostForm.Get("grant_type") != "client_credentials") {
			status = http.StatusUnauthorized
		}
		if status != 0 {
			rw.WriteHeader(status)
			_, _ = fmt.Fprint(rw, `{"error":"invalid_client"}`)
			return
		}
		tok := fmt.Sprintf("at-%d-%d", n, time.Now().UnixNano())
		w.mu.Lock()
		w.valid[tok] = true
		w.issued = append(w.issued, tok)
		w.mu.Unlock()
		_, _ = fmt.Fprintf(rw, `{"access_token":%q,"token_type":"Bearer","expires_in":3600}`, tok)
	}))
	t.Cleanup(w.tokenSrv.Close)
	w.destSrv = httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		w.destHits.Add(1)
		tok := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
		w.mu.Lock()
		ok, status := w.valid[tok], w.destStatus
		w.mu.Unlock()
		switch {
		case status != 0:
			rw.WriteHeader(status)
			_, _ = fmt.Fprintf(rw, `{"error":"refused %s"}`, tok)
		case !ok:
			rw.WriteHeader(http.StatusUnauthorized)
			// A careless API echoes the credential it refused.
			_, _ = fmt.Fprintf(rw, `{"error":"invalid token %s"}`, tok)
		case r.Method == http.MethodHead:
			rw.WriteHeader(http.StatusOK)
		default:
			rw.WriteHeader(http.StatusCreated)
			_, _ = fmt.Fprint(rw, `{"id":"c1"}`)
		}
	}))
	t.Cleanup(w.destSrv.Close)
	w.a = &Activities{
		d:       Deps{HTTP: &http.Client{Timeout: 5 * time.Second}, AllowPrivateDestinations: true},
		ledger:  newMemLedger(),
		secrets: memSecrets{"crm_oauth": oauthClientSecret, "wrong_oauth": "not-the-secret", "crm_token": "s3cr3t-value"},
	}
	return w
}

func (w *oauthWorld) auth(secretRef string) *DestinationAuth {
	return &DestinationAuth{Type: AuthOAuth2Client, SecretRef: secretRef, TokenURL: w.tokenSrv.URL + "/oauth/token",
		ClientID: "svc", Scope: "contacts.write"}
}

func (w *oauthWorld) revokeAll() {
	w.mu.Lock()
	w.valid = map[string]bool{}
	w.mu.Unlock()
}

func (w *oauthWorld) call(row int64, auth *DestinationAuth) (CallEndpointOutput, error) {
	w.t.Helper()
	suite := &testsuite.WorkflowTestSuite{}
	suite.SetLogger(log.NewStructuredLogger(slog.New(slog.NewTextHandler(&lockedWriter{w: &w.logs, mu: &w.mu}, &slog.HandlerOptions{Level: slog.LevelDebug}))))
	env := suite.NewTestActivityEnvironment()
	env.RegisterActivity(w.a)
	in := CallEndpointInput{
		JobID: 7, RowIndex: row, StepName: "main", Method: http.MethodPost, URL: w.destSrv.URL + "/contacts",
		Payload: map[string]any{"email": "a@example.test"}, HasBody: true, IdempotencyKey: fmt.Sprintf("k%d", row), Auth: auth,
	}
	val, err := env.ExecuteActivity(w.a.CallEndpoint, in)
	var out CallEndpointOutput
	if err == nil {
		if gerr := val.Get(&out); gerr != nil {
			w.t.Fatalf("decode output: %v", gerr)
		}
	}
	return out, err
}

type lockedWriter struct {
	w  *bytes.Buffer
	mu *sync.Mutex
}

func (l *lockedWriter) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.w.Write(p)
}

// assertNoLeak scans everything a call produced for the client secret and
// every issued token.
func (w *oauthWorld) assertNoLeak(texts ...string) {
	w.t.Helper()
	w.mu.Lock()
	defer w.mu.Unlock()
	haystack := strings.Join(texts, "\n") + "\n" + w.logs.String()
	for _, needle := range append([]string{oauthClientSecret}, w.issued...) {
		if strings.Contains(haystack, needle) {
			w.t.Fatalf("credential %q leaked into errors, outputs or logs", needle[:6]+"…")
		}
	}
}

func dump(out CallEndpointOutput, err error) string {
	b, _ := json.Marshal(out)
	s := string(b)
	if err != nil {
		s += " " + err.Error()
	}
	return s
}

func TestOAuth2TokenIsFetchedOnceAndReused(t *testing.T) {
	w := newOAuthWorld(t)
	var texts []string
	for row := int64(0); row < 5; row++ {
		out, err := w.call(row, w.auth("crm_oauth"))
		if err != nil || !out.Succeeded || out.Status != http.StatusCreated {
			t.Fatalf("row %d: %s", row, dump(out, err))
		}
		texts = append(texts, dump(out, err))
	}
	if got := w.tokenReqs.Load(); got != 1 {
		t.Fatalf("token requests = %d, want 1 (cached)", got)
	}
	if got := w.destHits.Load(); got != 5 {
		t.Fatalf("destination hits = %d, want 5", got)
	}
	w.assertNoLeak(texts...)
}

func TestOAuth2RefreshesOnceOn401AndRetriesOnce(t *testing.T) {
	w := newOAuthWorld(t)
	if out, err := w.call(0, w.auth("crm_oauth")); err != nil || !out.Succeeded {
		t.Fatalf("warm-up: %s", dump(out, err))
	}
	// The token is revoked early (or expired at the server's clock).
	w.revokeAll()
	out, err := w.call(1, w.auth("crm_oauth"))
	if err != nil || !out.Succeeded {
		t.Fatalf("after revocation the call must refresh and succeed: %s", dump(out, err))
	}
	if w.tokenReqs.Load() != 2 || w.destHits.Load() != 3 {
		t.Fatalf("token requests %d (want 2), destination hits %d (want 3)", w.tokenReqs.Load(), w.destHits.Load())
	}

	// A destination that keeps refusing gets exactly one retry.
	w.mu.Lock()
	w.destStatus = http.StatusUnauthorized
	w.mu.Unlock()
	hits, reqs := w.destHits.Load(), w.tokenReqs.Load()
	out, err = w.call(2, w.auth("crm_oauth"))
	if err != nil || out.Succeeded || out.Outcome != CallFailed || out.Status != http.StatusUnauthorized {
		t.Fatalf("persistent 401 must fail the row: %s", dump(out, err))
	}
	if w.destHits.Load()-hits != 2 || w.tokenReqs.Load()-reqs != 1 {
		t.Fatalf("persistent 401: %d sends (want 2), %d token requests (want 1)", w.destHits.Load()-hits, w.tokenReqs.Load()-reqs)
	}
	w.assertNoLeak(dump(out, err))
}

func TestOAuth2ConcurrentCallsShareOneToken(t *testing.T) {
	w := newOAuthWorld(t)
	var wg sync.WaitGroup
	errs := make(chan string, 16)
	for row := int64(0); row < 16; row++ {
		wg.Add(1)
		go func(row int64) {
			defer wg.Done()
			if out, err := w.call(row, w.auth("crm_oauth")); err != nil || !out.Succeeded {
				errs <- dump(out, err)
			}
		}(row)
	}
	wg.Wait()
	close(errs)
	for e := range errs {
		t.Fatal(e)
	}
	if got := w.tokenReqs.Load(); got != 1 {
		t.Fatalf("token requests = %d, want 1", got)
	}
}

func TestOAuth2TokenFailures(t *testing.T) {
	w := newOAuthWorld(t)

	// Wrong client secret: the row fails, nothing is sent, no retry.
	out, err := w.call(0, w.auth("wrong_oauth"))
	if errType(err) != ErrTypeOAuthToken {
		t.Fatalf("invalid client: want %s, got %s", ErrTypeOAuthToken, dump(out, err))
	}
	var appErr *temporal.ApplicationError
	if !strings.Contains(err.Error(), "OAuth2 token request failed: 401 invalid_client") {
		t.Fatalf("unclear error: %v", err)
	}
	if ok := asAppErr(err, &appErr); !ok || !appErr.NonRetryable() {
		t.Fatal("invalid_client must be non-retryable")
	}

	// Token endpoint down: retryable, nothing sent.
	w.mu.Lock()
	w.tokenStatus = http.StatusServiceUnavailable
	w.mu.Unlock()
	out2, err2 := w.call(1, w.auth("crm_oauth"))
	if !asAppErr(err2, &appErr) || appErr.NonRetryable() || appErr.Type() != ErrTypeOAuthToken {
		t.Fatalf("503 from the token endpoint must be retryable: %s", dump(out2, err2))
	}

	// Revoked / missing client secret: the existing "not available" error.
	out3, err3 := w.call(2, w.auth("revoked_oauth"))
	if errType(err3) != ErrTypeSecretUnavailable || !strings.Contains(err3.Error(), "not available") {
		t.Fatalf("revoked secret: %s", dump(out3, err3))
	}
	// Incomplete config never reads a secret.
	out4, err4 := w.call(3, &DestinationAuth{Type: AuthOAuth2Client, SecretRef: "crm_oauth"})
	if errType(err4) != ErrTypeSecretUnavailable || !strings.Contains(err4.Error(), "tokenUrl and clientId") {
		t.Fatalf("incomplete oauth2 config: %s", dump(out4, err4))
	}
	if w.destHits.Load() != 0 {
		t.Fatalf("nothing may reach the destination without a token, got %d hits", w.destHits.Load())
	}
	w.assertNoLeak(dump(out, err), dump(out2, err2), dump(out3, err3), dump(out4, err4))
}

func asAppErr(err error, target **temporal.ApplicationError) bool {
	return err != nil && errors.As(err, target)
}

func TestDestinationProbe(t *testing.T) {
	w := newOAuthWorld(t)
	ctx := context.Background()

	// OAuth2: the token request only; the destination is not contacted.
	res, err := w.a.TestDestination(ctx, 1, DestinationProbe{URL: w.destSrv.URL + "/contacts", Method: "POST", Auth: w.auth("crm_oauth")})
	if err != nil || !res.OK || res.Status != 200 || !strings.Contains(res.Message, "token request succeeded") {
		t.Fatalf("oauth2 probe: %+v %v", res, err)
	}
	if w.destHits.Load() != 0 {
		t.Fatal("an OAuth2 probe must not call the destination")
	}
	res, _ = w.a.TestDestination(ctx, 1, DestinationProbe{URL: w.destSrv.URL, Auth: w.auth("wrong_oauth")})
	if res.OK || res.Status != 401 || !strings.Contains(res.Message, "invalid_client") {
		t.Fatalf("oauth2 probe, wrong secret: %+v", res)
	}
	res, _ = w.a.TestDestination(ctx, 1, DestinationProbe{URL: w.destSrv.URL, Auth: w.auth("revoked_oauth")})
	if res.OK || !strings.Contains(res.Message, "not available to this organization") {
		t.Fatalf("oauth2 probe, revoked secret: %+v", res)
	}

	// Bearer against the token-protected destination: rejected.
	res, _ = w.a.TestDestination(ctx, 1, DestinationProbe{URL: w.destSrv.URL + "/contacts", Auth: &DestinationAuth{Type: AuthBearer, SecretRef: "crm_token"}})
	if res.OK || res.Status != 401 || !strings.HasPrefix(res.Message, "Credentials rejected") || res.Details["method"] != "HEAD" {
		t.Fatalf("bearer probe, rejected: %+v", res)
	}
	w.assertNoLeak(fmt.Sprint(res))
}

func TestDestinationProbeStatusMapping(t *testing.T) {
	var methods []string
	var mu sync.Mutex
	statusFor := map[string]int{}
	srv := httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		mu.Lock()
		methods = append(methods, r.Method+" "+r.Header.Get("Authorization"))
		st := statusFor[r.Method]
		mu.Unlock()
		if r.Method != http.MethodHead && r.Method != http.MethodGet {
			t.Errorf("probe sent %s; it must never create data", r.Method)
		}
		rw.WriteHeader(st)
	}))
	defer srv.Close()
	a := &Activities{d: Deps{HTTP: &http.Client{Timeout: 5 * time.Second}}, secrets: memSecrets{"crm_token": "s3cr3t-value"}}
	bearer := &DestinationAuth{Type: AuthBearer, SecretRef: "crm_token"}
	for _, tc := range []struct {
		head, get int
		ok        bool
		prefix    string
	}{
		{200, 0, true, "Reachable, credentials accepted (status 200)"},
		{302, 0, true, "Reachable, credentials accepted (status 302)"},
		{404, 0, true, "Reachable, credentials accepted (status 404)"},
		{405, 204, true, "Reachable, credentials accepted (status 204)"},
		{405, 405, true, "Reachable, credentials accepted (status 405)"},
		{403, 0, false, "Credentials rejected (status 403)"},
		{500, 0, false, "Destination responded with status 500"},
	} {
		mu.Lock()
		statusFor = map[string]int{http.MethodHead: tc.head, http.MethodGet: tc.get}
		methods = nil
		mu.Unlock()
		res, err := a.TestDestination(context.Background(), 1, DestinationProbe{URL: srv.URL + "/x", Method: "POST", Auth: bearer})
		if err != nil || res.OK != tc.ok || res.Message != tc.prefix {
			t.Fatalf("HEAD %d / GET %d: %+v %v", tc.head, tc.get, res, err)
		}
		mu.Lock()
		if !strings.HasSuffix(methods[0], "Bearer s3cr3t-value") {
			t.Fatalf("probe must send the auth header: %v", methods)
		}
		mu.Unlock()
	}
	res, _ := a.TestDestination(context.Background(), 1, DestinationProbe{URL: "https://user:pw@example.test/"})
	if res.OK || !strings.Contains(res.Message, "credentials") {
		t.Fatalf("userinfo URL: %+v", res)
	}
	if strings.Contains(fmt.Sprint(res), "s3cr3t-value") {
		t.Fatal("secret leaked into a probe result")
	}
}
