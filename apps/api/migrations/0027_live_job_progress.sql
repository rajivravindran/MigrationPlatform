-- DEF-008 / DEF-005 (WS5): live job progress.
--
-- 1. jobs.totals_json processed / failed / unresolved / total move as rows
--    settle. The job_rows trigger that already bumps jobs.outcome_revision on
--    every row-outcome write (0011) now also applies the row's status change
--    to the counts in the same UPDATE, so live counts cost no extra write and
--    are exact under concurrency (the jobs row lock orders the increments).
--    FinalizeJob, the API cancel path and per-batch publishing still write
--    full recounts, which agree with the increments.
-- 2. totals_json.expected mirrors jobs.expected_rows (0017) as soon as it is
--    known, and totals_json.expected / .execution survive writers that
--    replace totals_json with bare counts.
-- 3. A job that reaches (or is re-finalized in) a terminal status records a
--    final job_progress_samples row, so a job shorter than the sampling
--    interval still shows its rows in the hour they were committed.

CREATE OR REPLACE FUNCTION bump_job_outcome_revision() RETURNS trigger AS $$
DECLARE
  d_processed  BIGINT := 0;
  d_failed     BIGINT := 0;
  d_unresolved BIGINT := 0;
  d_total      BIGINT := 0;
BEGIN
  IF TG_OP = 'INSERT' THEN
    d_total := 1;
  ELSIF NEW.status IS NOT DISTINCT FROM OLD.status THEN
    UPDATE jobs SET outcome_revision = outcome_revision + 1 WHERE id = NEW.job_id;
    RETURN NEW;
  ELSE
    CASE OLD.status
      WHEN 'succeeded' THEN d_processed := -1;
      WHEN 'failed' THEN d_failed := -1;
      WHEN 'unresolved' THEN d_unresolved := -1;
      ELSE NULL;
    END CASE;
  END IF;
  CASE NEW.status
    WHEN 'succeeded' THEN d_processed := d_processed + 1;
    WHEN 'failed' THEN d_failed := d_failed + 1;
    WHEN 'unresolved' THEN d_unresolved := d_unresolved + 1;
    ELSE NULL;
  END CASE;
  UPDATE jobs SET
    outcome_revision = outcome_revision + 1,
    totals_json = totals_json || jsonb_build_object(
      'processed',  GREATEST(notify_json_count(totals_json->'processed') + d_processed, 0),
      'failed',     GREATEST(notify_json_count(totals_json->'failed') + d_failed, 0),
      'unresolved', GREATEST(notify_json_count(totals_json->'unresolved') + d_unresolved, 0),
      'total',      GREATEST(notify_json_count(totals_json->'total') + d_total, 0))
  WHERE id = NEW.job_id;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Keep the progress facts that are not row counts when a writer replaces
-- totals_json, and mirror the expected row count.
CREATE OR REPLACE FUNCTION jobs_keep_progress_facts() RETURNS trigger AS $$
BEGIN
  IF OLD.totals_json ? 'execution' AND NOT (NEW.totals_json ? 'execution') THEN
    NEW.totals_json := NEW.totals_json || jsonb_build_object('execution', OLD.totals_json->'execution');
  END IF;
  IF NEW.expected_rows IS NOT NULL THEN
    IF NEW.totals_json->'expected' IS DISTINCT FROM to_jsonb(NEW.expected_rows) THEN
      NEW.totals_json := NEW.totals_json || jsonb_build_object('expected', NEW.expected_rows);
    END IF;
  ELSIF OLD.totals_json ? 'expected' AND NOT (NEW.totals_json ? 'expected') THEN
    NEW.totals_json := NEW.totals_json || jsonb_build_object('expected', OLD.totals_json->'expected');
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER jobs_keep_progress_facts
  BEFORE UPDATE OF totals_json, expected_rows ON jobs
  FOR EACH ROW EXECUTE FUNCTION jobs_keep_progress_facts();

-- Final progress sample. Errors are swallowed: a sample must never block a
-- job's terminal transition.
CREATE OR REPLACE FUNCTION jobs_final_progress_sample() RETURNS trigger AS $$
DECLARE
  v_committed BIGINT;
BEGIN
  BEGIN
    IF NEW.status NOT IN ('succeeded', 'failed', 'cancelled') THEN
      RETURN NEW;
    END IF;
    IF OLD.status IS NOT DISTINCT FROM NEW.status AND OLD.finished_at IS NOT DISTINCT FROM NEW.finished_at THEN
      RETURN NEW;
    END IF;
    v_committed := notify_json_count(NEW.totals_json->'processed');
    INSERT INTO job_progress_samples (job_id, sampled_at, committed_rows, settled_rows)
    VALUES (NEW.id, COALESCE(NEW.finished_at, now()), v_committed,
            v_committed + notify_json_count(NEW.totals_json->'failed')
                        + notify_json_count(NEW.totals_json->'unresolved'))
    ON CONFLICT (job_id, sampled_at) DO UPDATE
      SET committed_rows = EXCLUDED.committed_rows, settled_rows = EXCLUDED.settled_rows;
  EXCEPTION WHEN OTHERS THEN
    RAISE WARNING 'final progress sample for job % not recorded: %', NEW.id, SQLERRM;
  END;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER jobs_final_progress_sample
  AFTER UPDATE OF status, finished_at ON jobs
  FOR EACH ROW EXECUTE FUNCTION jobs_final_progress_sample();

-- Backfill: exact counts for jobs still in flight (later increments apply on
-- top), expected for every job that knows it, and a final sample for jobs
-- that finished inside the sample retention window without one.
UPDATE jobs j SET totals_json = j.totals_json || c.counts
FROM (
  SELECT r.job_id, jsonb_build_object(
           'processed',  count(*) FILTER (WHERE r.status = 'succeeded'::row_status),
           'failed',     count(*) FILTER (WHERE r.status = 'failed'::row_status),
           'unresolved', count(*) FILTER (WHERE r.status = 'unresolved'::row_status),
           'total',      count(*)) AS counts
  FROM job_rows r
  WHERE r.job_id IN (SELECT id FROM jobs WHERE status IN ('pending', 'running', 'paused'))
  GROUP BY r.job_id
) c
WHERE j.id = c.job_id;

UPDATE jobs SET totals_json = totals_json || jsonb_build_object('expected', expected_rows)
WHERE expected_rows IS NOT NULL AND totals_json->'expected' IS DISTINCT FROM to_jsonb(expected_rows);

INSERT INTO job_progress_samples (job_id, sampled_at, committed_rows, settled_rows)
SELECT j.id, j.finished_at, notify_json_count(j.totals_json->'processed'),
       notify_json_count(j.totals_json->'processed') + notify_json_count(j.totals_json->'failed')
         + notify_json_count(j.totals_json->'unresolved')
FROM jobs j
WHERE j.status IN ('succeeded', 'failed', 'cancelled')
  AND j.finished_at IS NOT NULL
  AND j.finished_at > now() - interval '7 days'
  AND NOT EXISTS (SELECT 1 FROM job_progress_samples s WHERE s.job_id = j.id AND s.sampled_at >= j.finished_at)
ON CONFLICT (job_id, sampled_at) DO NOTHING;
