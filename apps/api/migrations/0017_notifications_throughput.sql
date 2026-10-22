-- P7 (BL-006 / R14, BL-008): product notifications, throughput and ETA.
--
-- Notifications use a transactional outbox: triggers on jobs, batches and
-- plan_runs record an event in the same transaction as the state change, so
-- an outcome can never be committed without its event. The API's
-- notification worker fans events out to subscribed channels and delivers
-- them with bounded retry. Delivery state lives only in the notification_*
-- tables; nothing here can change a migration outcome (the trigger body
-- swallows its own errors).

-- ---------------------------------------------------------------------------
-- Throughput / ETA inputs
-- ---------------------------------------------------------------------------

-- The ETA denominator: how many source rows the job will read. NULL until
-- known. 'source_count' is a counting pass over the source made before the
-- first batch; 'ingest_complete' is exact (the reader reached the end).
ALTER TABLE jobs
  ADD COLUMN expected_rows BIGINT CHECK (expected_rows IS NULL OR expected_rows >= 0),
  ADD COLUMN expected_rows_basis TEXT
    CHECK (expected_rows_basis IS NULL OR expected_rows_basis IN ('source_count', 'ingest_complete'));

-- Latest observed progress per job, maintained by the API's progress sampler.
-- last_progress_at is when the number of rows with an outcome last changed
-- (or the job was last seen paused); it drives stall detection.
CREATE TABLE job_progress (
  job_id            BIGINT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
  outcome_revision  BIGINT NOT NULL DEFAULT 0,
  committed_rows    BIGINT NOT NULL DEFAULT 0,
  settled_rows      BIGINT NOT NULL DEFAULT 0,
  last_progress_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
  last_sampled_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Periodic samples of committed (succeeded) and settled (any outcome) row
-- counts for running jobs. Throughput is the slope over a sliding window.
CREATE TABLE job_progress_samples (
  job_id          BIGINT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  sampled_at      TIMESTAMPTZ NOT NULL,
  committed_rows  BIGINT NOT NULL,
  settled_rows    BIGINT NOT NULL,
  PRIMARY KEY (job_id, sampled_at)
);
CREATE INDEX job_progress_samples_time_idx ON job_progress_samples (sampled_at);

-- Optional completion target per template (all versions of a template_key).
-- The clock starts when the job is created, so queue wait counts.
CREATE TABLE template_sla_targets (
  org_id          BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  template_key    TEXT NOT NULL,
  target_seconds  INT NOT NULL CHECK (target_seconds BETWEEN 60 AND 2592000),
  updated_by      BIGINT REFERENCES users(id) ON DELETE SET NULL,
  updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (org_id, template_key)
);

-- ---------------------------------------------------------------------------
-- Notification configuration
-- ---------------------------------------------------------------------------

CREATE TABLE notification_settings (
  org_id         BIGINT PRIMARY KEY REFERENCES organizations(id) ON DELETE CASCADE,
  stall_minutes  INT NOT NULL DEFAULT 30 CHECK (stall_minutes BETWEEN 1 AND 1440),
  updated_by     BIGINT REFERENCES users(id) ON DELETE SET NULL,
  updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- A destination for notifications. Secret material (webhook signing key,
-- Slack incoming-webhook URL) is stored encrypted in `secrets` (kind
-- 'internal') and referenced by secret_id; config_json holds only
-- non-secret settings (webhook URL, email recipients).
CREATE TABLE notification_channels (
  id           BIGSERIAL PRIMARY KEY,
  org_id       BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  name         TEXT NOT NULL,
  kind         TEXT NOT NULL CHECK (kind IN ('webhook', 'slack', 'email')),
  enabled      BOOLEAN NOT NULL DEFAULT true,
  config_json  JSONB NOT NULL DEFAULT '{}'::jsonb,
  secret_id    BIGINT REFERENCES secrets(id) ON DELETE SET NULL,
  created_by   BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (org_id, name)
);

CREATE TABLE notification_subscriptions (
  channel_id  BIGINT NOT NULL REFERENCES notification_channels(id) ON DELETE CASCADE,
  org_id      BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  event_type  TEXT NOT NULL CHECK (event_type IN (
                'job.failed', 'job.unresolved', 'job.stalled', 'job.sla_at_risk',
                'batch.failed', 'plan_run.failed', 'plan_run.blocked')),
  created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (channel_id, event_type)
);
CREATE INDEX notification_subscriptions_org_idx ON notification_subscriptions (org_id, event_type);

-- ---------------------------------------------------------------------------
-- Outbox and delivery log
-- ---------------------------------------------------------------------------

-- One row per event occurrence. dedupe_key is the event identity (for
-- example job.failed:42:r17 = job 42 failed at outcome revision 17);
-- event_id is derived from it, is stable across retries and is sent to
-- recipients so they can deduplicate. facts holds counts and identifiers
-- only: never row payloads, error text or credentials.
CREATE TABLE notification_events (
  id             BIGSERIAL PRIMARY KEY,
  event_id       UUID NOT NULL UNIQUE,
  org_id         BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  event_type     TEXT NOT NULL,
  subject_kind   TEXT NOT NULL CHECK (subject_kind IN ('job', 'batch', 'plan_run', 'channel')),
  subject_id     BIGINT NOT NULL,
  dedupe_key     TEXT NOT NULL UNIQUE,
  facts          JSONB NOT NULL DEFAULT '{}'::jsonb,
  occurred_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  fanned_out_at  TIMESTAMPTZ
);
CREATE INDEX notification_events_unfanned_idx ON notification_events (id) WHERE fanned_out_at IS NULL;
CREATE INDEX notification_events_org_idx ON notification_events (org_id, occurred_at DESC);

-- One delivery per (event, channel): an event routed to the same channel by
-- two paths is still sent once. 'failed' is terminal (attempts exhausted or
-- a permanent refusal); a retryable failure stays 'pending' with a later
-- next_attempt_at.
CREATE TABLE notification_deliveries (
  id                BIGSERIAL PRIMARY KEY,
  event_id          BIGINT NOT NULL REFERENCES notification_events(id) ON DELETE CASCADE,
  channel_id        BIGINT NOT NULL REFERENCES notification_channels(id) ON DELETE CASCADE,
  org_id            BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  status            TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'sending', 'delivered', 'failed')),
  attempts          INT NOT NULL DEFAULT 0,
  next_attempt_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  lease_until       TIMESTAMPTZ,
  last_error        TEXT,
  last_http_status  INT,
  delivered_at      TIMESTAMPTZ,
  created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (event_id, channel_id)
);
CREATE INDEX notification_deliveries_due_idx ON notification_deliveries (next_attempt_at)
  WHERE status IN ('pending', 'sending');
CREATE INDEX notification_deliveries_org_idx ON notification_deliveries (org_id, id DESC);

CREATE TABLE notification_delivery_attempts (
  id            BIGSERIAL PRIMARY KEY,
  delivery_id   BIGINT NOT NULL REFERENCES notification_deliveries(id) ON DELETE CASCADE,
  attempt_no    INT NOT NULL,
  started_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  finished_at   TIMESTAMPTZ,
  outcome       TEXT NOT NULL CHECK (outcome IN ('delivered', 'retry', 'failed')),
  http_status   INT,
  error         TEXT,
  UNIQUE (delivery_id, attempt_no)
);

-- ---------------------------------------------------------------------------
-- Event capture
-- ---------------------------------------------------------------------------

-- Records an event once per identity. Never raises: a notification problem
-- must not roll back the state change that produced it.
CREATE OR REPLACE FUNCTION notify_record_event(
  p_org_id BIGINT, p_event_type TEXT, p_subject_kind TEXT, p_subject_id BIGINT,
  p_dedupe_key TEXT, p_facts JSONB
) RETURNS void AS $$
BEGIN
  INSERT INTO notification_events (event_id, org_id, event_type, subject_kind, subject_id, dedupe_key, facts)
  VALUES (md5(p_org_id::text || '/' || p_dedupe_key)::uuid, p_org_id, p_event_type,
          p_subject_kind, p_subject_id, p_dedupe_key, COALESCE(p_facts, '{}'::jsonb))
  ON CONFLICT (dedupe_key) DO NOTHING;
EXCEPTION WHEN OTHERS THEN
  RAISE WARNING 'notification event % not recorded: %', p_dedupe_key, SQLERRM;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION notify_json_count(v JSONB) RETURNS BIGINT AS $$
  SELECT CASE WHEN jsonb_typeof(v) = 'number' THEN (v #>> '{}')::numeric::bigint ELSE 0 END;
$$ LANGUAGE sql IMMUTABLE;

CREATE OR REPLACE FUNCTION notify_job_event() RETURNS trigger AS $$
DECLARE
  v_unresolved BIGINT;
  v_facts JSONB;
  v_template TEXT;
  v_template_key TEXT;
  v_filename TEXT;
BEGIN
  BEGIN
    IF TG_OP = 'UPDATE' AND OLD.status IS NOT DISTINCT FROM NEW.status THEN
      RETURN NEW;
    END IF;
    IF NEW.status NOT IN ('succeeded', 'failed', 'cancelled') THEN
      RETURN NEW;
    END IF;
    v_unresolved := notify_json_count(NEW.totals_json->'unresolved');
    IF NEW.status <> 'failed' AND v_unresolved = 0 THEN
      RETURN NEW;
    END IF;
    SELECT name, template_key INTO v_template, v_template_key
      FROM rule_templates WHERE id = NEW.rule_template_id;
    v_filename := COALESCE(NULLIF(NEW.source_ref->>'filename', ''),
                           NULLIF(regexp_replace(COALESCE(NEW.source_ref->>'key', ''), '^.*/', ''), ''));
    v_facts := jsonb_build_object(
      'status', NEW.status::text,
      'processed', notify_json_count(NEW.totals_json->'processed'),
      'failed', notify_json_count(NEW.totals_json->'failed'),
      'unresolved', v_unresolved,
      'total', notify_json_count(NEW.totals_json->'total'),
      'execution_error', NEW.last_error IS NOT NULL,
      'template', v_template,
      'template_key', v_template_key,
      'template_version', NEW.rule_template_version,
      'source_filename', v_filename,
      'batch_id', NEW.batch_id,
      'schedule_id', NEW.schedule_id);
    IF NEW.status = 'failed' THEN
      PERFORM notify_record_event(NEW.org_id, 'job.failed', 'job', NEW.id,
        'job.failed:' || NEW.id || ':r' || NEW.outcome_revision, v_facts);
    END IF;
    IF v_unresolved > 0 THEN
      PERFORM notify_record_event(NEW.org_id, 'job.unresolved', 'job', NEW.id,
        'job.unresolved:' || NEW.id || ':r' || NEW.outcome_revision, v_facts);
    END IF;
  EXCEPTION WHEN OTHERS THEN
    RAISE WARNING 'job % notification capture failed: %', NEW.id, SQLERRM;
  END;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER jobs_notify_outcome
  AFTER INSERT OR UPDATE OF status ON jobs
  FOR EACH ROW EXECUTE FUNCTION notify_job_event();

CREATE OR REPLACE FUNCTION notify_batch_event() RETURNS trigger AS $$
DECLARE
  v_stages JSONB;
BEGIN
  BEGIN
    IF TG_OP = 'UPDATE' AND OLD.status IS NOT DISTINCT FROM NEW.status THEN
      RETURN NEW;
    END IF;
    IF NEW.status NOT IN ('failed', 'partial', 'quarantined') THEN
      RETURN NEW;
    END IF;
    SELECT jsonb_build_object(
             'stages', count(*),
             'stages_succeeded', count(*) FILTER (WHERE status = 'succeeded'),
             'stages_failed', count(*) FILTER (WHERE status IN ('failed', 'partial', 'quarantined')))
      INTO v_stages FROM batch_stages WHERE batch_id = NEW.id;
    PERFORM notify_record_event(NEW.org_id, 'batch.failed', 'batch', NEW.id,
      'batch.failed:' || NEW.id || ':' || NEW.status::text || ':' ||
        COALESCE(floor(extract(epoch FROM NEW.finished_at))::bigint::text, '0'),
      jsonb_build_object(
        'status', NEW.status::text,
        'batch_key', NEW.batch_key,
        'source_filename', COALESCE(NULLIF(NEW.source_ref->>'filename', ''),
                             NULLIF(regexp_replace(COALESCE(NEW.source_ref->>'key', ''), '^.*/', ''), '')),
        'schedule_id', NEW.schedule_id) || COALESCE(v_stages, '{}'::jsonb));
  EXCEPTION WHEN OTHERS THEN
    RAISE WARNING 'batch % notification capture failed: %', NEW.id, SQLERRM;
  END;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER batches_notify_outcome
  AFTER INSERT OR UPDATE OF status ON batches
  FOR EACH ROW EXECUTE FUNCTION notify_batch_event();

CREATE OR REPLACE FUNCTION notify_plan_run_event() RETURNS trigger AS $$
DECLARE
  v_facts JSONB;
BEGIN
  BEGIN
    SELECT jsonb_build_object(
             'status', NEW.status,
             'plan', p.name,
             'plan_key', p.plan_key,
             'plan_id', NEW.plan_id,
             'step_key', NEW.step_key,
             'source_filename', NEW.filename,
             'job_id', NEW.job_id)
      INTO v_facts FROM plans p WHERE p.id = NEW.plan_id;
    IF NEW.status = 'failed' AND (TG_OP = 'INSERT' OR OLD.status IS DISTINCT FROM 'failed') THEN
      PERFORM notify_record_event(NEW.org_id, 'plan_run.failed', 'plan_run', NEW.id,
        'plan_run.failed:' || NEW.id, v_facts);
    END IF;
    -- One blocked notification per run: a run that flaps between blocked
    -- and waiting does not page again.
    IF NEW.blocked AND NEW.status = 'waiting' AND (TG_OP = 'INSERT' OR NOT OLD.blocked) THEN
      PERFORM notify_record_event(NEW.org_id, 'plan_run.blocked', 'plan_run', NEW.id,
        'plan_run.blocked:' || NEW.id, v_facts);
    END IF;
  EXCEPTION WHEN OTHERS THEN
    RAISE WARNING 'plan run % notification capture failed: %', NEW.id, SQLERRM;
  END;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER plan_runs_notify_outcome
  AFTER INSERT OR UPDATE OF status, blocked ON plan_runs
  FOR EACH ROW EXECUTE FUNCTION notify_plan_run_event();
