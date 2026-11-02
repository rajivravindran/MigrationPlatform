// Package db wraps the pgx pool used by activities.
package db

import (
	"context"
	"fmt"
	"os"
	"strconv"
	"strings"

	"github.com/jackc/pgx/v5/pgxpool"
)

// DefaultMaxConns is the pool size when neither DATABASE_URL's
// pool_max_conns nor DB_MAX_CONNECTIONS sets one.
const DefaultMaxConns = 32

func NewPool(ctx context.Context, url string) (*pgxpool.Pool, error) {
	cfg, err := PoolConfig(url, os.Getenv("DB_MAX_CONNECTIONS"))
	if err != nil {
		return nil, err
	}
	return pgxpool.NewWithConfig(ctx, cfg)
}

// PoolConfig parses url and sizes the pool: pool_max_conns in the URL wins,
// then maxConns (the DB_MAX_CONNECTIONS setting), then DefaultMaxConns.
// Every replica opens up to this many connections, so replicas × pool size
// (plus the API's pools and Temporal's) must stay under Postgres
// max_connections; a fixed 32 that ignored both settings exhausted the
// Compose Postgres at two replicas (DEF-029).
func PoolConfig(url, maxConns string) (*pgxpool.Config, error) {
	cfg, err := pgxpool.ParseConfig(url)
	if err != nil {
		return nil, err
	}
	if strings.Contains(url, "pool_max_conns=") {
		return cfg, nil
	}
	cfg.MaxConns = DefaultMaxConns
	if v := strings.TrimSpace(maxConns); v != "" {
		n, err := strconv.Atoi(v)
		if err != nil || n < 1 || n > 1000 {
			return nil, fmt.Errorf("DB_MAX_CONNECTIONS must be an integer from 1 to 1000, got %q", maxConns)
		}
		cfg.MaxConns = int32(n)
	}
	return cfg, nil
}
