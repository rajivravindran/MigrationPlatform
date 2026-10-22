package quota

import (
	"context"
	"net/http"
	"sync"
	"testing"
	"time"

	"github.com/prometheus/client_golang/prometheus/testutil"
	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/metrics"
)

// fakeClock lets fallback tests run in virtual time.
type fakeClock struct {
	mu  sync.Mutex
	now time.Time
}

func (f *fakeClock) Now() time.Time {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.now
}

func (f *fakeClock) Sleep(ctx context.Context, d time.Duration) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	f.mu.Lock()
	f.now = f.now.Add(d)
	f.mu.Unlock()
	return nil
}

func withFakeClock(c *Coordinator) *fakeClock {
	clk := &fakeClock{now: time.Unix(1_700_000_000, 0)}
	c.now, c.sleep = clk.Now, clk.Sleep
	return clk
}

func env(m map[string]string) func(string) string {
	return func(k string) string { return m[k] }
}

func TestConfigFromEnv(t *testing.T) {
	cfg, err := ConfigFromEnv(env(nil))
	require.NoError(t, err)
	require.Equal(t, ModeCoordinated, cfg.Mode)
	require.EqualValues(t, 50, cfg.DefaultRPS)
	require.Equal(t, 100, cfg.DefaultBurst)
	require.Equal(t, 4, cfg.FallbackDivisor)

	cfg, err = ConfigFromEnv(env(map[string]string{
		"DESTINATION_RPS": "20", "DESTINATION_BURST": "5", "DESTINATION_RATE_WORKERS": "40",
	}))
	require.NoError(t, err)
	require.EqualValues(t, 20, cfg.DefaultRPS, "the deployment-wide DESTINATION_RPS is the default budget")
	require.Equal(t, 5, cfg.DefaultBurst)
	require.Equal(t, 40, cfg.FallbackDivisor, "the fallback divides by the declared replica count")

	cfg, err = ConfigFromEnv(env(map[string]string{
		"DESTINATION_RPS": "20", "DESTINATION_QUOTA_DEFAULT_RPS": "7.5", "DESTINATION_QUOTA_MODE": "local",
		"DESTINATION_QUOTA_FALLBACK_DIVISOR": "3", "DESTINATION_QUOTA_MAX_WAIT": "10s",
	}))
	require.NoError(t, err)
	require.Equal(t, ModeLocal, cfg.Mode)
	require.EqualValues(t, 7.5, cfg.DefaultRPS)
	require.Equal(t, 3, cfg.FallbackDivisor)
	require.Equal(t, 10*time.Second, cfg.MaxWait)

	for _, bad := range []map[string]string{
		{"DESTINATION_QUOTA_MODE": "cluster"},
		{"DESTINATION_QUOTA_DEFAULT_RPS": "fast"},
		{"DESTINATION_QUOTA_DEFAULT_BURST": "0"},
		{"DESTINATION_QUOTA_FALLBACK_DIVISOR": "-1"},
		{"DESTINATION_QUOTA_MAX_WAIT": "soon"},
	} {
		_, err := ConfigFromEnv(env(bad))
		require.Error(t, err, bad)
	}
}

func TestParseRetryAfter(t *testing.T) {
	now := time.Date(2026, 10, 22, 12, 0, 0, 0, time.UTC)
	h := http.Header{}
	require.Zero(t, ParseRetryAfter(h, now))
	h.Set("Retry-After", "3")
	require.Equal(t, 3*time.Second, ParseRetryAfter(h, now))
	h.Set("Retry-After", "0.5")
	require.Equal(t, 500*time.Millisecond, ParseRetryAfter(h, now))
	h.Set("Retry-After", now.Add(7*time.Second).Format(http.TimeFormat))
	require.Equal(t, 7*time.Second, ParseRetryAfter(h, now))
	h.Set("Retry-After", "-4")
	require.Zero(t, ParseRetryAfter(h, now))
	h.Set("Retry-After", "tomorrow")
	require.Zero(t, ParseRetryAfter(h, now))
}

func TestScopeNeverSharedAcrossOrganizations(t *testing.T) {
	require.NotEqual(t, Scope(1, "crm", "", ""), Scope(2, "crm", "", ""))
	require.NotEqual(t, Scope(1, "", "api.example", "tok_a"), Scope(1, "", "api.example", "tok_b"),
		"different credentials are different destination accounts")
	require.Equal(t, Scope(1, "crm", "a.example", "x"), Scope(1, "crm", "b.example", "y"),
		"a declared key spans hosts and credentials")
	c := New(Config{Mode: ModeLocal}, nil, nil)
	k1, k2 := c.keys(Scope(1, "crm", "", ""), 5), c.keys(Scope(1, "crm", "", ""), 6)
	require.Equal(t, k1[0], k2[0], "jobs share the bucket")
	require.NotEqual(t, k1[2], k2[2], "each job has its own fair-share key")
	require.Contains(t, k1[0], "{", "keys share a cluster hash tag")
}

func TestOffModeAdmitsImmediately(t *testing.T) {
	c := New(Config{Mode: ModeOff}, nil, nil)
	g, err := c.Acquire(context.Background(), Request{Scope: "s", RPS: 0.001, Burst: 1}, nil)
	require.NoError(t, err)
	require.Zero(t, g.Waited)
	g, err = c.Acquire(context.Background(), Request{Scope: "s", RPS: 0.001, Burst: 1}, nil)
	require.NoError(t, err)
	require.Zero(t, g.Waited)
}

func TestLocalModeEnforcesShareAndWaits(t *testing.T) {
	c := New(Config{Mode: ModeLocal, FallbackDivisor: 4}, nil, nil)
	clk := withFakeClock(c)
	start := clk.Now()
	beats := 0
	// 40 rps / 4 = 10 rps per process, burst 4/4 = 1.
	for i := 0; i < 21; i++ {
		g, err := c.Acquire(context.Background(), Request{Scope: "s", JobID: 1, RPS: 40, Burst: 4}, func() { beats++ })
		require.NoError(t, err)
		require.Equal(t, pathLocal, g.Path)
	}
	elapsed := clk.Now().Sub(start)
	require.InDelta(t, 2.0, elapsed.Seconds(), 0.05, "21 grants at 10/s with burst 1 take 2s")
	require.Greater(t, beats, 0, "a waiting caller heartbeats")
}

func TestLocalWaitExceededSendsNothing(t *testing.T) {
	c := New(Config{Mode: ModeLocal, FallbackDivisor: 1, MaxWait: 500 * time.Millisecond}, nil, nil)
	withFakeClock(c)
	req := Request{Scope: "s", JobID: 1, RPS: 1, Burst: 1}
	_, err := c.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	_, err = c.Acquire(context.Background(), req, nil)
	w, ok := IsWaitExceeded(err)
	require.True(t, ok, "want WaitExceededError, got %v", err)
	require.GreaterOrEqual(t, w.RetryAfter, time.Second)
	// The refused reservation was cancelled: after 1s one token is available.
	_ = c.sleep(context.Background(), time.Second)
	g, err := c.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	require.Zero(t, g.Waited)
}

func TestContextDeadlineReservesRequestTime(t *testing.T) {
	c := New(Config{Mode: ModeLocal, FallbackDivisor: 1, RequestReserve: 35 * time.Second}, nil, nil)
	req := Request{Scope: "s", JobID: 1, RPS: 0.5, Burst: 1}
	_, err := c.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	// 2s to the next token, but the activity has only 30s left and 35s are
	// reserved for the request itself: give up immediately, nothing sent.
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	_, err = c.Acquire(ctx, req, nil)
	_, ok := IsWaitExceeded(err)
	require.True(t, ok, "got %v", err)

	// A free token is granted even that close to the deadline: no wait.
	other := Request{Scope: "other", JobID: 1, RPS: 0.5, Burst: 1}
	g, err := c.Acquire(ctx, other, nil)
	require.NoError(t, err)
	require.Less(t, g.Waited, 50*time.Millisecond)
}

func TestLocalThrottledBlocksForRetryAfter(t *testing.T) {
	c := New(Config{Mode: ModeLocal, FallbackDivisor: 1}, nil, nil)
	clk := withFakeClock(c)
	req := Request{Scope: "s", JobID: 1, RPS: 100, Burst: 10}
	before := testutil.ToFloat64(metrics.QuotaBackoffs)
	require.Equal(t, 3*time.Second, c.Throttled(context.Background(), req, 3*time.Second))
	require.Equal(t, before+1, testutil.ToFloat64(metrics.QuotaBackoffs))
	start := clk.Now()
	_, err := c.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	require.GreaterOrEqual(t, clk.Now().Sub(start), 3*time.Second)
	require.Equal(t, time.Minute, c.Throttled(context.Background(), req, time.Hour), "Retry-After is capped")
	require.Equal(t, time.Second, c.Throttled(context.Background(), req, 0), "missing Retry-After uses the default")
}

func TestCoordinatedWithoutRedisFallsBackAndRecordsIt(t *testing.T) {
	c := New(Config{Mode: ModeCoordinated, FallbackDivisor: 2}, nil, nil)
	withFakeClock(c)
	require.Equal(t, 1.0, testutil.ToFloat64(metrics.QuotaDegraded))
	g, err := c.Acquire(context.Background(), Request{Scope: "s", JobID: 1, RPS: 10, Burst: 2}, nil)
	require.NoError(t, err)
	require.Equal(t, pathFallback, g.Path)
}
