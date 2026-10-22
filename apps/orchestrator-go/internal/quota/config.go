package quota

import (
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-redis/redis/v9"
)

// ConfigFromEnv reads the DESTINATION_QUOTA_* settings. getenv is
// os.Getenv in production.
//
//	DESTINATION_QUOTA_MODE              coordinated (default) | local | off
//	DESTINATION_QUOTA_DEFAULT_RPS       default DESTINATION_RPS, else 50
//	DESTINATION_QUOTA_DEFAULT_BURST     default DESTINATION_BURST, else 100
//	DESTINATION_QUOTA_FALLBACK_DIVISOR  default DESTINATION_RATE_WORKERS, else 4
//	DESTINATION_QUOTA_MAX_WAIT          default 75s
//	DESTINATION_QUOTA_REDIS_URL         default REDIS_URL (see RedisURL)
func ConfigFromEnv(getenv func(string) string) (Config, error) {
	cfg := DefaultConfig()
	get := func(keys ...string) string {
		for _, k := range keys {
			if v := strings.TrimSpace(getenv(k)); v != "" {
				return v
			}
		}
		return ""
	}
	switch m := Mode(get("DESTINATION_QUOTA_MODE")); m {
	case "":
	case ModeCoordinated, ModeLocal, ModeOff:
		cfg.Mode = m
	default:
		return cfg, fmt.Errorf("DESTINATION_QUOTA_MODE must be coordinated, local or off (got %q)", m)
	}
	if v := get("DESTINATION_QUOTA_DEFAULT_RPS", "DESTINATION_RPS"); v != "" {
		f, err := strconv.ParseFloat(v, 64)
		if err != nil {
			return cfg, fmt.Errorf("DESTINATION_QUOTA_DEFAULT_RPS must be a number: %w", err)
		}
		cfg.DefaultRPS = f
	}
	if v := get("DESTINATION_QUOTA_DEFAULT_BURST", "DESTINATION_BURST"); v != "" {
		n, err := strconv.Atoi(v)
		if err != nil || n <= 0 {
			return cfg, fmt.Errorf("DESTINATION_QUOTA_DEFAULT_BURST must be a positive integer")
		}
		cfg.DefaultBurst = n
	}
	if v := get("DESTINATION_QUOTA_FALLBACK_DIVISOR", "DESTINATION_RATE_WORKERS"); v != "" {
		n, err := strconv.Atoi(v)
		if err != nil || n <= 0 {
			return cfg, fmt.Errorf("DESTINATION_QUOTA_FALLBACK_DIVISOR must be a positive integer")
		}
		cfg.FallbackDivisor = n
	}
	if v := get("DESTINATION_QUOTA_MAX_WAIT"); v != "" {
		d, err := time.ParseDuration(v)
		if err != nil || d <= 0 {
			return cfg, fmt.Errorf("DESTINATION_QUOTA_MAX_WAIT must be a positive duration")
		}
		cfg.MaxWait = d
	}
	return cfg.normalize(), nil
}

// RedisURL is DESTINATION_QUOTA_REDIS_URL, else REDIS_URL.
func RedisURL(getenv func(string) string) string {
	if v := getenv("DESTINATION_QUOTA_REDIS_URL"); v != "" {
		return v
	}
	return getenv("REDIS_URL")
}

// NewRedisClient connects with short timeouts: a slow or absent Redis must
// degrade admission to the fallback quickly instead of stalling every
// destination request.
func NewRedisClient(url string) *redis.Client {
	opts, err := redis.ParseURL(url)
	if err != nil {
		opts = &redis.Options{Addr: url}
	}
	opts.DialTimeout = 500 * time.Millisecond
	opts.ReadTimeout = 500 * time.Millisecond
	opts.WriteTimeout = 500 * time.Millisecond
	opts.PoolTimeout = time.Second
	opts.MaxRetries = 1
	return redis.NewClient(opts)
}

// ParseRetryAfter reads a Retry-After header (delta-seconds or HTTP date).
// It returns 0 when the header is absent or unusable.
func ParseRetryAfter(h http.Header, now time.Time) time.Duration {
	v := strings.TrimSpace(h.Get("Retry-After"))
	if v == "" {
		return 0
	}
	if secs, err := strconv.ParseFloat(v, 64); err == nil {
		if secs <= 0 {
			return 0
		}
		return time.Duration(secs * float64(time.Second))
	}
	if t, err := http.ParseTime(v); err == nil {
		if d := t.Sub(now); d > 0 {
			return d
		}
	}
	return 0
}
