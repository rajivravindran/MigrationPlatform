//! Executive summary (P7): server-side numbers over every job of the
//! organization, derived from canonical row outcomes (`totals_json`, counted
//! once per source row, so retries never inflate progress), plus measured
//! throughput, ETA honesty, SLA/stall risk and notification health.
//!
//! Every installation is one environment (P1), so totals are for this
//! installation; `?campaign_id=` narrows jobs, packages and plan runs to one
//! campaign. Notification health stays organization-wide.

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::ApiResult;
use crate::middleware::auth::AuthUser;
use crate::notifications;
use crate::progress::{self, JobProgressRow, JOB_PROGRESS_SELECT};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/reports/executive", get(executive))
}

#[derive(sqlx::FromRow)]
struct JobTotals {
    jobs: i64,
    active: i64,
    running: i64,
    paused: i64,
    succeeded_jobs: i64,
    failed_jobs: i64,
    cancelled_jobs: i64,
    read_rows: Option<i64>,
    processed_rows: Option<i64>,
    failed_rows: Option<i64>,
    unresolved_rows: Option<i64>,
    reconciled_rows: Option<i64>,
    planned_rows: Option<i64>,
    jobs_without_size: i64,
}

#[derive(Debug, Deserialize)]
struct ReportQuery {
    /// Only jobs, packages and plan runs recorded in this campaign.
    campaign_id: Option<i64>,
}

async fn executive(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ReportQuery>,
) -> ApiResult<Json<Value>> {
    let org = claims.org;
    let campaign = q.campaign_id;
    let now = Utc::now();
    let t: JobTotals = sqlx::query_as(
        "SELECT count(*) AS jobs,
                count(*) FILTER (WHERE status IN ('pending', 'running', 'paused')) AS active,
                count(*) FILTER (WHERE status = 'running') AS running,
                count(*) FILTER (WHERE status = 'paused') AS paused,
                count(*) FILTER (WHERE status = 'succeeded') AS succeeded_jobs,
                count(*) FILTER (WHERE status = 'failed') AS failed_jobs,
                count(*) FILTER (WHERE status = 'cancelled') AS cancelled_jobs,
                sum(notify_json_count(totals_json->'total'))::bigint AS read_rows,
                sum(notify_json_count(totals_json->'processed'))::bigint AS processed_rows,
                sum(notify_json_count(totals_json->'failed'))::bigint AS failed_rows,
                sum(notify_json_count(totals_json->'unresolved'))::bigint AS unresolved_rows,
                sum(notify_json_count(totals_json->'processed')) FILTER (WHERE status = 'succeeded')::bigint AS reconciled_rows,
                sum(COALESCE(expected_rows,
                    CASE WHEN status = 'succeeded' THEN notify_json_count(totals_json->'total') END))::bigint AS planned_rows,
                count(*) FILTER (WHERE expected_rows IS NULL AND status <> 'succeeded') AS jobs_without_size
         FROM jobs WHERE org_id = $1 AND ($2::bigint IS NULL OR campaign_id = $2)",
    )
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
    for row in &active {
        let s = samples.remove(&row.id).unwrap_or_default();
        let p = progress::job_progress(row, &s, now, interval);
        if row.status == "running" {
            if let Some(r) = p.throughput.committed_rows_per_sec {
                committed_rate += r;
                measured += 1;
            }
            if p.eta.status == "available" {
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

    let trend: Vec<(DateTime<Utc>, Option<i64>)> = sqlx::query_as(
        "SELECT date_trunc('hour', sampled_at) AS hour, sum(GREATEST(committed_rows - prev, 0))::bigint
         FROM (
             SELECT s.sampled_at, s.committed_rows,
                    lag(s.committed_rows) OVER (PARTITION BY s.job_id ORDER BY s.sampled_at) AS prev
             FROM job_progress_samples s JOIN jobs j ON j.id = s.job_id
             WHERE j.org_id = $1 AND ($2::bigint IS NULL OR j.campaign_id = $2)
               AND s.sampled_at > now() - interval '24 hours'
         ) x
         WHERE prev IS NOT NULL
         GROUP BY 1 ORDER BY 1",
    )
    .bind(org)
    .bind(campaign)
    .fetch_all(&state.db)
    .await?;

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

    let planned = t.planned_rows.unwrap_or(0);
    let reconciled = t.reconciled_rows.unwrap_or(0);
    Ok(Json(json!({
        "generated_at": now,
        "scope": "organization",
        "jobs": {
            "total": t.jobs, "active": t.active, "running": t.running, "paused": t.paused,
            "succeeded": t.succeeded_jobs, "failed": t.failed_jobs, "cancelled": t.cancelled_jobs,
        },
        "rows": {
            "planned": planned,
            "jobs_without_known_size": t.jobs_without_size,
            "read": t.read_rows.unwrap_or(0),
            "processed": t.processed_rows.unwrap_or(0),
            "failed": t.failed_rows.unwrap_or(0),
            "unresolved": t.unresolved_rows.unwrap_or(0),
            "reconciled": reconciled,
            "reconciled_pct": if planned > 0 && t.jobs_without_size == 0 {
                Some(((reconciled as f64 / planned as f64) * 1000.0).round() / 10.0)
            } else { None },
        },
        "throughput": {
            "committed_rows_per_sec": (committed_rate * 100.0).round() / 100.0,
            "running_jobs": running,
            "measured_jobs": measured,
            "window_seconds": progress::WINDOW_SECS,
            "hourly_committed_rows": trend.into_iter().map(|(h, n)| json!({"hour": h, "rows": n.unwrap_or(0)})).collect::<Vec<_>>(),
        },
        "eta": overall_eta,
        "risk": {
            "sla": sla_counts,
            "stalled_jobs": stalled,
            "jobs": attention,
        },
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
