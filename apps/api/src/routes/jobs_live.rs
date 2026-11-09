//! Live views of jobs for the Jobs pages (WS2: DEF-008, DEF-011).
//!
//! * `GET /jobs/running`: every pending, running or paused job with
//!   "x of y", rate, failures, ETA, destination and row mode.
//! * `GET /destinations/capacity`: per destination (quota key, else URL
//!   host) its limit and how running jobs share it.
//! * `GET /jobs/:id/progress`: one job's progress band, counters,
//!   records-per-second series and run details.
//! * `GET /jobs/:id/timeline`: the job's timeline in words: audit records, lifecycle events, notifications and reconciliation runs (the audit trail itself is `GET /jobs/:id/activity` in `activity.rs`).
//!
//! Counts come from `jobs.totals_json` (kept current by the orchestrator;
//! `expected` and `execution` when it reports them). With the engine's
//! per-row trigger (migration `0027_live_job_progress`, WS5) those totals
//! move as each row settles. Without it they only move per ingest chunk, so
//! for jobs still in flight the counts are then taken from `job_rows`
//! (`counts_source: "job_rows"`), which the orchestrator writes per row.
//! Finished jobs never scan `job_rows`. Rates and the ETA come from the P7
//! progress samples (`crate::progress`).

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::AuthUser;
use crate::progress::{self, Sample};
use crate::routes::template_match::default_quota_rps;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/jobs/running", get(running_jobs))
        .route("/destinations/capacity", get(destination_capacity))
        .route("/jobs/:id/progress", get(job_progress))
        .route("/jobs/:id/timeline", get(job_activity))
}

/// Window of the "current rate": recent enough to follow a change, long
/// enough to span a few samples.
const CURRENT_RATE_SECS: i64 = 60;
const MAX_RUNNING: i64 = 500;

// ---------------------------------------------------------------------------
// Destinations
// ---------------------------------------------------------------------------

/// One destination a template calls.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DestinationRef {
    /// The quota key, or the URL host when the template declares none (the
    /// budget the orchestrator's quota draws from).
    pub destination: String,
    pub limit_rps: f64,
    /// Whether `limit_rps` comes from the template's `destination.quota`.
    pub declared_limit: bool,
    /// Calls each record makes to it (one per step that targets it).
    pub calls_per_record: u32,
}

fn host_of(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => u
            .host_str()
            .map(|h| match u.port() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            })
            .unwrap_or_else(|| url.to_string()),
        Err(_) => {
            // Templated URLs ("{{base}}/v1/x") or relative paths.
            let s = url.split("://").nth(1).unwrap_or(url);
            s.split('/').next().unwrap_or(s).to_ascii_lowercase()
        }
    }
}

/// The destinations of a template, from its (single or chained) steps.
pub fn destinations(schema: &Value, default_rps: f64) -> Vec<DestinationRef> {
    let mut dests: Vec<&Value> = Vec::new();
    if let Some(steps) = schema.get("steps").and_then(Value::as_array) {
        dests.extend(steps.iter().filter_map(|s| s.get("destination")));
    } else if let Some(d) = schema.get("destination") {
        dests.push(d);
    }
    let mut out: Vec<DestinationRef> = Vec::new();
    for d in dests {
        let quota = d.get("quota");
        let key = quota
            .and_then(|q| q.get("key"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| host_of(d.get("url").and_then(Value::as_str).unwrap_or("")));
        let declared = quota
            .and_then(|q| q.get("requestsPerSecond"))
            .and_then(Value::as_f64)
            .filter(|r| *r > 0.0);
        match out.iter_mut().find(|x| x.destination == key) {
            Some(x) => {
                x.calls_per_record += 1;
                if let Some(r) = declared {
                    // The lowest declared rate applies to a shared key.
                    if !x.declared_limit || r < x.limit_rps {
                        x.limit_rps = r;
                        x.declared_limit = true;
                    }
                }
            }
            None => out.push(DestinationRef {
                destination: key,
                limit_rps: declared.unwrap_or(default_rps),
                declared_limit: declared.is_some(),
                calls_per_record: 1,
            }),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Live progress
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow, Clone)]
struct LiveRow {
    id: i64,
    status: String,
    rule_template_id: i64,
    rule_template_version: i32,
    template_key: Option<String>,
    template_name: Option<String>,
    schema_json: Option<Value>,
    source_ref: Value,
    stage_file: Option<String>,
    batch_id: Option<i64>,
    totals_json: Value,
    expected_rows: Option<i64>,
    expected_rows_basis: Option<String>,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    paused_at: Option<DateTime<Utc>>,
    created_by_email: Option<String>,
    campaign_name: Option<String>,
    execution_mode: String,
    last_error: Option<String>,
    priority: i16,
    priority_source: Option<String>,
    priority_reason: Option<String>,
    queue_state: Option<String>,
    queued_at: Option<DateTime<Utc>>,
    admitted_at: Option<DateTime<Utc>>,
}

const LIVE_SELECT: &str = "SELECT j.id, j.status::text AS status, j.rule_template_id, j.rule_template_version,
        t.template_key, t.name AS template_name, t.schema_json, j.source_ref, s.file_path AS stage_file,
        j.batch_id, j.totals_json, j.expected_rows, j.expected_rows_basis, j.created_at, j.started_at,
        j.finished_at, j.paused_at, u.email::text AS created_by_email, c.name AS campaign_name,
        j.execution_mode, j.last_error, j.priority, j.priority_source, j.priority_reason,
        j.queue_state, j.queued_at, j.admitted_at
     FROM jobs j
     LEFT JOIN rule_templates t ON t.id = j.rule_template_id
     LEFT JOIN batch_stages s ON s.id = j.batch_stage_id
     LEFT JOIN users u ON u.id = j.created_by
     LEFT JOIN campaigns c ON c.id = j.campaign_id";

fn count(totals: &Value, key: &str) -> Option<i64> {
    totals.get(key).and_then(Value::as_i64).filter(|n| *n >= 0)
}

fn is_active(status: &str) -> bool {
    matches!(status, "pending" | "running" | "paused")
}

/// Waiting in the admission queue (BL-007): its workflow has started but
/// has not been given a running-job slot, so no record is being read.
fn is_queued(row: &LiveRow) -> bool {
    row.queue_state.as_deref() == Some("queued") && is_active(&row.status)
}

/// Whether `jobs.totals_json` moves per row: the engine's live-progress
/// migration (0027, WS5) installs the `jobs_keep_progress_facts` trigger
/// next to the per-row count increments. Without it the counts only move
/// per ingest chunk and [`apply_row_counts`] takes over for active jobs.
async fn totals_move_per_row(db: &sqlx::PgPool) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pg_trigger WHERE tgname = 'jobs_keep_progress_facts')",
    )
    .fetch_one(db)
    .await
}

/// Folds per-status row counts into a job's totals. A row is persisted
/// before the chunk totals are republished, so the larger of the two is the
/// current figure; `total` is every row written so far (any status).
fn apply_row_counts(totals: &mut Value, counts: &[(String, i64)]) {
    if !totals.is_object() {
        *totals = json!({});
    }
    let by = |status: &str| {
        counts
            .iter()
            .filter(|(s, _)| s == status)
            .map(|(_, n)| *n)
            .sum::<i64>()
    };
    let all: i64 = counts.iter().map(|(_, n)| *n).sum();
    for (key, n) in [
        ("processed", by("succeeded")),
        ("failed", by("failed")),
        ("unresolved", by("unresolved")),
        ("total", all),
    ] {
        let cur = count(totals, key).unwrap_or(0);
        totals[key] = json!(cur.max(n));
    }
    totals["counts_source"] = json!("job_rows");
}

fn file_name(row: &LiveRow) -> String {
    let r = &row.source_ref;
    row.stage_file
        .clone()
        .or_else(|| {
            r.get("filename")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            r.get("key")
                .and_then(Value::as_str)
                .map(|k| k.rsplit('/').next().unwrap_or(k).to_string())
        })
        .or_else(|| {
            r.get("connector_kind")
                .and_then(Value::as_str)
                .map(|k| format!("{k} connector"))
        })
        .unwrap_or_else(|| "source not recorded".into())
}

/// Row mode: what the orchestrator reports for this run, else what the
/// template declares (sequential unless it declares independent rows).
fn mode(totals: &Value, schema: Option<&Value>) -> Value {
    let reported = totals.get("execution").filter(|e| e.is_object());
    let declared = schema.and_then(|s| s.get("execution"));
    let src = reported.or(declared);
    let rows = src
        .and_then(|e| e.get("rows"))
        .and_then(Value::as_str)
        .unwrap_or("sequential");
    let rows = if rows == "independent" {
        "independent"
    } else {
        "sequential"
    };
    let max = if rows == "independent" {
        src.and_then(|e| e.get("maxParallelRows"))
            .and_then(Value::as_i64)
            .unwrap_or(4)
            .clamp(1, 64)
    } else {
        1
    };
    let mut m = json!({"rows": rows, "max_parallel_rows": max, "source": if reported.is_some() { "run" } else { "template" }});
    if let Some(chunks) = reported
        .and_then(|e| e.get("chunks"))
        .filter(|c| c.is_object())
    {
        m["chunks"] = chunks.clone();
    }
    // What the engine reports about how the run executes (WS5
    // `totals_json.execution`): `chunked` or `workflow`, worker count and
    // whether the whole source has been read.
    for (key, out) in [
        ("mode", "engine"),
        ("workers", "workers"),
        ("ingestDone", "ingest_done"),
    ] {
        if let Some(v) = reported.and_then(|e| e.get(key)) {
            m[out] = v.clone();
        }
    }
    m
}

/// Records reaching an outcome per second over the last minute of samples.
fn current_rate(samples: &[Sample], now: DateTime<Utc>, stale_after: i64) -> Option<f64> {
    let latest = samples.last()?;
    if (now - latest.at).num_seconds() > stale_after {
        return None;
    }
    let from = latest.at - Duration::seconds(CURRENT_RATE_SECS);
    let first = samples.iter().find(|s| s.at >= from)?;
    let span = (latest.at - first.at).num_milliseconds() as f64 / 1000.0;
    if span < 10.0 {
        return None;
    }
    let r = (latest.settled - first.settled).max(0) as f64 / span;
    Some((r * 100.0).round() / 100.0)
}

/// Records per second between consecutive samples, oldest first.
fn series(samples: &[Sample], now: DateTime<Utc>) -> Vec<Value> {
    let from = now - Duration::seconds(progress::WINDOW_SECS);
    samples
        .windows(2)
        .filter(|w| w[1].at >= from)
        .filter_map(|w| {
            let dt = (w[1].at - w[0].at).num_milliseconds() as f64 / 1000.0;
            (dt > 0.0).then(|| {
                let r = (w[1].settled - w[0].settled).max(0) as f64 / dt;
                json!({"at": w[1].at, "rps": (r * 100.0).round() / 100.0})
            })
        })
        .collect()
}

struct Live {
    json: Value,
    rate: Option<f64>,
    dests: Vec<DestinationRef>,
    samples: Vec<Sample>,
}

fn live(row: &LiveRow, samples: Vec<Sample>, now: DateTime<Utc>, sample_secs: u64) -> Live {
    let t = &row.totals_json;
    let processed = count(t, "processed").unwrap_or(0);
    let failed = count(t, "failed").unwrap_or(0);
    let unresolved = count(t, "unresolved").unwrap_or(0);
    let done = processed + failed + unresolved;
    let read = count(t, "total").unwrap_or(done).max(done);
    let (expected, basis) = match count(t, "expected") {
        Some(e) => (Some(e), Some("run".to_string())),
        None => (row.expected_rows, row.expected_rows_basis.clone()),
    };
    let expected = expected.map(|e| e.max(read));
    let in_flight = if matches!(row.status.as_str(), "running" | "pending" | "paused") {
        read - done
    } else {
        0
    };
    let remaining = expected.map(|e| (e - read).max(0));
    let stale_after = progress::stale_after_secs(sample_secs);
    let (tp, eta) = progress::evaluate(&progress::ProgressInput {
        status: &row.status,
        expected_rows: expected,
        expected_rows_basis: basis.as_deref(),
        samples: &samples,
        now,
        stale_after_secs: stale_after,
    });
    let running = row.status == "running";
    let rate = if running {
        current_rate(&samples, now, stale_after).or(tp.settled_rows_per_sec)
    } else {
        None
    };
    // The P7 ETA when it is reliable; otherwise a plain projection from the
    // current rate, marked as an estimate.
    let (eta_seconds, eta_status) = match (eta.status, eta.seconds) {
        ("available", Some(s)) => (Some(s), "available"),
        _ => match (expected, rate) {
            (Some(e), Some(r)) if running && r > 0.0 && e > done => {
                (Some(((e - done) as f64 / r).ceil() as i64), "estimated")
            }
            _ => (None, eta.status),
        },
    };
    let elapsed = row.started_at.map(|s| {
        let end = match row.status.as_str() {
            "paused" => row.paused_at.unwrap_or(now),
            "running" | "pending" => now,
            _ => row.finished_at.unwrap_or(now),
        };
        (end - s).num_seconds().max(0)
    });
    let dests = row
        .schema_json
        .as_ref()
        .map(|s| destinations(s, default_quota_rps()))
        .unwrap_or_default();
    let json = json!({
        "id": row.id,
        "template_id": row.rule_template_id,
        "template_key": row.template_key,
        "template_name": row.template_name,
        "template_version": row.rule_template_version,
        "file": file_name(row),
        "batch_id": row.batch_id,
        "status": row.status,
        "execution_mode": row.execution_mode,
        "expected": expected,
        "expected_basis": basis,
        "processed": processed,
        "failed": failed,
        "unresolved": unresolved,
        "done": done,
        "read": read,
        "in_flight": in_flight.max(0),
        "remaining": remaining,
        "rate_rps": rate,
        "throughput": tp,
        "eta_seconds": eta_seconds,
        "eta_status": eta_status,
        "eta_reason": eta.reason,
        "completes_at": eta_seconds.map(|s| now + Duration::seconds(s)),
        "created_at": row.created_at,
        "started_at": row.started_at,
        "finished_at": row.finished_at,
        "elapsed_seconds": elapsed,
        "destination": dests.first().map(|d| d.destination.clone()),
        "destinations": dests,
        "mode": mode(t, row.schema_json.as_ref()),
        "created_by_email": row.created_by_email,
        "campaign_name": row.campaign_name,
        "last_error": row.last_error,
        "source_size": row.source_ref.get("size").and_then(Value::as_i64),
        "counts_source": t.get("counts_source").and_then(Value::as_str).unwrap_or("totals"),
    });
    let mut json = json;
    // Intake priority and the admission queue (BL-007).
    let intake = json!({
        "priority": crate::priority::label(row.priority),
        "priority_source": row.priority_source,
        "priority_reason": row.priority_reason,
        "queue_state": row.queue_state,
        "queued_at": row.queued_at,
        "admitted_at": row.admitted_at,
        "queued": is_queued(row),
        "queue_wait_seconds": row.queued_at.map(|q| (row.admitted_at.unwrap_or(now) - q).num_seconds().max(0)),
    });
    if let (Some(obj), Value::Object(extra)) = (json.as_object_mut(), intake) {
        obj.extend(extra);
    }
    Live {
        json,
        rate,
        dests,
        samples,
    }
}

async fn load_live(
    state: &AppState,
    org: i64,
    filter: &str,
    id: Option<i64>,
) -> ApiResult<Vec<Live>> {
    let mut rows: Vec<LiveRow> = sqlx::query_as(&format!(
        "{LIVE_SELECT} WHERE j.org_id = $1 AND {filter} ORDER BY j.id DESC LIMIT $3"
    ))
    .bind(org)
    .bind(id)
    .bind(MAX_RUNNING)
    .fetch_all(&state.db)
    .await?;
    let active: Vec<i64> = rows
        .iter()
        .filter(|r| is_active(&r.status))
        .map(|r| r.id)
        .collect();
    if !active.is_empty() && !totals_move_per_row(&state.db).await? {
        let counted: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT job_id, status::text, count(*) FROM job_rows WHERE job_id = ANY($1) GROUP BY 1, 2",
        )
        .bind(&active)
        .fetch_all(&state.db)
        .await?;
        for r in rows.iter_mut().filter(|r| is_active(&r.status)) {
            let mine: Vec<(String, i64)> = counted
                .iter()
                .filter(|(j, _, _)| *j == r.id)
                .map(|(_, s, n)| (s.clone(), *n))
                .collect();
            apply_row_counts(&mut r.totals_json, &mine);
        }
    }
    let now = Utc::now();
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut samples = if ids.is_empty() {
        HashMap::new()
    } else {
        progress::load_samples(
            &state.db,
            &ids,
            now - Duration::seconds(progress::WINDOW_SECS * 2),
        )
        .await?
    };
    let sample_secs = crate::notifications::config().sample_secs;
    Ok(rows
        .iter()
        .map(|r| {
            live(
                r,
                samples.remove(&r.id).unwrap_or_default(),
                now,
                sample_secs,
            )
        })
        .collect())
}

const ACTIVE: &str =
    "j.status IN ('pending'::job_status, 'running'::job_status, 'paused'::job_status) AND ($2::bigint IS NULL OR j.id = $2)";

async fn running_jobs(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    let jobs = load_live(&state, claims.org, ACTIVE, None).await?;
    let combined: f64 = jobs.iter().filter_map(|l| l.rate).sum();
    // Queued jobs are listed apart, in the order the gate starts them
    // (band, then arrival), with their place in the installation's queue.
    let queue = crate::priority::load_queue(&state.db).await?;
    let (mut queued, running): (Vec<Value>, Vec<Value>) = jobs
        .into_iter()
        .map(|l| l.json)
        .partition(|j| j["queued"] == true);
    for j in queued.iter_mut() {
        let id = j["id"].as_i64().unwrap_or(0);
        j["queue_position"] = json!(queue.position(id));
    }
    queued.sort_by_key(|j| j["queue_position"].as_i64().unwrap_or(i64::MAX));
    let mut settings = queue.settings_json();
    settings["items"] = json!(queued);
    Ok(Json(json!({
        "items": running,
        "combined_rps": (combined * 100.0).round() / 100.0,
        "sample_seconds": crate::notifications::config().sample_secs,
        "queue": settings,
    })))
}

fn capacity(jobs: &[Live]) -> Vec<Value> {
    let mut by: BTreeMap<String, (f64, bool, f64, Vec<Value>)> = BTreeMap::new();
    for l in jobs.iter().filter(|l| l.json["status"] == "running") {
        let rate = l.rate.unwrap_or(0.0);
        for d in &l.dests {
            let e = by.entry(d.destination.clone()).or_insert((
                d.limit_rps,
                d.declared_limit,
                0.0,
                Vec::new(),
            ));
            // A declared limit wins over the default; the lowest declared
            // limit applies to a shared key.
            if d.declared_limit && (!e.1 || d.limit_rps < e.0) {
                e.0 = d.limit_rps;
                e.1 = true;
            }
            let rps = rate * d.calls_per_record as f64;
            e.2 += rps;
            e.3.push(json!({
                "job_id": l.json["id"],
                "name": l.json["template_name"],
                "rps": (rps * 100.0).round() / 100.0,
            }));
        }
    }
    by.into_iter()
        .map(|(dest, (limit, declared, used, jobs))| {
            json!({
                "destination": dest,
                "limit_rps": limit,
                "declared_limit": declared,
                "used_rps": (used * 100.0).round() / 100.0,
                "used_pct": if limit > 0.0 { ((used / limit) * 1000.0).round() / 10.0 } else { 0.0 },
                "jobs": jobs,
            })
        })
        .collect()
}

async fn destination_capacity(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    let jobs = load_live(&state, claims.org, ACTIVE, None).await?;
    Ok(Json(json!({"items": capacity(&jobs)})))
}

async fn job_progress(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let mut jobs = load_live(&state, claims.org, "j.id = $2", Some(id)).await?;
    let Some(l) = jobs.pop() else {
        return Err(ApiError::NotFound);
    };
    let mut out = l.json;
    let now = Utc::now();
    if out["queued"] == true {
        let queue = crate::priority::load_queue(&state.db).await?;
        out["queue_position"] = json!(queue.position(id));
        out["queue"] = queue.settings_json();
    }
    out["series"] = json!(series(&l.samples, now));
    out["window_seconds"] = json!(progress::WINDOW_SECS);
    // The destination this job draws most from, with every running job's
    // share of it, for the chart's quota line.
    let others = load_live(&state, claims.org, ACTIVE, None).await?;
    let cap = capacity(&others);
    out["capacity"] = json!(cap
        .into_iter()
        .filter(|c| l
            .dests
            .iter()
            .any(|d| c["destination"] == d.destination.as_str()))
        .collect::<Vec<_>>());
    Ok(Json(out))
}

// ---------------------------------------------------------------------------
// Activity
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct ActivityQuery {
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct ActivityRow {
    at: DateTime<Utc>,
    source: String,
    actor: Option<String>,
    action: String,
    entity_id: Option<String>,
    detail: Option<Value>,
}

const ACTIVITY: &str = "
SELECT a.ts AS at, 'audit' AS source, COALESCE(u.email::text, a.actor) AS actor,
       a.entity || '.' || a.action AS action, a.entity_id, COALESCE(a.after_json, a.before_json) AS detail
  FROM audit_log a LEFT JOIN users u ON u.id::text = a.actor
 WHERE a.org_id = $1
   AND ((a.entity = 'job' AND a.entity_id = $2::text)
        OR (a.entity IN ('job_row', 'job_row_exception') AND a.entity_id LIKE $2::text || ':%'))
UNION ALL
SELECT e.occurred_at, 'event', NULL, e.event_type, NULL, e.facts
  FROM notification_events e
 WHERE e.org_id = $1 AND e.subject_kind = 'job' AND e.subject_id = $2
UNION ALL
SELECT COALESCE(r.finished_at, r.created_at), 'reconciliation', r.requested_by, 'reconciliation.' || r.status, NULL,
       jsonb_build_object('revision', r.revision, 'verdict', r.verdict, 'mode', r.mode, 'counts', r.counts_json, 'error', r.error)
  FROM reconciliation_runs r
 WHERE r.org_id = $1 AND r.job_id = $2
UNION ALL
SELECT j.started_at, 'job', NULL, 'job.started', NULL, NULL
  FROM jobs j WHERE j.id = $2 AND j.org_id = $1 AND j.started_at IS NOT NULL
UNION ALL
SELECT j.finished_at, 'job', NULL, 'job.finished', NULL,
       jsonb_build_object('status', j.status::text, 'totals', j.totals_json, 'last_error', j.last_error)
  FROM jobs j WHERE j.id = $2 AND j.org_id = $1 AND j.finished_at IS NOT NULL";

fn n(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn row_of(entity_id: Option<&str>) -> String {
    entity_id
        .and_then(|e| e.split_once(':'))
        .map(|(_, r)| r.to_string())
        .unwrap_or_default()
}

/// One line of the job's activity, in words.
fn describe(r: &ActivityRow) -> String {
    let who = r.actor.clone().unwrap_or_else(|| "the platform".into());
    let d = r.detail.clone().unwrap_or(Value::Null);
    let row = row_of(r.entity_id.as_deref());
    match r.action.as_str() {
        "job.create" => format!("Job created by {who}"),
        "job.started" => "Job started".into(),
        "job.pause" => format!("Paused by {who}"),
        "job.resume" => format!("Resumed by {who}"),
        "job.cancel" => format!("Cancelled by {who}"),
        "job.retry_all_failed" => format!("{who} retried {} failed records", n(&d, "rows").max(0)),
        "job.retry_export" => format!("{who} re-ran the results export"),
        "job.finished" => {
            let t = d.get("totals").cloned().unwrap_or(Value::Null);
            format!(
                "Job finished: {} · {} succeeded, {} failed, {} unresolved",
                d.get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("finished"),
                n(&t, "processed"),
                n(&t, "failed"),
                n(&t, "unresolved")
            )
        }
        "job_row.retry" => format!("{who} retried row {row}"),
        "job_row.correct_input" => format!("{who} corrected the source of row {row}"),
        "job_row.correction_retry" => format!("{who} retried row {row} with corrected input"),
        "job_row_exception.resolve" => format!(
            "{who} resolved row {row}: {}",
            d.get("reason").and_then(Value::as_str).unwrap_or("")
        ),
        "job_row_exception.reopen" => format!("{who} reopened row {row}"),
        "job_row_exception.assign" => format!("{who} assigned row {row}"),
        a if a.starts_with("job.exceptions_bulk_") => format!(
            "{who}: {} on {} exceptions ({})",
            a.trim_start_matches("job.exceptions_bulk_"),
            d.get("rows").and_then(Value::as_array).map_or(0, Vec::len),
            d.get("group_title")
                .and_then(Value::as_str)
                .unwrap_or("selected records")
        ),
        "job.failed" | "job.unresolved" => format!(
            "{}: {} succeeded, {} failed, {} unresolved",
            if r.action == "job.failed" {
                "Job needs attention"
            } else {
                "Unresolved records"
            },
            n(&d, "processed"),
            n(&d, "failed"),
            n(&d, "unresolved")
        ),
        a if a.starts_with("reconciliation.") => format!(
            "Reconciliation r{} {}{}",
            n(&d, "revision"),
            a.trim_start_matches("reconciliation."),
            d.get("verdict")
                .and_then(Value::as_str)
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        a => format!("{a} by {who}"),
    }
}

async fn job_activity(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<ActivityQuery>,
) -> ApiResult<Json<Value>> {
    let owned: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id = $1 AND org_id = $2)")
            .bind(id)
            .bind(claims.org)
            .fetch_one(&state.db)
            .await?;
    if !owned {
        return Err(ApiError::NotFound);
    }
    let size = q.page_size.unwrap_or(20).clamp(1, 200);
    let page = q.page.unwrap_or(1).max(1);
    let total: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM ({ACTIVITY}) x"))
        .bind(claims.org)
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    let rows: Vec<ActivityRow> = sqlx::query_as(&format!(
        "SELECT * FROM ({ACTIVITY}) x ORDER BY at DESC LIMIT $3 OFFSET $4"
    ))
    .bind(claims.org)
    .bind(id)
    .bind(size)
    .bind((page - 1) * size)
    .fetch_all(&state.db)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "at": r.at, "source": r.source, "action": r.action, "actor": r.actor,
                "entity_id": r.entity_id, "text": describe(r),
            })
        })
        .collect();
    Ok(Json(
        json!({"items": items, "total": total, "page": page, "page_size": size}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-30T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn destinations_merge_by_quota_key_or_host() {
        let schema = json!({"steps": [
            {"destination": {"url": "https://crs.test/v1/guests", "quota": {"key": "crs", "requestsPerSecond": 40}}},
            {"destination": {"url": "https://crs.test/v1/resv", "quota": {"key": "crs", "requestsPerSecond": 30}}},
            {"destination": {"url": "{{base}}/loyalty"}}
        ]});
        let d = destinations(&schema, 50.0);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].destination, "crs");
        assert_eq!((d[0].limit_rps, d[0].calls_per_record), (30.0, 2));
        assert_eq!(d[1].destination, "{{base}}");
        assert_eq!(d[1].limit_rps, 50.0);
        let single = destinations(
            &json!({"destination": {"url": "http://mock-crs:8099/v1/guests"}}),
            50.0,
        );
        assert_eq!(single[0].destination, "mock-crs:8099");
        assert!(!single[0].declared_limit);
    }

    #[test]
    fn row_counts_take_over_when_totals_lag() {
        // Totals published at the last chunk: 500 read, 490 succeeded.
        let mut t = json!({"processed": 490, "failed": 10, "total": 500, "expected": 20000});
        let counted = vec![
            ("succeeded".to_string(), 1180),
            ("failed".to_string(), 15),
            ("unresolved".to_string(), 5),
            ("running".to_string(), 64),
        ];
        apply_row_counts(&mut t, &counted);
        assert_eq!(t["processed"], 1180);
        assert_eq!(t["failed"], 15);
        assert_eq!(t["unresolved"], 5);
        assert_eq!(t["total"], 1264);
        assert_eq!(t["expected"], 20000, "facts the rows cannot tell are kept");
        assert_eq!(t["counts_source"], "job_rows");
        // Nothing persisted yet: the published totals stand.
        let mut t = json!({"processed": 3, "total": 3});
        apply_row_counts(&mut t, &[]);
        assert_eq!(
            (t["processed"].as_i64(), t["total"].as_i64()),
            (Some(3), Some(3))
        );
        let mut t = Value::Null;
        apply_row_counts(&mut t, &[("succeeded".into(), 2)]);
        assert_eq!(t["processed"], 2);
    }

    #[test]
    fn mode_prefers_what_the_run_reports() {
        let tpl = json!({"execution": {"rows": "independent", "maxParallelRows": 16}});
        assert_eq!(mode(&json!({}), Some(&tpl))["max_parallel_rows"], 16);
        assert_eq!(mode(&json!({}), None)["rows"], "sequential");
        let run = json!({"execution": {"rows": "independent", "maxParallelRows": 32, "chunks": {"total": 4, "active": 2, "done": 1}}});
        let m = mode(&run, Some(&tpl));
        assert_eq!(m["max_parallel_rows"], 32);
        assert_eq!(m["chunks"]["active"], 2);
        assert_eq!(m["source"], "run");
    }

    fn samples(rate: i64, n: i64) -> Vec<Sample> {
        (0..n)
            .map(|i| Sample {
                at: t0() + Duration::seconds(15 * i),
                committed: i * 15 * rate,
                settled: i * 15 * rate,
            })
            .collect()
    }

    #[test]
    fn current_rate_needs_a_recent_span() {
        let s = samples(20, 5);
        let now = s.last().unwrap().at + Duration::seconds(2);
        assert_eq!(current_rate(&s, now, 60), Some(20.0));
        assert_eq!(current_rate(&s[..1], now, 60), None);
        assert_eq!(current_rate(&s, now + Duration::seconds(600), 60), None);
        assert_eq!(series(&s, now).len(), 4);
    }

    fn row(status: &str, totals: Value) -> LiveRow {
        LiveRow {
            id: 48,
            status: status.into(),
            rule_template_id: 3,
            rule_template_version: 2,
            template_key: Some("rt_guests".into()),
            template_name: Some("Guests".into()),
            schema_json: Some(
                json!({"destination": {"url": "https://crs.test/v1", "quota": {"requestsPerSecond": 50}}}),
            ),
            source_ref: json!({"filename": "guests.csv"}),
            stage_file: None,
            batch_id: None,
            totals_json: totals,
            expected_rows: None,
            expected_rows_basis: None,
            created_at: t0(),
            started_at: Some(t0()),
            finished_at: None,
            paused_at: None,
            created_by_email: None,
            campaign_name: None,
            execution_mode: "standard".into(),
            last_error: None,
            priority: 1,
            priority_source: Some("default".into()),
            priority_reason: None,
            queue_state: None,
            queued_at: None,
            admitted_at: None,
        }
    }

    #[test]
    fn queued_jobs_report_band_and_wait() {
        let now = t0() + Duration::seconds(300);
        let mut r = row("running", json!({}));
        r.priority = 0;
        r.queue_state = Some("queued".into());
        r.queued_at = Some(t0() + Duration::seconds(60));
        let l = live(&r, vec![], now, 5);
        assert_eq!(l.json["priority"], "P0");
        assert_eq!(l.json["queued"], true);
        assert_eq!(l.json["queue_wait_seconds"], 240);
        r.queue_state = Some("admitted".into());
        r.admitted_at = Some(t0() + Duration::seconds(120));
        let l = live(&r, vec![], now, 5);
        assert_eq!(l.json["queued"], false);
        assert_eq!(l.json["queue_wait_seconds"], 60);
        r.status = "succeeded".into();
        r.queue_state = Some("queued".into());
        assert_eq!(
            live(&r, vec![], now, 5).json["queued"],
            false,
            "a finished job is not waiting"
        );
    }

    #[test]
    fn live_counts_and_estimates() {
        let s = samples(20, 5);
        let now = s.last().unwrap().at + Duration::seconds(2);
        let l = live(
            &row(
                "running",
                json!({"processed": 1180, "failed": 15, "unresolved": 5, "total": 1264, "expected": 20000}),
            ),
            s,
            now,
            15,
        );
        let j = &l.json;
        assert_eq!(j["done"], 1200);
        assert_eq!(j["in_flight"], 64);
        assert_eq!(j["remaining"], 20000 - 1264);
        assert_eq!(j["rate_rps"], 20.0);
        // 60 s of steady samples: the P7 ETA is reliable.
        assert_eq!(j["eta_status"], "available");
        assert_eq!(j["eta_seconds"], (20000 - 1200) / 20);
        assert_eq!(j["file"], "guests.csv");
        assert_eq!(j["destination"], "crs.test");

        // 30 s in: P7 is still measuring, the current rate gives an estimate.
        let s = samples(20, 3);
        let now = s.last().unwrap().at + Duration::seconds(2);
        let l = live(
            &row(
                "running",
                json!({"processed": 600, "total": 600, "expected": 20000}),
            ),
            s,
            now,
            15,
        );
        assert_eq!(l.json["eta_status"], "estimated");
        assert_eq!(l.json["eta_seconds"], (20000 - 600) / 20);

        // Old jobs: no expected total, so no ETA and no remaining.
        let l = live(
            &row("running", json!({"processed": 10, "total": 10})),
            Vec::new(),
            now,
            15,
        );
        assert_eq!(l.json["expected"], Value::Null);
        assert_eq!(l.json["eta_seconds"], Value::Null);
        assert_eq!(l.json["remaining"], Value::Null);
    }

    #[test]
    fn capacity_shares_a_destination() {
        let s = samples(20, 5);
        let now = s.last().unwrap().at + Duration::seconds(2);
        let a = live(&row("running", json!({"processed": 1})), s.clone(), now, 15);
        let mut r2 = row("running", json!({"processed": 1}));
        r2.id = 47;
        let b = live(&r2, samples(10, 5), now, 15);
        let paused = live(&row("paused", json!({})), s, now, 15);
        let cap = capacity(&[a, b, paused]);
        assert_eq!(cap.len(), 1);
        assert_eq!(cap[0]["limit_rps"], 50.0);
        assert_eq!(cap[0]["used_rps"], 30.0);
        assert_eq!(cap[0]["used_pct"], 60.0);
        assert_eq!(cap[0]["jobs"].as_array().unwrap().len(), 2);
    }
}
