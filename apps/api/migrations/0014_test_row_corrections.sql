-- UX-04 / BL-004: edit a failed row's source values in a test execution and
-- retry just that row.

-- A test execution is declared when the job is submitted and never changes.
-- Only test executions accept source corrections; the API enforces this.
ALTER TABLE jobs
  ADD COLUMN execution_mode TEXT NOT NULL DEFAULT 'standard'
    CHECK (execution_mode IN ('standard', 'test'));

-- Which input revision the row's row_json and outcome were produced from.
-- NULL is the record as read (revision 0).
ALTER TABLE job_rows ADD COLUMN input_revision INT;
ALTER TABLE job_row_steps ADD COLUMN input_revision INT;

-- Input revisions of one row. Revision 0 is the record as read, captured
-- before the first correction overwrites anything; each correction is a new
-- revision. Rows are never updated or deleted while the job exists.
CREATE TABLE job_row_input_revisions (
  job_id          BIGINT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  row_index       BIGINT NOT NULL,
  revision        INT    NOT NULL CHECK (revision >= 0),
  base_revision   INT,
  row_json        JSONB  NOT NULL,
  changed_fields  TEXT[] NOT NULL DEFAULT '{}',
  note            TEXT,
  created_by      BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (job_id, row_index, revision),
  CHECK ((revision = 0) = (base_revision IS NULL))
);

-- One row retry requested through a correction. `request_id` is the
-- client's idempotency key: a repeated submission returns this row instead
-- of dispatching again. `prior_evidence` keeps the row and step outcome the
-- retry is about to overwrite, so every earlier attempt stays inspectable.
CREATE TABLE job_row_retries (
  id                 BIGSERIAL PRIMARY KEY,
  job_id             BIGINT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  row_index          BIGINT NOT NULL,
  request_id         TEXT   NOT NULL,
  input_revision     INT    NOT NULL,
  mode               TEXT   NOT NULL CHECK (mode IN ('resume', 'restart')),
  recovery_decision  TEXT CHECK (recovery_decision IN ('not_applied')),
  reused_steps       TEXT[] NOT NULL DEFAULT '{}',
  prior_evidence     JSONB  NOT NULL,
  status             TEXT   NOT NULL DEFAULT 'queued'
    CHECK (status IN ('queued', 'not_started', 'succeeded', 'failed', 'unresolved')),
  last_error         TEXT,
  payload_json       JSONB,
  response_json      JSONB,
  requested_by       BIGINT REFERENCES users(id) ON DELETE SET NULL,
  requested_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
  finished_at        TIMESTAMPTZ,
  UNIQUE (job_id, row_index, request_id),
  FOREIGN KEY (job_id, row_index, input_revision)
    REFERENCES job_row_input_revisions (job_id, row_index, revision)
);
CREATE INDEX job_row_retries_row_idx ON job_row_retries (job_id, row_index, id);
