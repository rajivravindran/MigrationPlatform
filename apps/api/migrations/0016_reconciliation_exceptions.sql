-- P6 / R11 + R12 (ADR 0006): business reconciliation runs, per-row
-- reconciliation results and exception-queue state.
--
-- A reconciliation run compares the records a job admitted (job_rows) with
-- what the destination is observed to hold. It reads job_rows; it never
-- writes them, so it does not bump jobs.outcome_revision. Each run carries
-- the outcome revision it read; a run publishes itself as the job's current
-- reconciliation only while that revision is still current (the same fence
-- as F5 results exports).

CREATE TABLE reconciliation_runs (
  id                   BIGSERIAL PRIMARY KEY,
  org_id               BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  job_id               BIGINT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  -- Per-job sequence (1, 2, ...): the reconciliation revision.
  revision             BIGINT NOT NULL,
  -- jobs.outcome_revision when the run was requested.
  outcome_revision     BIGINT NOT NULL,
  -- receipt: classify from recorded destination receipts only.
  -- readback: additionally run the template's read-only verification call.
  mode                 TEXT NOT NULL CHECK (mode IN ('receipt', 'readback')),
  status               TEXT NOT NULL DEFAULT 'pending'
                         CHECK (status IN ('pending', 'running', 'completed', 'stale', 'failed')),
  verdict              TEXT CHECK (verdict IN ('clean', 'discrepancies')),
  counts_json          JSONB NOT NULL DEFAULT '{}'::jsonb,
  -- The template's reconciliation block and identity step used by this run.
  config_json          JSONB,
  error                TEXT,
  temporal_workflow_id TEXT,
  -- SHA-256 of the run's rows section (the CSV evidence), recorded by the
  -- first evidence generation after completion; later generations must
  -- reproduce it.
  evidence_sha256      TEXT,
  evidence_sealed_at   TIMESTAMPTZ,
  requested_by         TEXT,
  created_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
  started_at           TIMESTAMPTZ,
  finished_at          TIMESTAMPTZ,
  UNIQUE (job_id, revision)
);
CREATE INDEX reconciliation_runs_org_idx ON reconciliation_runs (org_id, created_at DESC);

-- The revision of the job's current (published) reconciliation run; 0 = none.
ALTER TABLE jobs ADD COLUMN reconciliation_revision BIGINT NOT NULL DEFAULT 0;

-- One row per (run, source row). Retries never add rows: a source row has
-- exactly one current disposition per run.
CREATE TABLE reconciliation_rows (
  job_id          BIGINT NOT NULL,
  run_id          BIGINT NOT NULL,
  row_index       BIGINT NOT NULL,
  row_status      TEXT   NOT NULL,
  verdict         TEXT   NOT NULL CHECK (verdict IN ('matched', 'missing', 'mismatched', 'unverifiable')),
  -- What the verdict rests on: the recorded receipt, a read-back of the
  -- destination, or the row's recorded outcome alone (no destination effect).
  basis           TEXT   NOT NULL CHECK (basis IN ('receipt', 'readback', 'outcome')),
  destination_id  TEXT,
  http_status     INT,
  reason          TEXT,
  detail_json     JSONB,
  checked_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (job_id, run_id, row_index)
) PARTITION BY HASH (job_id);

DO $$
DECLARE i INT;
BEGIN
  FOR i IN 0..31 LOOP
    EXECUTE format(
      'CREATE TABLE reconciliation_rows_p%s PARTITION OF reconciliation_rows FOR VALUES WITH (MODULUS 32, REMAINDER %s);',
      i, i
    );
  END LOOP;
END$$;

CREATE INDEX reconciliation_rows_verdict_idx ON reconciliation_rows (job_id, run_id, verdict);
CREATE INDEX reconciliation_rows_dest_idx ON reconciliation_rows (job_id, run_id, destination_id)
  WHERE destination_id IS NOT NULL;

-- Exception queue state for one source row. The exception itself is derived
-- (a failed/unresolved row, or a discrepancy in the job's current
-- reconciliation); this table holds what operators did about it. A
-- resolution applies to the evidence it was made against (kind and the
-- row's attempt count): a later retry or a different discrepancy reopens it.
CREATE TABLE row_exception_states (
  job_id             BIGINT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  row_index          BIGINT NOT NULL,
  org_id             BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  kind               TEXT   NOT NULL,
  row_attempts       INT    NOT NULL DEFAULT 0,
  state              TEXT   NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'resolved')),
  assignee_id        BIGINT REFERENCES users(id) ON DELETE SET NULL,
  assigned_by        TEXT,
  assigned_at        TIMESTAMPTZ,
  resolution_reason  TEXT,
  resolved_by        TEXT,
  resolved_at        TIMESTAMPTZ,
  -- Optimistic concurrency: every action increments it; a client that acted
  -- on an older version gets 409 instead of overwriting another operator.
  version            INT    NOT NULL DEFAULT 0,
  updated_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (job_id, row_index)
);
CREATE INDEX row_exception_states_org_idx ON row_exception_states (org_id, state);
CREATE INDEX row_exception_states_assignee_idx ON row_exception_states (org_id, assignee_id)
  WHERE assignee_id IS NOT NULL;
