package quota

import (
	"context"
	"errors"
	"fmt"
	"os"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/go-redis/redis/v9"
	"github.com/prometheus/client_golang/prometheus/testutil"
	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/metrics"
)

// These tests need a real Redis 7. Point QUOTA_TEST_REDIS_URL at a
// disposable instance, e.g.
//
//	docker run -d --rm --name quota-redis -p 127.0.0.1:56391:6379 redis:7
//	QUOTA_TEST_REDIS_URL=redis://127.0.0.1:56391/0 go test ./internal/quota/
//
// Each simulated worker is a separate Coordinator with its own connection
// pool, i.e. its own process-local state; they share only Redis.
func redisURL(t *testing.T) string {
	t.Helper()
	url := os.Getenv("QUOTA_TEST_REDIS_URL")
	if url == "" {
		t.Skip("QUOTA_TEST_REDIS_URL not set; skipping coordinated quota tests against Redis")
	}
	c := NewRedisClient(url)
	defer c.Close()
	if err := c.Ping(context.Background()).Err(); err != nil {
		t.Fatalf("QUOTA_TEST_REDIS_URL set but Redis unreachable: %v", err)
	}
	return url
}

// newWorker uses generous Redis timeouts: under `go test -race` with other
// packages running, the production 500ms timeouts can trip, and the
// per-process fallback (correctly) admits on top of the shared budget,
// which is not what these tests measure. Fallback is tested separately.
func newWorker(t *testing.T, url string, cfg Config) *Coordinator {
	t.Helper()
	opts, err := redis.ParseURL(url)
	require.NoError(t, err)
	opts.DialTimeout, opts.ReadTimeout, opts.WriteTimeout = 5*time.Second, 5*time.Second, 5*time.Second
	rdb := redis.NewClient(opts)
	t.Cleanup(func() { _ = rdb.Close() })
	return New(cfg, rdb, nil)
}

func uniqueScope(t *testing.T) string {
	return fmt.Sprintf("test|%s|%d", t.Name(), time.Now().UnixNano())
}

// run drives `goroutines` callers per (worker, job) pair for d and returns
// grants per job.
func run(t *testing.T, d time.Duration, callers []caller) map[int64]int64 {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), d)
	defer cancel()
	var mu sync.Mutex
	counts := map[int64]int64{}
	var wg sync.WaitGroup
	for _, cl := range callers {
		for g := 0; g < cl.goroutines; g++ {
			wg.Add(1)
			go func(cl caller) {
				defer wg.Done()
				for ctx.Err() == nil {
					_, err := cl.worker.Acquire(ctx, cl.req, nil)
					if err != nil {
						if ctx.Err() != nil {
							return
						}
						if _, ok := IsWaitExceeded(err); ok {
							continue
						}
						t.Errorf("acquire: %v", err)
						return
					}
					if ctx.Err() != nil {
						return // granted after the window closed; not counted
					}
					mu.Lock()
					counts[cl.req.JobID]++
					mu.Unlock()
				}
			}(cl)
		}
	}
	wg.Wait()
	return counts
}

type caller struct {
	worker     *Coordinator
	req        Request
	goroutines int
}

func total(m map[int64]int64) int64 {
	var n int64
	for _, v := range m {
		n += v
	}
	return n
}

func TestRedisAggregateRateHoldsAcrossWorkers(t *testing.T) {
	url := redisURL(t)
	scope := uniqueScope(t)
	const rps, burst = 50.0, 10
	window := 3 * time.Second
	var callers []caller
	for w := 0; w < 4; w++ {
		worker := newWorker(t, url, Config{Mode: ModeCoordinated})
		for job := int64(1); job <= 2; job++ {
			callers = append(callers, caller{worker: worker, req: Request{Scope: scope, JobID: job, RPS: rps, Burst: burst}, goroutines: 8})
		}
	}
	errsBefore := testutil.ToFloat64(metrics.QuotaRedisErrors)
	got := total(run(t, window, callers))
	require.Equal(t, errsBefore, testutil.ToFloat64(metrics.QuotaRedisErrors),
		"the measurement must be of coordinated admission only (no fallback episodes)")
	ceiling := float64(burst) + rps*window.Seconds()
	t.Logf("4 workers x 2 jobs x 8 goroutines: %d grants in %s (ceiling %.0f; a per-process limiter would allow ~%.0f)",
		got, window, ceiling, 4*ceiling)
	require.LessOrEqual(t, float64(got), ceiling*1.03, "aggregate admitted rate must stay within rate*t + burst")
	require.GreaterOrEqual(t, float64(got), rps*window.Seconds()*0.85, "admission must be work-conserving")
}

func TestRedisFairShareAcrossJobs(t *testing.T) {
	url := redisURL(t)
	scope := uniqueScope(t)
	const rps, burst = 40.0, 4
	w1 := newWorker(t, url, Config{Mode: ModeCoordinated})
	w2 := newWorker(t, url, Config{Mode: ModeCoordinated})
	counts := run(t, 3*time.Second, []caller{
		{worker: w1, req: Request{Scope: scope, JobID: 1, RPS: rps, Burst: burst}, goroutines: 16},
		{worker: w2, req: Request{Scope: scope, JobID: 2, RPS: rps, Burst: burst}, goroutines: 1},
	})
	share := float64(counts[2]) / float64(total(counts))
	t.Logf("greedy job=%d grants, single-caller job=%d grants, share=%.2f (unfair FIFO would give ~%.2f)",
		counts[1], counts[2], share, 1.0/17)
	require.GreaterOrEqual(t, share, 0.30, "a job with one caller must get a fair share against a greedy job")
	require.LessOrEqual(t, float64(total(counts)), float64(burst)+rps*3*1.03)
}

func TestRedisLowestDeclaredRateWins(t *testing.T) {
	url := redisURL(t)
	scope := uniqueScope(t)
	w1 := newWorker(t, url, Config{Mode: ModeCoordinated})
	w2 := newWorker(t, url, Config{Mode: ModeCoordinated})
	counts := run(t, 2*time.Second, []caller{
		{worker: w1, req: Request{Scope: scope, JobID: 1, RPS: 200, Burst: 5}, goroutines: 4},
		{worker: w2, req: Request{Scope: scope, JobID: 2, RPS: 20, Burst: 5}, goroutines: 4},
	})
	got := total(counts)
	t.Logf("declared 200 and 20 rps on one key: %d grants in 2s", got)
	require.LessOrEqual(t, float64(got), 5+20*2*1.15+5, "the most conservative active declaration applies")
}

func TestRedisThrottleBlocksEveryWorkerAndHalvesRate(t *testing.T) {
	url := redisURL(t)
	scope := uniqueScope(t)
	const rps, burst = 40.0, 4
	w1 := newWorker(t, url, Config{Mode: ModeCoordinated, MaxPoll: 20 * time.Millisecond, RecoverPerSecond: 0.01})
	w2 := newWorker(t, url, Config{Mode: ModeCoordinated, MaxPoll: 20 * time.Millisecond, RecoverPerSecond: 0.01})
	req := Request{Scope: scope, JobID: 1, RPS: rps, Burst: burst}

	_, err := w2.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	// Several workers see the same 429 burst: the rate is reduced once.
	w1.Throttled(context.Background(), req, 800*time.Millisecond)
	w2.Throttled(context.Background(), req, 800*time.Millisecond)

	start := time.Now()
	g, err := w2.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	require.GreaterOrEqual(t, time.Since(start), 700*time.Millisecond, "another worker must honour Retry-After")
	require.Equal(t, pathCoordinated, g.Path)

	got := total(run(t, 2*time.Second, []caller{
		{worker: w1, req: req, goroutines: 4},
		{worker: w2, req: req, goroutines: 4},
	}))
	t.Logf("after one 429: %d grants in 2s at configured %v rps", got, rps)
	require.LessOrEqual(t, float64(got), rps*0.5*1.1*2+burst, "the shared rate must be reduced after a 429")
	require.GreaterOrEqual(t, float64(got), rps*0.5*0.7*2, "a single 429 reduces the rate once, not once per worker")
}

func TestRedisLongRetryAfterEndsTheWaitEarly(t *testing.T) {
	url := redisURL(t)
	c := newWorker(t, url, Config{Mode: ModeCoordinated, MaxWait: 2 * time.Second})
	req := Request{Scope: uniqueScope(t), JobID: 1, RPS: 10, Burst: 2}
	c.Throttled(context.Background(), req, 30*time.Second)
	start := time.Now()
	_, err := c.Acquire(context.Background(), req, nil)
	w, ok := IsWaitExceeded(err)
	require.True(t, ok, "got %v", err)
	require.Less(t, time.Since(start), time.Second, "a block longer than the wait budget is reported at once")
	require.Greater(t, w.RetryAfter, 25*time.Second, "the retry is scheduled after the destination's Retry-After")
}

// flakyScripter fails every call while down is set, like a Redis outage.
type flakyScripter struct {
	*redis.Client
	down atomic.Bool
}

func (f *flakyScripter) fail(ctx context.Context) *redis.Cmd {
	cmd := redis.NewCmd(ctx)
	cmd.SetErr(errors.New("dial tcp: connection refused"))
	return cmd
}

func (f *flakyScripter) Eval(ctx context.Context, s string, keys []string, args ...any) *redis.Cmd {
	if f.down.Load() {
		return f.fail(ctx)
	}
	return f.Client.Eval(ctx, s, keys, args...)
}

func (f *flakyScripter) EvalSha(ctx context.Context, sha string, keys []string, args ...any) *redis.Cmd {
	if f.down.Load() {
		return f.fail(ctx)
	}
	return f.Client.EvalSha(ctx, sha, keys, args...)
}

func TestRedisOutageDegradesToLocalLimitAndRecovers(t *testing.T) {
	url := redisURL(t)
	rdb := &flakyScripter{Client: NewRedisClient(url)}
	t.Cleanup(func() { _ = rdb.Close() })
	c := New(Config{Mode: ModeCoordinated, FallbackDivisor: 4, RedisRetryAfter: 300 * time.Millisecond}, rdb, nil)
	req := Request{Scope: uniqueScope(t), JobID: 1, RPS: 40, Burst: 4}
	errorsBefore := testutil.ToFloat64(metrics.QuotaRedisErrors)

	g, err := c.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	require.Equal(t, pathCoordinated, g.Path)
	require.Equal(t, 0.0, testutil.ToFloat64(metrics.QuotaDegraded))

	rdb.down.Store(true)
	start := time.Now()
	n := 0
	for time.Since(start) < time.Second {
		g, err := c.Acquire(context.Background(), req, nil)
		require.NoError(t, err, "an outage must not fail admission")
		require.Equal(t, pathFallback, g.Path)
		n++
	}
	t.Logf("fallback admitted %d in 1s at 40/4 = 10 rps", n)
	require.LessOrEqual(t, n, 12, "the fallback is the conservative per-process share")
	require.Equal(t, 1.0, testutil.ToFloat64(metrics.QuotaDegraded))
	require.Greater(t, testutil.ToFloat64(metrics.QuotaRedisErrors), errorsBefore)

	rdb.down.Store(false)
	time.Sleep(350 * time.Millisecond)
	g, err = c.Acquire(context.Background(), req, nil)
	require.NoError(t, err)
	require.Equal(t, pathCoordinated, g.Path, "coordinated admission resumes after Redis returns")
	require.Equal(t, 0.0, testutil.ToFloat64(metrics.QuotaDegraded))
}

func TestRedisUnreachableFailsOverFast(t *testing.T) {
	_ = redisURL(t)
	c := New(Config{Mode: ModeCoordinated, FallbackDivisor: 1}, NewRedisClient("redis://127.0.0.1:1/0"), nil)
	start := time.Now()
	g, err := c.Acquire(context.Background(), Request{Scope: uniqueScope(t), JobID: 1, RPS: 100, Burst: 10}, nil)
	require.NoError(t, err)
	require.Equal(t, pathFallback, g.Path)
	require.Less(t, time.Since(start), 3*time.Second, "an absent Redis must not stall admission")
}
