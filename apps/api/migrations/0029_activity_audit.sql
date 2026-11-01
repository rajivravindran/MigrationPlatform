-- DEF-015: Activity (audit trail) that people can read and trust.
--
-- * The actor is kept as it was at the time of the action (name, email,
--   role), so the trail survives a user being renamed or deleted. Rows that
--   name a numeric user id are filled from `users` by the insert trigger, so
--   every writer (API, orchestrator, CLI) gets it without passing it.
-- * `summary` and `changes` hold the readable "what happened / what changed"
--   computed by the API at write time ([{what, before, after}]).
-- * Append-only: UPDATE, DELETE and TRUNCATE are rejected by triggers. The
--   only exception is the explicit retention prune (`migration-admin
--   audit-prune`), which sets `migration.audit_retention = on` for its own
--   transaction, deletes only the oldest prefix of an organization's chain
--   and records an audited `audit_log prune` entry that anchors the chain.
-- * Tamper-evident: each organization's entries form a hash chain. `seq` is
--   the position in the chain, `prev_hash` the previous entry's hash, and
--   `hash` = sha256 over the canonical row (audit_log_canonical). The chain
--   head is kept in audit_chain_heads, which also serializes writers so the
--   chain never forks. Verification: GET /activity/verify or
--   `migration-admin audit-verify`.

ALTER TABLE audit_log
  ADD COLUMN actor_name  TEXT,
  ADD COLUMN actor_email TEXT,
  ADD COLUMN actor_role  TEXT,
  ADD COLUMN ip          TEXT,
  ADD COLUMN summary     TEXT,
  ADD COLUMN changes     JSONB,
  ADD COLUMN seq         BIGINT,
  ADD COLUMN prev_hash   TEXT,
  ADD COLUMN hash        TEXT;

CREATE TABLE audit_chain_heads (
  org_id      BIGINT PRIMARY KEY REFERENCES organizations(id) ON DELETE CASCADE,
  last_seq    BIGINT NOT NULL,
  last_hash   TEXT NOT NULL,
  updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The canonical form of an entry: a JSON array of every recorded field in a
-- fixed order (JSON keeps NULLs unambiguous; jsonb text output is stable).
-- `ts` enters as integer microseconds so the time zone setting is irrelevant.
CREATE FUNCTION audit_log_canonical(r audit_log) RETURNS text
LANGUAGE sql STABLE AS $$
  SELECT jsonb_build_array(
    r.org_id, r.seq, r.prev_hash,
    (extract(epoch FROM r.ts) * 1000000)::bigint,
    r.actor, r.actor_name, r.actor_email, r.actor_role,
    r.entity, r.entity_id, r.action,
    r.before_json, r.after_json,
    r.ip, r.summary, r.changes
  )::text
$$;

CREATE FUNCTION audit_log_row_hash(r audit_log) RETURNS text
LANGUAGE sql STABLE AS $$
  SELECT encode(sha256(convert_to(audit_log_canonical(r), 'UTF8')), 'hex')
$$;

-- Backfill: actor snapshot from today's users, then chain existing rows per
-- organization in insertion order.
UPDATE audit_log a
   SET actor_email = u.email::text,
       actor_role  = u.role::text
  FROM users u
 WHERE a.actor ~ '^[0-9]{1,18}$' AND u.id = a.actor::bigint;
UPDATE audit_log
   SET actor_name = COALESCE(NULLIF(split_part(actor_email, '@', 1), ''), actor);

DO $$
DECLARE
  r       audit_log;
  cur_org BIGINT := NULL;
  n       BIGINT := 0;
  prev    TEXT := repeat('0', 64);
BEGIN
  FOR r IN SELECT * FROM audit_log ORDER BY org_id, id LOOP
    IF cur_org IS DISTINCT FROM r.org_id THEN
      IF cur_org IS NOT NULL THEN
        INSERT INTO audit_chain_heads (org_id, last_seq, last_hash) VALUES (cur_org, n, prev);
      END IF;
      cur_org := r.org_id;
      n := 0;
      prev := repeat('0', 64);
    END IF;
    n := n + 1;
    r.seq := n;
    r.prev_hash := prev;
    r.hash := audit_log_row_hash(r);
    UPDATE audit_log SET seq = r.seq, prev_hash = r.prev_hash, hash = r.hash WHERE id = r.id;
    prev := r.hash;
  END LOOP;
  IF cur_org IS NOT NULL THEN
    INSERT INTO audit_chain_heads (org_id, last_seq, last_hash) VALUES (cur_org, n, prev);
  END IF;
END $$;

ALTER TABLE audit_log
  ALTER COLUMN seq SET NOT NULL,
  ALTER COLUMN prev_hash SET NOT NULL,
  ALTER COLUMN hash SET NOT NULL;

CREATE UNIQUE INDEX audit_log_chain_idx ON audit_log (org_id, seq);
CREATE INDEX audit_log_time_idx ON audit_log (org_id, ts DESC, id DESC);
CREATE INDEX audit_log_actor_idx ON audit_log (org_id, actor);

-- Seal every new entry: actor snapshot, then append to the org's chain. The
-- head row lock (FOR UPDATE) serializes concurrent writers of one
-- organization; under READ COMMITTED the locked read always sees the latest
-- committed head, so two entries can never claim the same predecessor.
CREATE FUNCTION audit_log_seal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  v_email TEXT;
  v_role  TEXT;
  v_seq   BIGINT;
  v_hash  TEXT;
BEGIN
  IF NEW.actor_email IS NULL AND NEW.actor ~ '^[0-9]{1,18}$' THEN
    SELECT u.email::text, u.role::text INTO v_email, v_role
      FROM users u WHERE u.id = NEW.actor::bigint;
    NEW.actor_email := v_email;
    NEW.actor_role := COALESCE(NEW.actor_role, v_role);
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

CREATE TRIGGER audit_log_seal BEFORE INSERT ON audit_log
  FOR EACH ROW EXECUTE FUNCTION audit_log_seal();

CREATE FUNCTION audit_log_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' AND current_setting('migration.audit_retention', true) = 'on' THEN
    RETURN OLD;
  END IF;
  RAISE EXCEPTION 'audit_log is append-only: % is not allowed', TG_OP
    USING ERRCODE = 'insufficient_privilege',
          HINT = 'old entries are removed only by migration-admin audit-prune';
END $$;

CREATE TRIGGER audit_log_append_only BEFORE UPDATE OR DELETE ON audit_log
  FOR EACH ROW EXECUTE FUNCTION audit_log_append_only();
CREATE TRIGGER audit_log_no_truncate BEFORE TRUNCATE ON audit_log
  FOR EACH STATEMENT EXECUTE FUNCTION audit_log_append_only();
