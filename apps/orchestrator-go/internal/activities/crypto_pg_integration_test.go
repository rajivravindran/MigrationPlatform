//go:build integration

package activities

import (
	"bytes"
	"context"
	"crypto/rand"
	"strings"
	"sync"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/migration-platform/orchestrator/internal/fieldcrypto"
	"github.com/migration-platform/orchestrator/internal/template"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

// putDataKey stores a key with version 1 the way the API does: random DEK
// and lookup key, both wrapped with the master key.
func putDataKey(t *testing.T, pool *pgxpool.Pool, org int64, name string) (int64, []byte) {
	t.Helper()
	dek, lookup := make([]byte, 32), make([]byte, 32)
	_, _ = rand.Read(dek)
	_, _ = rand.Read(lookup)
	lct, lnonce := seal(t, string(lookup))
	var id int64
	if err := pool.QueryRow(context.Background(), `
        INSERT INTO crypto_keys (org_id, name, lookup_ciphertext, lookup_nonce) VALUES ($1, $2, $3, $4) RETURNING id`,
		org, name, lct, lnonce).Scan(&id); err != nil {
		t.Fatal(err)
	}
	ct, nonce := seal(t, string(dek))
	if _, err := pool.Exec(context.Background(), `INSERT INTO crypto_key_versions (key_id, version, ciphertext, nonce) VALUES ($1, 1, $2, $3)`,
		id, ct, nonce); err != nil {
		t.Fatal(err)
	}
	return id, dek
}

// rotateDataKey adds version n+1 and makes it current, as POST /rotate does.
func rotateDataKey(t *testing.T, pool *pgxpool.Pool, id int64) []byte {
	t.Helper()
	dek := make([]byte, 32)
	_, _ = rand.Read(dek)
	ct, nonce := seal(t, string(dek))
	if _, err := pool.Exec(context.Background(), `
        WITH next AS (UPDATE crypto_keys SET current_version = current_version + 1 WHERE id = $1 RETURNING current_version)
        INSERT INTO crypto_key_versions (key_id, version, ciphertext, nonce) SELECT $1, current_version, $2, $3 FROM next`,
		id, ct, nonce); err != nil {
		t.Fatal(err)
	}
	return dek
}

func TestPGCryptoVaultTokenizeDetokenizeAndRotation(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	job := testdb.Job(t, pool, org, tpl, "running", "wf-crypto")
	ctx := context.Background()
	vaultID, _ := putDataKey(t, pool, org, "mrn-vault")
	_, piiV1 := putDataKey(t, pool, org, "pii-field-key")
	a := NewActivities(Deps{DB: pool, SecretsMasterKey: testMasterKey})

	resolve := func(jobID int64, op, key string, v any) (any, error) {
		in := CallEndpointInput{JobID: jobID, Payload: map[string]any{"v": template.Marker(0)},
			Crypto: []template.CryptoSlot{slot(0, template.TargetBody, "", "v", op, key, v)}}
		send, _, err := a.applyCrypto(ctx, in)
		if err != nil {
			return nil, err
		}
		return send.Payload["v"], nil
	}
	must := func(op, key string, v any) any {
		t.Helper()
		out, err := resolve(job, op, key, v)
		if err != nil {
			t.Fatalf("%s %v: %v", op, v, err)
		}
		return out
	}
	vaultRows := func() int {
		var n int
		_ = pool.QueryRow(ctx, `SELECT count(*) FROM crypto_tokens WHERE key_id = $1`, vaultID).Scan(&n)
		return n
	}

	// Stable token per (key, plaintext); the vault never stores plaintext.
	t1 := must("tokenize", "mrn-vault", "MRN-0042")
	if !fieldcrypto.IsToken(t1.(string)) || must("tokenize", "mrn-vault", "MRN-0042") != t1 || vaultRows() != 1 {
		t.Fatalf("token %v, rows %d", t1, vaultRows())
	}
	var stored []byte
	_ = pool.QueryRow(ctx, `SELECT ciphertext || plaintext_hmac FROM crypto_tokens WHERE token = $1`, t1).Scan(&stored)
	if bytes.Contains(stored, []byte("MRN-0042")) {
		t.Fatal("vault row holds the plaintext")
	}
	oldCipher := must("encrypt", "pii-field-key", "1234-5678-9012").(string)

	// Rotation: the same plaintext keeps its token, new plaintexts are
	// sealed with the new version, and everything still reverses.
	rotateDataKey(t, pool, vaultID)
	piiV2 := rotateDataKey(t, pool, 2)
	if must("tokenize", "mrn-vault", "MRN-0042") != t1 {
		t.Fatal("rotation must not change existing tokens")
	}
	t2 := must("tokenize", "mrn-vault", "MRN-0043")
	var v1, v2 int
	_ = pool.QueryRow(ctx, `SELECT key_version FROM crypto_tokens WHERE token = $1`, t1).Scan(&v1)
	_ = pool.QueryRow(ctx, `SELECT key_version FROM crypto_tokens WHERE token = $1`, t2).Scan(&v2)
	if v1 != 1 || v2 != 2 {
		t.Fatalf("vault versions %d %d", v1, v2)
	}
	if must("detokenize", "mrn-vault", t1) != "MRN-0042" || must("detokenize", "mrn-vault", t2) != "MRN-0043" {
		t.Fatal("detokenize across versions")
	}
	if must("decrypt", "pii-field-key", oldCipher) != "1234-5678-9012" {
		t.Fatal("a version-1 ciphertext must decrypt after rotation")
	}
	newCipher := must("encrypt", "pii-field-key", "1234-5678-9012").(string)
	if !strings.HasPrefix(newCipher, "mpenc1:2:") || !strings.HasPrefix(oldCipher, "mpenc1:1:") {
		t.Fatalf("versions %s / %s", oldCipher, newCipher)
	}
	if p, err := fieldcrypto.Decrypt("pii-field-key", 2, piiV2, newCipher); err != nil || string(p) != "1234-5678-9012" {
		t.Fatal("version 2 seals with the version-2 DEK")
	}
	if p, err := fieldcrypto.Decrypt("pii-field-key", 1, piiV1, oldCipher); err != nil || string(p) != "1234-5678-9012" {
		t.Fatal("version 1 sealed with the version-1 DEK")
	}

	// Concurrent first tokenizations of one plaintext converge.
	var wg sync.WaitGroup
	tokens := make([]any, 8)
	errs := make([]error, 8)
	for i := range tokens {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			tokens[i], errs[i] = resolve(job, "tokenize", "mrn-vault", "MRN-RACE")
		}(i)
	}
	wg.Wait()
	for i := range tokens {
		if errs[i] != nil || tokens[i] != tokens[0] {
			t.Fatalf("racing tokenize %d: %v %v", i, tokens[i], errs[i])
		}
	}
	if vaultRows() != 3 {
		t.Fatalf("vault rows %d, want 3", vaultRows())
	}

	// Another organization's job cannot use the key; a revoked key stops.
	var other int64
	_ = pool.QueryRow(ctx, `INSERT INTO organizations (name) VALUES ('other') RETURNING id`).Scan(&other)
	var otherTpl int64
	_ = pool.QueryRow(ctx, `INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
        VALUES ($1, 'x', 1, 'x', '{}', true) RETURNING id`, other).Scan(&otherTpl)
	otherJob := testdb.Job(t, pool, other, otherTpl, "running", "wf-crypto-other")
	if _, err := resolve(otherJob, "detokenize", "mrn-vault", t1); errType(err) != ErrTypeCryptoKeyUnavailable {
		t.Fatalf("cross-org detokenize: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE crypto_keys SET revoked_at = now() WHERE id = $1`, vaultID); err != nil {
		t.Fatal(err)
	}
	if _, err := resolve(job, "detokenize", "mrn-vault", t1); errType(err) != ErrTypeCryptoKeyUnavailable || !strings.Contains(err.Error(), "revoked") {
		t.Fatalf("revoked: %v", err)
	}
	// A key that cannot be unwrapped (wrong master key) fails closed.
	wrong := NewActivities(Deps{DB: pool, SecretsMasterKey: "another-master-key-another-master-key"})
	in := CallEndpointInput{JobID: job, Payload: map[string]any{"v": template.Marker(0)},
		Crypto: []template.CryptoSlot{slot(0, template.TargetBody, "", "v", "encrypt", "pii-field-key", "x")}}
	if _, _, err := wrong.applyCrypto(ctx, in); errType(err) != ErrTypeCryptoKeyUnavailable || !strings.Contains(err.Error(), "unwrapped") {
		t.Fatalf("wrong master key: %v", err)
	}
}
