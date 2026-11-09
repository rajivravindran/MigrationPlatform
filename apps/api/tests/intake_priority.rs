//! Route-level tests for intake priority queues (BL-007): the band on jobs
//! started through the API and on re-runs, the queue in `/jobs/running`,
//! `/jobs/{id}` and `/jobs/{id}/progress`, and the schedule and connector
//! settings.
//! Run with: `cargo test --test intake_priority -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, ResponseTemplate};

async fn queued_job(
    h: &Harness,
    org: &Org,
    band: i16,
    state: Option<&str>,
    status: &str,
    queued_secs_ago: i64,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id,
                           started_at, priority, priority_source, priority_reason, queue_state, queued_at, admitted_at)
         VALUES ($1, $2, 1, $3, $4::job_status, $5, now(), $6, 'pattern', 'filename matches *.vip.csv', $7,
                 now() - make_interval(secs => $8),
                 CASE WHEN $7 = 'admitted' THEN now() END)
         RETURNING id",
    )
    .bind(org.id)
    .bind(org.template_id)
    .bind(json!({"type": "minio", "filename": format!("f{queued_secs_ago}.csv"), "key": "orgs/x/f.csv"}))
    .bind(status)
    .bind(format!("watch-{}-{}", org.id, uuid::Uuid::new_v4()))
    .bind(band)
    .bind(state)
    .bind(queued_secs_ago as f64)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore] // requires docker
async fn jobs_record_their_band_and_a_rerun_makes_its_own_choice() {
    let h = setup().await;
    let file = h.upload(&h.a, "guests.csv").await;
    let source = json!({"source_id": file["source_id"]});

    let mut body = h.job_body(&h.a, source.clone());
    body["priority"] = json!("P0");
    let (s, vip) = h.call(&h.a, "POST", "/jobs", Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{vip}");
    assert_eq!(vip["priority"], "P0");
    assert_eq!(vip["priority_source"], "request");
    assert!(vip["priority_reason"].as_str().unwrap().contains("P0"));
    let vip_id = vip["id"].as_i64().unwrap();

    let (s, plain) = h
        .call(
            &h.a,
            "POST",
            "/jobs",
            Some(h.job_body(&h.a, source.clone())),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{plain}");
    assert_eq!(plain["priority"], "P1");
    assert_eq!(plain["priority_source"], "default");

    let mut bad = h.job_body(&h.a, source.clone());
    bad["priority"] = json!("P7");
    let jobs_before = h.job_count(&h.a).await;
    let (s, err) = h.call(&h.a, "POST", "/jobs", Some(bad)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(
        h.job_count(&h.a).await,
        jobs_before,
        "a rejected band creates no job"
    );

    // The job page and the list carry the band and why.
    let (_, got) = h.call(&h.a, "GET", &format!("/jobs/{vip_id}"), None).await;
    assert_eq!(got["priority"], "P0");
    assert_eq!(got["priority_source"], "request");
    assert!(
        got.get("queue_position").is_none(),
        "not queued, no position"
    );
    let (_, list) = h.call(&h.a, "GET", "/jobs?page=1&page_size=10", None).await;
    let item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == vip_id)
        .unwrap();
    assert_eq!(item["priority"], "P0");

    // Run again keeps the original's band unless it chooses another; the
    // original job's band never changes.
    let (s, again) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{vip_id}/rerun"),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{again}");
    let again_id = again["job"]["id"].as_i64().unwrap();
    let (_, again_job) = h
        .call(&h.a, "GET", &format!("/jobs/{again_id}"), None)
        .await;
    assert_eq!(again_job["priority"], "P0");
    assert_eq!(again_job["priority_source"], "rerun");
    assert!(again_job["priority_reason"]
        .as_str()
        .unwrap()
        .contains(&format!("#{vip_id}")));

    let (s, lower) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{vip_id}/rerun"),
            Some(json!({"priority": "P2"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{lower}");
    let (_, lower_job) = h
        .call(&h.a, "GET", &format!("/jobs/{}", lower["job"]["id"]), None)
        .await;
    assert_eq!(lower_job["priority"], "P2");
    assert_eq!(lower_job["priority_source"], "request");
    let (_, original) = h.call(&h.a, "GET", &format!("/jobs/{vip_id}"), None).await;
    assert_eq!(
        original["priority"], "P0",
        "a re-run never changes the original's band"
    );

    // The database refuses a later change to an admitted band.
    let changed = sqlx::query("UPDATE jobs SET priority = 2 WHERE id = $1")
        .bind(vip_id)
        .execute(&h.db)
        .await;
    assert!(changed.is_err(), "priority changed after admission");
}

#[tokio::test]
#[ignore] // requires docker
async fn running_lists_the_queue_in_start_order_with_positions() {
    let h = setup().await;
    sqlx::query("UPDATE admission_state SET max_running = 1, fair_share_every = 4")
        .execute(&h.db)
        .await
        .unwrap();
    let running = queued_job(&h, &h.a, 2, Some("admitted"), "running", 600).await;
    let low = queued_job(&h, &h.a, 2, Some("queued"), "running", 180).await;
    let vip = queued_job(&h, &h.a, 0, Some("queued"), "running", 60).await;
    let normal = queued_job(&h, &h.a, 1, Some("queued"), "pending", 120).await;
    // Another organization's P0, queued first: it is ahead in the shared
    // queue, so it counts in A's positions, but A never sees it.
    let other = queued_job(&h, &h.b, 0, Some("queued"), "running", 240).await;
    // A finished job left marked queued is not waiting.
    queued_job(&h, &h.a, 0, Some("queued"), "cancelled", 900).await;

    let (s, body) = h.call(&h.a, "GET", "/jobs/running", None).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let ids = |v: &Value| {
        v.as_array()
            .unwrap()
            .iter()
            .map(|j| j["id"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&body["items"]),
        vec![running],
        "only work that holds a slot is running now"
    );
    let q = &body["queue"];
    assert_eq!(
        ids(&q["items"]),
        vec![vip, normal, low],
        "band first, then arrival"
    );
    let positions: Vec<i64> = q["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["queue_position"].as_i64().unwrap())
        .collect();
    assert_eq!(positions, vec![2, 3, 4]);
    assert_eq!(q["total_queued"], 4);
    assert_eq!(q["max_running"], 1);
    assert_eq!(q["fair_share_every"], 4);
    assert_eq!(q["capped"], true);
    let first = &q["items"][0];
    assert_eq!(first["priority"], "P0");
    assert_eq!(first["priority_source"], "pattern");
    assert_eq!(first["priority_reason"], "filename matches *.vip.csv");
    assert_eq!(first["queued"], true);
    assert!(first["queue_wait_seconds"].as_i64().unwrap() >= 59);

    let (_, b) = h.call(&h.b, "GET", "/jobs/running", None).await;
    assert_eq!(ids(&b["queue"]["items"]), vec![other]);
    assert_eq!(b["queue"]["items"][0]["queue_position"], 1);
    assert!(ids(&b["items"]).is_empty());

    let (_, job) = h.call(&h.a, "GET", &format!("/jobs/{vip}"), None).await;
    assert_eq!(job["queue_state"], "queued");
    assert_eq!(job["queue_position"], 2);
    assert_eq!(job["queue"]["max_running"], 1);
    let (_, progress) = h
        .call(&h.a, "GET", &format!("/jobs/{vip}/progress"), None)
        .await;
    assert_eq!(progress["queue_position"], 2);
    assert_eq!(progress["priority"], "P0");
    let (_, admitted) = h.call(&h.a, "GET", &format!("/jobs/{running}"), None).await;
    assert_eq!(admitted["queue_state"], "admitted");
    assert!(admitted.get("queue_position").is_none());
    let (s, _) = h.call(&h.b, "GET", &format!("/jobs/{vip}"), None).await;
    assert_eq!(
        s,
        StatusCode::NOT_FOUND,
        "another organization's queued job"
    );
}

#[tokio::test]
#[ignore] // requires docker
async fn schedules_and_connectors_take_priority_settings() {
    let h = setup().await;
    Mock::given(method("POST"))
        .and(path_regex("^/v1/schedules/.*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&h.mocks)
        .await;

    let prefix = format!("orgs/{}/incoming/", h.a.id);
    let connector = |name: &str, extra: Value| {
        let mut cfg = json!({"bucket": BUCKET, "prefix": prefix, "glob": "*", "sort": "mtime"});
        for (k, v) in extra.as_object().unwrap() {
            cfg[k] = v.clone();
        }
        json!({"name": name, "connector_kind": "watched_prefix", "config_json": cfg})
    };
    let (s, conn) = h
        .call(&h.a, "POST", "/connectors", Some(connector("landing", json!({
            "priority_rules": [{"pattern": "*.vip.csv", "priority": "P0"}, {"pattern": "bulk-*", "priority": "P2"}]
        }))))
        .await;
    assert_eq!(s, StatusCode::OK, "{conn}");
    assert_eq!(conn["config_json"]["priority_rules"][0]["priority"], "P0");
    for (name, bad) in [
        ("bad-band", json!({"priority": "urgent"})),
        ("bad-rules", json!({"priority_rules": {"pattern": "*"}})),
        (
            "bad-rule-band",
            json!({"priority_rules": [{"pattern": "*", "priority": "P5"}]}),
        ),
        (
            "bad-glob",
            json!({"priority_rules": [{"pattern": "[abc", "priority": "P0"}]}),
        ),
    ] {
        let (s, err) = h
            .call(&h.a, "POST", "/connectors", Some(connector(name, bad)))
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{name}: {err}");
    }
    let (s, err) = h
        .call(&h.a, "POST", "/connectors", Some(json!({"name": "sf", "connector_kind": "salesforce", "config_json": {"priority": "P0"}})))
        .await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "priority on a non-watched connector: {err}"
    );

    let schedule = |name: &str, priority: Value| {
        json!({
            "name": name, "rule_template_id": h.a.template_id, "rule_template_version": 1,
            "connector_id": conn["id"], "spec": {"cron": "*/5 * * * *"}, "priority": priority,
        })
    };
    let (s, sch) = h
        .call(
            &h.a,
            "POST",
            "/schedules",
            Some(schedule("vip", json!("P2"))),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{sch}");
    assert_eq!(sch["priority"], "P2");
    let id = sch["id"].as_i64().unwrap();
    let (s, plain) = h
        .call(
            &h.a,
            "POST",
            "/schedules",
            Some(schedule("plain", Value::Null)),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{plain}");
    assert!(plain["priority"].is_null());
    let (s, err) = h
        .call(
            &h.a,
            "POST",
            "/schedules",
            Some(schedule("bad", json!("P4"))),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{err}");

    let (s, upd) = h
        .call(
            &h.a,
            "PUT",
            &format!("/schedules/{id}"),
            Some(json!({"priority": 0})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{upd}");
    assert_eq!(upd["priority"], "P0");
    let (_, kept) = h
        .call(
            &h.a,
            "PUT",
            &format!("/schedules/{id}"),
            Some(json!({"catchup_window_seconds": 60})),
        )
        .await;
    assert_eq!(
        kept["priority"], "P0",
        "an update that omits priority keeps it"
    );
    let (s, err) = h
        .call(
            &h.a,
            "PUT",
            &format!("/schedules/{id}"),
            Some(json!({"priority": "high"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{err}");
    let (_, cleared) = h
        .call(
            &h.a,
            "PUT",
            &format!("/schedules/{id}"),
            Some(json!({"priority": null})),
        )
        .await;
    assert!(
        cleared["priority"].is_null(),
        "null clears the band: {cleared}"
    );

    let (_, list) = h.call(&h.a, "GET", "/schedules", None).await;
    assert!(list["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s.get("priority").is_some()));
    let stored: Option<i16> = sqlx::query_scalar("SELECT priority FROM schedules WHERE id = $1")
        .bind(id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(stored, None);
}

#[tokio::test]
#[ignore] // requires docker
async fn packages_report_their_band() {
    let h = setup().await;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, priority, priority_source, priority_reason)
         VALUES ($1, '{}', 'running', 'batch-test', 0, 'connector', 'the connector sets P0 for everything it picks up')
         RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let (s, b) = h.call(&h.a, "GET", &format!("/batches/{id}"), None).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let batch = if b.get("batch").is_some() {
        &b["batch"]
    } else {
        &b
    };
    assert_eq!(batch["priority"], "P0");
    assert_eq!(batch["priority_source"], "connector");
    let (_, list) = h.call(&h.a, "GET", "/batches", None).await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items[0]["priority"], "P0");

    let (s, err) = h
        .call(
            &h.a,
            "POST",
            "/batches",
            Some(json!({"source_ref": {"source_id": 1}, "priority": "P9"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{err}");
}
