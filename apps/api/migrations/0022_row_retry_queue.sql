-- WS2 (DEF-010): bulk "Retry" on the Exceptions page.
--
-- Retries of one job share one workflow id ({job workflow}-retry), so only
-- one runs per job at a time. When a bulk retry selects every failed row of
-- a job, one RetryFailedRowsWorkflow handles them. Otherwise the selected
-- rows are queued here and the API's retry drainer starts the same
-- single-row retry the job page uses (RetryRowWorkflow), one row per job at
-- a time, as each previous retry finishes.
--
-- A queued row is only sent while it is still failed with the attempt count
-- it had when it was queued; anything else (it was retried or corrected
-- meanwhile) skips it. Unresolved rows are never queued: whether their last
-- call was applied is unknown and needs an operator decision per row.
CREATE TABLE row_retry_queue (
  job_id        BIGINT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  row_index     BIGINT NOT NULL,
  org_id        BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  -- The bulk request that queued the row (also on its audit record).
  request_id    UUID NOT NULL,
  requested_by  TEXT NOT NULL,
  row_attempts  INT NOT NULL,
  status        TEXT NOT NULL DEFAULT 'queued'
                  CHECK (status IN ('queued', 'started', 'skipped', 'failed')),
  reason        TEXT,
  queued_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (job_id, row_index)
);
CREATE INDEX row_retry_queue_due_idx ON row_retry_queue (job_id, row_index) WHERE status = 'queued';
CREATE INDEX row_retry_queue_org_idx ON row_retry_queue (org_id, status);
