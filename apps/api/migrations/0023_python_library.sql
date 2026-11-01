-- Python library (DEF-006): plug-and-play transformation functions.
--
-- A module is the text of a .py file owned by an organization. Each upload
-- creates a new immutable version; templates pin a version in their field
-- pipelines ({"lib": {"module", "version", "function"}}). The transform
-- worker loads a version's source by name and version at run time.

CREATE TABLE python_modules (
  id           BIGSERIAL PRIMARY KEY,
  org_id       BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  name         TEXT NOT NULL CHECK (name ~ '^[A-Za-z][A-Za-z0-9_]{0,63}$'),
  description  TEXT,
  created_by   BIGINT REFERENCES users(id),
  created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (org_id, name)
);

CREATE TABLE python_module_versions (
  id           BIGSERIAL PRIMARY KEY,
  module_id    BIGINT NOT NULL REFERENCES python_modules(id) ON DELETE CASCADE,
  version      TEXT NOT NULL CHECK (version ~ '^[0-9]+(\.[0-9]+){0,2}$'),
  source       TEXT NOT NULL,
  -- Hex SHA-256 of source (UTF-8); the worker checks it before caching.
  sha256       TEXT NOT NULL,
  -- [{name, params: [{name, default}], doc}] extracted on upload.
  functions    JSONB NOT NULL DEFAULT '[]'::jsonb,
  imports      JSONB NOT NULL DEFAULT '[]'::jsonb,
  filename     TEXT,
  -- Set when the version arrived with a release bundle.
  release_id   BIGINT REFERENCES releases(id) ON DELETE SET NULL,
  created_by   BIGINT REFERENCES users(id),
  created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (module_id, version)
);

CREATE INDEX python_module_versions_module_idx ON python_module_versions(module_id, created_at DESC);

-- Versions are immutable: a template that pins one must always run the same code.
CREATE FUNCTION python_module_versions_immutable() RETURNS trigger AS $$
BEGIN
  IF NEW.source IS DISTINCT FROM OLD.source
     OR NEW.sha256 IS DISTINCT FROM OLD.sha256
     OR NEW.version IS DISTINCT FROM OLD.version
     OR NEW.module_id IS DISTINCT FROM OLD.module_id THEN
    RAISE EXCEPTION 'python module versions are immutable; upload a new version';
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER python_module_versions_immutable
  BEFORE UPDATE ON python_module_versions
  FOR EACH ROW EXECUTE FUNCTION python_module_versions_immutable();
