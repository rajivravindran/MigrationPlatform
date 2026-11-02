//! Throughput, ETA and SLA state for jobs (BL-008).
//!
//! Throughput is committed useful rows per second (rows whose destination
//! write succeeded) measured as the slope of periodic progress samples over a
//! sliding window. It is not API attempts and not rows read. The ETA uses the
//! rate at which rows reach any outcome, and is only offered when the total
//! row count (the denominator) is known and the rate has been sustained over
//! the window; otherwise it is `uncertain` or `unavailable` with the reason.
//!
//! The sampler (`sample_tick`) runs in the API's background worker; see
//! `notifications::worker`.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::PgPool;

/// Sliding window over which throughput is measured.
pub const WINDOW_SECS: i64 = 300;
/// Minimum measured span before a rate is reported.
pub const MIN_SPAN_SECS: i64 = 60;
/// Minimum samples in the window before a rate is reported.
pub const MIN_SAMPLES: usize = 3;
/// Fewer rows than this reaching an outcome in the window is too small a
/// sample to project from.
pub const MIN_SETTLED_ROWS: i64 = 20;
/// When the first and second half of the window differ by more than this
/// factor the rate is not sustained.
pub const UNSTEADY_RATIO: f64 = 3.0;
/// Before an SLA deadline with no reliable ETA, a job is reported at risk once
/// this share of the target has elapsed.
pub const SLA_AT_RISK_SHARE: f64 = 0.8;
/// Advisory lock key held while one API replica samples progress.
const SAMPLER_LOCK_KEY: i64 = 0x4d50_5037_5341_4d50; // "MPP7SAMP"
/// Samples older than this are deleted.
const SAMPLE_RETENTION_DAYS: i64 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub at: DateTime<Utc>,
    pub committed: i64,
    pub settled: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Throughput {
    /// `measured`, `measuring` (not enough samples yet), `stale` (sampler
    /// behind) or `not_running`.
    pub status: &'static str,
    pub window_seconds: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_seconds: Option<i64>,
    /// Rows the destination accepted per second.
    pub committed_rows_per_sec: Option<f64>,
    /// Rows reaching any outcome (succeeded, failed, unresolved) per second.
    pub settled_rows_per_sec: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Eta {
    /// `available`, `uncertain` (some conditions hold, not all) or
    /// `unavailable`. `seconds` is only set when `available`.
    pub status: &'static str,
    pub seconds: Option<i64>,
    pub completes_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub expected_rows: Option<i64>,
    pub expected_rows_basis: Option<String>,
    pub remaining_rows: Option<i64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Sla {
    pub target_seconds: i64,
    pub deadline: DateTime<Utc>,
    /// `on_track`, `unknown` (no reliable ETA yet), `at_risk`, `breached`,
    /// `met` or `missed`.
    pub state: &'static str,
    pub reason: String,
}

pub struct ProgressInput<'a> {
    pub status: &'a str,
    pub expected_rows: Option<i64>,
    pub expected_rows_basis: Option<&'a str>,
    /// Ascending by time; may extend before the window.
    pub samples: &'a [Sample],
    pub now: DateTime<Utc>,
    /// A newest sample older than this means the sampler is behind.
    pub stale_after_secs: i64,
}

fn secs_between(a: DateTime<Utc>, b: DateTime<Utc>) -> f64 {
    (b - a).num_milliseconds() as f64 / 1000.0
}

fn round_rate(r: f64) -> f64 {
    (r * 100.0).round() / 100.0
}

fn not_running_reason(status: &str) -> &'static str {
    match status {
        "pending" => "the job has not started",
        "paused" => "the job is paused",
        "succeeded" | "failed" | "cancelled" => "the job has finished",
        _ => "the job is not running",
    }
}

/// Throughput and ETA for one job from its progress samples.
pub fn evaluate(input: &ProgressInput<'_>) -> (Throughput, Eta) {
    let mut eta = Eta {
        status: "unavailable",
        seconds: None,
        completes_at: None,
        reason: None,
        expected_rows: input.expected_rows,
        expected_rows_basis: input.expected_rows_basis.map(str::to_string),
        remaining_rows: None,
    };
    let mut tp = Throughput {
        status: "not_running",
        window_seconds: WINDOW_SECS,
        measured_seconds: None,
        committed_rows_per_sec: None,
        settled_rows_per_sec: None,
        reason: None,
    };
    let unavailable = |mut eta: Eta, reason: String| {
        eta.status = "unavailable";
        eta.reason = Some(reason);
        eta
    };

    if input.status != "running" {
        let why = not_running_reason(input.status);
        tp.reason = Some(why.to_string());
        return (tp, unavailable(eta, why.to_string()));
    }
    let Some(latest) = input.samples.last().copied() else {
        tp.status = "measuring";
        tp.reason = Some("no progress samples yet".into());
        return (
            tp,
            unavailable(eta, "throughput has not been measured yet".into()),
        );
    };
    if let Some(expected) = input.expected_rows {
        eta.remaining_rows = Some((expected - latest.settled).max(0));
    }
    let age = secs_between(latest.at, input.now);
    if age > input.stale_after_secs as f64 {
        tp.status = "stale";
        tp.reason = Some(format!(
            "the newest progress sample is {} s old; the progress sampler is behind or stopped",
            age.round() as i64
        ));
        return (tp, unavailable(eta, "progress samples are stale".into()));
    }
    let window_start = latest.at - Duration::seconds(WINDOW_SECS);
    let window: Vec<Sample> = input
        .samples
        .iter()
        .copied()
        .filter(|s| s.at >= window_start)
        .collect();
    let first = window[0];
    let span = secs_between(first.at, latest.at);
    if window.len() < MIN_SAMPLES || span < MIN_SPAN_SECS as f64 {
        tp.status = "measuring";
        tp.measured_seconds = Some(span.round() as i64);
        tp.reason = Some(format!(
            "measuring: {} s of progress samples so far, at least {MIN_SPAN_SECS} s needed",
            span.round() as i64
        ));
        return (
            tp,
            unavailable(eta, "throughput has not been measured long enough".into()),
        );
    }
    let committed_delta = (latest.committed - first.committed).max(0);
    let settled_delta = (latest.settled - first.settled).max(0);
    let settled_rate = settled_delta as f64 / span;
    tp.status = "measured";
    tp.measured_seconds = Some(span.round() as i64);
    tp.committed_rows_per_sec = Some(round_rate(committed_delta as f64 / span));
    tp.settled_rows_per_sec = Some(round_rate(settled_rate));

    let Some(expected) = input.expected_rows else {
        return (
            tp,
            unavailable(
                eta,
                "the total row count is not known yet (the source is read incrementally)".into(),
            ),
        );
    };
    let remaining = expected - latest.settled;
    if remaining <= 0 {
        eta.status = "uncertain";
        eta.reason = Some(
            "every expected row has an outcome; the job is retrying rows or finalizing".into(),
        );
        return (tp, eta);
    }
    if settled_delta == 0 {
        return (
            tp,
            unavailable(
                eta,
                format!(
                    "no row reached an outcome in the last {} s",
                    span.round() as i64
                ),
            ),
        );
    }
    if settled_delta < MIN_SETTLED_ROWS {
        eta.status = "uncertain";
        eta.reason = Some(format!(
            "only {settled_delta} rows reached an outcome in the window; too few to project from"
        ));
        return (tp, eta);
    }
    // Sustained: the first and second half of the window must agree.
    let mid_time = first.at + Duration::milliseconds((span * 500.0) as i64);
    let mid = window
        .iter()
        .copied()
        .rfind(|s| s.at <= mid_time)
        .unwrap_or(first);
    let first_half = secs_between(first.at, mid.at);
    let second_half = secs_between(mid.at, latest.at);
    if first_half > 0.0 && second_half > 0.0 {
        let r1 = (mid.settled - first.settled).max(0) as f64 / first_half;
        let r2 = (latest.settled - mid.settled).max(0) as f64 / second_half;
        let (lo, hi) = if r1 < r2 { (r1, r2) } else { (r2, r1) };
        if lo == 0.0 || hi / lo > UNSTEADY_RATIO {
            eta.status = "uncertain";
            eta.reason = Some(format!(
                "throughput is not sustained ({:.1} rows/s, then {:.1} rows/s)",
                r1, r2
            ));
            return (tp, eta);
        }
    }
    let seconds = (remaining as f64 / settled_rate).ceil() as i64;
    eta.status = "available";
    eta.seconds = Some(seconds);
    eta.completes_at = Some(input.now + Duration::seconds(seconds));
    (tp, eta)
}

/// SLA state for a job against a completion target measured from creation.
pub fn evaluate_sla(
    target_seconds: i64,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    status: &str,
    eta: &Eta,
    now: DateTime<Utc>,
) -> Sla {
    let deadline = created_at + Duration::seconds(target_seconds);
    let fmt_min = |s: i64| {
        if s.abs() < 120 {
            format!("{s} s")
        } else {
            format!("{} min", (s as f64 / 60.0).round() as i64)
        }
    };
    let (state, reason) = match (status, finished_at) {
        ("succeeded" | "failed" | "cancelled", Some(done)) => {
            if done <= deadline {
                (
                    "met",
                    format!(
                        "finished {} before the deadline",
                        fmt_min((deadline - done).num_seconds())
                    ),
                )
            } else {
                (
                    "missed",
                    format!(
                        "finished {} after the deadline",
                        fmt_min((done - deadline).num_seconds())
                    ),
                )
            }
        }
        ("succeeded" | "failed" | "cancelled", None) => (
            "unknown",
            "the job finished without a recorded finish time".to_string(),
        ),
        _ if now > deadline => (
            "breached",
            format!(
                "the deadline passed {} ago and the job has not finished",
                fmt_min((now - deadline).num_seconds())
            ),
        ),
        _ => match (eta.status, eta.completes_at) {
            ("available", Some(done)) if done > deadline => (
                "at_risk",
                format!(
                    "the estimated finish is {} after the deadline",
                    fmt_min((done - deadline).num_seconds())
                ),
            ),
            ("available", Some(done)) => (
                "on_track",
                format!(
                    "the estimated finish is {} before the deadline",
                    fmt_min((deadline - done).num_seconds())
                ),
            ),
            _ => {
                let elapsed = (now - created_at).num_seconds().max(0);
                let share = elapsed as f64 / target_seconds as f64;
                if share >= SLA_AT_RISK_SHARE {
                    (
                        "at_risk",
                        format!(
                            "{}% of the target has elapsed and there is no reliable ETA",
                            (share * 100.0).round() as i64
                        ),
                    )
                } else {
                    (
                        "unknown",
                        format!(
                            "no reliable ETA yet; {}% of the target has elapsed",
                            (share * 100.0).round() as i64
                        ),
                    )
                }
            }
        },
    };
    Sla {
        target_seconds,
        deadline,
        state,
        reason,
    }
}

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

/// Samples for the given jobs since `since`, ascending per job.
pub async fn load_samples(
    db: &PgPool,
    job_ids: &[i64],
    since: DateTime<Utc>,
) -> sqlx::Result<HashMap<i64, Vec<Sample>>> {
    let rows: Vec<(i64, DateTime<Utc>, i64, i64)> = sqlx::query_as(
        "SELECT job_id, sampled_at, committed_rows, settled_rows FROM job_progress_samples
         WHERE job_id = ANY($1) AND sampled_at >= $2
         ORDER BY job_id, sampled_at",
    )
    .bind(job_ids)
    .bind(since)
    .fetch_all(db)
    .await?;
    let mut out: HashMap<i64, Vec<Sample>> = HashMap::new();
    for (job, at, committed, settled) in rows {
        out.entry(job).or_default().push(Sample {
            at,
            committed,
            settled,
        });
    }
    Ok(out)
}

/// What the progress view of one job needs from the database.
#[derive(sqlx::FromRow, Clone, Debug)]
pub struct JobProgressRow {
    pub id: i64,
    pub org_id: i64,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub expected_rows: Option<i64>,
    pub expected_rows_basis: Option<String>,
    pub template_key: Option<String>,
    pub sla_target_seconds: Option<i32>,
    pub last_progress_at: Option<DateTime<Utc>>,
    pub stall_minutes: Option<i32>,
}

pub const JOB_PROGRESS_SELECT: &str = "SELECT j.id, j.org_id, j.status::text AS status, j.created_at, j.finished_at,
        j.expected_rows, j.expected_rows_basis, rt.template_key,
        sla.target_seconds AS sla_target_seconds, p.last_progress_at, ns.stall_minutes
     FROM jobs j
     LEFT JOIN rule_templates rt ON rt.id = j.rule_template_id
     LEFT JOIN template_sla_targets sla ON sla.org_id = j.org_id AND sla.template_key = rt.template_key
     LEFT JOIN job_progress p ON p.job_id = j.id
     LEFT JOIN notification_settings ns ON ns.org_id = j.org_id";

/// Default stall threshold when an organization has not set one.
pub const DEFAULT_STALL_MINUTES: i32 = 30;

/// Staleness threshold for the newest sample, from the sampling interval.
pub fn stale_after_secs(sample_interval_secs: u64) -> i64 {
    (sample_interval_secs as i64 * 3).max(60)
}

pub struct JobProgress {
    pub throughput: Throughput,
    pub eta: Eta,
    pub sla: Option<Sla>,
    pub stalled_since: Option<DateTime<Utc>>,
}

pub fn job_progress(
    row: &JobProgressRow,
    samples: &[Sample],
    now: DateTime<Utc>,
    sample_interval_secs: u64,
) -> JobProgress {
    let (throughput, eta) = evaluate(&ProgressInput {
        status: &row.status,
        expected_rows: row.expected_rows,
        expected_rows_basis: row.expected_rows_basis.as_deref(),
        samples,
        now,
        stale_after_secs: stale_after_secs(sample_interval_secs),
    });
    let sla = row.sla_target_seconds.map(|target| {
        evaluate_sla(
            target as i64,
            row.created_at,
            row.finished_at,
            &row.status,
            &eta,
            now,
        )
    });
    let stall_minutes = row.stall_minutes.unwrap_or(DEFAULT_STALL_MINUTES) as i64;
    let stalled_since = match (row.status.as_str(), row.last_progress_at) {
        ("running", Some(at)) if now - at >= Duration::minutes(stall_minutes) => Some(at),
        _ => None,
    };
    JobProgress {
        throughput,
        eta,
        sla,
        stalled_since,
    }
}

impl JobProgress {
    pub fn to_json(&self, row: &JobProgressRow) -> Value {
        json!({
            "throughput": self.throughput,
            "eta": self.eta,
            "sla": self.sla,
            "stalled": self.stalled_since.map(|since| json!({
                "since": since,
                "threshold_minutes": row.stall_minutes.unwrap_or(DEFAULT_STALL_MINUTES),
            })),
            "last_progress_at": row.last_progress_at,
        })
    }
}

/// Progress for one job of an organization; None when it does not exist.
pub async fn load_job_progress(
    db: &PgPool,
    org_id: i64,
    job_id: i64,
    sample_interval_secs: u64,
) -> sqlx::Result<Option<Value>> {
    let row: Option<JobProgressRow> = sqlx::query_as(&format!(
        "{JOB_PROGRESS_SELECT} WHERE j.id = $1 AND j.org_id = $2"
    ))
    .bind(job_id)
    .bind(org_id)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let now = Utc::now();
    let samples = if row.status == "running" {
        load_samples(db, &[row.id], now - Duration::seconds(WINDOW_SECS * 2))
            .await?
            .remove(&row.id)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let p = job_progress(&row, &samples, now, sample_interval_secs);
    Ok(Some(p.to_json(&row)))
}

/// Outcome of one sampling pass.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SampleStats {
    pub sampled: usize,
    pub counted: usize,
    pub skipped_lock: bool,
}

/// Record one progress sample for every running job and refresh
/// `job_progress`. Row counts come from `jobs.totals_json`, which the
/// `job_rows` trigger keeps exact per row (migration 0027), so a tick never
/// scans `job_rows`; they are re-read only when the job's outcome revision
/// moved since the last sample. Only one replica samples at a time.
pub async fn sample_tick(db: &PgPool, now: DateTime<Utc>) -> sqlx::Result<SampleStats> {
    let mut tx = db.begin().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(SAMPLER_LOCK_KEY)
        .fetch_one(&mut *tx)
        .await?;
    if !locked {
        tx.rollback().await?;
        return Ok(SampleStats {
            skipped_lock: true,
            ..Default::default()
        });
    }
    // (id, status, outcome_revision, sampled revision, committed, settled,
    //  live committed, live settled)
    type ActiveJob = (
        i64,
        String,
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
        i64,
    );
    let jobs: Vec<ActiveJob> = sqlx::query_as(
        "SELECT j.id,
                CASE WHEN j.queue_state = 'queued' THEN 'queued' ELSE j.status::text END,
                j.outcome_revision, p.outcome_revision, p.committed_rows, p.settled_rows,
                notify_json_count(j.totals_json->'processed'),
                notify_json_count(j.totals_json->'processed') + notify_json_count(j.totals_json->'failed')
                  + notify_json_count(j.totals_json->'unresolved')
         FROM jobs j LEFT JOIN job_progress p ON p.job_id = j.id
         WHERE j.status IN ('running', 'paused')",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut stats = SampleStats::default();
    for (
        job_id,
        status,
        revision,
        seen_revision,
        committed_prev,
        settled_prev,
        live_committed,
        live_settled,
    ) in jobs
    {
        if status == "paused" || status == "queued" {
            // A paused job, or one waiting in the admission queue (BL-007),
            // is not stalled: restart the stall clock.
            sqlx::query(
                "INSERT INTO job_progress (job_id, outcome_revision, last_progress_at, last_sampled_at)
                 VALUES ($1, $2, $3, $3)
                 ON CONFLICT (job_id) DO UPDATE SET last_progress_at = $3, last_sampled_at = $3",
            )
            .bind(job_id)
            .bind(revision)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            continue;
        }
        let (committed, settled) = match (seen_revision, committed_prev, settled_prev) {
            (Some(seen), Some(c), Some(s)) if seen == revision => (c, s),
            _ => {
                stats.counted += 1;
                (live_committed, live_settled)
            }
        };
        sqlx::query(
            "INSERT INTO job_progress_samples (job_id, sampled_at, committed_rows, settled_rows)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(job_id)
        .bind(now)
        .bind(committed)
        .bind(settled)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO job_progress (job_id, outcome_revision, committed_rows, settled_rows, last_progress_at, last_sampled_at)
             VALUES ($1, $2, $3, $4, $5, $5)
             ON CONFLICT (job_id) DO UPDATE SET
               outcome_revision = EXCLUDED.outcome_revision,
               committed_rows = EXCLUDED.committed_rows,
               last_progress_at = CASE WHEN job_progress.settled_rows <> EXCLUDED.settled_rows
                                       THEN EXCLUDED.last_progress_at ELSE job_progress.last_progress_at END,
               settled_rows = EXCLUDED.settled_rows,
               last_sampled_at = EXCLUDED.last_sampled_at",
        )
        .bind(job_id)
        .bind(revision)
        .bind(committed)
        .bind(settled)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        stats.sampled += 1;
    }
    sqlx::query("DELETE FROM job_progress_samples WHERE sampled_at < $1")
        .bind(now - Duration::days(SAMPLE_RETENTION_DAYS))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-22T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    /// Samples every 15 s for `n` samples with a constant rate.
    fn steady(n: i64, rate_per_sample: i64) -> Vec<Sample> {
        (0..n)
            .map(|i| Sample {
                at: t0() + Duration::seconds(15 * i),
                committed: i * rate_per_sample,
                settled: i * rate_per_sample,
            })
            .collect()
    }

    fn input<'a>(samples: &'a [Sample], expected: Option<i64>) -> ProgressInput<'a> {
        ProgressInput {
            status: "running",
            expected_rows: expected,
            expected_rows_basis: expected.map(|_| "source_count"),
            samples,
            now: samples.last().map(|s| s.at).unwrap_or_else(t0) + Duration::seconds(5),
            stale_after_secs: 60,
        }
    }

    #[test]
    fn steady_job_with_known_total_has_an_eta() {
        // 150 rows per 15 s = 10 rows/s over 300 s.
        let s = steady(21, 150);
        let (tp, eta) = evaluate(&input(&s, Some(10_000)));
        assert_eq!(tp.status, "measured");
        assert_eq!(tp.committed_rows_per_sec, Some(10.0));
        assert_eq!(eta.status, "available", "{eta:?}");
        // 10_000 - 3_000 settled = 7_000 rows at 10/s.
        assert_eq!(eta.remaining_rows, Some(7_000));
        assert_eq!(eta.seconds, Some(700));
    }

    #[test]
    fn eta_tracks_a_throughput_change() {
        // 5 minutes at 10 rows/s, then the window only sees 2 rows/s.
        let mut s = steady(21, 150);
        let last = *s.last().unwrap();
        for i in 1..=21 {
            s.push(Sample {
                at: last.at + Duration::seconds(15 * i),
                committed: last.committed + 30 * i,
                settled: last.settled + 30 * i,
            });
        }
        let (tp, eta) = evaluate(&input(&s, Some(10_000)));
        assert_eq!(tp.committed_rows_per_sec, Some(2.0));
        assert_eq!(eta.status, "available");
        let remaining = 10_000 - s.last().unwrap().settled;
        assert_eq!(eta.seconds, Some(remaining / 2));
    }

    #[test]
    fn unknown_denominator_gives_no_eta() {
        let s = steady(21, 150);
        let (tp, eta) = evaluate(&input(&s, None));
        assert_eq!(tp.status, "measured");
        assert_eq!(eta.status, "unavailable");
        assert!(eta.reason.unwrap().contains("not known"));
        assert_eq!(eta.seconds, None);
    }

    #[test]
    fn tiny_sample_is_uncertain_not_precise() {
        // 1 row per 15 s: 20 samples settle only 20 rows... use 1 per sample
        // over 5 samples (60 s) = 4 rows.
        let s = steady(5, 1);
        let (_, eta) = evaluate(&input(&s, Some(1_000)));
        assert_eq!(eta.status, "uncertain");
        assert_eq!(eta.seconds, None);
        assert!(eta.reason.unwrap().contains("too few"));
    }

    #[test]
    fn short_measurement_is_measuring() {
        let s = steady(3, 100); // 30 s
        let (tp, eta) = evaluate(&input(&s, Some(1_000)));
        assert_eq!(tp.status, "measuring");
        assert_eq!(tp.committed_rows_per_sec, None);
        assert_eq!(eta.status, "unavailable");
    }

    #[test]
    fn bursty_progress_is_not_sustained() {
        // Nothing for 150 s, then 1_000 rows.
        let mut s: Vec<Sample> = (0..11)
            .map(|i| Sample {
                at: t0() + Duration::seconds(15 * i),
                committed: 0,
                settled: 0,
            })
            .collect();
        for i in 11..21 {
            s.push(Sample {
                at: t0() + Duration::seconds(15 * i),
                committed: (i - 10) * 100,
                settled: (i - 10) * 100,
            });
        }
        let (_, eta) = evaluate(&input(&s, Some(100_000)));
        assert_eq!(eta.status, "uncertain", "{eta:?}");
        assert!(eta.reason.unwrap().contains("not sustained"));
    }

    #[test]
    fn no_progress_in_window_is_unavailable() {
        let s = steady(21, 0);
        let (tp, eta) = evaluate(&input(&s, Some(100)));
        assert_eq!(tp.committed_rows_per_sec, Some(0.0));
        assert_eq!(eta.status, "unavailable");
        assert!(eta.reason.unwrap().contains("no row reached an outcome"));
    }

    #[test]
    fn stale_samples_are_flagged() {
        let s = steady(21, 150);
        let mut i = input(&s, Some(10_000));
        i.now = s.last().unwrap().at + Duration::seconds(600);
        let (tp, eta) = evaluate(&i);
        assert_eq!(tp.status, "stale");
        assert_eq!(eta.status, "unavailable");
    }

    #[test]
    fn paused_job_reports_not_running() {
        let s = steady(21, 150);
        let mut i = input(&s, Some(10_000));
        i.status = "paused";
        let (tp, eta) = evaluate(&i);
        assert_eq!(tp.status, "not_running");
        assert_eq!(eta.reason.as_deref(), Some("the job is paused"));
    }

    #[test]
    fn retries_after_every_row_settled_are_uncertain() {
        let s = steady(21, 150);
        let (_, eta) = evaluate(&input(&s, Some(3_000)));
        assert_eq!(eta.status, "uncertain");
        assert_eq!(eta.remaining_rows, Some(0));
    }

    #[test]
    fn committed_rate_excludes_failed_rows() {
        let s: Vec<Sample> = (0..21)
            .map(|i| Sample {
                at: t0() + Duration::seconds(15 * i),
                committed: i * 75,
                settled: i * 150,
            })
            .collect();
        let (tp, eta) = evaluate(&input(&s, Some(10_000)));
        assert_eq!(tp.committed_rows_per_sec, Some(5.0));
        assert_eq!(tp.settled_rows_per_sec, Some(10.0));
        assert_eq!(eta.seconds, Some(700));
    }

    fn eta_at(done: DateTime<Utc>) -> Eta {
        Eta {
            status: "available",
            seconds: Some(1),
            completes_at: Some(done),
            reason: None,
            expected_rows: Some(1),
            expected_rows_basis: None,
            remaining_rows: Some(1),
        }
    }

    fn no_eta() -> Eta {
        Eta {
            status: "unavailable",
            seconds: None,
            completes_at: None,
            reason: Some("x".into()),
            expected_rows: None,
            expected_rows_basis: None,
            remaining_rows: None,
        }
    }

    #[test]
    fn sla_states() {
        let created = t0();
        let target = 3_600;
        let now = created + Duration::minutes(30);
        let on = evaluate_sla(
            target,
            created,
            None,
            "running",
            &eta_at(now + Duration::minutes(10)),
            now,
        );
        assert_eq!(on.state, "on_track");
        let risk = evaluate_sla(
            target,
            created,
            None,
            "running",
            &eta_at(now + Duration::minutes(45)),
            now,
        );
        assert_eq!(risk.state, "at_risk");
        let unknown = evaluate_sla(target, created, None, "running", &no_eta(), now);
        assert_eq!(unknown.state, "unknown");
        let late = created + Duration::minutes(50);
        assert_eq!(
            evaluate_sla(target, created, None, "running", &no_eta(), late).state,
            "at_risk"
        );
        let after = created + Duration::minutes(61);
        assert_eq!(
            evaluate_sla(target, created, None, "paused", &no_eta(), after).state,
            "breached"
        );
        let met = evaluate_sla(
            target,
            created,
            Some(created + Duration::minutes(59)),
            "succeeded",
            &no_eta(),
            after,
        );
        assert_eq!(met.state, "met");
        let missed = evaluate_sla(target, created, Some(after), "failed", &no_eta(), after);
        assert_eq!(missed.state, "missed");
    }
}
