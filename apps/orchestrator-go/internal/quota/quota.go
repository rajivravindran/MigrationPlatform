// Package quota is the destination admission seam (architecture review A6):
// every outbound destination request takes a token from a budget keyed by
// the destination account/contract, shared by all workers of the
// deployment through Redis.
//
// Guarantees and limits:
//   - Coordinated mode: one token bucket per (organization, account key) in
//     Redis, updated by an atomic Lua script that reads the Redis clock. The
//     aggregate admitted rate across any number of workers stays within
//     rate*t + burst.
//   - Backpressure: a caller that cannot take a token waits (heartbeating)
//     rather than failing, up to a bounded wait; only then does it return
//     WaitExceededError, which is retryable and means nothing was sent.
//   - Fairness: jobs active on the same key get an equal share while they
//     contend; spare capacity is not reserved for idle jobs.
//   - Throttling responses (429) block the key for Retry-After and halve the
//     shared rate, recovering linearly.
//   - Redis unavailable: each worker falls back to a local limiter at
//     rate/FallbackDivisor (conservative, per process), records it in
//     metrics and logs, and probes Redis again after RedisRetryAfter.
package quota

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"log/slog"
	"math/rand"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"github.com/go-redis/redis/v9"

	"github.com/migration-platform/orchestrator/internal/metrics"
)

// Mode selects how destination requests are admitted.
type Mode string

const (
	// ModeCoordinated shares one budget per destination account across all
	// workers through Redis (default).
	ModeCoordinated Mode = "coordinated"
	// ModeLocal enforces rate/FallbackDivisor per worker process without
	// Redis: a per-process approximation, not a destination-wide guarantee.
	ModeLocal Mode = "local"
	// ModeOff disables destination admission (tests and isolated tools).
	ModeOff Mode = "off"
)

// Metric label values for the admission path that served a request.
const (
	pathCoordinated = "coordinated"
	pathFallback    = "fallback"
	pathLocal       = "local"
)

// Config tunes the limiter. Zero values are replaced by defaults in
// normalize.
type Config struct {
	Mode Mode
	// DefaultRPS / DefaultBurst apply when a destination declares no quota
	// rate. DefaultRPS <= 0 disables admission for such destinations.
	DefaultRPS   float64
	DefaultBurst int
	// FallbackDivisor divides a key's rate and burst for the per-process
	// limiter used in ModeLocal and while Redis is unavailable. Set it to the
	// maximum number of orchestrator replicas for the fallback to stay within
	// the destination budget.
	FallbackDivisor int
	// MaxWait bounds how long one request waits for a token.
	MaxWait time.Duration
	// RequestReserve is kept free of waiting before the caller's context
	// deadline so the request itself can still complete.
	RequestReserve time.Duration
	// MaxPoll caps one sleep between coordinated attempts.
	MaxPoll time.Duration
	// HeartbeatEvery is how often a waiting caller's heartbeat runs.
	HeartbeatEvery time.Duration
	// RedisRetryAfter is how long to use the fallback after a Redis error
	// before probing Redis again.
	RedisRetryAfter time.Duration
	// ActiveWindow: a job that requested within this window counts toward
	// the fair share.
	ActiveWindow time.Duration
	// ConfigHold: how long the lowest declared rate for a key holds after
	// its last use.
	ConfigHold time.Duration
	// KeyTTL expires idle keys in Redis.
	KeyTTL time.Duration
	// BackoffFactor multiplies the shared rate on a 429, not below
	// MinFactor; the rate recovers by RecoverPerSecond (fraction of the
	// configured rate per second).
	BackoffFactor    float64
	MinFactor        float64
	RecoverPerSecond float64
	// BackoffGuard: at most one rate reduction per key per guard interval.
	BackoffGuard time.Duration
	// MaxRetryAfter caps a destination's Retry-After.
	MaxRetryAfter time.Duration
	// DefaultRetryAfter applies to a 429 without a usable Retry-After.
	DefaultRetryAfter time.Duration
}

// DefaultConfig returns the built-in defaults.
func DefaultConfig() Config {
	return Config{
		Mode:              ModeCoordinated,
		DefaultRPS:        50,
		DefaultBurst:      100,
		FallbackDivisor:   4,
		MaxWait:           75 * time.Second,
		RequestReserve:    35 * time.Second,
		MaxPoll:           250 * time.Millisecond,
		HeartbeatEvery:    5 * time.Second,
		RedisRetryAfter:   5 * time.Second,
		ActiveWindow:      2 * time.Second,
		ConfigHold:        60 * time.Second,
		KeyTTL:            10 * time.Minute,
		BackoffFactor:     0.5,
		MinFactor:         0.05,
		RecoverPerSecond:  0.05,
		BackoffGuard:      time.Second,
		MaxRetryAfter:     60 * time.Second,
		DefaultRetryAfter: time.Second,
	}
}

func (c Config) normalize() Config {
	d := DefaultConfig()
	if c.Mode == "" {
		c.Mode = d.Mode
	}
	if c.DefaultBurst <= 0 {
		c.DefaultBurst = d.DefaultBurst
	}
	if c.FallbackDivisor <= 0 {
		c.FallbackDivisor = d.FallbackDivisor
	}
	durations := []struct {
		v   *time.Duration
		def time.Duration
	}{
		{&c.MaxWait, d.MaxWait}, {&c.MaxPoll, d.MaxPoll}, {&c.HeartbeatEvery, d.HeartbeatEvery},
		{&c.RedisRetryAfter, d.RedisRetryAfter}, {&c.ActiveWindow, d.ActiveWindow}, {&c.ConfigHold, d.ConfigHold},
		{&c.KeyTTL, d.KeyTTL}, {&c.BackoffGuard, d.BackoffGuard}, {&c.MaxRetryAfter, d.MaxRetryAfter},
		{&c.DefaultRetryAfter, d.DefaultRetryAfter},
	}
	for _, x := range durations {
		if *x.v <= 0 {
			*x.v = x.def
		}
	}
	if c.RequestReserve < 0 {
		c.RequestReserve = 0
	}
	if c.BackoffFactor <= 0 || c.BackoffFactor >= 1 {
		c.BackoffFactor = d.BackoffFactor
	}
	if c.MinFactor <= 0 || c.MinFactor > 1 {
		c.MinFactor = d.MinFactor
	}
	if c.RecoverPerSecond <= 0 {
		c.RecoverPerSecond = d.RecoverPerSecond
	}
	return c
}

// Request names the budget one destination request draws from.
type Request struct {
	// Scope identifies the destination account within an organization; the
	// caller qualifies it (see Scope).
	Scope string
	// JobID is the fairness unit.
	JobID int64
	// RPS / Burst are the declared quota; zero uses the configured default.
	RPS   float64
	Burst int
}

// Scope builds the budget identity: organization plus the declared account
// key, or the destination host and auth secret when no key is declared.
// Budgets are never shared across organizations.
func Scope(orgID int64, key, host, secretRef string) string {
	if key != "" {
		return fmt.Sprintf("org:%d|key:%s", orgID, key)
	}
	return fmt.Sprintf("org:%d|host:%s|secret:%s", orgID, host, secretRef)
}

// Grant reports how a token was obtained.
type Grant struct {
	Waited time.Duration
	// Path is "coordinated", "fallback" or "local"; empty when admission is off.
	Path string
}

// WaitExceededError means no token could be taken within the wait budget.
// Nothing was sent; the caller should retry after RetryAfter.
type WaitExceededError struct {
	Waited     time.Duration
	RetryAfter time.Duration
}

func (e *WaitExceededError) Error() string {
	return fmt.Sprintf("destination quota: no capacity after waiting %s; retry after %s",
		e.Waited.Round(time.Millisecond), e.RetryAfter.Round(time.Millisecond))
}

// Limiter admits destination requests.
type Limiter interface {
	// Acquire blocks until the request may be sent. heartbeat, when not
	// nil, runs periodically while waiting.
	Acquire(ctx context.Context, r Request, heartbeat func()) (Grant, error)
	// Throttled records a throttling response so every worker backs off.
	Throttled(ctx context.Context, r Request, retryAfter time.Duration) time.Duration
}

// Coordinator implements Limiter over Redis with a local fallback.
type Coordinator struct {
	cfg   Config
	rdb   redis.Scripter
	log   *slog.Logger
	local *localLimiter

	// degradedUntil (unix nanos): Redis is not tried before this time.
	degradedUntil atomic.Int64
	degraded      atomic.Bool

	now   func() time.Time
	sleep func(ctx context.Context, d time.Duration) error
	rngMu sync.Mutex
	rng   *rand.Rand
}

// New returns a Coordinator. rdb may be nil only in ModeLocal/ModeOff;
// a coordinated limiter without Redis runs on the fallback.
func New(cfg Config, rdb redis.Scripter, log *slog.Logger) *Coordinator {
	cfg = cfg.normalize()
	if log == nil {
		log = slog.Default()
	}
	c := &Coordinator{
		cfg: cfg, rdb: rdb, log: log,
		local: newLocalLimiter(),
		now:   time.Now,
		sleep: sleepCtx,
		rng:   rand.New(rand.NewSource(time.Now().UnixNano())),
	}
	metrics.QuotaDegraded.Set(0)
	if cfg.Mode == ModeCoordinated && rdb == nil {
		c.degraded.Store(true)
		metrics.QuotaDegraded.Set(1)
		log.Warn("destination quota: coordinated mode without Redis; using the per-process fallback limit",
			"fallbackDivisor", cfg.FallbackDivisor)
	}
	return c
}

// Config returns the normalized configuration.
func (c *Coordinator) Config() Config { return c.cfg }

func (c *Coordinator) resolve(r Request) (float64, int) {
	rps, burst := r.RPS, r.Burst
	if rps <= 0 {
		rps = c.cfg.DefaultRPS
	}
	if burst <= 0 {
		burst = c.cfg.DefaultBurst
	}
	return rps, burst
}

// Acquire implements Limiter.
func (c *Coordinator) Acquire(ctx context.Context, r Request, heartbeat func()) (Grant, error) {
	if c == nil || c.cfg.Mode == ModeOff {
		return Grant{}, nil
	}
	rps, burst := c.resolve(r)
	if rps <= 0 {
		return Grant{}, nil
	}
	start := c.now()
	deadline := start.Add(c.cfg.MaxWait)
	if d, ok := ctx.Deadline(); ok {
		if limit := d.Add(-c.cfg.RequestReserve); limit.Before(deadline) {
			deadline = limit
		}
	}
	if c.cfg.Mode == ModeCoordinated && c.rdb != nil {
		for polls := 0; c.redisUsable(); polls++ {
			res, err := c.acquireRedis(ctx, r.Scope, r.JobID, rps, burst)
			if err != nil {
				if ctx.Err() != nil {
					return Grant{}, ctx.Err()
				}
				c.markDegraded(err)
				break
			}
			c.markHealthy()
			if res.granted {
				return c.granted(pathCoordinated, start), nil
			}
			// The earliest a token can exist is res.wait away (Retry-After
			// block or refill); past the budget, give up now so the activity
			// retries later instead of spinning.
			if c.now().Add(res.wait).After(deadline) {
				return Grant{}, c.exceeded(pathCoordinated, start, res.wait)
			}
			// Callers that keep losing back off (doubling, capped at MaxPoll)
			// so many waiters do not poll Redis in lock step.
			wait := res.wait
			if wait < time.Millisecond {
				wait = time.Millisecond
			}
			if polls > 0 && polls < 8 {
				wait <<= polls
			} else if polls >= 8 {
				wait = c.cfg.MaxPoll
			}
			if wait > c.cfg.MaxPoll {
				wait = c.cfg.MaxPoll
			}
			wait += c.jitter(wait / 4)
			if c.now().Add(wait).After(deadline) {
				wait = deadline.Sub(c.now())
				if wait <= 0 {
					return Grant{}, c.exceeded(pathCoordinated, start, res.wait)
				}
			}
			if err := c.wait(ctx, wait, heartbeat); err != nil {
				return Grant{}, err
			}
		}
	}
	path := pathFallback
	if c.cfg.Mode == ModeLocal {
		path = pathLocal
	}
	div := c.cfg.FallbackDivisor
	delay, ok := c.local.reserve(r.Scope, rps/float64(div), (burst+div-1)/div, c.now(), deadline)
	if !ok {
		return Grant{}, c.exceeded(path, start, delay)
	}
	if err := c.wait(ctx, delay, heartbeat); err != nil {
		return Grant{}, err
	}
	return c.granted(path, start), nil
}

// Throttled implements Limiter. It returns the delay callers should observe
// before retrying (Retry-After, defaulted and capped).
func (c *Coordinator) Throttled(ctx context.Context, r Request, retryAfter time.Duration) time.Duration {
	if c == nil {
		return retryAfter
	}
	if retryAfter <= 0 {
		retryAfter = c.cfg.DefaultRetryAfter
	}
	if retryAfter > c.cfg.MaxRetryAfter {
		retryAfter = c.cfg.MaxRetryAfter
	}
	if c.cfg.Mode == ModeOff {
		return retryAfter
	}
	metrics.QuotaBackoffs.Inc()
	c.local.block(r.Scope, c.now().Add(retryAfter))
	if c.cfg.Mode == ModeCoordinated && c.rdb != nil && c.redisUsable() {
		keys := c.keys(r.Scope, r.JobID)
		_, err := penalizeScript.Run(ctx, c.rdb, keys[:1],
			retryAfter.Microseconds(), c.cfg.BackoffFactor, c.cfg.MinFactor, c.cfg.KeyTTL.Milliseconds(),
			c.cfg.BackoffGuard.Microseconds(), c.cfg.RecoverPerSecond).Result()
		if err != nil && ctx.Err() == nil {
			c.markDegraded(err)
		}
	}
	return retryAfter
}

type redisResult struct {
	granted bool
	wait    time.Duration
}

func (c *Coordinator) acquireRedis(ctx context.Context, scope string, jobID int64, rps float64, burst int) (redisResult, error) {
	raw, err := acquireScript.Run(ctx, c.rdb, c.keys(scope, jobID),
		rps, burst, strconv.FormatInt(jobID, 10), c.cfg.KeyTTL.Milliseconds(),
		c.cfg.ConfigHold.Microseconds(), c.cfg.ActiveWindow.Microseconds(), c.cfg.RecoverPerSecond).Result()
	if err != nil {
		return redisResult{}, err
	}
	vals, ok := raw.([]any)
	if !ok || len(vals) < 2 {
		return redisResult{}, fmt.Errorf("quota script returned %T", raw)
	}
	granted, _ := vals[0].(int64)
	waitUs, _ := vals[1].(int64)
	return redisResult{granted: granted == 1, wait: time.Duration(waitUs) * time.Microsecond}, nil
}

// keys returns the bucket, active-jobs and job fair-share keys. They share
// one Redis Cluster hash tag so the script touches a single slot. The scope
// is hashed: it may contain host names and secret names.
func (c *Coordinator) keys(scope string, jobID int64) []string {
	sum := sha256.Sum256([]byte(scope))
	tag := "mpq:{" + hex.EncodeToString(sum[:12]) + "}"
	return []string{tag + ":bucket", tag + ":jobs", tag + ":job:" + strconv.FormatInt(jobID, 10)}
}

func (c *Coordinator) redisUsable() bool {
	return c.now().UnixNano() >= c.degradedUntil.Load()
}

func (c *Coordinator) markDegraded(err error) {
	metrics.QuotaRedisErrors.Inc()
	c.degradedUntil.Store(c.now().Add(c.cfg.RedisRetryAfter).UnixNano())
	if c.degraded.CompareAndSwap(false, true) {
		metrics.QuotaDegraded.Set(1)
		c.log.Warn("destination quota: Redis unavailable; using the per-process fallback limit",
			"error", err.Error(), "fallbackDivisor", c.cfg.FallbackDivisor, "retryRedisAfter", c.cfg.RedisRetryAfter.String())
	}
}

func (c *Coordinator) markHealthy() {
	if c.degraded.CompareAndSwap(true, false) {
		metrics.QuotaDegraded.Set(0)
		c.log.Info("destination quota: Redis available again; coordinated admission resumed")
	}
}

func (c *Coordinator) granted(path string, start time.Time) Grant {
	waited := c.now().Sub(start)
	metrics.QuotaWait.WithLabelValues(path).Observe(waited.Seconds())
	if waited > 0 {
		metrics.QuotaThrottled.WithLabelValues(path).Inc()
	}
	return Grant{Waited: waited, Path: path}
}

func (c *Coordinator) exceeded(path string, start time.Time, retry time.Duration) error {
	waited := c.now().Sub(start)
	metrics.QuotaWait.WithLabelValues(path).Observe(waited.Seconds())
	metrics.QuotaWaitExceeded.WithLabelValues(path).Inc()
	if retry < time.Second {
		retry = time.Second
	}
	if retry > c.cfg.MaxRetryAfter {
		retry = c.cfg.MaxRetryAfter
	}
	return &WaitExceededError{Waited: waited, RetryAfter: retry}
}

// wait sleeps for d, running heartbeat at least every HeartbeatEvery.
func (c *Coordinator) wait(ctx context.Context, d time.Duration, heartbeat func()) error {
	for d > 0 {
		step := d
		if heartbeat != nil && step > c.cfg.HeartbeatEvery {
			step = c.cfg.HeartbeatEvery
		}
		if err := c.sleep(ctx, step); err != nil {
			return err
		}
		d -= step
		if heartbeat != nil {
			heartbeat()
		}
	}
	return nil
}

func (c *Coordinator) jitter(max time.Duration) time.Duration {
	if max <= 0 {
		return 0
	}
	c.rngMu.Lock()
	defer c.rngMu.Unlock()
	return time.Duration(c.rng.Int63n(int64(max)))
}

func sleepCtx(ctx context.Context, d time.Duration) error {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-t.C:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// IsWaitExceeded reports whether err is a WaitExceededError and returns it.
func IsWaitExceeded(err error) (*WaitExceededError, bool) {
	var w *WaitExceededError
	if errors.As(err, &w) {
		return w, true
	}
	return nil, false
}
