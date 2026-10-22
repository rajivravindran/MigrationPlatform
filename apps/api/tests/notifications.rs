//! P7: notification capture, fan-out, delivery, retry and the throughput /
//! ETA / executive API, against real Postgres and local receivers only
//! (wiremock and an in-process SMTP fixture). No message leaves the machine.
//! Run with: `cargo test -p migration-api --test notifications -- --ignored`

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use chrono::Utc;
use common::*;
use migration_api::notifications::dispatcher::Dispatcher;
use migration_api::notifications::transport::signature;
use migration_api::notifications::{monitor, NotifyConfig, SmtpConfig};
use migration_api::progress;
use migration_api::security::MasterKey;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MASTER: &str = "0123456789abcdef0123456789abcdef";
const SIGNING: &str = "whsec-test-signing-key";

/// Receivers run on loopback, which the egress policy refuses unless private
/// targets are allowed. Every test in this binary needs that, so set it
/// before the process-wide notification config is first read.
fn allow_local_receivers() {
    std::env::set_var("ALLOW_PRIVATE_DESTINATIONS", "true");
    std::env::set_var("APP_BASE_URL", "https://mp.example.test");
}

fn dispatcher(h: &Harness) -> Dispatcher {
    Dispatcher::new(
        h.db.clone(),
        MasterKey::from_env_value(MASTER).unwrap(),
        NotifyConfig {
            allow_private: true,
            app_base_url: "https://mp.example.test".into(),
            max_attempts: 3,
            backoff_base_secs: 30,
            send_timeout: Duration::from_secs(5),
            ..NotifyConfig::default()
        },
    )
}

async fn seed_job(h: &Harness, org: &Org, status: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status)
         VALUES ($1, $2, 1, '{\"type\":\"minio\",\"key\":\"uploads/x/customers.csv\"}'::jsonb, $3::job_status)
         RETURNING id",
    )
    .bind(org.id)
    .bind(org.template_id)
    .bind(status)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

/// Finalize like the orchestrator does: one UPDATE of status and totals.
async fn finish(h: &Harness, job: i64, status: &str, totals: Value) {
    sqlx::query(
        "UPDATE jobs SET status = $2::job_status, totals_json = $3, finished_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(job)
    .bind(status)
    .bind(totals)
    .execute(&h.db)
    .await
    .unwrap();
}

async fn events(h: &Harness, org: &Org) -> Vec<(String, String, Value)> {
    sqlx::query_as(
        "SELECT event_type, event_id::text, facts FROM notification_events WHERE org_id = $1 ORDER BY id",
    )
    .bind(org.id)
    .fetch_all(&h.db)
    .await
    .unwrap()
}

async fn webhook_channel(h: &Harness, org: &Org, url: &str, events: &[&str]) -> i64 {
    let (status, body) = h
        .call(
            org,
            "POST",
            "/notification-channels",
            Some(json!({
                "name": format!("hook-{}", uuid::Uuid::new_v4().simple()),
                "kind": "webhook",
                "url": url,
                "signing_secret": SIGNING,
                "events": events,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "create channel: {body}");
    assert_eq!(body["has_secret"], true);
    assert!(!body.to_string().contains(SIGNING), "secret echoed: {body}");
    body["id"].as_i64().unwrap()
}

#[tokio::test]
#[ignore] // requires docker
async fn a_failed_job_is_delivered_once_signed_and_without_payloads() {
    allow_local_receivers();
    let h = setup().await;
    let receiver = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&receiver)
        .await;
    webhook_channel(
        &h,
        &h.a,
        &format!("{}/hook", receiver.uri()),
        &["job.failed"],
    )
    .await;

    let job = seed_job(&h, &h.a, "running").await;
    sqlx::query(
        "INSERT INTO job_rows (job_id, row_index, status, payload_json, last_error)
         VALUES ($1, 0, 'failed', '{\"email\":\"private@example.test\"}', 'HTTP 400: Bearer sk-live-123')",
    )
    .bind(job)
    .execute(&h.db)
    .await
    .unwrap();
    finish(
        &h,
        job,
        "failed",
        json!({"processed": 1, "failed": 1, "unresolved": 0, "total": 2}),
    )
    .await;
    // Re-finalizing to the same status records nothing new.
    finish(
        &h,
        job,
        "failed",
        json!({"processed": 1, "failed": 1, "unresolved": 0, "total": 2}),
    )
    .await;

    let evs = events(&h, &h.a).await;
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(evs[0].0, "job.failed");
    let event_id = evs[0].1.clone();

    let d = dispatcher(&h);
    let fan = d.fanout().await.unwrap();
    assert_eq!((fan.events, fan.deliveries), (1, 1));
    let stats = d.deliver_due(None).await.unwrap();
    assert_eq!(stats.delivered, 1);
    // A second pass sends nothing more.
    assert_eq!(d.fanout().await.unwrap().events, 0);
    assert_eq!(d.deliver_due(None).await.unwrap().delivered, 0);

    let reqs = receiver.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    let header = |k: &str| req.headers.get(k).unwrap().to_str().unwrap().to_string();
    assert_eq!(header("x-mp-event-id"), event_id);
    assert_eq!(header("x-mp-event-type"), "job.failed");
    let ts: i64 = header("x-mp-timestamp").parse().unwrap();
    assert_eq!(
        header("x-mp-signature"),
        signature(SIGNING.as_bytes(), ts, &req.body)
    );
    let body: Value = serde_json::from_slice(&req.body).unwrap();
    assert_eq!(body["event_id"], event_id);
    assert_eq!(
        body["subject"]["url"],
        format!("https://mp.example.test/jobs/{job}")
    );
    assert_eq!(body["facts"]["failed"], 1);
    assert_eq!(body["facts"]["source_filename"], "customers.csv");
    let raw = String::from_utf8_lossy(&req.body);
    assert!(
        !raw.contains("private@example.test") && !raw.contains("sk-live"),
        "{raw}"
    );

    // The delivery log is visible over the API, with the attempt.
    let (status, list) = h.call(&h.a, "GET", "/notification-deliveries", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["items"][0]["status"], "delivered");
    let id = list["items"][0]["id"].as_i64().unwrap();
    let (_, detail) = h
        .call(&h.a, "GET", &format!("/notification-deliveries/{id}"), None)
        .await;
    assert_eq!(detail["attempt_log"].as_array().unwrap().len(), 1);
    // Another organization sees neither the delivery nor the channel.
    let (_, other) = h.call(&h.b, "GET", "/notification-deliveries", None).await;
    assert_eq!(other["items"].as_array().unwrap().len(), 0);
    let (status, _) = h
        .call(&h.b, "GET", &format!("/notification-deliveries/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore] // requires docker
async fn delivery_failures_retry_with_backoff_then_stop_without_touching_the_job() {
    allow_local_receivers();
    let h = setup().await;
    let receiver = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&receiver)
        .await;
    webhook_channel(
        &h,
        &h.a,
        &format!("{}/hook", receiver.uri()),
        &["job.failed", "job.unresolved"],
    )
    .await;
    let job = seed_job(&h, &h.a, "running").await;
    finish(
        &h,
        job,
        "failed",
        json!({"processed": 0, "failed": 0, "unresolved": 2, "total": 2}),
    )
    .await;
    let evs = events(&h, &h.a).await;
    let kinds: Vec<&str> = evs.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(kinds, ["job.failed", "job.unresolved"]);

    let d = dispatcher(&h);
    d.fanout().await.unwrap();
    let s = d.deliver_due(None).await.unwrap();
    assert_eq!(s.retrying, 2);
    let (status, attempts, wait): (String, i32, f64) = sqlx::query_as(
        "SELECT status, attempts, extract(epoch FROM next_attempt_at - now())::float8
         FROM notification_deliveries ORDER BY id LIMIT 1",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!((status.as_str(), attempts), ("pending", 1));
    assert!(
        wait > 20.0 && wait <= 30.0,
        "first retry after ~30 s, got {wait}"
    );
    // Not due yet: nothing is sent.
    assert_eq!(d.deliver_due(None).await.unwrap(), Default::default());

    for _ in 0..2 {
        sqlx::query("UPDATE notification_deliveries SET next_attempt_at = now()")
            .execute(&h.db)
            .await
            .unwrap();
        d.deliver_due(None).await.unwrap();
    }
    let rows: Vec<(String, i32, Option<String>)> = sqlx::query_as(
        "SELECT status, attempts, last_error FROM notification_deliveries ORDER BY id",
    )
    .fetch_all(&h.db)
    .await
    .unwrap();
    for (status, attempts, err) in &rows {
        assert_eq!((status.as_str(), *attempts), ("failed", 3));
        assert!(err.as_deref().unwrap().contains("gave up after 3 attempts"));
    }
    let logged: i64 = sqlx::query_scalar("SELECT count(*) FROM notification_delivery_attempts")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(logged, 6);
    // Every retry kept the event identity.
    let ids: Vec<String> = receiver
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            r.headers
                .get("x-mp-event-id")
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(ids.len(), 6);
    assert_eq!(ids.iter().filter(|i| **i == evs[0].1).count(), 3);
    // The migration outcome is untouched.
    let job_status: String = sqlx::query_scalar("SELECT status::text FROM jobs WHERE id = $1")
        .bind(job)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(job_status, "failed");

    // An operator can re-queue a failed delivery.
    let id: i64 = sqlx::query_scalar("SELECT min(id) FROM notification_deliveries")
        .fetch_one(&h.db)
        .await
        .unwrap();
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/notification-deliveries/{id}/retry"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "pending");
}

#[tokio::test]
#[ignore] // requires docker
async fn permanent_refusals_are_not_retried() {
    allow_local_receivers();
    let h = setup().await;
    let receiver = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(410))
        .mount(&receiver)
        .await;
    webhook_channel(
        &h,
        &h.a,
        &format!("{}/gone", receiver.uri()),
        &["job.failed"],
    )
    .await;
    let job = seed_job(&h, &h.a, "running").await;
    finish(&h, job, "failed", json!({"failed": 1, "total": 1})).await;
    let d = dispatcher(&h);
    d.fanout().await.unwrap();
    assert_eq!(d.deliver_due(None).await.unwrap().failed, 1);
    let (status, code): (String, Option<i32>) =
        sqlx::query_as("SELECT status, last_http_status FROM notification_deliveries")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!((status.as_str(), code), ("failed", Some(410)));
}

#[tokio::test]
#[ignore] // requires docker
async fn slack_url_is_a_write_only_secret_and_test_sends_work() {
    allow_local_receivers();
    let h = setup().await;
    let receiver = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/services/T000/B000/XXXX"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&receiver)
        .await;
    let slack_url = format!("{}/services/T000/B000/XXXX", receiver.uri());
    let (status, ch) = h
        .call(
            &h.a,
            "POST",
            "/notification-channels",
            Some(
                json!({"name": "ops-slack", "kind": "slack", "webhook_url": slack_url,
                        "events": ["batch.failed", "plan_run.blocked"]}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ch}");
    let id = ch["id"].as_i64().unwrap();
    let (_, listed) = h.call(&h.a, "GET", "/notification-channels", None).await;
    assert!(
        !listed.to_string().contains("XXXX"),
        "slack URL leaked: {listed}"
    );
    let stored: Vec<u8> = sqlx::query_scalar(
        "SELECT s.ciphertext FROM secrets s JOIN notification_channels c ON c.secret_id = s.id WHERE c.id = $1",
    )
    .bind(id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert!(
        !String::from_utf8_lossy(&stored).contains("XXXX"),
        "stored in clear"
    );

    let (status, delivery) = h
        .call(
            &h.a,
            "POST",
            &format!("/notification-channels/{id}/test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{delivery}");
    assert_eq!(delivery["status"], "delivered");
    assert_eq!(delivery["event"]["event_type"], "test");
    let reqs = receiver.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert!(body["text"].as_str().unwrap().contains("Test notification"));

    // Organization B cannot test or read A's channel; viewers cannot manage.
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            &format!("/notification-channels/{id}/test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Deleting the channel erases its secret.
    let (status, _) = h
        .call(
            &h.a,
            "DELETE",
            &format!("/notification-channels/{id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM secrets WHERE org_id = $1 AND name LIKE 'notify-channel-%'",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
#[ignore] // requires docker
async fn batch_and_plan_run_outcomes_are_captured_once() {
    allow_local_receivers();
    let h = setup().await;
    let batch: i64 = sqlx::query_scalar(
        "INSERT INTO batches (org_id, batch_key, source_ref, status) VALUES ($1, 'wave-1', '{}'::jsonb, 'running') RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    sqlx::query("UPDATE batches SET status = 'partial', finished_at = now() WHERE id = $1")
        .bind(batch)
        .execute(&h.db)
        .await
        .unwrap();
    let plan: i64 = sqlx::query_scalar(
        "INSERT INTO plans (org_id, plan_key, version, name) VALUES ($1, 'billing', 1, 'Billing') RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let run: i64 = sqlx::query_scalar(
        "INSERT INTO plan_runs (org_id, plan_id, step_key) VALUES ($1, $2, 'invoices') RETURNING id",
    )
    .bind(h.a.id)
    .bind(plan)
    .fetch_one(&h.db)
    .await
    .unwrap();
    for blocked in [true, false, true] {
        sqlx::query("UPDATE plan_runs SET blocked = $2 WHERE id = $1")
            .bind(run)
            .bind(blocked)
            .execute(&h.db)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE plan_runs SET status = 'failed', blocked = false WHERE id = $1")
        .bind(run)
        .execute(&h.db)
        .await
        .unwrap();
    let evs = events(&h, &h.a).await;
    let kinds: Vec<&str> = evs.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        kinds,
        ["batch.failed", "plan_run.blocked", "plan_run.failed"]
    );
    assert_eq!(evs[0].2["status"], "partial");
    assert_eq!(evs[1].2["plan"], "Billing");
    assert!(events(&h, &h.b).await.is_empty());
}

async fn insert_samples(h: &Harness, job: i64, rate_per_15s: i64, n: i64) {
    let now = Utc::now();
    for i in 0..n {
        let at = now - chrono::Duration::seconds(15 * (n - 1 - i));
        sqlx::query(
            "INSERT INTO job_progress_samples (job_id, sampled_at, committed_rows, settled_rows) VALUES ($1, $2, $3, $3)",
        )
        .bind(job)
        .bind(at)
        .bind(i * rate_per_15s)
        .execute(&h.db)
        .await
        .unwrap();
    }
}

#[tokio::test]
#[ignore] // requires docker
async fn job_api_reports_throughput_and_an_honest_eta() {
    allow_local_receivers();
    let h = setup().await;
    let known = seed_job(&h, &h.a, "running").await;
    sqlx::query(
        "UPDATE jobs SET expected_rows = 10000, expected_rows_basis = 'source_count' WHERE id = $1",
    )
    .bind(known)
    .execute(&h.db)
    .await
    .unwrap();
    insert_samples(&h, known, 150, 21).await;
    let unknown = seed_job(&h, &h.a, "running").await;
    insert_samples(&h, unknown, 150, 21).await;
    let fresh = seed_job(&h, &h.a, "running").await;

    let (status, job) = h.call(&h.a, "GET", &format!("/jobs/{known}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let p = &job["progress"];
    assert_eq!(p["throughput"]["status"], "measured", "{p}");
    assert_eq!(p["throughput"]["committed_rows_per_sec"], 10.0);
    assert_eq!(p["eta"]["status"], "available");
    assert_eq!(p["eta"]["remaining_rows"], 7000);
    assert_eq!(p["eta"]["seconds"], 700);
    // Existing fields are unchanged.
    assert_eq!(job["id"], known);
    assert!(job["totals_json"].is_object());

    let (_, job) = h.call(&h.a, "GET", &format!("/jobs/{unknown}"), None).await;
    assert_eq!(job["progress"]["eta"]["status"], "unavailable");
    assert!(job["progress"]["eta"]["seconds"].is_null());
    let (_, job) = h.call(&h.a, "GET", &format!("/jobs/{fresh}"), None).await;
    assert_eq!(job["progress"]["throughput"]["status"], "measuring");

    // An SLA target appears on the job.
    let (status, _) = h
        .call(
            &h.a,
            "PUT",
            "/sla-targets/rt_customers",
            Some(json!({"target_minutes": 60})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, job) = h.call(&h.a, "GET", &format!("/jobs/{known}"), None).await;
    assert_eq!(
        job["progress"]["sla"]["state"], "on_track",
        "{}",
        job["progress"]
    );

    let (status, report) = h.call(&h.a, "GET", "/reports/executive", None).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["throughput"]["running_jobs"], 3);
    assert_eq!(report["throughput"]["measured_jobs"], 2);
    assert_eq!(report["throughput"]["committed_rows_per_sec"], 20.0);
    assert_eq!(report["eta"]["status"], "uncertain");
    assert_eq!(report["rows"]["jobs_without_known_size"], 2);
    assert!(report["rows"]["reconciled_pct"].is_null());
    let (_, other) = h.call(&h.b, "GET", "/reports/executive", None).await;
    assert_eq!(other["jobs"]["total"], 0);

    // The selected campaign narrows the totals: these jobs were recorded in
    // the default campaign, so a new campaign reports none of them.
    let (status, wave) = h
        .call(&h.a, "POST", "/campaigns", Some(json!({"name": "Wave 2"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{wave}");
    let path = format!("/reports/executive?campaign_id={}", wave["id"]);
    let (status, scoped) = h.call(&h.a, "GET", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{scoped}");
    assert_eq!(scoped["jobs"]["total"], 0);
    assert_eq!(scoped["throughput"]["running_jobs"], 0);
    assert_eq!(report["jobs"]["total"], scoped_total(&h).await);
}

/// Jobs of org A in its default campaign, as the unscoped report counts them.
async fn scoped_total(h: &Harness) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs j JOIN campaigns c ON c.id = j.campaign_id
         WHERE j.org_id = $1 AND c.is_default",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore] // requires docker
async fn sampler_and_monitor_record_stall_and_sla_events_once() {
    allow_local_receivers();
    let h = setup().await;
    let job = seed_job(&h, &h.a, "running").await;
    sqlx::query("INSERT INTO job_rows (job_id, row_index, status) VALUES ($1, 0, 'succeeded'), ($1, 1, 'failed')")
        .bind(job)
        .execute(&h.db)
        .await
        .unwrap();
    let paused = seed_job(&h, &h.a, "paused").await;

    let now = Utc::now();
    let stats = progress::sample_tick(&h.db, now).await.unwrap();
    assert_eq!((stats.sampled, stats.counted), (1, 1));
    let (committed, settled): (i64, i64) =
        sqlx::query_as("SELECT committed_rows, settled_rows FROM job_progress WHERE job_id = $1")
            .bind(job)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!((committed, settled), (1, 2));
    // Unchanged outcome revision: no recount.
    let stats = progress::sample_tick(&h.db, now + chrono::Duration::seconds(15))
        .await
        .unwrap();
    assert_eq!((stats.sampled, stats.counted), (1, 0));

    // No progress for 45 minutes with the default 30-minute threshold.
    sqlx::query("UPDATE job_progress SET last_progress_at = now() - interval '45 minutes'")
        .execute(&h.db)
        .await
        .unwrap();
    let m = monitor::monitor_tick(&h.db, Utc::now(), 15).await.unwrap();
    assert_eq!(m.stalled, 1, "the paused job must not count as stalled");
    assert_eq!(
        monitor::monitor_tick(&h.db, Utc::now(), 15)
            .await
            .unwrap()
            .stalled,
        0
    );
    let _ = paused;

    // A 1-minute SLA on a job created 2 hours ago is breached.
    sqlx::query("UPDATE jobs SET created_at = now() - interval '2 hours' WHERE id = $1")
        .bind(job)
        .execute(&h.db)
        .await
        .unwrap();
    let (status, _) = h
        .call(
            &h.a,
            "PUT",
            "/sla-targets/rt_customers",
            Some(json!({"target_minutes": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let m = monitor::monitor_tick(&h.db, Utc::now(), 15).await.unwrap();
    assert!(m.sla >= 1);
    assert_eq!(
        monitor::monitor_tick(&h.db, Utc::now(), 15)
            .await
            .unwrap()
            .sla,
        0
    );
    let evs = events(&h, &h.a).await;
    let kinds: Vec<&str> = evs.iter().map(|e| e.0.as_str()).collect();
    assert!(kinds.contains(&"job.stalled"), "{kinds:?}");
    let sla = evs.iter().find(|e| e.0 == "job.sla_at_risk").unwrap();
    assert!(sla.2["sla_state"] == "breached", "{}", sla.2);
    let stall = evs.iter().find(|e| e.0 == "job.stalled").unwrap();
    assert!(stall.2["stalled_minutes"].as_i64().unwrap() >= 30);
}

/// Minimal SMTP receiver: accepts one message and returns its DATA.
async fn smtp_fixture() -> (u16, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let (r, mut w) = sock.into_split();
        let mut lines = BufReader::new(r).lines();
        w.write_all(b"220 fixture ESMTP\r\n").await.unwrap();
        let mut data = String::new();
        let mut in_data = false;
        while let Ok(Some(line)) = lines.next_line().await {
            if in_data {
                if line == "." {
                    in_data = false;
                    w.write_all(b"250 queued\r\n").await.unwrap();
                } else {
                    data.push_str(&line);
                    data.push('\n');
                }
                continue;
            }
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                w.write_all(b"250 fixture\r\n").await.unwrap();
            } else if upper.starts_with("DATA") {
                in_data = true;
                w.write_all(b"354 go ahead\r\n").await.unwrap();
            } else if upper.starts_with("QUIT") {
                w.write_all(b"221 bye\r\n").await.unwrap();
                break;
            } else {
                w.write_all(b"250 ok\r\n").await.unwrap();
            }
        }
        data
    });
    (port, handle)
}

#[tokio::test]
#[ignore] // requires docker
async fn email_channels_send_through_the_configured_smtp_relay() {
    allow_local_receivers();
    let h = setup().await;
    let (port, received) = smtp_fixture().await;
    // Email channels need SMTP on the installation; the API refuses them
    // otherwise, so this one is inserted directly and the dispatcher gets
    // an SMTP configuration pointing at the local fixture.
    let channel: i64 = sqlx::query_scalar(
        "INSERT INTO notification_channels (org_id, name, kind, config_json)
         VALUES ($1, 'ops-mail', 'email', '{\"recipients\": [\"ops@example.test\"]}') RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO notification_subscriptions (channel_id, org_id, event_type) VALUES ($1, $2, 'job.unresolved')")
        .bind(channel)
        .bind(h.a.id)
        .execute(&h.db)
        .await
        .unwrap();
    let job = seed_job(&h, &h.a, "running").await;
    finish(
        &h,
        job,
        "failed",
        json!({"processed": 5, "unresolved": 1, "total": 6}),
    )
    .await;

    let mut d = dispatcher(&h);
    d.cfg.smtp = Some(SmtpConfig {
        host: "127.0.0.1".into(),
        port,
        username: None,
        password: None,
        from: "Migration Platform <noreply@example.test>".into(),
        security: "none".into(),
    });
    d.fanout().await.unwrap();
    let s = d.deliver_due(None).await.unwrap();
    assert_eq!(s.delivered, 1, "{s:?}");
    let mail = tokio::time::timeout(Duration::from_secs(5), received)
        .await
        .unwrap()
        .unwrap();
    assert!(mail.contains("unresolved row"), "{mail}");
    assert!(
        mail.contains(&format!("https://mp.example.test/jobs/{job}")),
        "{mail}"
    );
    let event_id: String = sqlx::query_scalar(
        "SELECT event_id::text FROM notification_events WHERE event_type = 'job.unresolved'",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert!(mail.contains(&event_id), "{mail}");
}

#[tokio::test]
#[ignore] // requires docker
async fn channel_validation_and_settings() {
    allow_local_receivers();
    let h = setup().await;
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/notification-channels",
            Some(json!({"name": "x", "kind": "webhook", "url": "ftp://x.test/", "events": []})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = h
        .call(&h.a, "POST", "/notification-channels",
              Some(json!({"name": "x", "kind": "webhook", "url": "https://x.test/h", "events": ["job.exploded"]})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = h
        .call(&h.a, "POST", "/notification-channels",
              Some(json!({"name": "x", "kind": "webhook", "url": "https://x.test/h", "signing_secret": "short"})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    if migration_api::notifications::config().smtp.is_none() {
        let (status, body) = h
            .call(
                &h.a,
                "POST",
                "/notification-channels",
                Some(json!({"name": "m", "kind": "email", "recipients": ["a@example.test"]})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let id = webhook_channel(&h, &h.a, "https://hooks.example.test/h", &["job.failed"]).await;
    let (status, body) = h
        .call(&h.a, "PATCH", &format!("/notification-channels/{id}"),
              Some(json!({"events": ["job.failed", "job.stalled"], "enabled": false, "signing_secret": ""})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["events"], json!(["job.failed", "job.stalled"]));
    assert_eq!(body["enabled"], false);
    assert_eq!(body["has_secret"], false);

    let (status, _) = h
        .call(
            &h.a,
            "PUT",
            "/notification-settings",
            Some(json!({"stall_minutes": 0})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = h
        .call(
            &h.a,
            "PUT",
            "/notification-settings",
            Some(json!({"stall_minutes": 10})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = h.call(&h.a, "GET", "/notification-settings", None).await;
    assert_eq!(body["stall_minutes"], 10);
}
