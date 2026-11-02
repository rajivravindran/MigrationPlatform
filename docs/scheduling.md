# Scheduling recurring jobs

Schedules are backed by **Temporal Schedules**. The Rust API mirrors the
relevant config into Postgres (`schedules` + `schedule_runs`) so the UI can
list/filter them with the rest of the platform data, and audit changes.

## Model

`schedules` row:

| Column                   | Example                                   |
| ------------------------ | ----------------------------------------- |
| `id`                     | 42                                        |
| `name`                   | "Nightly Salesforce sync"                |
| `rule_template_id`       | 7 (must be published)                     |
| `connector_id`           | 3                                         |
| `spec_json`              | `{ "cron":"0 2 * * *" }`                 |
| `timezone`               | `"America/Los_Angeles"` (IANA)            |
| `overlap_policy`         | one of `skip`/`buffer_one`/`buffer_all`/`cancel_other`/`allow_all` |
| `catchup_window_seconds` | 3600                                      |
| `enabled`                | true                                      |
| `priority`               | `P0`, `P1`, `P2` or `null` (BL-007; see below) |

Each scheduled firing creates a `schedule_runs` row and, if overlap policy
allows, a new `jobs` row with `schedule_id` set.

## Cron spec

Use POSIX 5-field cron (`m h dom mon dow`). Seconds and lists are
supported via the standard Temporal cron parser. Examples:

| Expression        | Meaning                          |
| ----------------- | -------------------------------- |
| `*/5 * * * *`     | every 5 minutes                  |
| `0 2 * * *`       | 02:00 every day                  |
| `0 9 * * MON-FRI` | 09:00 weekdays                   |
| `0 0 1 * *`       | midnight on the 1st of each month|

The UI's **Next 5 fires** preview uses a client-side parser; the server
returns `next_run_at` from Temporal which is the authoritative source.

## Timezones

`timezone` uses IANA names (`America/Los_Angeles`, `Europe/Paris`, `Asia/Tokyo`,
`UTC`). DST is handled correctly by Temporal; use explicit `Etc/UTC` if you
don't want DST shifts.

## Overlap policies

| Policy         | Behaviour                                                                  |
| -------------- | -------------------------------------------------------------------------- |
| `skip`         | If a run is still active, drop the next fire. (Default.)                  |
| `buffer_one`   | Queue at most one additional run.                                          |
| `buffer_all`   | Queue every fire; run them serially.                                       |
| `cancel_other` | Cancel the in-progress run and start the new one.                          |
| `allow_all`    | Start runs in parallel.                                                    |

Use `skip` for long-running migrations to avoid pile-ups; `cancel_other` for
"latest data wins" destinations.

## Catch-up

`catchup_window_seconds` controls how far back Temporal will backfill missed
fires after an outage. Default 3600 (1h). Set to 0 to disable catch-up.

## Incremental mode

When a schedule runs repeatedly against the same source, persistent state
avoids reprocessing. The orchestrator stores a **cursor** per
(schedule, connector):

- Salesforce: last `SystemModstamp` (or template-specified field).
- Watched prefix / SFTP: map of `{ key: etag }` per schedule under
  `connectors.config_json.cursor.bySchedule.<scheduleId>.seen`, advanced by
  `WatchPrefixWorkflow` after successfully starting each object job. The older
  connector-wide `cursor.seen` is still honoured as seen for every schedule
  (see ADR 0005).
- Custom HTTP: last pagination cursor value.

Watched-prefix schedules fire **`WatchPrefixWorkflow`** (not `MigrationWorkflow`
directly). That workflow lists the bucket/prefix, diffs against the cursor, and
starts one child `MigrationWorkflow` per new plain file (CSV/JSON/XML), or one
child `BatchWorkflow` per archive (`.tar.gz` / `.tgz` / `.zip` with in-archive
`manifest.json`).

The cursor is stored in `connectors.config_json.cursor` and updated via the
`AdvanceConnectorCursor` activity. Clear `cursor.bySchedule.<scheduleId>` to
reprocess for one schedule, or the whole `cursor` to reprocess for all; the
jobs already created keep their identity, so a cleared cursor restarts only
objects whose execution was never recorded for that schedule.

Each discovered object becomes one job per schedule: the child workflow id
hashes organization, schedule, bucket, key and ETag, so two schedules that
route the same file to different templates or destinations both run, while a
redelivered or caught-up fire of the same schedule reuses the existing job.
A template version change within a schedule does not reprocess objects that
schedule has already seen.

## Intake priority and the admission queue (BL-007)

### Bands

Each job and package has a priority band, **P0**, **P1** (default) or
**P2**, decided once when it is recorded and never changed afterwards (a
database trigger refuses updates). For watched files the band comes from,
in order: the schedule's `priority`, the connector's `priority`, the
connector's `priority_rules`, the object's metadata or tags, the default
(details in [connectors](connectors.md#intake-priority-bl-007)). A stage
job takes its package's band; a plan run's job takes its schedule's band,
else P1. A job started through `POST /jobs` takes the request's `priority`,
else P1. **Run again** takes the request's `priority`, else the original
job's band, and records that as the new job's own choice.

Setting or clearing a schedule's `priority` (`PUT /schedules/{id}`) affects
files picked up from then on; jobs already recorded keep their band.

### Admission

The orchestrator caps how many jobs run at once across the installation
with `ADMISSION_MAX_RUNNING` (see [operations](operations.md#intake-admission-queue-bl-007)).
`0`, the default, means no cap: every job starts at once and nothing
queues. With a cap, a new job's `MigrationWorkflow` asks the gate
(`AdmitJob`) before it loads its template. If no slot is free the job is
**queued** (`queue_state = queued`) and asks again every
`ADMISSION_POLL_INTERVAL`; once it is given a slot it is **admitted** and
runs as before.

The exact rule, applied on every gate call under one lock:

1. **Capacity.** Slots in use = jobs admitted by the gate that are
   `pending`, `running` or `paused`, plus jobs that started without the gate
   (before the upgrade) that are `running` or `paused`. While slots in use <
   `ADMISSION_MAX_RUNNING`, the gate starts one queued job at a time.
2. **Head.** The head of the queue is the oldest job (earliest `queued_at`,
   then lowest id) of the highest band that has any queued job.
3. **Bypass count.** Starting the head while a lower band also has queued
   jobs counts one *bypass*. Starting the head when no lower band is waiting
   resets the count to 0. The count is kept in `admission_state`, so it
   holds across gate calls, workers and restarts.
4. **Fair share.** When `ADMISSION_FAIR_SHARE_EVERY` = N > 0 and the count
   has reached N, the next start goes instead to the job that has waited
   longest among all bands below the head's band (earliest `queued_at`, then
   lowest id), whatever its band, and the count resets to 0. If no
   lower-band job is waiting any more, the head starts and the count resets.
   N = 0 is strict priority.

So while lower-band work waits, at least one of every N+1 consecutive starts
goes to it, oldest first: the k-th oldest waiting lower-band job starts
within k×(N+1) starts, however much higher-band work keeps arriving. P2 is
never starved. The rule governs which waiting job starts next, not how fast
a running job sends rows (that is the destination quota, P5).

What the gate does not do:

- It never preempts. A running or paused job keeps its slot until it
  finishes; a paused job still counts.
- It does not reorder work inside a job, retries of an existing job's rows
  (`retry-failed`, single-row retry), or a package's own unpacking; a
  package's stage jobs queue individually at the package's band.
- It is installation-wide, not per organization: one organization's P0
  work starts before another's P1. Positions shown to an organization count
  every organization's queued jobs, since they share the slots.

`queue_position` (API, Jobs page) is the job's place in queue order (band,
then arrival). It is exact for the next start except when the fair-share
exception is due, when a lower-band job goes first.

### Relation to SLA targets (BL-008)

Bands only order intake; they are not SLA classes. The completion target
stays per template (`/sla-targets`, BL-008), and its clock starts when the
job is created, so time spent queued counts against it and can make a
low-band job miss its target. A queued job has no ETA yet (no rows have
moved), so BL-008 judges it by elapsed time alone: at risk once the
configured share of the target has passed, breached after the deadline,
and `job.sla_at_risk` is raised as for any other job. A queued job is not
reported as stalled.

## Controls

UI buttons and their API equivalents:

| UI                | API                                        | Notes                               |
| ----------------- | ------------------------------------------ | ----------------------------------- |
| Pause             | `POST /schedules/{id}/pause`               | Temporal `pauseSchedule`.           |
| Resume            | `POST /schedules/{id}/resume`              | Temporal `unpauseSchedule`.         |
| Trigger now       | `POST /schedules/{id}/trigger`             | Immediate ad-hoc run; respects overlap. |
| Run history       | `GET /schedules/{id}/runs`                 | Latest 50 `schedule_runs` rows.     |

## Admin CLI

`migration-admin` has no schedule commands: use the API calls above (or
the UI). The one schedule-related subcommand is
`migration-admin merge-cursors [--connector <id>]`, which folds
per-schedule discovery cursors into the connector-wide cursor before an
orchestrator rollback (ADR 0005).
