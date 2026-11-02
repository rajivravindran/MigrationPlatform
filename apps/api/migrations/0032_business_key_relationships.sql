-- no-transaction
-- R10 (ADR 0009): persistent business-key relationships across records,
-- stages and jobs.
--
-- 1. A row whose parent record is absent, failed, unresolved or itself
--    blocked is "blocked": nothing is sent for it, the reason names the
--    parent, and it is retried once the parent resolves (end-of-job sweep,
--    retry-all, or a single-row retry). Enum values are added outside a
--    transaction; nothing in this file casts to the new value.
ALTER TYPE row_status ADD VALUE IF NOT EXISTS 'blocked';

-- 2. The business-key map: (organization, campaign, entity, source business
--    key) -> the confirmed destination id and receipt. The confirmed state is
--    written by the operation ledger in the same transaction as the identity
--    step's receipt, never from an unconfirmed outcome. While no confirmed
--    mapping exists the row holds the latest claim on the key and its
--    reason, so a child row can say why its parent is not available:
--    pending (the identity step is being sent; taken in the ledger
--    transaction that opens the attempt, so two rows cannot both create the
--    record), failed, unresolved or blocked. A claim never overwrites a
--    confirmed mapping, and never takes over another row's live pending
--    claim.
--    Lookups read only this organization's and campaign's rows; the
--    environment is the installation's (ADR 0007) and recorded for evidence.
CREATE TABLE business_keys (
  org_id          BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  campaign_id     BIGINT NOT NULL,
  entity          TEXT   NOT NULL,
  business_key    TEXT   NOT NULL,
  state           TEXT   NOT NULL CHECK (state IN ('pending', 'confirmed', 'failed', 'unresolved', 'blocked')),
  destination_id  TEXT,
  receipt_status  INT,
  receipt_json    JSONB,
  reason          TEXT,
  job_id          BIGINT NOT NULL,
  row_index       BIGINT NOT NULL,
  step_name       TEXT,
  attempt_id      TEXT,
  environment     TEXT,
  confirmed_at    TIMESTAMPTZ,
  updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (org_id, campaign_id, entity, business_key),
  FOREIGN KEY (campaign_id, org_id) REFERENCES campaigns(id, org_id) ON DELETE CASCADE,
  CONSTRAINT business_keys_confirmed_has_id CHECK (state <> 'confirmed' OR destination_id IS NOT NULL)
);
CREATE INDEX business_keys_job_idx ON business_keys (job_id, row_index);
CREATE INDEX business_keys_entity_idx ON business_keys (org_id, campaign_id, entity, updated_at DESC);

-- 3. The parent links a row resolved (entity, key, destination id used), so
--    reconciliation can compare them with the mapping's current state.
ALTER TABLE job_rows ADD COLUMN IF NOT EXISTS links_json JSONB;

-- 4. Reconciliation may rest a verdict on the relationship check.
ALTER TABLE reconciliation_rows DROP CONSTRAINT IF EXISTS reconciliation_rows_basis_check;
ALTER TABLE reconciliation_rows
  ADD CONSTRAINT reconciliation_rows_basis_check
  CHECK (basis IN ('receipt', 'readback', 'outcome', 'relationship'));

-- 5. Live totals (0027) count blocked rows under their own key.
CREATE OR REPLACE FUNCTION bump_job_outcome_revision() RETURNS trigger AS $$
DECLARE
  d_processed  BIGINT := 0;
  d_failed     BIGINT := 0;
  d_unresolved BIGINT := 0;
  d_blocked    BIGINT := 0;
  d_total      BIGINT := 0;
BEGIN
  IF TG_OP = 'INSERT' THEN
    d_total := 1;
  ELSIF NEW.status IS NOT DISTINCT FROM OLD.status THEN
    UPDATE jobs SET outcome_revision = outcome_revision + 1 WHERE id = NEW.job_id;
    RETURN NEW;
  ELSE
    CASE OLD.status::text
      WHEN 'succeeded' THEN d_processed := -1;
      WHEN 'failed' THEN d_failed := -1;
      WHEN 'unresolved' THEN d_unresolved := -1;
      WHEN 'blocked' THEN d_blocked := -1;
      ELSE NULL;
    END CASE;
  END IF;
  CASE NEW.status::text
    WHEN 'succeeded' THEN d_processed := d_processed + 1;
    WHEN 'failed' THEN d_failed := d_failed + 1;
    WHEN 'unresolved' THEN d_unresolved := d_unresolved + 1;
    WHEN 'blocked' THEN d_blocked := d_blocked + 1;
    ELSE NULL;
  END CASE;
  UPDATE jobs SET
    outcome_revision = outcome_revision + 1,
    totals_json = totals_json || jsonb_build_object(
      'processed',  GREATEST(notify_json_count(totals_json->'processed') + d_processed, 0),
      'failed',     GREATEST(notify_json_count(totals_json->'failed') + d_failed, 0),
      'unresolved', GREATEST(notify_json_count(totals_json->'unresolved') + d_unresolved, 0),
      'blocked',    GREATEST(notify_json_count(totals_json->'blocked') + d_blocked, 0),
      'total',      GREATEST(notify_json_count(totals_json->'total') + d_total, 0))
  WHERE id = NEW.job_id;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
