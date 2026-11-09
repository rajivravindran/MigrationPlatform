package main

import (
	"log/slog"
	"os"

	"github.com/go-redis/redis/v9"

	"github.com/migration-platform/orchestrator/internal/quota"
)

// newDestinationQuota builds the coordinated destination admission limiter
// from DESTINATION_QUOTA_* (architecture review A6). It returns a nil
// limiter when admission is off.
func newDestinationQuota(logger *slog.Logger) (quota.Limiter, func(), error) {
	cfg, err := quota.ConfigFromEnv(os.Getenv)
	if err != nil {
		return nil, func() {}, err
	}
	if cfg.Mode == quota.ModeOff {
		logger.Warn("destination quota disabled (DESTINATION_QUOTA_MODE=off)")
		return nil, func() {}, nil
	}
	var rdb *redis.Client
	if cfg.Mode == quota.ModeCoordinated {
		if url := quota.RedisURL(os.Getenv); url != "" {
			rdb = quota.NewRedisClient(url)
		}
	}
	log := logger.With("component", "destination-quota")
	var lim *quota.Coordinator
	if rdb != nil {
		lim = quota.New(cfg, rdb, log)
	} else {
		lim = quota.New(cfg, nil, log)
	}
	logger.Info("destination quota",
		"mode", string(cfg.Mode), "defaultRPS", cfg.DefaultRPS, "defaultBurst", cfg.DefaultBurst,
		"fallbackDivisor", cfg.FallbackDivisor, "maxWait", cfg.MaxWait.String())
	return lim, func() {
		if rdb != nil {
			_ = rdb.Close()
		}
	}, nil
}
