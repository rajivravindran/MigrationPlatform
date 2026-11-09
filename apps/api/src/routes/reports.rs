//! Executive summary (P7, DEF-003/004/005): server-side numbers over every
//! job of the organization, derived from canonical row outcomes
//! (`totals_json`, counted once per source row, so retries never inflate
//! progress), plus measured throughput, ETA honesty, SLA/stall risk and
//! notification health.
//!
//! "Reconciled" means confirmed by reconciliation: the `matched` rows of each
//! job's current, completed reconciliation run. A job that finished without
//! failures but was never reconciled is "not yet reconciled"
//! (`rows.completed_clean` keeps that separate figure).
//!
//! Every installation is one environment (P1), so totals are for this
//! installation; `?campaign_id=` narrows jobs, packages and plan runs to one
//! campaign. Notification health stays organization-wide.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::error::ApiResult;
use crate::middleware::auth::AuthUser;
use crate::notifications;
use crate::progress::{self, JobProgressRow, JOB_PROGRESS_SELECT};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/reports/executive", get(executive))
}

/// Default and largest page of business objects.
const OBJECTS_PAGE_SIZE: i64 = 8;
const OBJECTS_MAX_PAGE_SIZE: i64 = 50;
/// Days in the "records migrated per day" series (today included).
const DAILY_DAYS: i64 = 7;
/// Items in the "needs attention" list.
const ATTENTION_ITEMS: usize = 6;

#[derive(sqlx::FromRow)]
struct JobTotals {
    jobs: i64,
    active: i64,
    running: i64,
    paused: i64,
    succeeded_jobs: i64,
    failed_jobs: i64,
    cancelled_jobs: i64,
    reconciled_jobs: i64,
    read_rows: Option<i64>,
    processed_rows: Option<i64>,
    failed_rows: Option<i64>,
    unresolved_rows: Option<i64>,
    completed_clean_rows: Option<i64>,
    reconciled_rows: Option<i64>,
    planned_rows: Option<i64>,
    jobs_without_size: i64,
    last_finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
struct ReportQuery {
    /// Only jobs, packages and plan runs recorded in this campaign.
    campaign_id: Option<i64>,
    /// 1-based page of the business-object list.
    objects_page: Option<i64>,
    objects_page_size: Option<i64>,
    /// IANA time zone for day and hour buckets (default UTC).
    tz: Option<String>,
}

/// Jobs in scope joined to their current, completed reconciliation run.
/// `$1` org, `$2` campaign (NULL for all).
const SCOPED_JOBS: &str = "scoped AS (
    SELECT j.id, j.status::text AS status, j.created_at, j.finished_at, j.expected_rows,
           j.totals_json, j.source_ref, rt.template_key,
           CASE WHEN r.id IS NOT NULL THEN notify_json_count(r.counts_json->'matched') END AS matched
    FROM jobs j
    JOIN rule_templates rt ON rt.id = j.rule_template_id
    LEFT JOIN reconciliation_runs r
      ON r.job_id = j.id AND r.revision = j.reconciliation_revision
     AND j.reconciliation_revision > 0 AND r.status = 'completed'
    WHERE j.org_id = $1 AND ($2::bigint IS NULL OR j.campaign_id = $2)
)";

async fn executive(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ReportQuery>,
) -> ApiResult<Json<Value>> {
    let org = claims.org;
    let campaign = q.campaign_id;
    let now = Utc::now();
    let tz = time_zone(&state.db, q.tz.as_deref()).await?;
    let t: JobTotals = sqlx::query_as(&format!(
        "WITH {SCOPED_JOBS}
         SELECT count(*) AS jobs,
                count(*) FILTER (WHERE status IN ('pending', 'running', 'paused')) AS active,
                count(*) FILTER (WHERE status = 'running') AS running,
                count(*) FILTER (WHERE status = 'paused') AS paused,
                count(*) FILTER (WHERE status = 'succeeded') AS succeeded_jobs,
                count(*) FILTER (WHERE status = 'failed') AS failed_jobs,
                count(*) FILTER (WHERE status = 'cancelled') AS cancelled_jobs,
                count(*) FILTER (WHERE matched IS NOT NULL) AS reconciled_jobs,
                sum(notify_json_count(totals_json->'total'))::bigint AS read_rows,
                sum(notify_json_count(totals_json->'processed'))::bigint AS processed_rows,
                sum(notify_json_count(totals_json->'failed'))::bigint AS failed_rows,
                sum(notify_json_count(totals_json->'unresolved'))::bigint AS unresolved_rows,
                sum(notify_json_count(totals_json->'processed')) FILTER (WHERE status = 'succeeded')::bigint AS completed_clean_rows,
                sum(matched)::bigint AS reconciled_rows,
                sum(COALESCE(expected_rows,
                    CASE WHEN status = 'succeeded' THEN notify_json_count(totals_json->'total') END))::bigint AS planned_rows,
                count(*) FILTER (WHERE expected_rows IS NULL AND status <> 'succeeded') AS jobs_without_size,
                max(finished_at) AS last_finished_at
         FROM scoped"
    ))
    .bind(org)
    .bind(campaign)
    .fetch_one(&state.db)
    .await?;

    // Active jobs: throughput, ETA, SLA, stalls.
    let active: Vec<JobProgressRow> = sqlx::query_as(&format!(
        "{JOB_PROGRESS_SELECT} WHERE j.org_id = $1 AND ($2::bigint IS NULL OR j.campaign_id = $2)
           AND j.status IN ('pending', 'running', 'paused')
         ORDER BY j.id DESC LIMIT 500"
    ))
    .bind(org)
    .bind(campaign)
    .fetch_all(&state.db)
    .await?;
    let running_ids: Vec<i64> = active
        .iter()
        .filter(|r| r.status == "running")
        .map(|r| r.id)
        .collect();
    let mut samples = progress::load_samples(
        &state.db,
        &running_ids,
        now - Duration::seconds(progress::WINDOW_SECS * 2),
    )
    .await?;
    let interval = notifications::config().sample_secs;
    let mut committed_rate = 0.0;
    let mut measured = 0usize;
    let mut eta_available = 0usize;
    let mut latest_finish: Option<DateTime<Utc>> = None;
    let mut eta_gaps: Vec<Value> = Vec::new();
    let mut sla_counts = json!({"on_track": 0, "unknown": 0, "at_risk": 0, "breached": 0});
    let mut attention: Vec<Value> = Vec::new();
    let mut stalled = 0usize;
    // Per business object (template key): every running job has an ETA, and
    // the latest of them.
    let mut object_eta: HashMap<String, (bool, Option<DateTime<Utc>>)> = HashMap::new();
    for row in &active {
        let s = samples.remove(&row.id).unwrap_or_default();
        let p = progress::job_progress(row, &s, now, interval);
        if row.status == "running" {
            if let Some(r) = p.throughput.committed_rows_per_sec {
                committed_rate += r;
                measured += 1;
            }
            let known = p.eta.status == "available";
            if let Some(key) = &row.template_key {
                let e = object_eta.entry(key.clone()).or_insert((true, None));
                e.0 &= known;
                e.1 = e.1.max(p.eta.completes_at);
            }
            if known {
                eta_available += 1;
                latest_finish = latest_finish.max(p.eta.completes_at);
            } else if eta_gaps.len() < 10 {
                eta_gaps.push(
                    json!({"job_id": row.id, "status": p.eta.status, "reason": p.eta.reason}),
                );
            }
        }
        if let Some(sla) = &p.sla {
            if let Some(n) = sla_counts.get_mut(sla.state) {
                *n = json!(n.as_i64().unwrap_or(0) + 1);
            }
        }
        if p.stalled_since.is_some() {
            stalled += 1;
        }
        let risky = p
            .sla
            .as_ref()
            .is_some_and(|s| matches!(s.state, "at_risk" | "breached"));
        if (risky || p.stalled_since.is_some()) && attention.len() < 20 {
            attention.push(json!({
                "job_id": row.id,
                "status": row.status,
                "template_key": row.template_key,
                "sla": p.sla,
                "stalled_since": p.stalled_since,
                "eta": p.eta,
            }));
        }
    }
    let running = running_ids.len();
    let overall_eta = if running == 0 {
        json!({"status": "unavailable", "reason": "no job is running"})
    } else if eta_available == running {
        json!({"status": "available", "completes_at": latest_finish,
               "seconds": latest_finish.map(|f| (f - now).num_seconds().max(0))})
    } else {
        json!({"status": "uncertain",
               "reason": format!("{} of {running} running jobs have no reliable ETA", running - eta_available),
               "jobs": eta_gaps})
    };

    // DEF-005: committed rows per hour (last 24 h) and per day (last 7 days).
    let hourly = committed_rows_by(
        &state.db,
        org,
        campaign,
        "hour",
        now - Duration::hours(24),
        &tz,
    )
    .await?;
    let day_start: DateTime<Utc> = sqlx::query_scalar(
        "SELECT (((now() AT TIME ZONE $1)::date - $2::int)::timestamp) AT TIME ZONE $1",
    )
    .bind(&tz)
    .bind((DAILY_DAYS - 1) as i32)
    .fetch_one(&state.db)
    .await?;
    let daily_rows = committed_rows_by(&state.db, org, campaign, "day", day_start, &tz).await?;
    let daily = daily_series(&state.db, &tz, &daily_rows).await?;

    let (batches_blocked, batches_active): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status IN ('failed', 'partial', 'quarantined')),
                count(*) FILTER (WHERE status IN ('pending', 'running'))
         FROM batches WHERE org_id = $1 AND ($2::bigint IS NULL OR campaign_id = $2)",
    )
    .bind(org)
    .bind(campaign)
    .fetch_one(&state.db)
    .await?;
    let (runs_blocked, runs_failed, runs_waiting): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'waiting' AND blocked),
                count(*) FILTER (WHERE status = 'failed'),
                count(*) FILTER (WHERE status = 'waiting' AND NOT blocked)
         FROM plan_runs WHERE org_id = $1 AND ($2::bigint IS NULL OR campaign_id = $2)",
    )
    .bind(org)
    .bind(campaign)
    .fetch_one(&state.db)
    .await?;
    let (n_delivered, n_failed, n_pending, channels): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'delivered' AND updated_at > now() - interval '24 hours'),
                count(*) FILTER (WHERE status = 'failed' AND updated_at > now() - interval '24 hours'),
                count(*) FILTER (WHERE status IN ('pending', 'sending')),
                (SELECT count(*) FROM notification_channels WHERE org_id = $1 AND enabled)
         FROM notification_deliveries WHERE org_id = $1",
    )
    .bind(org)
    .fetch_one(&state.db)
    .await?;

    let page_size = q
        .objects_page_size
        .unwrap_or(OBJECTS_PAGE_SIZE)
        .clamp(1, OBJECTS_MAX_PAGE_SIZE);
    let page = q.objects_page.unwrap_or(1).max(1);
    let objects = business_objects(&state.db, org, campaign, page, page_size, &object_eta).await?;

    let planned = t.planned_rows.unwrap_or(0);
    let migrated = t.processed_rows.unwrap_or(0);
    let reconciled = t.reconciled_rows.unwrap_or(0);
    let failed = t.failed_rows.unwrap_or(0);
    let unresolved = t.unresolved_rows.unwrap_or(0);
    let sizes_known = planned > 0 && t.jobs_without_size == 0;
    let pct = |n: i64| sizes_known.then(|| ((n as f64 / planned as f64) * 1000.0).round() / 10.0);

    let needs_attention =
        attention_items(&state.db, org, campaign, failed, unresolved, &attention).await?;

    let forecast = if t.jobs == 0 && runs_waiting + runs_blocked == 0 {
        json!({"status": "unavailable", "reason": "nothing has run in this scope yet"})
    } else if t.active == 0 && runs_waiting + runs_blocked == 0 {
        json!({"status": "complete", "completes_at": t.last_finished_at})
    } else if t.active == 0 {
        json!({"status": "uncertain", "reason": "work is waiting for prerequisites"})
    } else if overall_eta["status"] == "available"
        && runs_waiting + runs_blocked + t.active - t.running == 0
    {
        json!({"status": "available", "completes_at": latest_finish})
    } else {
        let reason = if overall_eta["status"] == "available" {
            "queued or waiting work has no ETA yet".to_string()
        } else {
            overall_eta["reason"]
                .as_str()
                .unwrap_or("no reliable ETA")
                .to_string()
        };
        json!({"status": "uncertain", "completes_at": latest_finish, "reason": reason})
    };

    Ok(Json(json!({
        "generated_at": now,
        "scope": "organization",
        "time_zone": tz,
        "jobs": {
            "total": t.jobs, "active": t.active, "running": t.running, "paused": t.paused,
            "succeeded": t.succeeded_jobs, "failed": t.failed_jobs, "cancelled": t.cancelled_jobs,
            "reconciled": t.reconciled_jobs,
        },
        "rows": {
            "planned": planned,
            "jobs_without_known_size": t.jobs_without_size,
            "read": t.read_rows.unwrap_or(0),
            "processed": migrated,
            "migrated": migrated,
            "migrated_pct": pct(migrated),
            "failed": failed,
            "unresolved": unresolved,
            "needs_attention": failed + unresolved,
            "reconciled": reconciled,
            "reconciled_pct": pct(reconciled),
            "not_yet_reconciled": (migrated - reconciled).max(0),
            "completed_clean": t.completed_clean_rows.unwrap_or(0),
        },
        "forecast": forecast,
        "throughput": {
            "committed_rows_per_sec": (committed_rate * 100.0).round() / 100.0,
            "running_jobs": running,
            "measured_jobs": measured,
            "window_seconds": progress::WINDOW_SECS,
            "hourly_committed_rows": hourly.into_iter().map(|(h, _, n)| json!({"hour": h, "rows": n})).collect::<Vec<_>>(),
            "daily_committed_rows": daily,
        },
        "eta": overall_eta,
        "risk": {
            "sla": sla_counts,
            "stalled_jobs": stalled,
            "jobs": attention,
        },
        "objects": objects,
        "attention": needs_attention,
        "packages": { "blocked": batches_blocked, "active": batches_active },
        "plan_runs": { "blocked": runs_blocked, "failed": runs_failed, "waiting": runs_waiting },
        "notifications": {
            "enabled_channels": channels,
            "delivered_24h": n_delivered,
            "failed_24h": n_failed,
            "pending": n_pending,
        },
    })))
}

/// A known IANA zone name, or UTC.
async fn time_zone(db: &PgPool, requested: Option<&str>) -> sqlx::Result<String> {
    let Some(name) = requested.filter(|n| !n.is_empty() && n.len() <= 64) else {
        return Ok("UTC".into());
    };
    let known: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
            .bind(name)
            .fetch_one(db)
            .await?;
    Ok(if known {
        name.to_string()
    } else {
        "UTC".into()
    })
}

/// Rows committed (accepted by the destination) per `unit` ("hour" or
/// "day", in `tz`) since `since`, from progress samples (DEF-005).
///
/// Each job's series is its samples plus, once it has finished, its final
/// count at `finished_at`, so a job that ended between samples (or before
/// the first one) still counts; when a sample was taken at the finish the
/// extra point adds nothing. A point counts the rows committed since the
/// job's previous point: the previous sample in the window, else the last
/// sample before the window, else zero when the job started inside the
/// window (its first sample counts from 0). A job that started before the
/// window and has no earlier sample left only counts from its first point.
async fn committed_rows_by(
    db: &PgPool,
    org: i64,
    campaign: Option<i64>,
    unit: &str,
    since: DateTime<Utc>,
    tz: &str,
) -> sqlx::Result<Vec<(DateTime<Utc>, NaiveDateTime, i64)>> {
    sqlx::query_as(
        "WITH pts AS (
             SELECT s.job_id, s.sampled_at AS at, s.committed_rows AS committed
             FROM job_progress_samples s JOIN jobs j ON j.id = s.job_id
             WHERE j.org_id = $1 AND ($2::bigint IS NULL OR j.campaign_id = $2)
               AND s.sampled_at >= $3
             UNION ALL
             SELECT j.id, j.finished_at, notify_json_count(j.totals_json->'processed')
             FROM jobs j
             WHERE j.org_id = $1 AND ($2::bigint IS NULL OR j.campaign_id = $2)
               AND j.status IN ('succeeded', 'failed', 'cancelled') AND j.finished_at >= $3
         ), seq AS (
             SELECT job_id, at, committed,
                    lag(committed) OVER (PARTITION BY job_id ORDER BY at, committed) AS prev
             FROM pts
         )
         SELECT bucket AT TIME ZONE $5 AS bucket, bucket AS local, rows FROM (
             SELECT date_trunc($4, seq.at AT TIME ZONE $5) AS bucket,
                    sum(GREATEST(seq.committed - COALESCE(seq.prev, base.committed,
                        CASE WHEN j.started_at IS NULL OR j.started_at >= $3 THEN 0 ELSE seq.committed END), 0))::bigint AS rows
             FROM seq
             JOIN jobs j ON j.id = seq.job_id
             LEFT JOIN LATERAL (
                 SELECT b.committed_rows AS committed FROM job_progress_samples b
                 WHERE seq.prev IS NULL AND b.job_id = seq.job_id AND b.sampled_at < $3
                 ORDER BY b.sampled_at DESC LIMIT 1
             ) base ON true
             GROUP BY 1
         ) x
         WHERE rows > 0
         ORDER BY 1",
    )
    .bind(org)
    .bind(campaign)
    .bind(since)
    .bind(unit)
    .bind(tz)
    .fetch_all(db)
    .await
}

/// The last `DAILY_DAYS` local days, oldest first, with zero for idle days.
async fn daily_series(
    db: &PgPool,
    tz: &str,
    rows: &[(DateTime<Utc>, NaiveDateTime, i64)],
) -> sqlx::Result<Vec<Value>> {
    let today: NaiveDate = sqlx::query_scalar("SELECT (now() AT TIME ZONE $1)::date")
        .bind(tz)
        .fetch_one(db)
        .await?;
    let mut by_day: HashMap<NaiveDate, i64> = HashMap::new();
    for (_, local, n) in rows {
        *by_day.entry(local.date()).or_default() += n;
    }
    Ok((0..DAILY_DAYS)
        .rev()
        .map(|back| {
            let day = today - Duration::days(back);
            json!({"day": day, "rows": by_day.get(&day).copied().unwrap_or(0), "today": back == 0})
        })
        .collect())
}

#[derive(sqlx::FromRow)]
struct ObjectRow {
    template_key: String,
    template_id: Option<i64>,
    name: Option<String>,
    destination_url: Option<String>,
    jobs: i64,
    running_jobs: i64,
    planned: Option<i64>,
    jobs_without_size: i64,
    migrated: Option<i64>,
    failed: Option<i64>,
    unresolved: Option<i64>,
    reconciled: Option<i64>,
    finished_at: Option<DateTime<Utc>>,
    latest_source: Option<Value>,
    source_pattern: Option<String>,
    waiting_runs: i64,
    waiting_reason: Option<String>,
    waiting_file: Option<String>,
    next_run_at: Option<DateTime<Utc>>,
    status: String,
    total: i64,
}

/// "What is being migrated": one row per business object (template key) in
/// scope, paged. An object is in scope when it has jobs or waiting plan runs
/// in the campaign, or (for all campaigns or the default campaign) an
/// enabled schedule.
async fn business_objects(
    db: &PgPool,
    org: i64,
    campaign: Option<i64>,
    page: i64,
    page_size: i64,
    eta: &HashMap<String, (bool, Option<DateTime<Utc>>)>,
) -> sqlx::Result<Value> {
    let rows: Vec<ObjectRow> = sqlx::query_as(&format!(
        "WITH {SCOPED_JOBS},
         by_key AS (
             SELECT template_key,
                    count(*) AS jobs,
                    count(*) FILTER (WHERE status = 'running') AS running_jobs,
                    count(*) FILTER (WHERE status IN ('pending', 'paused')) AS queued_jobs,
                    sum(COALESCE(expected_rows,
                        CASE WHEN status = 'succeeded' THEN notify_json_count(totals_json->'total') END))::bigint AS planned,
                    count(*) FILTER (WHERE expected_rows IS NULL AND status <> 'succeeded') AS jobs_without_size,
                    sum(notify_json_count(totals_json->'processed'))::bigint AS migrated,
                    sum(notify_json_count(totals_json->'failed'))::bigint AS failed,
                    sum(notify_json_count(totals_json->'unresolved'))::bigint AS unresolved,
                    sum(matched)::bigint AS reconciled,
                    max(finished_at) AS finished_at,
                    max(COALESCE(finished_at, created_at)) AS last_activity,
                    (array_agg(status ORDER BY created_at DESC, id DESC))[1] AS latest_status,
                    (array_agg(source_ref ORDER BY created_at DESC, id DESC))[1] AS latest_source
             FROM scoped GROUP BY template_key
         ),
         waiting AS (
             SELECT COALESCE(rt.template_key, ps.default_template_key) AS template_key,
                    count(*) AS n,
                    (array_agg(pr.reason ORDER BY pr.created_at DESC) FILTER (WHERE pr.reason IS NOT NULL))[1] AS reason,
                    (array_agg(pr.filename ORDER BY pr.created_at DESC) FILTER (WHERE pr.filename IS NOT NULL))[1] AS filename,
                    max(pr.created_at) AS last_activity
             FROM plan_runs pr
             LEFT JOIN rule_templates rt ON rt.id = pr.rule_template_id
             LEFT JOIN plan_steps ps ON ps.plan_id = pr.plan_id AND ps.step_key = pr.step_key
             WHERE pr.org_id = $1 AND ($2::bigint IS NULL OR pr.campaign_id = $2) AND pr.status = 'waiting'
             GROUP BY 1
         ),
         sched AS (
             SELECT rt.template_key, min(sc.next_run_at) AS next_run_at
             FROM schedules sc JOIN rule_templates rt ON rt.id = sc.rule_template_id
             WHERE sc.org_id = $1 AND sc.enabled
               AND ($2::bigint IS NULL OR EXISTS (SELECT 1 FROM campaigns c WHERE c.id = $2 AND c.org_id = $1 AND c.is_default))
             GROUP BY rt.template_key
         ),
         patterns AS (
             SELECT DISTINCT ON (ps.default_template_key) ps.default_template_key AS template_key, ps.file_pattern
             FROM plan_steps ps JOIN plans p ON p.id = ps.plan_id
             WHERE p.org_id = $1 AND ($2::bigint IS NULL OR p.campaign_id = $2)
               AND ps.default_template_key IS NOT NULL AND ps.file_pattern IS NOT NULL
             ORDER BY ps.default_template_key, p.status = 'published' DESC, p.version DESC
         ),
         keys AS (
             SELECT template_key FROM by_key
             UNION SELECT template_key FROM waiting WHERE template_key IS NOT NULL
             UNION SELECT template_key FROM sched
         ),
         latest AS (
             SELECT DISTINCT ON (template_key) template_key, id, name,
                    COALESCE(schema_json->'destination'->>'url',
                             schema_json->'steps'->0->'destination'->>'url') AS destination_url
             FROM rule_templates WHERE org_id = $1
             ORDER BY template_key, version DESC
         ),
         obj AS (
             SELECT k.template_key, l.id AS template_id, l.name, l.destination_url,
                    COALESCE(b.jobs, 0) AS jobs, COALESCE(b.running_jobs, 0) AS running_jobs,
                    b.planned, COALESCE(b.jobs_without_size, 0) AS jobs_without_size,
                    b.migrated, b.failed, b.unresolved, b.reconciled, b.finished_at,
                    b.latest_source, pt.file_pattern AS source_pattern,
                    COALESCE(w.n, 0) AS waiting_runs, w.reason AS waiting_reason, w.filename AS waiting_file,
                    sc.next_run_at,
                    GREATEST(b.last_activity, w.last_activity) AS last_activity,
                    CASE WHEN COALESCE(b.running_jobs, 0) > 0 THEN 'running'
                         WHEN COALESCE(b.queued_jobs, 0) > 0 OR COALESCE(w.n, 0) > 0 THEN 'waiting'
                         WHEN b.latest_status = 'failed' THEN 'failed'
                         WHEN b.latest_status = 'cancelled' THEN 'cancelled'
                         WHEN b.latest_status = 'succeeded' THEN 'complete'
                         ELSE 'scheduled' END AS status
             FROM keys k
             LEFT JOIN by_key b ON b.template_key = k.template_key
             LEFT JOIN waiting w ON w.template_key = k.template_key
             LEFT JOIN sched sc ON sc.template_key = k.template_key
             LEFT JOIN patterns pt ON pt.template_key = k.template_key
             LEFT JOIN latest l ON l.template_key = k.template_key
         )
         SELECT template_key, template_id, name, destination_url, jobs, running_jobs, planned,
                jobs_without_size, migrated, failed, unresolved, reconciled, finished_at,
                latest_source, source_pattern, waiting_runs, waiting_reason, waiting_file,
                next_run_at, status, count(*) OVER () AS total
         FROM obj
         ORDER BY CASE status WHEN 'running' THEN 0 WHEN 'failed' THEN 1 WHEN 'waiting' THEN 2
                              WHEN 'scheduled' THEN 3 WHEN 'cancelled' THEN 4 ELSE 5 END,
                  last_activity DESC NULLS LAST, name, template_key
         LIMIT $3 OFFSET $4"
    ))
    .bind(org)
    .bind(campaign)
    .bind(page_size)
    .bind((page - 1) * page_size)
    .fetch_all(db)
    .await?;
    let total = match rows.first() {
        Some(r) => r.total,
        // Past the last page: report the real total.
        None if page > 1 => return Box::pin(business_objects(db, org, campaign, 1, 1, eta))
            .await
            .map(
                |v| json!({"items": [], "total": v["total"], "page": page, "page_size": page_size}),
            ),
        None => 0,
    };
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let planned = r.planned.unwrap_or(0);
            let migrated = r.migrated.unwrap_or(0);
            let reconciled = r.reconciled.unwrap_or(0);
            let known = planned > 0 && r.jobs_without_size == 0;
            let pct = |n: i64| {
                known.then(|| (((n as f64 / planned as f64) * 1000.0).round() / 10.0).min(100.0))
            };
            let (eta_status, eta_at) = match (r.status.as_str(), eta.get(&r.template_key)) {
                ("running", Some((true, at))) => ("available", *at),
                ("running", Some((false, at))) => ("uncertain", *at),
                ("running", None) => ("uncertain", None),
                _ => ("unavailable", None),
            };
            let last_file = r
                .latest_source
                .as_ref()
                .and_then(source_file_name)
                .or(r.waiting_file.clone());
            json!({
                "template_key": r.template_key,
                "template_id": r.template_id,
                "name": r.name.unwrap_or_else(|| r.template_key.clone()),
                "source_pattern": r.source_pattern,
                "last_file": last_file,
                "destination_host": r.destination_url.as_deref().and_then(destination_host),
                "jobs": r.jobs,
                "running_jobs": r.running_jobs,
                "planned": planned,
                "planned_known": known,
                "migrated": migrated,
                "reconciled": reconciled,
                "failed": r.failed.unwrap_or(0),
                "unresolved": r.unresolved.unwrap_or(0),
                "migrated_pct": pct(migrated),
                "reconciled_pct": pct(reconciled),
                "status": r.status,
                "finished_at": r.finished_at,
                "eta": {"status": eta_status, "completes_at": eta_at},
                "waiting_runs": r.waiting_runs,
                "waiting_reason": r.waiting_reason,
                "next_run_at": r.next_run_at,
            })
        })
        .collect();
    Ok(json!({"items": items, "total": total, "page": page, "page_size": page_size}))
}

/// File name of a job's source: the archive stage file, the upload's name or
/// the object key's base name.
fn source_file_name(source: &Value) -> Option<String> {
    ["batch_stage_file", "filename", "key"]
        .iter()
        .filter_map(|k| source.get(*k).and_then(Value::as_str))
        .find(|s| !s.is_empty())
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s).to_string())
}

/// Host of a destination URL template ("https://crs.example/api/{id}" →
/// "crs.example"); templated hosts are returned as written.
fn destination_host(url: &str) -> Option<String> {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            return Some(match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            });
        }
    }
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    (!host.is_empty()).then(|| host.to_string())
}

#[derive(sqlx::FromRow)]
struct AttentionRun {
    id: i64,
    plan_id: i64,
    plan: String,
    step: Option<String>,
    reason: Option<String>,
    filename: Option<String>,
    status: String,
}

/// "Needs attention": blocked packages and plan steps with their reason,
/// records awaiting correction, and stalled or at-risk jobs. Destination
/// outages are not derived here.
async fn attention_items(
    db: &PgPool,
    org: i64,
    campaign: Option<i64>,
    failed: i64,
    unresolved: i64,
    risk: &[Value],
) -> sqlx::Result<Value> {
    let mut items: Vec<Value> = Vec::new();
    let runs: Vec<AttentionRun> = sqlx::query_as(
        "SELECT pr.id, pr.plan_id, p.name AS plan, COALESCE(ps.label, pr.step_key) AS step,
                    pr.reason, pr.filename, pr.status
             FROM plan_runs pr
             JOIN plans p ON p.id = pr.plan_id
             LEFT JOIN plan_steps ps ON ps.plan_id = pr.plan_id AND ps.step_key = pr.step_key
             WHERE pr.org_id = $1 AND ($2::bigint IS NULL OR pr.campaign_id = $2)
               AND ((pr.status = 'waiting' AND pr.blocked) OR pr.status = 'failed')
             ORDER BY pr.status = 'failed' DESC, pr.updated_at DESC
             LIMIT $3",
    )
    .bind(org)
    .bind(campaign)
    .bind(ATTENTION_ITEMS as i64)
    .fetch_all(db)
    .await?;
    for run in runs {
        let AttentionRun {
            id,
            plan_id,
            plan,
            step,
            reason,
            filename,
            status,
        } = run;
        let step = step.unwrap_or_else(|| filename.unwrap_or_else(|| "A file".into()));
        let title = if status == "failed" {
            format!("{step} failed in {plan}")
        } else {
            format!("{step} is blocked in {plan}")
        };
        items.push(json!({
            "kind": "plan_step", "tone": if status == "failed" { "fail" } else { "warn" },
            "id": id, "title": title,
            "detail": reason.unwrap_or_else(|| "Waiting for a prerequisite that failed.".into()),
            "href": format!("/plans/{plan_id}"),
        }));
    }
    let packages: Vec<(i64, Option<String>, String, Option<String>)> = sqlx::query_as(
        "SELECT id, COALESCE(NULLIF(batch_key, ''), source_ref->>'key'), status::text, error_message
         FROM batches
         WHERE org_id = $1 AND ($2::bigint IS NULL OR campaign_id = $2)
           AND status IN ('failed', 'partial', 'quarantined')
         ORDER BY updated_at DESC LIMIT $3",
    )
    .bind(org)
    .bind(campaign)
    .bind(ATTENTION_ITEMS as i64)
    .fetch_all(db)
    .await?;
    for (id, name, status, error) in packages {
        let name = name
            .map(|n| n.rsplit('/').next().unwrap_or(&n).to_string())
            .unwrap_or_else(|| format!("Package #{id}"));
        items.push(json!({
            "kind": "package", "tone": "fail", "id": id,
            "title": format!("Package {name} is {status}"),
            "detail": error.unwrap_or_else(|| "One or more of its files did not complete.".into()),
            "href": format!("/batches/{id}"),
        }));
    }
    if failed + unresolved > 0 {
        let detail = match (failed, unresolved) {
            (f, 0) => format!("{f} failed record{} awaiting correction.", plural(f)),
            (0, u) => format!(
                "{u} record{} with an unknown destination effect.",
                plural(u)
            ),
            (f, u) => format!("{f} failed, {u} with an unknown destination effect."),
        };
        let n = failed + unresolved;
        items.push(json!({
            "kind": "records", "tone": "warn",
            "title": format!("{n} record{} need{} attention", plural(n), if n == 1 { "s" } else { "" }),
            "detail": detail, "href": "/exceptions",
        }));
    }
    for job in risk {
        let id = job["job_id"].as_i64().unwrap_or(0);
        let detail = if job["stalled_since"].is_null() {
            job["sla"]["reason"]
                .as_str()
                .unwrap_or("Completion target at risk.")
                .to_string()
        } else {
            "No progress recently: the job may be stalled.".to_string()
        };
        items.push(json!({
            "kind": "job", "tone": "warn", "id": id,
            "title": format!("Job #{id} {}", if job["stalled_since"].is_null() { "may miss its target" } else { "is stalled" }),
            "detail": detail, "href": format!("/jobs/{id}"),
        }));
    }
    let total = items.len();
    items.truncate(ATTENTION_ITEMS);
    Ok(json!({
        "failed_rows": failed,
        "unresolved_rows": unresolved,
        "total": total,
        "items": items,
        "destination_outages": null,
    }))
}

fn plural(n: i64) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_hosts() {
        assert_eq!(
            destination_host("https://crs.example.test/api/profiles").as_deref(),
            Some("crs.example.test")
        );
        assert_eq!(
            destination_host("http://localhost:18099/guests/{id}").as_deref(),
            Some("localhost:18099")
        );
        assert_eq!(
            destination_host("{{base}}/guests").as_deref(),
            Some("{{base}}")
        );
        assert_eq!(destination_host(""), None);
    }

    #[test]
    fn source_names() {
        assert_eq!(
            source_file_name(&json!({"key": "uploads/a/guests.csv"})).as_deref(),
            Some("guests.csv")
        );
        assert_eq!(
            source_file_name(&json!({"filename": "x.csv", "key": "k/y.csv"})).as_deref(),
            Some("x.csv")
        );
        assert_eq!(source_file_name(&json!({})), None);
    }
}
