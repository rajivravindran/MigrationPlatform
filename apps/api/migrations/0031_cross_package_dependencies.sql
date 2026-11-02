-- P4: cross-package prerequisites, the historical completion index and the
-- persisted evidence identity a dependent was dispatched on.
-- See docs/adr/0008-cross-package-dependencies.md.

-- A plan's completion policy says what a prerequisite needs before a
-- dependent may start on it: a successful execution ('execution'), or a
-- successful execution plus a clean reconciliation of that execution
-- ('reconciled'). Packages that name the plan (manifest v2 `plan`) and runs
-- of the plan are gated by it; a standalone package uses 'execution'.
ALTER TABLE plans ADD COLUMN completion_policy TEXT NOT NULL DEFAULT 'execution'
  CHECK (completion_policy IN ('execution', 'reconciled'));

-- External prerequisites of a plan step: dependency keys and versions that
-- another package or plan provides in the same campaign and environment,
-- `[{"key": "customers", "version": "1"}]`. In-plan order stays in
-- depends_on.
ALTER TABLE plan_steps ADD COLUMN requires JSONB NOT NULL DEFAULT '[]'::jsonb
  CHECK (jsonb_typeof(requires) = 'array');

-- A published plan version is the frozen graph its runs execute under:
-- its steps (dependencies, requirements, versions, rules) and its completion
-- policy cannot change. A coordinator edit revises the plan into a new
-- version. Deleting the plan itself (cascade) is not blocked.
CREATE FUNCTION guard_published_plan_steps() RETURNS trigger AS $$
DECLARE
  pid BIGINT := CASE WHEN TG_OP = 'DELETE' THEN OLD.plan_id ELSE NEW.plan_id END;
  st TEXT;
BEGIN
  SELECT status INTO st FROM plans WHERE id = pid;
  IF st = 'published' THEN
    RAISE EXCEPTION 'plan % is published: its dependency graph is frozen; revise the plan to create a new version', pid
      USING ERRCODE = 'check_violation';
  END IF;
  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER plan_steps_frozen BEFORE INSERT OR UPDATE OR DELETE ON plan_steps
  FOR EACH ROW EXECUTE FUNCTION guard_published_plan_steps();

CREATE FUNCTION guard_published_plan_policy() RETURNS trigger AS $$
BEGIN
  IF OLD.status = 'published' AND NEW.completion_policy IS DISTINCT FROM OLD.completion_policy THEN
    RAISE EXCEPTION 'plan % is published: its completion policy is frozen; revise the plan to create a new version', OLD.id
      USING ERRCODE = 'check_violation';
  END IF;
  IF OLD.status = 'published' AND NEW.status <> 'published' THEN
    RAISE EXCEPTION 'plan % is published and cannot return to draft', OLD.id USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER plans_frozen_policy BEFORE UPDATE ON plans
  FOR EACH ROW EXECUTE FUNCTION guard_published_plan_policy();

-- ---------------------------------------------------------------------------
-- The historical completion index: one row per execution that provided a
-- dependency key at a version, in the campaign and environment it ran in.
-- Rows are written by triggers from the canonical outcomes (a batch stage
-- reaching 'succeeded', a plan run reaching 'completed'); nothing else
-- inserts here. The evidence columns say whether the row still qualifies:
-- a reconciliation of the execution that found discrepancies, a coordinator
-- reopening it, or the execution's outcome ceasing to be a success set
-- invalidated_at. Every change of evidence bumps evidence_revision.
CREATE TABLE dependency_completions (
  id                    BIGSERIAL PRIMARY KEY,
  org_id                BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  campaign_id           BIGINT NOT NULL,
  environment           TEXT CHECK (environment IN ('development', 'uat', 'production')),
  dependency_key        TEXT NOT NULL,
  dependency_version    TEXT NOT NULL,
  -- Provider identity: 'package:<packageKey>/<file id>' or
  -- 'plan:<plan_key>/<step_key>'. Re-runs of the same provider are ordered
  -- by completion time; different providers of one key are ambiguous.
  provider_kind         TEXT NOT NULL CHECK (provider_kind IN ('batch_stage', 'plan_run')),
  provider_key          TEXT NOT NULL,
  batch_id              BIGINT REFERENCES batches(id) ON DELETE SET NULL,
  batch_stage_id        BIGINT REFERENCES batch_stages(id) ON DELETE SET NULL,
  plan_id               BIGINT REFERENCES plans(id) ON DELETE SET NULL,
  plan_run_id           BIGINT REFERENCES plan_runs(id) ON DELETE SET NULL,
  job_id                BIGINT REFERENCES jobs(id) ON DELETE SET NULL,
  -- Every record of the execution succeeded (job status 'succeeded'). A
  -- plan run that met a tolerance rule with failed or unresolved records is
  -- not clean: it satisfies the steps of its own plan (the rule the
  -- coordinator declared) but never a cross-package requirement.
  clean                 BOOLEAN NOT NULL DEFAULT true,
  -- Evidence.
  execution_status      TEXT NOT NULL DEFAULT 'succeeded'
                        CHECK (execution_status IN ('succeeded', 'reopened', 'outcome_changed')),
  reconciliation_status TEXT NOT NULL DEFAULT 'none'
                        CHECK (reconciliation_status IN ('none', 'clean', 'discrepancies')),
  reconciliation_run_id BIGINT,
  evidence_revision     BIGINT NOT NULL DEFAULT 1,
  completed_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
  invalidated_at        TIMESTAMPTZ,
  invalidation_reason   TEXT,
  invalidated_by        TEXT,
  updated_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
  FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns (id, org_id)
);
CREATE INDEX dependency_completions_scope_idx
  ON dependency_completions (org_id, campaign_id, dependency_key, dependency_version);
CREATE INDEX dependency_completions_job_idx ON dependency_completions (job_id);
CREATE UNIQUE INDEX dependency_completions_stage_once
  ON dependency_completions (batch_stage_id, dependency_key, dependency_version) WHERE batch_stage_id IS NOT NULL;
CREATE UNIQUE INDEX dependency_completions_run_once
  ON dependency_completions (plan_run_id, dependency_key, dependency_version) WHERE plan_run_id IS NOT NULL;

-- The evidence a dependent was dispatched on: for every requirement of a
-- batch stage or plan run, which completion (execution and evidence
-- revision) satisfied it. Written in the same transaction that decides
-- readiness, under a share lock on the completion, so an invalidation
-- either sees the claim (and marks it affected) or precedes the claim (and
-- the claim refuses).
--   satisfied    — dispatched on evidence that still qualifies;
--   affected     — the evidence was invalidated after the dependent started:
--                  its destination effects rest on withdrawn evidence and
--                  need investigation (nothing is undone automatically);
--   acknowledged — a person investigated an affected dependent and recorded
--                  what they found;
--   released     — the evidence was invalidated before the dependent's job
--                  was created, so it was not started on it.
CREATE TABLE dependency_claims (
  id                  BIGSERIAL PRIMARY KEY,
  org_id              BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  campaign_id         BIGINT NOT NULL,
  environment         TEXT CHECK (environment IN ('development', 'uat', 'production')),
  dependency_key      TEXT NOT NULL,
  dependency_version  TEXT NOT NULL,
  dependent_kind      TEXT NOT NULL CHECK (dependent_kind IN ('batch_stage', 'plan_run')),
  batch_id            BIGINT REFERENCES batches(id) ON DELETE CASCADE,
  batch_stage_id      BIGINT REFERENCES batch_stages(id) ON DELETE CASCADE,
  plan_run_id         BIGINT REFERENCES plan_runs(id) ON DELETE CASCADE,
  -- 'package': the provider is a file of the same package or a step of the
  -- same plan; 'history': a qualified completion of earlier work.
  source              TEXT NOT NULL CHECK (source IN ('package', 'history')),
  completion_id       BIGINT NOT NULL REFERENCES dependency_completions(id),
  provider_job_id     BIGINT,
  evidence_revision   BIGINT NOT NULL,
  completion_policy   TEXT NOT NULL CHECK (completion_policy IN ('execution', 'reconciled')),
  claimed_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
  state               TEXT NOT NULL DEFAULT 'satisfied'
                      CHECK (state IN ('satisfied', 'affected', 'acknowledged', 'released')),
  affected_at         TIMESTAMPTZ,
  affected_reason     TEXT,
  acknowledged_by     TEXT,
  acknowledged_at     TIMESTAMPTZ,
  acknowledgement     TEXT,
  FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns (id, org_id),
  CHECK ((dependent_kind = 'batch_stage') = (batch_stage_id IS NOT NULL)),
  CHECK ((dependent_kind = 'plan_run') = (plan_run_id IS NOT NULL))
);
CREATE UNIQUE INDEX dependency_claims_stage_once
  ON dependency_claims (batch_stage_id, dependency_key, dependency_version) WHERE batch_stage_id IS NOT NULL;
CREATE UNIQUE INDEX dependency_claims_run_once
  ON dependency_claims (plan_run_id, dependency_key, dependency_version) WHERE plan_run_id IS NOT NULL;
CREATE INDEX dependency_claims_completion_idx ON dependency_claims (completion_id);
CREATE INDEX dependency_claims_scope_idx
  ON dependency_claims (org_id, campaign_id, dependency_key, dependency_version);

CREATE TRIGGER dependency_completions_environment BEFORE INSERT ON dependency_completions
  FOR EACH ROW EXECUTE FUNCTION stamp_installation_environment();
CREATE TRIGGER dependency_claims_environment BEFORE INSERT ON dependency_claims
  FOR EACH ROW EXECUTE FUNCTION stamp_installation_environment();

-- ---------------------------------------------------------------------------
-- Qualification and selection.

-- Whether a completion satisfies a requirement under a completion policy.
-- allow_partial: the requirement is restricted to a provider of the same
-- plan, whose step rule may accept a tolerated failure rate.
CREATE FUNCTION dependency_completion_qualifies(c dependency_completions, p_policy TEXT, p_allow_partial BOOLEAN DEFAULT false)
RETURNS BOOLEAN AS $$
  SELECT c.invalidated_at IS NULL
     AND c.execution_status = 'succeeded'
     AND (c.clean OR p_allow_partial)
     AND (p_policy = 'execution' OR c.reconciliation_status = 'clean');
$$ LANGUAGE sql IMMUTABLE;

-- Why a completion does not qualify, for people.
CREATE FUNCTION dependency_completion_disqualification(c dependency_completions, p_policy TEXT, p_allow_partial BOOLEAN DEFAULT false)
RETURNS TEXT AS $$
  SELECT CASE
    WHEN c.execution_status = 'reopened' THEN
      'reopened' || COALESCE(' by ' || c.invalidated_by, '') || COALESCE(': ' || c.invalidation_reason, '')
    WHEN c.execution_status = 'outcome_changed' THEN COALESCE(c.invalidation_reason, 'its outcome is no longer a success')
    WHEN c.reconciliation_status = 'discrepancies' THEN
      'its reconciliation (run ' || COALESCE(c.reconciliation_run_id::text, '?') || ') found discrepancies'
    WHEN c.invalidated_at IS NOT NULL THEN COALESCE(c.invalidation_reason, 'invalidated')
    WHEN NOT c.clean AND NOT p_allow_partial THEN
      'it completed within a failure tolerance, with failed or unresolved records; a partial execution never satisfies another package'
    WHEN p_policy = 'reconciled' AND c.reconciliation_status <> 'clean' THEN
      'awaiting a clean reconciliation (the plan requires reconciled completions)'
    ELSE NULL END;
$$ LANGUAGE sql IMMUTABLE;

-- A short name for a completion's provider execution, e.g.
-- "package wave-1/customers (job 12)".
CREATE FUNCTION dependency_completion_label(c dependency_completions) RETURNS TEXT AS $$
  SELECT CASE WHEN c.provider_kind = 'batch_stage' THEN 'package ' ELSE 'plan ' END
      || split_part(c.provider_key, ':', 2)
      || COALESCE(' (job ' || c.job_id::text || ')', ' (no job)');
$$ LANGUAGE sql IMMUTABLE;

-- The resolution of one requirement in one scope under one policy:
--   'selected'                — completion_id is the evidence to dispatch on;
--   'ambiguous'               — qualified completions come from more than one
--                               provider; nothing is chosen (blocked);
--   'invalidated'             — completions exist but none qualifies
--                               (reopened, discrepancies, outcome changed,
--                               partial): blocked;
--   'awaiting_reconciliation' — a successful execution exists but the
--                               policy needs a clean reconciliation: waiting;
--   'version_mismatch'        — only other versions are complete: waiting;
--   'missing'                 — nothing has provided it yet: waiting.
-- Rule: among qualified completions, when all share one provider_key the
-- latest (completed_at, then id) wins — re-runs of one provider supersede
-- each other; otherwise the requirement is ambiguous until a coordinator
-- retires the completions that must not count.
-- p_provider, when given, restricts candidates to that provider (in-plan and
-- in-package prerequisites). A caller that records a dispatch locks the
-- candidate rows (FOR SHARE) in its transaction before calling this, and
-- re-locks the selected row, so the answer cannot change under the claim.
CREATE FUNCTION dependency_resolve(
  p_org BIGINT, p_campaign BIGINT, p_env TEXT, p_key TEXT, p_version TEXT, p_policy TEXT, p_provider TEXT DEFAULT NULL
) RETURNS TABLE (
  outcome TEXT, completion_id BIGINT, evidence_revision BIGINT, job_id BIGINT, provider_key TEXT, reason TEXT
) AS $$
DECLARE
  partial_ok BOOLEAN := p_provider IS NOT NULL;
  chosen dependency_completions;
  providers INT;
  other_versions TEXT;
  invalid_list TEXT;
  awaiting INT;
  ambiguous_list TEXT;
BEGIN
  SELECT count(DISTINCT c.provider_key) INTO providers
  FROM dependency_completions c
  WHERE c.org_id = p_org AND c.campaign_id = p_campaign AND c.environment IS NOT DISTINCT FROM p_env
    AND c.dependency_key = p_key AND c.dependency_version = p_version
    AND (p_provider IS NULL OR c.provider_key = p_provider)
    AND dependency_completion_qualifies(c, p_policy, partial_ok);
  IF providers = 1 THEN
    SELECT c.* INTO chosen
    FROM dependency_completions c
    WHERE c.org_id = p_org AND c.campaign_id = p_campaign AND c.environment IS NOT DISTINCT FROM p_env
      AND c.dependency_key = p_key AND c.dependency_version = p_version
      AND (p_provider IS NULL OR c.provider_key = p_provider)
      AND dependency_completion_qualifies(c, p_policy, partial_ok)
    ORDER BY c.completed_at DESC, c.id DESC LIMIT 1;
    RETURN QUERY SELECT 'selected'::text, chosen.id, chosen.evidence_revision, chosen.job_id, chosen.provider_key,
      (p_key || '@' || p_version || ' satisfied by ' || dependency_completion_label(chosen))::text;
    RETURN;
  END IF;
  IF providers > 1 THEN
    SELECT string_agg(dependency_completion_label(c) || ' completed '
             || to_char(c.completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') || ' UTC',
             '; ' ORDER BY c.completed_at DESC, c.id DESC)
      INTO ambiguous_list
    FROM dependency_completions c
    WHERE c.org_id = p_org AND c.campaign_id = p_campaign AND c.environment IS NOT DISTINCT FROM p_env
      AND c.dependency_key = p_key AND c.dependency_version = p_version
      AND (p_provider IS NULL OR c.provider_key = p_provider)
      AND dependency_completion_qualifies(c, p_policy, partial_ok);
    RETURN QUERY SELECT 'ambiguous'::text, NULL::bigint, NULL::bigint, NULL::bigint, NULL::text,
      (p_key || '@' || p_version || ' is provided by more than one qualified completion in this campaign: ' || ambiguous_list
       || '. Retire the completions that must not count (Dependencies page) so exactly one provider remains; nothing is chosen until then.')::text;
    RETURN;
  END IF;
  -- Nothing qualifies: explain the closest misses. Withdrawn or partial
  -- evidence blocks; a completion still awaiting reconciliation only delays.
  SELECT string_agg(dependency_completion_label(c) || ': ' || dependency_completion_disqualification(c, p_policy, partial_ok),
           '; ' ORDER BY c.completed_at DESC, c.id DESC)
    INTO invalid_list
  FROM dependency_completions c
  WHERE c.org_id = p_org AND c.campaign_id = p_campaign AND c.environment IS NOT DISTINCT FROM p_env
    AND c.dependency_key = p_key AND c.dependency_version = p_version
    AND (p_provider IS NULL OR c.provider_key = p_provider)
    AND (c.invalidated_at IS NOT NULL OR c.execution_status <> 'succeeded' OR (NOT c.clean AND NOT partial_ok));
  IF invalid_list IS NOT NULL THEN
    RETURN QUERY SELECT 'invalidated'::text, NULL::bigint, NULL::bigint, NULL::bigint, NULL::text,
      (p_key || '@' || p_version || ' has no qualified completion: ' || invalid_list
       || '. Re-run the provider successfully (and reconcile it when the plan requires that) to unblock dependents.')::text;
    RETURN;
  END IF;
  SELECT count(*) INTO awaiting
  FROM dependency_completions c
  WHERE c.org_id = p_org AND c.campaign_id = p_campaign AND c.environment IS NOT DISTINCT FROM p_env
    AND c.dependency_key = p_key AND c.dependency_version = p_version
    AND (p_provider IS NULL OR c.provider_key = p_provider);
  IF awaiting > 0 THEN
    RETURN QUERY SELECT 'awaiting_reconciliation'::text, NULL::bigint, NULL::bigint, NULL::bigint, NULL::text,
      (p_key || '@' || p_version || ' completed but awaits a clean reconciliation (the plan requires reconciled completions)')::text;
    RETURN;
  END IF;
  SELECT string_agg(DISTINCT c.dependency_version, ', ') INTO other_versions
  FROM dependency_completions c
  WHERE c.org_id = p_org AND c.campaign_id = p_campaign AND c.environment IS NOT DISTINCT FROM p_env
    AND c.dependency_key = p_key AND c.dependency_version <> p_version
    AND (p_provider IS NULL OR c.provider_key = p_provider)
    AND dependency_completion_qualifies(c, p_policy, partial_ok);
  IF other_versions IS NOT NULL THEN
    RETURN QUERY SELECT 'version_mismatch'::text, NULL::bigint, NULL::bigint, NULL::bigint, NULL::text,
      (p_key || ' is complete only at version ' || other_versions || ' in this campaign and environment; version '
       || p_version || ' is required and a completion at another version never counts')::text;
    RETURN;
  END IF;
  RETURN QUERY SELECT 'missing'::text, NULL::bigint, NULL::bigint, NULL::bigint, NULL::text,
    ('nothing has completed ' || p_key || '@' || p_version || ' in this campaign and environment yet')::text;
END;
$$ LANGUAGE plpgsql STABLE;

-- ---------------------------------------------------------------------------
-- Maintaining the index from canonical outcomes.

-- A job's reconciliation evidence: its published reconciliation run (the
-- completed run at the job's current reconciliation revision), if any.
CREATE FUNCTION job_reconciliation_evidence(p_job BIGINT, OUT verdict TEXT, OUT run_id BIGINT) AS $$
  SELECT r.verdict, r.id
  FROM reconciliation_runs r JOIN jobs j ON j.id = r.job_id AND r.revision = j.reconciliation_revision
  WHERE r.job_id = p_job AND r.status = 'completed' AND r.verdict IS NOT NULL;
$$ LANGUAGE sql STABLE;

-- A new completion starts with the job's current reconciliation evidence.
CREATE FUNCTION dependency_completion_fill() RETURNS trigger AS $$
DECLARE
  ev RECORD;
BEGIN
  IF NEW.job_id IS NOT NULL THEN
    SELECT * INTO ev FROM job_reconciliation_evidence(NEW.job_id);
    IF ev.verdict IS NOT NULL THEN
      NEW.reconciliation_status := ev.verdict;
      NEW.reconciliation_run_id := ev.run_id;
      IF ev.verdict = 'discrepancies' THEN
        NEW.invalidated_at := COALESCE(NEW.invalidated_at, now());
        NEW.invalidation_reason := COALESCE(NEW.invalidation_reason,
          'reconciliation run ' || ev.run_id::text || ' found discrepancies');
      END IF;
    END IF;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER dependency_completions_fill BEFORE INSERT ON dependency_completions
  FOR EACH ROW EXECUTE FUNCTION dependency_completion_fill();

-- Any change of evidence bumps the revision.
CREATE FUNCTION dependency_completion_revise() RETURNS trigger AS $$
BEGIN
  IF NEW.execution_status IS DISTINCT FROM OLD.execution_status
     OR NEW.reconciliation_status IS DISTINCT FROM OLD.reconciliation_status
     OR NEW.reconciliation_run_id IS DISTINCT FROM OLD.reconciliation_run_id
     OR NEW.invalidated_at IS DISTINCT FROM OLD.invalidated_at
     OR NEW.clean IS DISTINCT FROM OLD.clean THEN
    NEW.evidence_revision := OLD.evidence_revision + 1;
    NEW.updated_at := now();
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER dependency_completions_revise BEFORE UPDATE ON dependency_completions
  FOR EACH ROW EXECUTE FUNCTION dependency_completion_revise();

-- Invalidated evidence marks every dependent dispatched on it as affected.
-- Dependents that have not claimed it yet fail to claim it later.
-- Destination effects of an affected dependent are not undone here: the
-- mark asks a person to investigate.
CREATE FUNCTION dependency_completion_invalidated() RETURNS trigger AS $$
BEGIN
  IF NEW.invalidated_at IS NOT NULL AND OLD.invalidated_at IS NULL THEN
    UPDATE dependency_claims SET state = 'affected', affected_at = now(),
      affected_reason = NEW.dependency_key || '@' || NEW.dependency_version || ' from ' || dependency_completion_label(NEW)
        || ' was invalidated after this started: ' || COALESCE(NEW.invalidation_reason, 'evidence withdrawn')
    WHERE completion_id = NEW.id AND state = 'satisfied';
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER dependency_completions_invalidated AFTER UPDATE ON dependency_completions
  FOR EACH ROW EXECUTE FUNCTION dependency_completion_invalidated();

-- A batch stage that succeeded provides what its manifest declared. A stage
-- that leaves 'succeeded' withdraws that evidence; one that returns to it
-- restores evidence withdrawn only because of the outcome change.
CREATE FUNCTION dependency_index_batch_stage() RETURNS trigger AS $$
DECLARE
  b batches%ROWTYPE;
  ref JSONB;
  old_status TEXT := CASE WHEN TG_OP = 'UPDATE' THEN OLD.status::text END;
BEGIN
  IF NEW.status = 'succeeded' AND old_status IS DISTINCT FROM 'succeeded' THEN
    SELECT * INTO b FROM batches WHERE id = NEW.batch_id;
    FOR ref IN SELECT value FROM jsonb_array_elements(COALESCE(NEW.provides, '[]'::jsonb)) LOOP
      INSERT INTO dependency_completions AS dc (org_id, campaign_id, environment, dependency_key, dependency_version,
        provider_kind, provider_key, batch_id, batch_stage_id, plan_id, job_id, clean, completed_at)
      VALUES (b.org_id, b.campaign_id, b.environment, ref->>'key', ref->>'version',
        'batch_stage', 'package:' || COALESCE(NULLIF(b.batch_key, ''), 'batch-' || b.id::text) || '/' || NEW.stage_key,
        NEW.batch_id, NEW.id, b.plan_id, NEW.job_id, true, now())
      ON CONFLICT (batch_stage_id, dependency_key, dependency_version) WHERE batch_stage_id IS NOT NULL DO UPDATE SET
        job_id = COALESCE(EXCLUDED.job_id, dc.job_id),
        execution_status = CASE WHEN dc.execution_status = 'outcome_changed' THEN 'succeeded' ELSE dc.execution_status END,
        invalidated_at = CASE WHEN dc.execution_status = 'outcome_changed' AND dc.reconciliation_status <> 'discrepancies'
                              THEN NULL ELSE dc.invalidated_at END,
        invalidation_reason = CASE WHEN dc.execution_status = 'outcome_changed' AND dc.reconciliation_status <> 'discrepancies'
                                   THEN NULL ELSE dc.invalidation_reason END;
    END LOOP;
  ELSIF old_status = 'succeeded' AND NEW.status <> 'succeeded' THEN
    UPDATE dependency_completions SET execution_status = 'outcome_changed', invalidated_at = COALESCE(invalidated_at, now()),
      invalidation_reason = COALESCE(invalidation_reason, 'the stage outcome changed from succeeded to ' || NEW.status::text)
    WHERE batch_stage_id = NEW.id AND execution_status = 'succeeded';
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER batch_stages_dependency_index AFTER INSERT OR UPDATE OF status ON batch_stages
  FOR EACH ROW EXECUTE FUNCTION dependency_index_batch_stage();

-- A completed plan run provides its step at the step's dependency version
-- (of the plan version the run executed under).
CREATE FUNCTION dependency_index_plan_run() RETURNS trigger AS $$
DECLARE
  pk TEXT;
  dv TEXT;
  is_clean BOOLEAN;
  old_status TEXT := CASE WHEN TG_OP = 'UPDATE' THEN OLD.status END;
BEGIN
  IF NEW.step_key IS NULL THEN
    RETURN NEW;
  END IF;
  IF NEW.status = 'completed' AND old_status IS DISTINCT FROM 'completed' THEN
    SELECT p.plan_key, COALESCE(s.dependency_version, '1') INTO pk, dv
    FROM plans p LEFT JOIN plan_steps s ON s.plan_id = p.id AND s.step_key = NEW.step_key
    WHERE p.id = NEW.plan_id;
    is_clean := EXISTS (SELECT 1 FROM jobs j WHERE j.id = NEW.job_id AND j.status = 'succeeded');
    INSERT INTO dependency_completions AS dc (org_id, campaign_id, environment, dependency_key, dependency_version,
      provider_kind, provider_key, plan_id, plan_run_id, job_id, clean, completed_at)
    VALUES (NEW.org_id, NEW.campaign_id, NEW.environment, NEW.step_key, dv,
      'plan_run', 'plan:' || pk || '/' || NEW.step_key, NEW.plan_id, NEW.id, NEW.job_id, is_clean,
      COALESCE(NEW.finished_at, now()))
    ON CONFLICT (plan_run_id, dependency_key, dependency_version) WHERE plan_run_id IS NOT NULL DO UPDATE SET
      job_id = COALESCE(EXCLUDED.job_id, dc.job_id),
      clean = EXCLUDED.clean,
      execution_status = CASE WHEN dc.execution_status = 'outcome_changed' THEN 'succeeded' ELSE dc.execution_status END,
      invalidated_at = CASE WHEN dc.execution_status = 'outcome_changed' AND dc.reconciliation_status <> 'discrepancies'
                            THEN NULL ELSE dc.invalidated_at END,
      invalidation_reason = CASE WHEN dc.execution_status = 'outcome_changed' AND dc.reconciliation_status <> 'discrepancies'
                                 THEN NULL ELSE dc.invalidation_reason END;
  ELSIF old_status = 'completed' AND NEW.status <> 'completed' THEN
    UPDATE dependency_completions SET execution_status = 'outcome_changed', invalidated_at = COALESCE(invalidated_at, now()),
      invalidation_reason = COALESCE(invalidation_reason, 'the plan run outcome changed from completed to ' || NEW.status)
    WHERE plan_run_id = NEW.id AND execution_status = 'succeeded';
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER plan_runs_dependency_index AFTER INSERT OR UPDATE OF status ON plan_runs
  FOR EACH ROW EXECUTE FUNCTION dependency_index_plan_run();

-- A job whose status leaves 'succeeded' (e.g. a row retry reopened it)
-- withdraws the evidence of every completion of a batch stage it backed; a
-- job that returns to 'succeeded' restores evidence withdrawn only for that
-- reason. Plan-run completions follow the plan run's own status (a
-- tolerance rule may complete a run whose job did not succeed).
CREATE FUNCTION dependency_index_job_outcome() RETURNS trigger AS $$
BEGIN
  IF OLD.status = 'succeeded' AND NEW.status <> 'succeeded' THEN
    UPDATE dependency_completions SET execution_status = 'outcome_changed', invalidated_at = COALESCE(invalidated_at, now()),
      invalidation_reason = COALESCE(invalidation_reason, 'job ' || NEW.id::text || ' is no longer succeeded (' || NEW.status::text || ')')
    WHERE job_id = NEW.id AND provider_kind = 'batch_stage' AND execution_status = 'succeeded';
  ELSIF NEW.status = 'succeeded' AND OLD.status <> 'succeeded' THEN
    UPDATE dependency_completions SET execution_status = 'succeeded',
      invalidated_at = CASE WHEN reconciliation_status = 'discrepancies' THEN invalidated_at END,
      invalidation_reason = CASE WHEN reconciliation_status = 'discrepancies' THEN invalidation_reason END
    WHERE job_id = NEW.id AND provider_kind = 'batch_stage' AND execution_status = 'outcome_changed';
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER jobs_dependency_index AFTER UPDATE OF status ON jobs
  FOR EACH ROW EXECUTE FUNCTION dependency_index_job_outcome();

-- The job's published reconciliation is its reconciliation evidence.
-- Discrepancies invalidate; a later clean run restores the evidence (with a
-- new revision) unless a person reopened the completion or its outcome
-- changed. A reconciliation that could not finish ('failed', 'stale') is not
-- evidence either way.
CREATE FUNCTION dependency_index_reconciliation() RETURNS trigger AS $$
DECLARE
  published BIGINT;
BEGIN
  IF NEW.status = 'completed' AND OLD.status IS DISTINCT FROM 'completed' AND NEW.verdict IS NOT NULL THEN
    SELECT reconciliation_revision INTO published FROM jobs WHERE id = NEW.job_id;
    IF published = NEW.revision THEN
      UPDATE dependency_completions SET
        reconciliation_status = NEW.verdict,
        reconciliation_run_id = NEW.id,
        invalidated_at = CASE
          WHEN NEW.verdict = 'discrepancies' THEN COALESCE(invalidated_at, now())
          WHEN execution_status = 'succeeded' THEN NULL
          ELSE invalidated_at END,
        invalidation_reason = CASE
          WHEN NEW.verdict = 'discrepancies' THEN
            'reconciliation run ' || NEW.id::text || ' (revision ' || NEW.revision::text || ') found discrepancies'
          WHEN execution_status = 'succeeded' THEN NULL
          ELSE invalidation_reason END
      WHERE job_id = NEW.job_id;
    END IF;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER reconciliation_runs_dependency_index AFTER UPDATE OF status ON reconciliation_runs
  FOR EACH ROW EXECUTE FUNCTION dependency_index_reconciliation();

-- ---------------------------------------------------------------------------
-- Backfill: executions that completed before the index existed.
INSERT INTO dependency_completions (org_id, campaign_id, environment, dependency_key, dependency_version,
  provider_kind, provider_key, batch_id, batch_stage_id, plan_id, job_id, clean, completed_at)
SELECT b.org_id, b.campaign_id, b.environment, ref->>'key', ref->>'version',
  'batch_stage', 'package:' || COALESCE(NULLIF(b.batch_key, ''), 'batch-' || b.id::text) || '/' || s.stage_key,
  b.id, s.id, b.plan_id, s.job_id, true, s.updated_at
FROM batch_stages s
JOIN batches b ON b.id = s.batch_id
CROSS JOIN LATERAL jsonb_array_elements(s.provides) ref
WHERE s.status = 'succeeded'
ON CONFLICT DO NOTHING;

INSERT INTO dependency_completions (org_id, campaign_id, environment, dependency_key, dependency_version,
  provider_kind, provider_key, plan_id, plan_run_id, job_id, clean, completed_at)
SELECT r.org_id, r.campaign_id, r.environment, r.step_key, COALESCE(s.dependency_version, '1'),
  'plan_run', 'plan:' || p.plan_key || '/' || r.step_key, r.plan_id, r.id, r.job_id,
  EXISTS (SELECT 1 FROM jobs j WHERE j.id = r.job_id AND j.status = 'succeeded'),
  COALESCE(r.finished_at, r.updated_at)
FROM plan_runs r
JOIN plans p ON p.id = r.plan_id
LEFT JOIN plan_steps s ON s.plan_id = r.plan_id AND s.step_key = r.step_key
WHERE r.status = 'completed' AND r.step_key IS NOT NULL
ON CONFLICT DO NOTHING;
