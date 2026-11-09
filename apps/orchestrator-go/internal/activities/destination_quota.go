package activities

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/quota"
)

// Error types for destination admission.
const (
	// ErrTypeQuotaWait: no destination quota became available within the
	// wait budget. Nothing was sent and no attempt was opened; retryable.
	ErrTypeQuotaWait = "DestinationQuotaWait"
	// ErrTypeDestinationThrottled: the destination answered 429. Nothing was
	// applied; the retry honours Retry-After.
	ErrTypeDestinationThrottled = "DestinationThrottled"
)

// QuotaRef is the destination's declared quota (template destination.quota),
// forwarded by the workflow. Nil uses the deployment default for the
// destination host and auth secret.
type QuotaRef struct {
	Key               string  `json:"key,omitempty"`
	RequestsPerSecond float64 `json:"requestsPerSecond,omitempty"`
	Burst             int     `json:"burst,omitempty"`
}

// quotaRequest names the budget a call draws from: the job's organization
// plus the declared account key, or the destination host and auth secret.
func (a *Activities) quotaRequest(ctx context.Context, in CallEndpointInput) (quota.Request, error) {
	org, err := a.jobOrgID(ctx, in.JobID)
	if err != nil {
		return quota.Request{}, err
	}
	var key, secret string
	var rps float64
	var burst int
	if in.Quota != nil {
		key, rps, burst = in.Quota.Key, in.Quota.RequestsPerSecond, in.Quota.Burst
	}
	if in.Auth != nil {
		secret = in.Auth.SecretRef
	}
	host := ""
	if u, err := url.Parse(in.URL); err == nil {
		host = strings.ToLower(u.Host)
	}
	return quota.Request{Scope: quota.Scope(org, key, host, secret), JobID: in.JobID, RPS: rps, Burst: burst}, nil
}

// chunkHeartbeatKey marks the context of a row run by ProcessRowChunk.
type chunkHeartbeatKey struct{}

// withChunkHeartbeat marks ctx as belonging to a row chunk, whose own ticker
// heartbeats with the activity's context (DEF-023).
func withChunkHeartbeat(ctx context.Context) context.Context {
	return context.WithValue(ctx, chunkHeartbeatKey{}, true)
}

func chunkOwnsHeartbeat(ctx context.Context) bool {
	v, _ := ctx.Value(chunkHeartbeatKey{}).(bool)
	return v
}

// quotaWaitHeartbeat is what a quota wait calls while it waits: the
// activity's heartbeat, except inside a row chunk. There a row's context
// is a short-lived per-attempt context; the SDK batches heartbeats and
// flushes the last one with the context it was given, after the row has
// finished and cancelled it. That flush fails, the SDK treats the failure
// as a lost heartbeat and cancels the whole chunk activity locally, and
// the server only notices at the heartbeat timeout: under destination
// quota backpressure chunks were cancelled and retried with growing
// backoff and throughput collapsed (DEF-023). The chunk's ticker keeps
// the activity alive instead.
func quotaWaitHeartbeat(ctx context.Context) func() {
	if chunkOwnsHeartbeat(ctx) {
		return nil
	}
	return func() { activity.RecordHeartbeat(ctx) }
}

// admitDestination waits for destination quota. It runs before the
// operation ledger opens an attempt, so a wait that ends the activity
// (worker loss, timeout) leaves no "sending" operation behind.
func (a *Activities) admitDestination(ctx context.Context, in CallEndpointInput) (*quota.Request, error) {
	if a.d.Quota == nil {
		return nil, nil
	}
	req, err := a.quotaRequest(ctx, in)
	if err != nil {
		return nil, fmt.Errorf("destination quota scope: %w", err)
	}
	if err := a.admit(ctx, req); err != nil {
		return nil, err
	}
	return &req, nil
}

func (a *Activities) admit(ctx context.Context, req quota.Request) error {
	_, err := a.d.Quota.Acquire(ctx, req, quotaWaitHeartbeat(ctx))
	if w, ok := quota.IsWaitExceeded(err); ok {
		return temporal.NewApplicationErrorWithOptions(w.Error(), ErrTypeQuotaWait,
			temporal.ApplicationErrorOptions{NextRetryDelay: w.RetryAfter})
	}
	return err
}

// throttledError records a 429 against the shared quota (every worker backs
// off) and returns a retryable error that honours Retry-After.
func (a *Activities) throttledError(ctx context.Context, req *quota.Request, header http.Header, msg string) error {
	retryAfter := quota.ParseRetryAfter(header, time.Now())
	if a.d.Quota != nil && req != nil {
		delay := a.d.Quota.Throttled(ctx, *req, retryAfter)
		if retryAfter > 0 {
			retryAfter = delay
		}
	}
	if retryAfter > 0 {
		if retryAfter > time.Minute {
			retryAfter = time.Minute
		}
		return temporal.NewApplicationErrorWithOptions(msg, ErrTypeDestinationThrottled,
			temporal.ApplicationErrorOptions{NextRetryDelay: retryAfter})
	}
	return temporal.NewApplicationError(msg, ErrTypeDestinationThrottled)
}

// jobOrgID resolves (and caches) a job's organization for quota scoping.
func (a *Activities) jobOrgID(ctx context.Context, jobID int64) (int64, error) {
	if a.jobOrgs == nil {
		return 0, errors.New("job organization lookup is not configured")
	}
	return a.jobOrgs.lookup(ctx, jobID)
}

// jobOrgCache maps job id to organization id. Jobs never change
// organization, so entries never go stale; the map is reset when full.
type jobOrgCache struct {
	mu    sync.Mutex
	orgs  map[int64]int64
	fetch func(ctx context.Context, jobID int64) (int64, error)
}

const maxJobOrgEntries = 4096

func newJobOrgCache(fetch func(ctx context.Context, jobID int64) (int64, error)) *jobOrgCache {
	return &jobOrgCache{orgs: map[int64]int64{}, fetch: fetch}
}

func (c *jobOrgCache) lookup(ctx context.Context, jobID int64) (int64, error) {
	c.mu.Lock()
	org, ok := c.orgs[jobID]
	c.mu.Unlock()
	if ok {
		return org, nil
	}
	org, err := c.fetch(ctx, jobID)
	if err != nil {
		return 0, err
	}
	c.mu.Lock()
	if len(c.orgs) >= maxJobOrgEntries {
		c.orgs = map[int64]int64{}
	}
	c.orgs[jobID] = org
	c.mu.Unlock()
	return org, nil
}

func pgJobOrg(db *pgxpool.Pool) func(ctx context.Context, jobID int64) (int64, error) {
	return func(ctx context.Context, jobID int64) (int64, error) {
		if db == nil {
			return 0, errors.New("no database configured")
		}
		var org int64
		err := db.QueryRow(ctx, `SELECT org_id FROM jobs WHERE id = $1`, jobID).Scan(&org)
		if errors.Is(err, pgx.ErrNoRows) {
			return 0, temporal.NewNonRetryableApplicationError(fmt.Sprintf("job %d not found", jobID), "JobNotFound", nil)
		}
		return org, err
	}
}
