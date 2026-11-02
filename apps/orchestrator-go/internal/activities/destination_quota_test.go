package activities

import (
	"context"
	"errors"
	"io"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/quota"
	"github.com/migration-platform/orchestrator/internal/template"
)

// fakeQuota records admission calls; its ledger probe proves admission
// happens before the operation ledger opens an attempt.
type fakeQuota struct {
	mu         sync.Mutex
	acquired   []quota.Request
	throttled  []time.Duration
	exceed     bool
	beforeOpen func() bool
	sawOpen    bool
}

func (q *fakeQuota) Acquire(_ context.Context, r quota.Request, heartbeat func()) (quota.Grant, error) {
	q.mu.Lock()
	defer q.mu.Unlock()
	q.acquired = append(q.acquired, r)
	if q.beforeOpen != nil && q.beforeOpen() {
		q.sawOpen = true
	}
	if heartbeat != nil {
		heartbeat()
	}
	if q.exceed {
		return quota.Grant{}, &quota.WaitExceededError{Waited: time.Minute, RetryAfter: 7 * time.Second}
	}
	return quota.Grant{Path: "coordinated"}, nil
}

func (q *fakeQuota) Throttled(_ context.Context, _ quota.Request, retryAfter time.Duration) time.Duration {
	q.mu.Lock()
	defer q.mu.Unlock()
	q.throttled = append(q.throttled, retryAfter)
	if retryAfter <= 0 {
		return time.Second
	}
	return retryAfter
}

func withQuota(f *endpointFixture, q *fakeQuota) {
	f.a.d.Quota = q
	f.a.jobOrgs = newJobOrgCache(func(_ context.Context, jobID int64) (int64, error) {
		if jobID != 7 {
			return 0, errors.New("unexpected job")
		}
		return 42, nil
	})
}

func nextRetryDelay(err error) time.Duration {
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) {
		return appErr.NextRetryDelay()
	}
	return 0
}

func TestCallEndpointAdmitsBeforeOpeningAnAttempt(t *testing.T) {
	f := newEndpointFixture(t, status(201))
	q := &fakeQuota{}
	q.beforeOpen = func() bool {
		f.ledger.mu.Lock()
		defer f.ledger.mu.Unlock()
		return len(f.ledger.ops) > 0
	}
	withQuota(f, q)
	in := f.input("POST")
	in.Auth = &DestinationAuth{Type: "bearer", SecretRef: "crm_token"}
	in.Quota = &QuotaRef{Key: "crm-prod", RequestsPerSecond: 12, Burst: 3}
	out, err := f.call(in)
	if err != nil || !out.Succeeded {
		t.Fatalf("out=%+v err=%v", out, err)
	}
	if len(q.acquired) != 1 || q.sawOpen {
		t.Fatalf("want one admission before the ledger opened an attempt; acquired=%d sawOpen=%v", len(q.acquired), q.sawOpen)
	}
	got := q.acquired[0]
	if got.Scope != quota.Scope(42, "crm-prod", "", "") || got.JobID != 7 || got.RPS != 12 || got.Burst != 3 {
		t.Fatalf("admission request %+v", got)
	}
}

func TestCallEndpointDefaultScopeIsHostAndCredential(t *testing.T) {
	f := newEndpointFixture(t, status(200))
	q := &fakeQuota{}
	withQuota(f, q)
	in := f.input("PUT")
	in.Auth = &DestinationAuth{Type: "bearer", SecretRef: "crm_token"}
	if _, err := f.call(in); err != nil {
		t.Fatal(err)
	}
	host := strings.TrimPrefix(f.srv.URL, "http://")
	if want := quota.Scope(42, "", host, "crm_token"); q.acquired[0].Scope != want {
		t.Fatalf("scope %q, want %q", q.acquired[0].Scope, want)
	}
}

func TestCallEndpointQuotaWaitSendsNothingAndOpensNoAttempt(t *testing.T) {
	f := newEndpointFixture(t, status(201))
	withQuota(f, &fakeQuota{exceed: true})
	_, err := f.call(f.input("POST"))
	if errType(err) != ErrTypeQuotaWait {
		t.Fatalf("want %s, got %v", ErrTypeQuotaWait, err)
	}
	if d := nextRetryDelay(err); d != 7*time.Second {
		t.Fatalf("retry should wait for the quota's suggestion; NextRetryDelay=%s", d)
	}
	if f.hits.Load() != 0 || len(f.ledger.ops) != 0 {
		t.Fatalf("nothing may be sent or opened; hits=%d ops=%d", f.hits.Load(), len(f.ledger.ops))
	}
}

func TestCallEndpoint429BacksOffSharedQuotaAndHonoursRetryAfter(t *testing.T) {
	f := newEndpointFixture(t, func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Retry-After", "2")
		w.WriteHeader(http.StatusTooManyRequests)
	})
	q := &fakeQuota{}
	withQuota(f, q)
	_, err := f.call(f.input("POST"))
	if errType(err) != ErrTypeDestinationThrottled {
		t.Fatalf("want %s, got %v", ErrTypeDestinationThrottled, err)
	}
	if d := nextRetryDelay(err); d != 2*time.Second {
		t.Fatalf("NextRetryDelay=%s, want Retry-After 2s", d)
	}
	if len(q.throttled) != 1 || q.throttled[0] != 2*time.Second {
		t.Fatalf("the shared quota must record the 429: %v", q.throttled)
	}
	if got := f.ledger.state(t); got != opPending {
		t.Fatalf("a 429 was not applied; state %s, want pending", got)
	}
}

func TestCallEndpoint429WithoutQuotaStillRetryable(t *testing.T) {
	f := newEndpointFixture(t, status(429))
	_, err := f.call(f.input("POST"))
	if err == nil || errType(err) != ErrTypeDestinationThrottled {
		t.Fatalf("want a retryable %s, got %v", ErrTypeDestinationThrottled, err)
	}
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) && appErr.NonRetryable() {
		t.Fatal("429 must be retryable")
	}
}

func TestCallEndpointLookupThenSendTakesATokenPerRequest(t *testing.T) {
	sends := 0
	f := newEndpointFixture(t, func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/lookup") {
			_, _ = io.WriteString(w, `{"items":[]}`)
			return
		}
		sends++
		if sends == 1 {
			status(504)(w, r)
			return
		}
		status(201)(w, r)
	})
	q := &fakeQuota{}
	withQuota(f, q)
	in := f.input("POST")
	in.DeliveryMode = template.DeliveryLookup
	in.Lookup = &RenderedLookup{URL: f.srv.URL + "/lookup?email=a@example.test", FoundPath: "$.items[0].id"}
	if _, err := f.call(in); errType(err) != ErrTypeOutcomeUnknown {
		t.Fatalf("first attempt: %v", err)
	}
	out, err := f.call(in)
	if err != nil || !out.Succeeded {
		t.Fatalf("lookup found nothing, so the second attempt sends: out=%+v err=%v", out, err)
	}
	// send; then lookup + send.
	if len(q.acquired) != 3 {
		t.Fatalf("admissions=%d, want 3 (one per destination request)", len(q.acquired))
	}
}

// DEF-023: inside a row chunk a quota wait must not heartbeat with the row's
// short-lived context. The SDK flushes a batched heartbeat with the context
// it was given; once the row had cancelled it the flush failed and the SDK
// cancelled the whole chunk. The chunk's ticker heartbeats instead.
func TestQuotaWaitHeartbeatsOnlyOutsideRowChunks(t *testing.T) {
	if quotaWaitHeartbeat(withChunkHeartbeat(context.Background())) != nil {
		t.Fatal("a row chunk's quota wait must leave heartbeats to the chunk")
	}
	if !chunkOwnsHeartbeat(withChunkHeartbeat(context.WithoutCancel(context.Background()))) {
		t.Fatal("the marker must survive WithoutCancel")
	}
	if quotaWaitHeartbeat(context.Background()) == nil {
		t.Fatal("a per-row CallEndpoint activity still heartbeats while it waits")
	}
}
