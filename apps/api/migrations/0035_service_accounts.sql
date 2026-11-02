-- BL-009: machine identity.
--
-- A service account is a non-person account of an organization with a role
-- (the same `user_role` people have) and long-lived API keys. It is backed
-- by a `users` row (email NULL, no usable password) so every `created_by`
-- foreign key, every audit entry and every role check works unchanged: an
-- API key authenticates as that user with the account's current role.
--
-- Keys are stored hashed (SHA-256 of the full key); only the prefix is
-- kept in clear, so a key can be recognised in the UI and in Activity but
-- never recovered. The full key is shown once, when it is created.

ALTER TABLE users
  ADD COLUMN account_kind TEXT NOT NULL DEFAULT 'person'
    CHECK (account_kind IN ('person', 'service'));

CREATE TABLE service_accounts (
  id           BIGSERIAL PRIMARY KEY,
  org_id       BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  user_id      BIGINT NOT NULL UNIQUE REFERENCES users(id) ON DELETE CASCADE,
  name         TEXT NOT NULL,
  description  TEXT,
  disabled     BOOLEAN NOT NULL DEFAULT false,
  created_by   BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (org_id, name)
);
CREATE INDEX service_accounts_org_idx ON service_accounts (org_id);

CREATE TABLE api_keys (
  id                  BIGSERIAL PRIMARY KEY,
  org_id              BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  service_account_id  BIGINT NOT NULL REFERENCES service_accounts(id) ON DELETE CASCADE,
  name                TEXT NOT NULL,
  -- `mpk_<10 chars>`: the part of the key that is shown, and the lookup key.
  key_prefix          TEXT NOT NULL UNIQUE,
  -- hex SHA-256 of the full key.
  key_hash            TEXT NOT NULL,
  -- Scopes the key may use (see security::api_keys::SCOPES); '*' = every scope.
  scopes              TEXT[] NOT NULL DEFAULT '{}',
  expires_at          TIMESTAMPTZ,
  last_used_at        TIMESTAMPTZ,
  revoked_at          TIMESTAMPTZ,
  revoked_by          BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_by          BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX api_keys_service_account_idx ON api_keys (service_account_id);
CREATE INDEX api_keys_org_idx ON api_keys (org_id);

-- Activity entries written by a service account name the account (people
-- are named by the local part of their email, see migration 0029).
CREATE OR REPLACE FUNCTION audit_log_seal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  v_email TEXT;
  v_role  TEXT;
  v_kind  TEXT;
  v_seq   BIGINT;
  v_hash  TEXT;
BEGIN
  IF NEW.actor_email IS NULL AND NEW.actor ~ '^[0-9]{1,18}$' THEN
    SELECT u.email::text, u.role::text, u.account_kind INTO v_email, v_role, v_kind
      FROM users u WHERE u.id = NEW.actor::bigint;
    NEW.actor_email := v_email;
    NEW.actor_role := COALESCE(NEW.actor_role, v_role);
    IF NEW.actor_name IS NULL AND v_kind = 'service' THEN
      SELECT sa.name INTO NEW.actor_name
        FROM service_accounts sa WHERE sa.user_id = NEW.actor::bigint;
    END IF;
  END IF;
  IF NEW.actor_name IS NULL THEN
    NEW.actor_name := COALESCE(NULLIF(split_part(NEW.actor_email, '@', 1), ''), NEW.actor);
  END IF;

  INSERT INTO audit_chain_heads (org_id, last_seq, last_hash)
  VALUES (NEW.org_id, 0, repeat('0', 64))
  ON CONFLICT (org_id) DO NOTHING;
  SELECT last_seq, last_hash INTO v_seq, v_hash
    FROM audit_chain_heads WHERE org_id = NEW.org_id FOR UPDATE;

  NEW.seq := v_seq + 1;
  NEW.prev_hash := v_hash;
  NEW.hash := audit_log_row_hash(NEW);
  UPDATE audit_chain_heads
     SET last_seq = NEW.seq, last_hash = NEW.hash, updated_at = now()
   WHERE org_id = NEW.org_id;
  RETURN NEW;
END $$;
