-- Release promotion between separate Dev / UAT / Prod installations
-- (docs/promotion.md). A release bundle is digest-addressed and immutable;
-- importing records it with provenance, approvals are append-only, and
-- activation materializes the bundle's templates and plans as new published
-- versions for future executions.

-- How this installation names its own resources in a bundle. A destination
-- binding maps a logical name to a local base URL; secret and connector
-- bindings map a logical name to a local secret or connector name (absent
-- binding = same name).
CREATE TABLE release_bindings (
  id            BIGSERIAL PRIMARY KEY,
  org_id        BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  kind          TEXT NOT NULL CHECK (kind IN ('destination', 'secret', 'connector')),
  logical_name  TEXT NOT NULL CHECK (logical_name ~ '^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$'),
  local_value   TEXT NOT NULL CHECK (length(local_value) BETWEEN 1 AND 2048),
  created_by    BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (org_id, kind, logical_name),
  -- Export translates local → logical, so each local value has one name.
  UNIQUE (org_id, kind, local_value)
);

-- Bundles produced by this installation (export history).
CREATE TABLE release_exports (
  id            BIGSERIAL PRIMARY KEY,
  org_id        BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  digest        TEXT NOT NULL CHECK (digest ~ '^sha256:[0-9a-f]{64}$'),
  label         TEXT,
  author        TEXT,
  commit_sha    TEXT,
  summary       JSONB NOT NULL,
  exported_by   BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX release_exports_org_idx ON release_exports(org_id, created_at DESC);

-- Bundles imported into this installation. One row per digest: importing
-- the same digest again is a no-op.
CREATE TABLE releases (
  id                   BIGSERIAL PRIMARY KEY,
  org_id               BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  digest               TEXT NOT NULL CHECK (digest ~ '^sha256:[0-9a-f]{64}$'),
  format_version       INT NOT NULL,
  label                TEXT,
  bundle_json          JSONB NOT NULL,
  -- Provenance: claims from the bundle plus who imported it here.
  author               TEXT,
  commit_sha           TEXT,
  source_environment   TEXT,
  source_installation  TEXT,
  environment          TEXT NOT NULL CHECK (environment IN ('development', 'uat', 'production')),
  approval_required    BOOLEAN NOT NULL,
  status               TEXT NOT NULL CHECK (status IN ('pending_approval', 'approved', 'rejected', 'ready')),
  -- Verification report and binding resolution at import time.
  import_result        JSONB NOT NULL,
  imported_by          BIGINT REFERENCES users(id) ON DELETE SET NULL,
  imported_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
  last_activated_at    TIMESTAMPTZ,
  UNIQUE (org_id, digest)
);
CREATE INDEX releases_org_idx ON releases(org_id, imported_at DESC);

-- A bundle never changes after import; only its lifecycle columns do.
CREATE FUNCTION releases_immutable() RETURNS trigger AS $$
BEGIN
  IF NEW.digest IS DISTINCT FROM OLD.digest
     OR NEW.bundle_json IS DISTINCT FROM OLD.bundle_json
     OR NEW.org_id IS DISTINCT FROM OLD.org_id
     OR NEW.imported_by IS DISTINCT FROM OLD.imported_by
     OR NEW.imported_at IS DISTINCT FROM OLD.imported_at THEN
    RAISE EXCEPTION 'release % is immutable', OLD.id;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER releases_immutable BEFORE UPDATE ON releases
  FOR EACH ROW EXECUTE FUNCTION releases_immutable();

-- Server-enforced approval records (append-only).
CREATE TABLE release_approvals (
  id            BIGSERIAL PRIMARY KEY,
  release_id    BIGINT NOT NULL REFERENCES releases(id) ON DELETE CASCADE,
  digest        TEXT NOT NULL,
  environment   TEXT NOT NULL,
  decision      TEXT NOT NULL CHECK (decision IN ('approved', 'rejected')),
  approver      BIGINT REFERENCES users(id) ON DELETE SET NULL,
  approver_email TEXT,
  note          TEXT,
  -- Production approval references the UAT evidence it relies on.
  evidence      TEXT,
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX release_approvals_release_idx ON release_approvals(release_id, created_at);

CREATE FUNCTION release_approvals_append_only() RETURNS trigger AS $$
BEGIN
  RAISE EXCEPTION 'release approvals are append-only';
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER release_approvals_append_only BEFORE UPDATE OR DELETE ON release_approvals
  FOR EACH ROW WHEN (pg_trigger_depth() = 0) EXECUTE FUNCTION release_approvals_append_only();

-- Each time a release was selected for future executions. Activating an
-- earlier release again is how a definition is reverted.
CREATE TABLE release_activations (
  id            BIGSERIAL PRIMARY KEY,
  release_id    BIGINT NOT NULL REFERENCES releases(id) ON DELETE CASCADE,
  activated_by  BIGINT REFERENCES users(id) ON DELETE SET NULL,
  -- Local template/plan ids and versions the release resolved to.
  items         JSONB NOT NULL,
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX release_activations_release_idx ON release_activations(release_id, created_at DESC);

-- Which release a template or plan version was materialized from.
ALTER TABLE rule_templates ADD COLUMN release_id BIGINT REFERENCES releases(id) ON DELETE SET NULL;
ALTER TABLE plans ADD COLUMN release_id BIGINT REFERENCES releases(id) ON DELETE SET NULL;
