//! Events derived from progress rather than from a state change: a running
//! job that made no progress for the organization's stall threshold, and a
//! job whose template SLA is at risk or breached. Each is recorded once per
//! episode through the same `notify_record_event` function the triggers use.

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::progress::{self, JobProgressRow, JOB_PROGRESS_SELECT};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct MonitorStats {
    pub stalled: usize,
    pub sla: usize,
}

async fn record_event(
    db: &PgPool,
    org_id: i64,
    event_type: &str,
    job_id: i64,
    dedupe_key: &str,
    facts: &Value,
) -> sqlx::Result<()> {
    sqlx::query("SELECT notify_record_event($1, $2, 'job', $3, $4, $5)")
        .bind(org_id)
        .bind(event_type)
        .bind(job_id)
        .bind(dedupe_key)
        .bind(facts)
        .execute(db)
        .await?;
    Ok(())
}

/// Job facts shared by stall and SLA events.
async fn job_facts(db: &PgPool, job_id: i64) -> sqlx::Result<Value> {
    let facts: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'status', j.status::text,
             'processed', notify_json_count(j.totals_json->'processed'),
             'failed', notify_json_count(j.totals_json->'failed'),
             'unresolved', notify_json_count(j.totals_json->'unresolved'),
             'total', notify_json_count(j.totals_json->'total'),
             'template', rt.name,
             'template_key', rt.template_key,
             'template_version', j.rule_template_version,
             'source_filename', COALESCE(NULLIF(j.source_ref->>'filename', ''),
                 NULLIF(regexp_replace(COALESCE(j.source_ref->>'key', ''), '^.*/', ''), '')),
             'batch_id', j.batch_id)
         FROM jobs j LEFT JOIN rule_templates rt ON rt.id = j.rule_template_id
         WHERE j.id = $1",
    )
    .bind(job_id)
    .fetch_optional(db)
    .await?;
    Ok(facts.unwrap_or_else(|| json!({})))
}

fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            b.insert(k.clone(), v.clone());
        }
    }
    base
}

/// Record `job.stalled` and `job.sla_at_risk` events that are due.
pub async fn monitor_tick(
    db: &PgPool,
    now: DateTime<Utc>,
    sample_interval_secs: u64,
) -> sqlx::Result<MonitorStats> {
    let mut stats = MonitorStats::default();

    // Stalls: one event per stall episode (identified by when progress
    // last moved).
    let stalled: Vec<(i64, i64, DateTime<Utc>, i32)> = sqlx::query_as(
        "SELECT j.id, j.org_id, p.last_progress_at, COALESCE(ns.stall_minutes, $2)
         FROM jobs j
         JOIN job_progress p ON p.job_id = j.id
         LEFT JOIN notification_settings ns ON ns.org_id = j.org_id
         WHERE j.status = 'running'
           AND j.queue_state IS DISTINCT FROM 'queued'
           AND p.last_progress_at < $1 - make_interval(mins => COALESCE(ns.stall_minutes, $2))
           AND NOT EXISTS (
               SELECT 1 FROM notification_events e
               WHERE e.dedupe_key = 'job.stalled:' || j.id || ':' || floor(extract(epoch FROM p.last_progress_at))::bigint)",
    )
    .bind(now)
    .bind(progress::DEFAULT_STALL_MINUTES)
    .fetch_all(db)
    .await?;
    for (job_id, org_id, since, threshold) in stalled {
        let key = format!("job.stalled:{job_id}:{}", since.timestamp());
        let minutes = (now - since).num_minutes().max(threshold as i64);
        let facts = merge(
            job_facts(db, job_id).await?,
            json!({ "stalled_minutes": minutes, "last_progress_at": since.to_rfc3339() }),
        );
        record_event(db, org_id, "job.stalled", job_id, &key, &facts).await?;
        stats.stalled += 1;
    }

    // SLA: active jobs whose template has a target.
    let rows: Vec<JobProgressRow> = sqlx::query_as(&format!(
        "{JOB_PROGRESS_SELECT}
         WHERE j.status IN ('pending', 'running', 'paused') AND sla.target_seconds IS NOT NULL"
    ))
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(stats);
    }
    let running: Vec<i64> = rows
        .iter()
        .filter(|r| r.status == "running")
        .map(|r| r.id)
        .collect();
    let mut samples = progress::load_samples(
        db,
        &running,
        now - Duration::seconds(progress::WINDOW_SECS * 2),
    )
    .await?;
    for row in rows {
        let s = samples.remove(&row.id).unwrap_or_default();
        let p = progress::job_progress(&row, &s, now, sample_interval_secs);
        let Some(sla) = p.sla else { continue };
        if !matches!(sla.state, "at_risk" | "breached") {
            continue;
        }
        // Once per state per job: at risk, then (possibly) breached.
        let key = format!(
            "job.sla_at_risk:{}:{}:{}",
            row.id,
            sla.state,
            row.created_at.timestamp()
        );
        let seen: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM notification_events WHERE dedupe_key = $1)",
        )
        .bind(&key)
        .fetch_one(db)
        .await?;
        if seen {
            continue;
        }
        let facts = merge(
            job_facts(db, row.id).await?,
            json!({
                "sla_state": sla.state,
                "sla_reason": sla.reason,
                "sla_target_seconds": sla.target_seconds,
                "sla_deadline": sla.deadline.to_rfc3339(),
            }),
        );
        record_event(db, row.org_id, "job.sla_at_risk", row.id, &key, &facts).await?;
        stats.sla += 1;
    }
    Ok(stats)
}
