-- BL-007: intake priority bands and the admission queue.
--
-- Every job and package carries a priority band (0 = P0, 1 = P1, 2 = P2;
-- P1 is the default), where it came from and why, decided once at
-- admission and immutable afterwards. A re-run makes its own choice.
--
-- When the orchestrator caps how many jobs may run at once
-- (ADMISSION_MAX_RUNNING), a job that cannot start waits in the queue:
-- queue_state 'queued' with queued_at, then 'admitted' with admitted_at.
-- NULL queue_state means the job never went through the gate (started
-- before this migration, or a kind of run the gate does not cover).

ALTER TABLE jobs
  ADD COLUMN priority        SMALLINT NOT NULL DEFAULT 1 CHECK (priority BETWEEN 0 AND 2),
  ADD COLUMN priority_source TEXT,
  ADD COLUMN priority_reason TEXT,
  ADD COLUMN queue_state     TEXT CHECK (queue_state IN ('queued', 'admitted')),
  ADD COLUMN queued_at       TIMESTAMPTZ,
  ADD COLUMN admitted_at     TIMESTAMPTZ;

ALTER TABLE batches
  ADD COLUMN priority        SMALLINT NOT NULL DEFAULT 1 CHECK (priority BETWEEN 0 AND 2),
  ADD COLUMN priority_source TEXT,
  ADD COLUMN priority_reason TEXT;

-- An explicit per-schedule band; NULL leaves the decision to the connector,
-- the filename rules, the object's metadata and finally the default.
ALTER TABLE schedules
  ADD COLUMN priority SMALLINT CHECK (priority BETWEEN 0 AND 2);

-- The queue in start order: band first, then first come first served.
CREATE INDEX jobs_admission_queue_idx ON jobs (priority, queued_at, id) WHERE queue_state = 'queued';
CREATE INDEX jobs_admitted_running_idx ON jobs (status) WHERE queue_state = 'admitted';

-- One row: the fair-share counter the scheduler keeps between starts, and
-- the orchestrator's current settings so the API can show the capacity
-- the queue is waiting for.
CREATE TABLE admission_state (
  id               SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
  bypass_starts    INTEGER NOT NULL DEFAULT 0,
  max_running      INTEGER NOT NULL DEFAULT 0,
  fair_share_every INTEGER NOT NULL DEFAULT 0,
  updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);
INSERT INTO admission_state (id) VALUES (1);

-- The priority a job or package was admitted with never changes.
CREATE FUNCTION priority_is_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.priority IS DISTINCT FROM OLD.priority
     OR NEW.priority_source IS DISTINCT FROM OLD.priority_source
     OR NEW.priority_reason IS DISTINCT FROM OLD.priority_reason THEN
    RAISE EXCEPTION 'priority of % % is immutable once admitted', TG_TABLE_NAME, OLD.id
      USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER jobs_priority_immutable
  BEFORE UPDATE ON jobs FOR EACH ROW EXECUTE FUNCTION priority_is_immutable();
CREATE TRIGGER batches_priority_immutable
  BEFORE UPDATE ON batches FOR EACH ROW EXECUTE FUNCTION priority_is_immutable();
