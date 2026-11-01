-- DEF-016: an explicit active version per template.
--
-- Every saved version stays its own immutable row. The active version is
-- the one new uploads, schedules and plan steps use when they do not pin a
-- version; running jobs keep the version they started with.
--
-- * Publishing a version that is newer than the active one makes it active
--   (today's "latest published wins" behaviour, on every publish path:
--   the API, release activation, imports).
-- * POST /rule-templates/{id}/activate makes any published version active
--   (a rollback), with a reason, recorded in Activity. Publishing an older
--   draft later does not take over from a newer active version.

ALTER TABLE rule_templates ADD COLUMN published_at TIMESTAMPTZ;
-- Before this migration the publish time was not recorded; the creation
-- time is the best lower bound.
UPDATE rule_templates SET published_at = created_at WHERE published;

CREATE TABLE template_active_versions (
  org_id            BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  template_key      TEXT NOT NULL,
  rule_template_id  BIGINT NOT NULL REFERENCES rule_templates(id),
  activated_by      BIGINT REFERENCES users(id) ON DELETE SET NULL,
  activated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  reason            TEXT,
  PRIMARY KEY (org_id, template_key)
);
CREATE INDEX template_active_versions_template_idx ON template_active_versions (rule_template_id);

-- Backfill: the latest published version of each template is active.
INSERT INTO template_active_versions (org_id, template_key, rule_template_id, reason)
SELECT DISTINCT ON (org_id, template_key) org_id, template_key, id, 'latest published version when active versions were introduced'
  FROM rule_templates
 WHERE published
 ORDER BY org_id, template_key, version DESC;

CREATE FUNCTION rule_templates_stamp_published() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.published AND (TG_OP = 'INSERT' OR NOT OLD.published) THEN
    NEW.published_at := COALESCE(NEW.published_at, now());
  END IF;
  RETURN NEW;
END $$;

CREATE TRIGGER rule_templates_stamp_published
  BEFORE INSERT OR UPDATE OF published ON rule_templates
  FOR EACH ROW EXECUTE FUNCTION rule_templates_stamp_published();

CREATE FUNCTION rule_templates_follow_publish() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.published AND (TG_OP = 'INSERT' OR NOT OLD.published) THEN
    INSERT INTO template_active_versions (org_id, template_key, rule_template_id, reason)
    VALUES (NEW.org_id, NEW.template_key, NEW.id, format('published v%s', NEW.version))
    ON CONFLICT (org_id, template_key) DO UPDATE
       SET rule_template_id = EXCLUDED.rule_template_id,
           activated_by = NULL,
           activated_at = now(),
           reason = EXCLUDED.reason
     WHERE (SELECT t.version FROM rule_templates t
             WHERE t.id = template_active_versions.rule_template_id) < NEW.version;
  END IF;
  RETURN NULL;
END $$;

CREATE TRIGGER rule_templates_follow_publish
  AFTER INSERT OR UPDATE OF published ON rule_templates
  FOR EACH ROW EXECUTE FUNCTION rule_templates_follow_publish();

-- Schedules follow the template's active version unless pinned. Existing
-- schedules follow it too: the product rule is "new uploads, schedules and
-- plans use the active version". rule_template_id / rule_template_version
-- remain the version the schedule was created with and name the template.
ALTER TABLE schedules
  ADD COLUMN follow_active_version BOOLEAN NOT NULL DEFAULT true;

-- Versions page: jobs per version.
CREATE INDEX IF NOT EXISTS jobs_rule_template_idx ON jobs (rule_template_id, id DESC);
