-- P1 domain model: migration campaigns, installation environment identity,
-- and the pinned package binding recorded at admission (manifest v1 and v2).
-- See docs/adr/0007-campaigns-environments-manifest-v2.md.

-- The installation's environment. Development, UAT and Production are
-- separate installations, so one database belongs to exactly one environment.
-- The API writes this row at startup from INSTALLATION_ENVIRONMENT and refuses
-- to start when the configured value disagrees with the recorded one. Nothing
-- an archive or a client sends can set it.
CREATE TABLE installation (
  singleton        BOOLEAN PRIMARY KEY DEFAULT true CHECK (singleton),
  installation_id  UUID NOT NULL,
  environment      TEXT NOT NULL CHECK (environment IN ('development', 'uat', 'production')),
  configured_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- A campaign is a coordinated body of migration work in one organization.
-- Every organization has one default campaign; executions recorded before
-- campaigns existed belong to it, and submissions that name no campaign use it.
CREATE TABLE campaigns (
  id            BIGSERIAL PRIMARY KEY,
  org_id        BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  campaign_key  TEXT NOT NULL CHECK (campaign_key ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
  name          TEXT NOT NULL CHECK (length(btrim(name)) > 0),
  description   TEXT,
  is_default    BOOLEAN NOT NULL DEFAULT false,
  created_by    BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (org_id, campaign_key),
  -- Target of the (campaign_id, org_id) foreign keys below, so a row can
  -- never reference another organization's campaign.
  UNIQUE (id, org_id)
);
CREATE UNIQUE INDEX campaigns_one_default_per_org ON campaigns (org_id) WHERE is_default;

-- The organization's default campaign, created on first use.
CREATE FUNCTION org_default_campaign(p_org BIGINT) RETURNS BIGINT AS $$
DECLARE
  cid BIGINT;
BEGIN
  SELECT id INTO cid FROM campaigns WHERE org_id = p_org AND is_default;
  IF cid IS NULL THEN
    INSERT INTO campaigns (org_id, campaign_key, name, description, is_default)
    VALUES (p_org, 'default', 'Default campaign',
            'Work submitted without a campaign, including everything recorded before campaigns existed.', true)
    ON CONFLICT DO NOTHING
    RETURNING id INTO cid;
    IF cid IS NULL THEN
      SELECT id INTO cid FROM campaigns WHERE org_id = p_org AND is_default;
    END IF;
  END IF;
  RETURN cid;
END;
$$ LANGUAGE plpgsql;

SELECT org_default_campaign(id) FROM organizations;

-- Scope columns. environment stays NULL only until the API has recorded the
-- installation environment; it then backfills every NULL (each row in this
-- database was executed by this installation) and the trigger below stamps
-- every new row.
ALTER TABLE jobs
  ADD COLUMN campaign_id BIGINT,
  ADD COLUMN environment TEXT CHECK (environment IN ('development', 'uat', 'production'));
ALTER TABLE batches
  ADD COLUMN campaign_id BIGINT,
  ADD COLUMN environment TEXT CHECK (environment IN ('development', 'uat', 'production')),
  -- Admission binding (P1): the manifest version the archive declared, the
  -- plan release it named (v2) and the pinned internal form every file runs
  -- under. Written once; a redelivered admission keeps the first binding.
  ADD COLUMN manifest_version INT,
  ADD COLUMN plan_id BIGINT REFERENCES plans(id) ON DELETE SET NULL,
  ADD COLUMN binding_json JSONB;
ALTER TABLE plans
  ADD COLUMN campaign_id BIGINT,
  ADD COLUMN environment TEXT CHECK (environment IN ('development', 'uat', 'production'));
ALTER TABLE plan_runs
  ADD COLUMN campaign_id BIGINT,
  ADD COLUMN environment TEXT CHECK (environment IN ('development', 'uat', 'production'));
ALTER TABLE plan_intakes
  ADD COLUMN campaign_id BIGINT,
  ADD COLUMN environment TEXT CHECK (environment IN ('development', 'uat', 'production'));

UPDATE jobs t SET campaign_id = org_default_campaign(t.org_id);
UPDATE batches t SET campaign_id = org_default_campaign(t.org_id);
UPDATE plans t SET campaign_id = org_default_campaign(t.org_id);
UPDATE plan_runs t SET campaign_id = p.campaign_id FROM plans p WHERE p.id = t.plan_id;
UPDATE plan_intakes t SET campaign_id = p.campaign_id FROM plans p WHERE p.id = t.plan_id;

ALTER TABLE jobs ALTER COLUMN campaign_id SET NOT NULL,
  ADD CONSTRAINT jobs_campaign_fk FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns (id, org_id);
ALTER TABLE batches ALTER COLUMN campaign_id SET NOT NULL,
  ADD CONSTRAINT batches_campaign_fk FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns (id, org_id);
ALTER TABLE plans ALTER COLUMN campaign_id SET NOT NULL,
  ADD CONSTRAINT plans_campaign_fk FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns (id, org_id);
ALTER TABLE plan_runs ALTER COLUMN campaign_id SET NOT NULL,
  ADD CONSTRAINT plan_runs_campaign_fk FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns (id, org_id);
ALTER TABLE plan_intakes ALTER COLUMN campaign_id SET NOT NULL,
  ADD CONSTRAINT plan_intakes_campaign_fk FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns (id, org_id);

CREATE INDEX jobs_campaign_idx ON jobs (campaign_id, id DESC);
CREATE INDEX batches_campaign_idx ON batches (campaign_id, id DESC);
CREATE INDEX plans_campaign_idx ON plans (campaign_id);
CREATE INDEX plan_runs_scope_idx ON plan_runs (org_id, campaign_id, step_key, status);

-- Every execution row is stamped with the installation environment; a value
-- supplied by the inserting code is ignored once the installation is
-- configured, so no code path (or archive) can claim another environment.
CREATE FUNCTION stamp_installation_environment() RETURNS trigger AS $$
DECLARE
  env TEXT;
BEGIN
  SELECT environment INTO env FROM installation;
  IF env IS NOT NULL THEN
    NEW.environment := env;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Campaign and environment are part of an execution's identity: once set
-- they never change. (A NULL environment may be filled in once, by the
-- backfill after the installation is configured.)
CREATE FUNCTION guard_execution_scope() RETURNS trigger AS $$
BEGIN
  IF NEW.campaign_id IS DISTINCT FROM OLD.campaign_id THEN
    RAISE EXCEPTION '%: campaign of row % cannot change', TG_TABLE_NAME, OLD.id;
  END IF;
  IF OLD.environment IS NOT NULL AND NEW.environment IS DISTINCT FROM OLD.environment THEN
    RAISE EXCEPTION '%: environment of row % cannot change', TG_TABLE_NAME, OLD.id;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Batches and plans default to the organization's default campaign.
CREATE FUNCTION default_execution_campaign() RETURNS trigger AS $$
BEGIN
  IF NEW.campaign_id IS NULL THEN
    NEW.campaign_id := org_default_campaign(NEW.org_id);
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- A job that belongs to a batch always takes the batch's campaign; other
-- jobs default to the organization's default campaign.
CREATE FUNCTION job_execution_campaign() RETURNS trigger AS $$
DECLARE
  batch_campaign BIGINT;
BEGIN
  IF NEW.batch_id IS NOT NULL THEN
    SELECT campaign_id INTO batch_campaign FROM batches WHERE id = NEW.batch_id;
    IF batch_campaign IS NOT NULL THEN
      NEW.campaign_id := batch_campaign;
    END IF;
  END IF;
  IF NEW.campaign_id IS NULL THEN
    NEW.campaign_id := org_default_campaign(NEW.org_id);
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- A plan's runs and intakes always belong to the plan's campaign.
CREATE FUNCTION plan_execution_campaign() RETURNS trigger AS $$
BEGIN
  SELECT campaign_id INTO NEW.campaign_id FROM plans WHERE id = NEW.plan_id;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER jobs_campaign BEFORE INSERT ON jobs
  FOR EACH ROW EXECUTE FUNCTION job_execution_campaign();
CREATE TRIGGER batches_campaign BEFORE INSERT ON batches
  FOR EACH ROW EXECUTE FUNCTION default_execution_campaign();
CREATE TRIGGER plans_campaign BEFORE INSERT ON plans
  FOR EACH ROW EXECUTE FUNCTION default_execution_campaign();
CREATE TRIGGER plan_runs_campaign BEFORE INSERT ON plan_runs
  FOR EACH ROW EXECUTE FUNCTION plan_execution_campaign();
CREATE TRIGGER plan_intakes_campaign BEFORE INSERT ON plan_intakes
  FOR EACH ROW EXECUTE FUNCTION plan_execution_campaign();

CREATE TRIGGER jobs_environment BEFORE INSERT ON jobs
  FOR EACH ROW EXECUTE FUNCTION stamp_installation_environment();
CREATE TRIGGER batches_environment BEFORE INSERT ON batches
  FOR EACH ROW EXECUTE FUNCTION stamp_installation_environment();
CREATE TRIGGER plans_environment BEFORE INSERT ON plans
  FOR EACH ROW EXECUTE FUNCTION stamp_installation_environment();
CREATE TRIGGER plan_runs_environment BEFORE INSERT ON plan_runs
  FOR EACH ROW EXECUTE FUNCTION stamp_installation_environment();
CREATE TRIGGER plan_intakes_environment BEFORE INSERT ON plan_intakes
  FOR EACH ROW EXECUTE FUNCTION stamp_installation_environment();

CREATE TRIGGER jobs_scope_guard BEFORE UPDATE OF campaign_id, environment ON jobs
  FOR EACH ROW EXECUTE FUNCTION guard_execution_scope();
CREATE TRIGGER batches_scope_guard BEFORE UPDATE OF campaign_id, environment ON batches
  FOR EACH ROW EXECUTE FUNCTION guard_execution_scope();
CREATE TRIGGER plans_scope_guard BEFORE UPDATE OF campaign_id, environment ON plans
  FOR EACH ROW EXECUTE FUNCTION guard_execution_scope();
CREATE TRIGGER plan_runs_scope_guard BEFORE UPDATE OF campaign_id, environment ON plan_runs
  FOR EACH ROW EXECUTE FUNCTION guard_execution_scope();
CREATE TRIGGER plan_intakes_scope_guard BEFORE UPDATE OF campaign_id, environment ON plan_intakes
  FOR EACH ROW EXECUTE FUNCTION guard_execution_scope();

-- Dependency version: the version of the output a step provides to its
-- dependents. A dependency is satisfied only by a completion of the same
-- step key at the version the dependent's plan requires, in the same
-- campaign and environment. Existing steps start at version 1.
ALTER TABLE plan_steps
  ADD COLUMN dependency_version TEXT NOT NULL DEFAULT '1'
    CHECK (dependency_version ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$');

-- Per-file admission binding (P1): the content digest verified at unpack,
-- the digest of the bound template version, and the declared dependency
-- keys (manifest v2). Older stages have NULL digests and empty lists.
ALTER TABLE batch_stages
  ADD COLUMN sha256 TEXT,
  ADD COLUMN template_digest TEXT,
  ADD COLUMN requires JSONB NOT NULL DEFAULT '[]'::jsonb,
  ADD COLUMN provides JSONB NOT NULL DEFAULT '[]'::jsonb;
