//go:build integration

package activities

import (
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"crypto/sha256"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/migration-platform/orchestrator/internal/security"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

const testMasterKey = "0123456789abcdef0123456789abcdef"

// seal encrypts like the API's MasterKey (raw key string, SHA-256 hashed).
func seal(t *testing.T, plain string) (ct, nonce []byte) {
	t.Helper()
	key := sha256.Sum256([]byte(testMasterKey))
	block, _ := aes.NewCipher(key[:])
	gcm, _ := cipher.NewGCM(block)
	nonce = make([]byte, gcm.NonceSize())
	_, _ = rand.Read(nonce)
	return gcm.Seal(nil, nonce, []byte(plain), nil), nonce
}

func putSecret(t *testing.T, pool *pgxpool.Pool, org int64, name, value string, revoked bool) {
	t.Helper()
	ct, nonce := seal(t, value)
	_, err := pool.Exec(context.Background(), `
        INSERT INTO secrets (org_id, name, ciphertext, nonce, kind, revoked_at)
        VALUES ($1, $2, $3, $4, 'destination', CASE WHEN $5 THEN now() END)`, org, name, ct, nonce, revoked)
	if err != nil {
		t.Fatal(err)
	}
}

// The resolver serves calls (scoped by job) and Test connection (scoped by
// organization) from the same rows, and returns the owning organization
// for the OAuth2 token cache key.
func TestPGSecretResolverScopes(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	var other int64
	if err := pool.QueryRow(context.Background(), `INSERT INTO organizations (name) VALUES ('other') RETURNING id`).Scan(&other); err != nil {
		t.Fatal(err)
	}
	job := testdb.Job(t, pool, org, tpl, "running", "wf-secrets")
	putSecret(t, pool, org, "crm_client", "cs-value", false)
	putSecret(t, pool, org, "gone", "old", true)
	putSecret(t, pool, other, "theirs", "x", false)
	r := pgSecretResolver{db: pool, masterKey: security.MasterKeys{Current: testMasterKey}}
	ctx := context.Background()

	for _, scope := range []secretScope{{JobID: job}, {OrgID: org}} {
		sec, err := r.destinationSecret(ctx, scope, "crm_client")
		if err != nil || sec.Value != "cs-value" || sec.OrgID != org {
			t.Fatalf("%+v: %+v %v", scope, sec, err)
		}
		for _, name := range []string{"gone", "theirs", "missing"} {
			_, err := r.destinationSecret(ctx, scope, name)
			if errType(err) != ErrTypeSecretUnavailable || !strings.Contains(err.Error(), "not available") {
				t.Fatalf("%+v %s: %v", scope, name, err)
			}
		}
	}
}
