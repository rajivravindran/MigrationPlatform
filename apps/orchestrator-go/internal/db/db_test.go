package db

import "testing"

// DEF-029: the pool size is configurable, so replicas × pool size can be kept
// under Postgres max_connections.
func TestPoolConfigSizesThePool(t *testing.T) {
	const url = "postgres://u:p@db:5432/migration"
	cases := []struct {
		url, env string
		want     int32
	}{
		{url, "", DefaultMaxConns},
		{url, "12", 12},
		{url + "?pool_max_conns=7", "", 7},
		{url + "?pool_max_conns=7", "12", 7},
	}
	for _, c := range cases {
		cfg, err := PoolConfig(c.url, c.env)
		if err != nil {
			t.Fatalf("%s %q: %v", c.url, c.env, err)
		}
		if cfg.MaxConns != c.want {
			t.Fatalf("%s %q: MaxConns %d, want %d", c.url, c.env, cfg.MaxConns, c.want)
		}
	}
	for _, bad := range []string{"0", "-1", "x", "5000"} {
		if _, err := PoolConfig(url, bad); err == nil {
			t.Fatalf("DB_MAX_CONNECTIONS=%q accepted", bad)
		}
	}
}
