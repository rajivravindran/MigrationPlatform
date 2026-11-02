//go:build integration

package activities

import (
	"context"
	"strings"
	"testing"

	"github.com/migration-platform/orchestrator/internal/template"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

// During a master-key rotation the API runs with the new MASTER_KEY and the
// old one in MASTER_KEY_PREV until `migration-admin rotate-secrets` has
// re-wrapped everything. Every worker read path (destination secrets,
// connector credentials, data keys) must open values still wrapped with the
// old key, and must stop opening them once MASTER_KEY_PREV is removed.
func TestPGMasterKeyRotationReadPaths(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	job := testdb.Job(t, pool, org, tpl, "running", "wf-master-key")
	ctx := context.Background()

	// All of these are wrapped with testMasterKey, the key being retired.
	putSecret(t, pool, org, "crm_token", "token-under-old-key", false)
	ct, nonce := seal(t, "sftp-password-under-old-key")
	var secretID, connectorID int64
	if err := pool.QueryRow(ctx, `INSERT INTO secrets (org_id, name, ciphertext, nonce) VALUES ($1, 'conn', $2, $3) RETURNING id`,
		org, ct, nonce).Scan(&secretID); err != nil {
		t.Fatal(err)
	}
	if err := pool.QueryRow(ctx, `
        INSERT INTO connectors (org_id, name, connector_kind, config_json, secret_id)
        VALUES ($1, 'feed', 'custom', '{}'::jsonb, $2) RETURNING id`, org, secretID).Scan(&connectorID); err != nil {
		t.Fatal(err)
	}
	putDataKey(t, pool, org, "pii-field-key")

	const newKey = "the-new-master-key-the-new-master-key-0000"
	rotating := NewActivities(Deps{DB: pool, SecretsMasterKey: newKey, SecretsMasterKeyPrev: testMasterKey})
	retired := NewActivities(Deps{DB: pool, SecretsMasterKey: newKey})

	encrypt := func(a *Activities) error {
		in := CallEndpointInput{JobID: job, Payload: map[string]any{"v": template.Marker(0)},
			Crypto: []template.CryptoSlot{slot(0, template.TargetBody, "", "v", "encrypt", "pii-field-key", "x")}}
		_, _, err := a.applyCrypto(ctx, in)
		return err
	}

	sec, err := rotating.secrets.destinationSecret(ctx, secretScope{JobID: job}, "crm_token")
	if err != nil || sec.Value != "token-under-old-key" {
		t.Fatalf("destination secret with MASTER_KEY_PREV: %+v %v", sec, err)
	}
	conn, err := rotating.sources.store.Connector(ctx, org, connectorID)
	if err != nil || conn.Secret != "sftp-password-under-old-key" {
		t.Fatalf("connector secret with MASTER_KEY_PREV: %+v %v", conn, err)
	}
	if err := encrypt(rotating); err != nil {
		t.Fatalf("data key with MASTER_KEY_PREV: %v", err)
	}

	// Without the previous key the old values fail closed.
	if _, err := retired.secrets.destinationSecret(ctx, secretScope{JobID: job}, "crm_token"); errType(err) != ErrTypeSecretUnavailable ||
		!strings.Contains(err.Error(), "cannot be decrypted") {
		t.Fatalf("destination secret without MASTER_KEY_PREV: %v", err)
	}
	if _, err := retired.sources.store.Connector(ctx, org, connectorID); err == nil || !strings.Contains(err.Error(), "decrypt") {
		t.Fatalf("connector secret without MASTER_KEY_PREV: %v", err)
	}
	if err := encrypt(retired); errType(err) != ErrTypeCryptoKeyUnavailable {
		t.Fatalf("data key without MASTER_KEY_PREV: %v", err)
	}
}
