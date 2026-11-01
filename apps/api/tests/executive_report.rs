//! DEF-003/004/005: the executive report says what was migrated (per
//! business object), counts as reconciled only rows matched by a job's
//! current completed reconciliation run, and puts every committed row in
//! the hour and day it was committed, however short the job.
//! Run with: `cargo test -p migration-api --test executive_report -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};

async fn job(h: &Harness, template: i64, status: &str, key: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, started_at)
         VALUES ($1, $2, 1, jsonb_build_object('type', 'minio', 'key', $4::text), $3::job_status, now())
         RETURNING id",
    )
    .bind(h.a.id)
    .bind(template)
    .bind(status)
    .bind(key)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

async fn finish(h: &Harness, job: i64, status: &str, totals: Value) {
    sqlx::query(
        "UPDATE jobs SET status = $2::job_status, totals_json = $3, expected_rows = ($3->>'total')::bigint,
                finished_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(job)
    .bind(status)
    .bind(totals)
    .execute(&h.db)
    .await
    .unwrap();
}

/// Record a reconciliation run and, when `publish`, make it the job's current one.
async fn reconcile(
    h: &Harness,
    job: i64,
    revision: i64,
    status: &str,
    matched: i64,
    publish: bool,
) {
    sqlx::query(
        "INSERT INTO reconciliation_runs (org_id, job_id, revision, outcome_revision, mode, status, verdict, counts_json, finished_at)
         VALUES ($1, $2, $3, 0, 'receipt', $4, CASE WHEN $4 = 'completed' THEN 'clean' END,
                 jsonb_build_object('expected', 8, 'matched', $5::bigint), now())",
    )
    .bind(h.a.id)
    .bind(job)
    .bind(revision)
    .bind(status)
    .bind(matched)
    .execute(&h.db)
    .await
    .unwrap();
    if publish {
        sqlx::query("UPDATE jobs SET reconciliation_revision = $2 WHERE id = $1")
            .bind(job)
            .bind(revision)
            .execute(&h.db)
            .await
            .unwrap();
    }
}

async fn sample(h: &Harness, job: i64, ago_secs: i64, committed: i64) {
    sqlx::query(
        "INSERT INTO job_progress_samples (job_id, sampled_at, committed_rows, settled_rows)
         VALUES ($1, now() - make_interval(secs => $2), $3, $3)",
    )
    .bind(job)
    .bind(ago_secs as f64)
    .bind(committed)
    .execute(&h.db)
    .await
    .unwrap();
}

async fn report(h: &Harness, query: &str) -> Value {
    let (status, body) = h
        .call(&h.a, "GET", &format!("/reports/executive{query}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn hourly_total(r: &Value) -> i64 {
    r["throughput"]["hourly_committed_rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["rows"].as_i64().unwrap())
        .sum()
}

fn today(r: &Value) -> i64 {
    let days = r["throughput"]["daily_committed_rows"].as_array().unwrap();
    assert_eq!(days.len(), 7, "{days:?}");
    assert_eq!(days[6]["today"], true);
    days[6]["rows"].as_i64().unwrap()
}

#[tokio::test]
#[ignore] // requires docker
async fn reconciled_counts_only_matched_rows_of_the_current_completed_run() {
    let h = setup().await;
    sqlx::query(
        "UPDATE rule_templates SET name = 'CRS guests',
                schema_json = '{\"destination\": {\"type\": \"http\", \"method\": \"POST\", \"url\": \"https://crs.example.test/api/guests\"}}'
         WHERE id = $1",
    )
    .bind(h.a.template_id)
    .execute(&h.db)
    .await
    .unwrap();

    // A clean migration that was never reconciled (DEF-004 acceptance 1).
    let j = job(&h, h.a.template_id, "running", "uploads/u/guests.csv").await;
    finish(
        &h,
        j,
        "succeeded",
        json!({"processed": 8, "failed": 0, "unresolved": 0, "total": 8}),
    )
    .await;
    let r = report(&h, "").await;
    assert_eq!(r["rows"]["planned"], 8);
    assert_eq!(r["rows"]["migrated"], 8);
    assert_eq!(r["rows"]["reconciled"], 0, "{}", r["rows"]);
    assert_eq!(r["rows"]["reconciled_pct"], 0.0);
    assert_eq!(r["rows"]["not_yet_reconciled"], 8);
    assert_eq!(r["rows"]["completed_clean"], 8);
    assert_eq!(r["jobs"]["reconciled"], 0);
    assert_eq!(r["forecast"]["status"], "complete");

    // DEF-003: the overview names what was migrated, to where, and how.
    let objects = &r["objects"];
    assert_eq!(objects["total"], 1, "{objects}");
    let o = &objects["items"][0];
    assert_eq!(o["name"], "CRS guests");
    assert_eq!(o["template_key"], "rt_customers");
    assert_eq!(o["template_id"], h.a.template_id);
    assert_eq!(o["last_file"], "guests.csv");
    assert_eq!(o["destination_host"], "crs.example.test");
    assert_eq!(o["planned"], 8);
    assert_eq!(o["migrated_pct"], 100.0);
    assert_eq!(o["reconciled_pct"], 0.0);
    assert_eq!(o["status"], "complete");
    assert!(o["finished_at"].is_string());

    // A run in progress or gone stale does not count.
    reconcile(&h, j, 1, "stale", 8, false).await;
    assert_eq!(report(&h, "").await["rows"]["reconciled"], 0);

    // A clean reconciliation: 100% (acceptance 2).
    reconcile(&h, j, 2, "completed", 8, true).await;
    let r = report(&h, "").await;
    assert_eq!(r["rows"]["reconciled"], 8);
    assert_eq!(r["rows"]["reconciled_pct"], 100.0);
    assert_eq!(r["jobs"]["reconciled"], 1);
    assert_eq!(r["objects"]["items"][0]["reconciled_pct"], 100.0);

    // A later run with discrepancies lowers it (acceptance 3).
    reconcile(&h, j, 3, "completed", 6, true).await;
    let r = report(&h, "").await;
    assert_eq!(r["rows"]["reconciled"], 6);
    assert_eq!(r["rows"]["reconciled_pct"], 75.0);

    // A second business object, failed, pages separately and sorts first.
    let other: i64 = sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
         VALUES ($1, 'rt_rates', 1, 'Rate plans', '{\"steps\": [{\"name\": \"a\", \"destination\": {\"url\": \"http://rates.example.test:8443/r\"}}]}', true)
         RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let f = job(&h, other, "running", "uploads/u/rates.xml").await;
    finish(
        &h,
        f,
        "failed",
        json!({"processed": 3, "failed": 1, "unresolved": 0, "total": 4}),
    )
    .await;
    let r = report(&h, "?objects_page_size=1").await;
    assert_eq!(r["objects"]["total"], 2);
    assert_eq!(r["objects"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(r["objects"]["items"][0]["name"], "Rate plans");
    assert_eq!(r["objects"]["items"][0]["status"], "failed");
    assert_eq!(
        r["objects"]["items"][0]["destination_host"],
        "rates.example.test:8443"
    );
    let p2 = report(&h, "?objects_page_size=1&objects_page=2").await;
    assert_eq!(p2["objects"]["items"][0]["name"], "CRS guests");
    let p9 = report(&h, "?objects_page_size=1&objects_page=9").await;
    assert_eq!(p9["objects"]["total"], 2);
    assert!(p9["objects"]["items"].as_array().unwrap().is_empty());

    assert_eq!(r["rows"]["needs_attention"], 1);
    let attention = r["attention"]["items"].as_array().unwrap();
    assert!(
        attention.iter().any(|i| i["kind"] == "records"),
        "{attention:?}"
    );

    // Campaign scope: a new campaign has none of it.
    let (_, wave) = h
        .call(&h.a, "POST", "/campaigns", Some(json!({"name": "Wave 2"})))
        .await;
    let scoped = report(&h, &format!("?campaign_id={}", wave["id"])).await;
    assert_eq!(scoped["objects"]["total"], 0);
    assert_eq!(scoped["rows"]["reconciled"], 0);
}

#[tokio::test]
#[ignore] // requires docker
async fn committed_rows_include_one_sample_and_unsampled_jobs_without_double_counting() {
    let h = setup().await;

    // A running job with a single sample: counted from zero (DEF-005).
    let one = job(&h, h.a.template_id, "running", "uploads/u/one.csv").await;
    sample(&h, one, 30, 5).await;
    let r = report(&h, "").await;
    assert_eq!(hourly_total(&r), 5, "{}", r["throughput"]);
    assert_eq!(today(&r), 5);

    // A job that finished before any sample was taken.
    let quick = job(&h, h.a.template_id, "running", "uploads/u/quick.csv").await;
    finish(
        &h,
        quick,
        "succeeded",
        json!({"processed": 8, "failed": 0, "unresolved": 0, "total": 8}),
    )
    .await;
    assert_eq!(hourly_total(&report(&h, "").await), 13);

    // A sampled job whose last sample equals its final count, plus a final
    // sample at the finish: its rows are counted once.
    let long = job(&h, h.a.template_id, "running", "uploads/u/long.csv").await;
    sample(&h, long, 120, 3).await;
    sample(&h, long, 60, 7).await;
    finish(
        &h,
        long,
        "succeeded",
        json!({"processed": 10, "failed": 0, "unresolved": 0, "total": 10}),
    )
    .await;
    let r = report(&h, "").await;
    assert_eq!(hourly_total(&r), 23, "{}", r["throughput"]);
    sample(&h, long, 0, 10).await;
    let r = report(&h, "").await;
    assert_eq!(hourly_total(&r), 23, "{}", r["throughput"]);
    assert_eq!(today(&r), 23);

    // A job that started before the window counts only what it committed
    // inside it.
    let old = job(&h, h.a.template_id, "running", "uploads/u/old.csv").await;
    sqlx::query("UPDATE jobs SET started_at = now() - interval '30 hours' WHERE id = $1")
        .bind(old)
        .execute(&h.db)
        .await
        .unwrap();
    sample(&h, old, 26 * 3600, 100).await;
    sample(&h, old, 600, 140).await;
    let r = report(&h, "").await;
    assert_eq!(hourly_total(&r), 63, "{}", r["throughput"]);

    // Day buckets follow the requested time zone; an unknown zone is UTC.
    let r = report(&h, "?tz=Asia/Kolkata").await;
    assert_eq!(r["time_zone"], "Asia/Kolkata");
    let r = report(&h, "?tz=Not/AZone").await;
    assert_eq!(r["time_zone"], "UTC");
}
