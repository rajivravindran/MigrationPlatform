-- BL-005: organization data keys for field-level encrypt / decrypt /
-- tokenize / detokenize ($crypto steps).
--
-- A key is an identity (crypto_keys) with numbered versions
-- (crypto_key_versions). Each version's data-encryption key (DEK, 32
-- random bytes) is wrapped with AES_MASTER_KEY like a destination secret
-- (nonce || ciphertext || tag, see apps/api/src/security/secrets.rs) and is
-- unwrapped only inside the orchestrator's CallEndpoint activity. Rotating
-- adds a version and makes it current; earlier versions stay so ciphertexts
-- and tokens produced with them keep decrypting. Revoking stops every use.
--
-- The lookup key (crypto_keys.lookup_*) is a per-key HMAC secret, also
-- wrapped, that lets tokenize find an existing token for a plaintext
-- without storing the plaintext: crypto_tokens keeps HMAC(lookup key,
-- plaintext), the token, and the plaintext encrypted with the DEK version
-- current at the time. The HMAC key does not rotate with the DEK so a
-- plaintext keeps its token across rotations.

CREATE TABLE crypto_keys (
  id                 BIGSERIAL PRIMARY KEY,
  org_id             BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  name               TEXT NOT NULL CHECK (name ~ '^[A-Za-z0-9_.-]{1,128}$'),
  label              TEXT CHECK (label IS NULL OR char_length(label) <= 120),
  current_version    INT NOT NULL DEFAULT 1,
  lookup_ciphertext  BYTEA NOT NULL,
  lookup_nonce       BYTEA NOT NULL,
  created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_by         BIGINT REFERENCES users(id) ON DELETE SET NULL,
  revoked_at         TIMESTAMPTZ,
  UNIQUE (org_id, name)
);

CREATE TABLE crypto_key_versions (
  key_id      BIGINT NOT NULL REFERENCES crypto_keys(id) ON DELETE CASCADE,
  version     INT NOT NULL CHECK (version >= 1),
  ciphertext  BYTEA NOT NULL,
  nonce       BYTEA NOT NULL,
  created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
  created_by  BIGINT REFERENCES users(id) ON DELETE SET NULL,
  PRIMARY KEY (key_id, version)
);

CREATE TABLE crypto_tokens (
  key_id          BIGINT NOT NULL REFERENCES crypto_keys(id) ON DELETE CASCADE,
  token           TEXT NOT NULL,
  plaintext_hmac  BYTEA NOT NULL,
  key_version     INT NOT NULL,
  ciphertext      BYTEA NOT NULL,
  nonce           BYTEA NOT NULL,
  created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (key_id, token),
  UNIQUE (key_id, plaintext_hmac),
  FOREIGN KEY (key_id, key_version) REFERENCES crypto_key_versions(key_id, version)
);
