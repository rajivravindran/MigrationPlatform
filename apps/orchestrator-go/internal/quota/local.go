package quota

import (
	"sync"
	"time"

	"golang.org/x/time/rate"
)

// maxLocalScopes bounds the fallback limiter's memory; scopes are few in
// practice (one per destination account in use by this worker).
const maxLocalScopes = 10000

// localLimiter is the per-process fallback: one token bucket per scope plus
// a Retry-After block. It is a conservative approximation, not a
// destination-wide guarantee.
type localLimiter struct {
	mu     sync.Mutex
	scopes map[string]*localScope
}

type localScope struct {
	lim          *rate.Limiter
	blockedUntil time.Time
}

func newLocalLimiter() *localLimiter {
	return &localLimiter{scopes: map[string]*localScope{}}
}

func (l *localLimiter) scope(name string, rps float64, burst int) *localScope {
	s, ok := l.scopes[name]
	if !ok {
		if len(l.scopes) >= maxLocalScopes {
			l.scopes = map[string]*localScope{}
		}
		s = &localScope{lim: rate.NewLimiter(rate.Limit(rps), burst)}
		l.scopes[name] = s
		return s
	}
	if s.lim.Limit() != rate.Limit(rps) {
		s.lim.SetLimit(rate.Limit(rps))
	}
	if s.lim.Burst() != burst {
		s.lim.SetBurst(burst)
	}
	return s
}

// reserve takes one token for scope. It returns how long the caller must
// wait, and false (with nothing reserved) when that would pass deadline.
func (l *localLimiter) reserve(name string, rps float64, burst int, now, deadline time.Time) (time.Duration, bool) {
	if burst < 1 {
		burst = 1
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	s := l.scope(name, rps, burst)
	from := now
	if s.blockedUntil.After(now) {
		from = s.blockedUntil
	}
	res := s.lim.ReserveN(from, 1)
	if !res.OK() {
		return time.Second, false
	}
	delay := from.Sub(now) + res.DelayFrom(from)
	if delay > 0 && now.Add(delay).After(deadline) {
		res.CancelAt(now)
		return delay, false
	}
	return delay, true
}

// block refuses grants for scope until the given time (Retry-After).
func (l *localLimiter) block(name string, until time.Time) {
	l.mu.Lock()
	defer l.mu.Unlock()
	s, ok := l.scopes[name]
	if !ok {
		if len(l.scopes) >= maxLocalScopes {
			l.scopes = map[string]*localScope{}
		}
		// Rate is set on first reserve; until then only the block matters.
		s = &localScope{lim: rate.NewLimiter(rate.Inf, 1)}
		l.scopes[name] = s
	}
	if until.After(s.blockedUntil) {
		s.blockedUntil = until
	}
}
