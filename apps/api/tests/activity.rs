//! Activity (DEF-015) and template versions / Run again (DEF-016), at the
//! route level on a real database.
//! Run with: `cargo test --test activity -- --ignored`

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use migration_api::security::audit;
use serde_json::{json, Value};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

async fn ok(h: &Harness, org: &Org, m: &str, uri: &str, body: Option<Value>) -> Value {
    let (code, body) = h.call(org, m, uri, body).await;
    assert!(code.is_success(), "{m} {uri}: {code} {body}");
    body
}

async fn entries(
    h: &Harness,
    org: i64,
    entity: &str,
    action: &str,
) -> Vec<(Option<String>, Value, Option<String>, Value)> {
    sqlx::query_as(
        "SELECT entity_id, COALESCE(after_json, 'null'::jsonb), summary, COALESCE(changes, '[]'::jsonb)
           FROM audit_log WHERE org_id = $1 AND entity = $2 AND action = $3 ORDER BY id",
    )
    .bind(org)
    .bind(entity)
    .bind(action)
    .fetch_all(&h.db)
    .await
    .unwrap()
}

fn guest_template(last_name: Value, parallel: Option<i64>) -> Value {
    let mut t = json!({
        "id": "rt_guest", "version": 1, "name": "Guests",
        "source": {"type": "csv", "schema": [
            {"name": "email", "type": "string"}, {"name": "last_name", "type": "string"}]},
        "preprocess": [],
        "mapping": {"payload": {"email": {"$from": "email"}, "profile": {"lastName": last_name}}},
        "destination": {"type": "http", "method": "POST", "url": "https://crs.example.test/v1/guests",
                        "auth": {"type": "bearer", "secretRef": "crs_token"}}
    });
    if let Some(n) = parallel {
        t["execution"] = json!({"rows": "independent", "maxParallelRows": n});
    }
    t
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn the_trail_is_append_only_and_hash_chained() {
    let h = setup().await;
    for i in 0..3 {
        audit::record_audit(
            &h.db,
            h.a.id,
            "system",
            "batch",
            Some(i.to_string()),
            "quarantine",
            None,
            Some(&json!({"n": i})),
        )
        .await
        .unwrap();
    }
    // Another organization's chain is independent.
    audit::record_audit(
        &h.db,
        h.b.id,
        "system",
        "batch",
        None,
        "quarantine",
        None,
        None,
    )
    .await
    .unwrap();

    for sql in [
        "UPDATE audit_log SET action = 'edited' WHERE org_id = $1",
        "DELETE FROM audit_log WHERE org_id = $1",
    ] {
        let err = sqlx::query(sql)
            .bind(h.a.id)
            .execute(&h.db)
            .await
            .expect_err(sql);
        assert!(err.to_string().contains("append-only"), "{sql}: {err}");
    }
    let err = sqlx::query("TRUNCATE audit_log")
        .execute(&h.db)
        .await
        .expect_err("truncate");
    assert!(err.to_string().contains("append-only"), "{err}");

    let report = audit::verify_chain(&h.db, h.a.id).await.unwrap();
    assert!(report.ok, "{report:?}");
    assert_eq!(
        (report.checked, report.first_seq, report.last_seq),
        (3, Some(1), Some(3))
    );
    let rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT seq, prev_hash, hash FROM audit_log WHERE org_id = $1 ORDER BY seq")
            .bind(h.a.id)
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(rows[0].1, audit::GENESIS_HASH);
    assert_eq!(
        rows[1].1, rows[0].2,
        "each entry links to the one before it"
    );
    assert_eq!(rows[2].1, rows[1].2);

    // Someone with database superuser rights bypasses the trigger and edits
    // an entry: the chain shows it.
    let mut tx = h.db.begin().await.unwrap();
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE audit_log SET after_json = '{\"n\": 99}' WHERE org_id = $1 AND seq = 2")
        .bind(h.a.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = audit::verify_chain(&h.db, h.a.id).await.unwrap();
    assert!(!report.ok);
    assert!(
        report.problems[0].contains("seq 2") && report.problems[0].contains("changed"),
        "{report:?}"
    );

    // ...or deletes one: the gap shows.
    let mut tx = h.db.begin().await.unwrap();
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM audit_log WHERE org_id = $1 AND seq = 2")
        .bind(h.a.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = audit::verify_chain(&h.db, h.a.id).await.unwrap();
    assert!(
        report.problems.iter().any(|p| p.contains("missing")),
        "{report:?}"
    );
    assert!(audit::verify_chain(&h.db, h.b.id).await.unwrap().ok);

    // The API exposes the same check to administrators.
    let (code, body) = h.call(&h.b, "GET", "/activity/verify", None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["ok"], true);
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn retention_prune_is_explicit_audited_and_keeps_the_chain_verifiable() {
    let h = setup().await;
    for i in 0..3 {
        sqlx::query(
            "INSERT INTO audit_log (org_id, actor, entity, entity_id, action, ts)
             VALUES ($1, 'system', 'batch', $2, 'quarantine', now() - interval '40 days')",
        )
        .bind(h.a.id)
        .bind(i.to_string())
        .execute(&h.db)
        .await
        .unwrap();
    }
    audit::record_audit(
        &h.db,
        h.a.id,
        "system",
        "batch",
        None,
        "quarantine",
        None,
        None,
    )
    .await
    .unwrap();

    let report = audit::prune(&h.db, h.a.id, 30, "ops").await.unwrap();
    assert_eq!(report.deleted, 3);
    assert_eq!(report.through_seq, Some(3));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE org_id = $1")
        .bind(h.a.id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(left, 2, "the recent entry and the prune record remain");
    let chain = audit::verify_chain(&h.db, h.a.id).await.unwrap();
    assert!(
        chain.ok,
        "the pruned chain is anchored by the prune record: {chain:?}"
    );
    let prune = entries(&h, h.a.id, "audit_log", "prune").await;
    assert_eq!(prune.len(), 1);
    assert_eq!(prune[0].1["deleted"], 3);
    assert_eq!(
        prune[0].2.as_deref(),
        Some("Removed 3 activity entries past retention")
    );

    // Outside the retention job, deleting stays impossible.
    let err = sqlx::query("DELETE FROM audit_log WHERE org_id = $1")
        .bind(h.a.id)
        .execute(&h.db)
        .await;
    assert!(err.is_err());
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn sign_ins_uploads_and_cli_users_are_recorded_with_who_and_where() {
    let h = setup().await;
    let hash = migration_api::security::passwords::hash_password("s3cret-pw").unwrap();
    sqlx::query("UPDATE users SET password_hash = $1 WHERE org_id = $2")
        .bind(&hash)
        .bind(h.a.id)
        .execute(&h.db)
        .await
        .unwrap();
    let login = |password: &str, email: &str| {
        Request::builder()
            .method("POST")
            .uri("/auth/login")
            .header("content-type", "application/json")
            .header("x-forwarded-for", "10.0.4.21, 172.16.0.1")
            .body(Body::from(
                json!({"email": email, "password": password}).to_string(),
            ))
            .unwrap()
    };
    let (code, _) = h.send(login("s3cret-pw", "admin@org-a.test")).await;
    assert_eq!(code, StatusCode::OK);
    let (code, _) = h.send(login("wrong-pw", "admin@org-a.test")).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);

    let ok_login = entries(&h, h.a.id, "auth", "login").await;
    assert_eq!(ok_login.len(), 1);
    assert_eq!(ok_login[0].2.as_deref(), Some("Signed in"));
    let failed = entries(&h, h.a.id, "auth", "login_failed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0.as_deref(), Some("admin@org-a.test"));
    assert_eq!(failed[0].1["reason"], "wrong_password");
    let (ip, email, name): (Option<String>, Option<String>, Option<String>) =
        sqlx::query_as("SELECT ip, actor_email, actor_name FROM audit_log WHERE action = 'login'")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(
        ip.as_deref(),
        Some("10.0.4.21"),
        "the client's address, not the proxy's"
    );
    assert_eq!(email.as_deref(), Some("admin@org-a.test"));
    assert_eq!(name.as_deref(), Some("admin"));
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE audit_log_canonical(audit_log) LIKE '%pw%'",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(leaked, 0, "passwords are never recorded");

    // Uploads: name, size and content hash.
    let up = h.upload(&h.a, "guests.csv").await;
    let uploads = entries(&h, h.a.id, "source", "upload").await;
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].1["filename"], "guests.csv");
    assert_eq!(uploads[0].1["size"], CSV.len());
    assert_eq!(uploads[0].1["sha256"], up["source_ref"]["sha256"]);
    assert!(uploads[0]
        .2
        .as_deref()
        .unwrap()
        .starts_with("Uploaded guests.csv"));

    // Users created or changed with the CLI.
    let made = migration_api::user_admin::upsert_user(
        &h.db,
        h.a.id,
        "riya@org-a.test",
        "operator",
        &hash,
        "ops",
    )
    .await
    .unwrap();
    assert!(made.created);
    let changed = migration_api::user_admin::upsert_user(
        &h.db,
        h.a.id,
        "riya@org-a.test",
        "editor",
        &hash,
        "ops",
    )
    .await
    .unwrap();
    assert_eq!(
        changed,
        migration_api::user_admin::UpsertedUser {
            id: made.id,
            created: false
        }
    );
    let created = entries(&h, h.a.id, "user", "create").await;
    let updated = entries(&h, h.a.id, "user", "update").await;
    assert_eq!((created.len(), updated.len()), (1, 1));
    assert_eq!(
        updated[0].2.as_deref(),
        Some("Updated user riya@org-a.test")
    );
    assert!(updated[0]
        .3
        .as_array()
        .unwrap()
        .contains(&json!({"what": "Role", "before": "operator", "after": "editor"})));
    let cli_name: String =
        sqlx::query_scalar("SELECT actor_name FROM audit_log WHERE entity = 'user' LIMIT 1")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(cli_name, "migration-admin (ops)");
    assert!(!updated[0].1.to_string().contains(&hash));

    // The actor stays readable after the account is deleted.
    let (id,): (i64,) = sqlx::query_as("SELECT id FROM users WHERE email = 'riya@org-a.test'")
        .fetch_one(&h.db)
        .await
        .unwrap();
    let riya = h.jwt.issue(id, h.a.id, "editor").unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/rule-templates")
        .header("authorization", format!("Bearer {riya}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"name": "Guests", "schema_json": guest_template(json!({"$from": "last_name"}), None)}).to_string()))
        .unwrap();
    let (code, body) = h.send(req).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    sqlx::query("UPDATE rule_templates SET created_by = NULL WHERE created_by = $1")
        .bind(id)
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id)
        .execute(&h.db)
        .await
        .unwrap();
    let page = ok(&h, &h.a, "GET", "/activity?entity=rule_template", None).await;
    assert_eq!(page["items"][0]["actor"]["email"], "riya@org-a.test");
    assert_eq!(page["items"][0]["actor"]["role"], "editor");
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn pause_and_resume_appear_on_the_jobs_activity_with_the_state_change() {
    let h = setup().await;
    let job: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id)
         VALUES ($1, $2, 1, '{}'::jsonb, 'running', 'wf-pause') RETURNING id",
    )
    .bind(h.a.id)
    .bind(h.a.template_id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let mount = |paused: bool| {
        let mocks = &h.mocks;
        async move {
            mocks.reset().await;
            Mock::given(method("POST"))
                .and(path("/v1/workflows/signal"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
                .mount(mocks)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/workflows/query"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"result": {"paused": paused}})),
                )
                .mount(mocks)
                .await;
        }
    };
    mount(true).await;
    ok(&h, &h.a, "POST", &format!("/jobs/{job}/pause"), None).await;
    mount(false).await;
    ok(&h, &h.a, "POST", &format!("/jobs/{job}/resume"), None).await;

    // Any role that can see the job can read its activity.
    let viewer = h.user(&h.a, "viewer@org-a.test", "viewer").await;
    let feed = ok(&h, &viewer, "GET", &format!("/jobs/{job}/activity"), None).await;
    assert_eq!(feed["total"], 2);
    let resume = &feed["items"][0];
    assert_eq!(resume["summary"], format!("Resumed job #{job}"));
    assert_eq!(resume["actor"]["name"], "admin");
    assert_eq!(
        resume["changes"][0],
        json!({"what": "Status", "before": "paused", "after": "running"})
    );
    assert_eq!(
        feed["items"][1]["changes"][0],
        json!({"what": "Status", "before": "running", "after": "paused"})
    );
    let (code, _) = h
        .call(&h.b, "GET", &format!("/jobs/{job}/activity"), None)
        .await;
    assert_eq!(
        code,
        StatusCode::NOT_FOUND,
        "another organization cannot read it"
    );
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn activity_filters_pages_and_exports_csv_for_admins_only() {
    let h = setup().await;
    let editor = h.user(&h.a, "dana@org-a.test", "editor").await;
    for i in 0..5 {
        audit::record_audit(
            &h.db,
            h.a.id,
            "system",
            "job",
            Some(format!("{}", 100 + i)),
            "cancel",
            Some(&json!({"status": "running"})),
            Some(&json!({"status": "cancelled"})),
        )
        .await
        .unwrap();
    }
    let dana: String =
        sqlx::query_scalar("SELECT id::text FROM users WHERE email = 'dana@org-a.test'")
            .fetch_one(&h.db)
            .await
            .unwrap();
    audit::record_audit(
        &h.db,
        h.a.id,
        &dana,
        "schedule",
        Some("7".into()),
        "update",
        Some(&json!({"name": "nightly"})),
        Some(&json!({"name": "hourly"})),
    )
    .await
    .unwrap();
    audit::record_audit(
        &h.db,
        h.b.id,
        "system",
        "job",
        Some("1".into()),
        "cancel",
        None,
        None,
    )
    .await
    .unwrap();

    let all = ok(&h, &h.a, "GET", "/activity?page_size=4", None).await;
    assert_eq!(all["total"], 6, "only this organization's entries");
    assert_eq!(all["items"].as_array().unwrap().len(), 4);
    assert_eq!(all["retention_days"], 2555);
    let second = ok(&h, &h.a, "GET", "/activity?page_size=4&page=2", None).await;
    assert_eq!(second["items"].as_array().unwrap().len(), 2);
    assert_ne!(all["items"][0]["id"], second["items"][0]["id"]);

    let jobs = ok(
        &h,
        &h.a,
        "GET",
        "/activity?entity=job,job_row&action=cancel",
        None,
    )
    .await;
    assert_eq!(jobs["total"], 5);
    assert_eq!(jobs["items"][0]["summary"], "Cancelled job #104");
    let one = ok(&h, &h.a, "GET", "/activity?entity=job&entity_id=102", None).await;
    assert_eq!(one["total"], 1);
    let by_person = ok(&h, &h.a, "GET", "/activity?actor=dana", None).await;
    assert_eq!(by_person["total"], 1);
    assert_eq!(by_person["items"][0]["actor"]["email"], "dana@org-a.test");
    assert_eq!(by_person["items"][0]["actor"]["role"], "editor");
    assert_eq!(
        by_person["items"][0]["changes"][0],
        json!({"what": "Name", "before": "nightly", "after": "hourly"})
    );
    let by_id = ok(&h, &h.a, "GET", &format!("/activity?actor={dana}"), None).await;
    assert_eq!(by_id["total"], 1);
    let search = ok(&h, &h.a, "GET", "/activity?q=%23103", None).await;
    assert_eq!(search["total"], 1, "searching #103 finds job 103");
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let dated = ok(
        &h,
        &h.a,
        "GET",
        &format!("/activity?from={today}&to={today}"),
        None,
    )
    .await;
    assert_eq!(dated["total"], 6);
    let future = ok(&h, &h.a, "GET", "/activity?from=2999-01-01", None).await;
    assert_eq!(future["total"], 0);
    let (code, _) = h.call(&h.a, "GET", "/activity?from=yesterday", None).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let actors = ok(&h, &h.a, "GET", "/activity/actors", None).await;
    assert_eq!(actors["items"].as_array().unwrap().len(), 2);

    for (role_user, path) in [
        (&editor, "/activity"),
        (&editor, "/activity/export.csv"),
        (&editor, "/activity/verify"),
    ] {
        let (code, _) = h.call(role_user, "GET", path, None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{path} is for administrators");
    }

    let req = Request::builder()
        .uri("/activity/export.csv?entity=job")
        .header("authorization", format!("Bearer {}", h.a.token))
        .body(Body::empty())
        .unwrap();
    let resp = h.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/csv"));
    assert!(resp.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains("attachment"));
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let headers = reader.headers().unwrap().clone();
    assert_eq!(&headers[0], "id");
    assert_eq!(&headers[8], "summary");
    let rows: Vec<csv::StringRecord> = reader.records().map(Result::unwrap).collect();
    assert_eq!(rows.len(), 5);
    assert_eq!(&rows[0][8], "Cancelled job #104");
    assert_eq!(&rows[0][9], "Status: running -> cancelled");
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn template_versions_record_readable_diffs_and_the_active_version_rules() {
    let h = setup().await;
    let v1 = ok(&h, &h.a, "POST", "/rule-templates",
        Some(json!({"name": "Guests", "template_key": "rt_guest", "schema_json": guest_template(json!({"$from": "last_name"}), None)}))).await;
    let v1_id = v1["id"].as_i64().unwrap();
    ok(
        &h,
        &h.a,
        "POST",
        &format!("/rule-templates/{v1_id}/publish"),
        None,
    )
    .await;
    let v2 = ok(
        &h,
        &h.a,
        "POST",
        &format!("/rule-templates/{v1_id}/versions"),
        Some(json!({"name": "Guests", "schema_json": guest_template(
            json!({"$from": "last_name", "$steps": [{"fn": "builtin.upper"}]}), Some(16))})),
    )
    .await;
    let v2_id = v2["id"].as_i64().unwrap();

    let saved = entries(&h, h.a.id, "rule_template", "create_version").await;
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].2.as_deref(),
        Some("Saved Guests v2 (draft) — 1 mapping change, speed changed since v1")
    );
    let changes = saved[0].3.as_array().unwrap();
    assert!(changes.contains(&json!({"what": "last_name → profile.lastName", "before": "no transformation", "after": "Upper case"})), "{changes:?}");
    assert!(
        changes
            .contains(&json!({"what": "Speed", "before": null, "after": "16 records in parallel"})),
        "{changes:?}"
    );

    // A draft cannot become active; v1 is active until v2 is published.
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{v2_id}/activate"),
            Some(json!({"reason": "try"})),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    ok(
        &h,
        &h.a,
        "POST",
        &format!("/rule-templates/{v2_id}/publish"),
        None,
    )
    .await;
    let published = entries(&h, h.a.id, "rule_template", "publish").await;
    assert_eq!(published.len(), 2);
    assert!(
        published[1]
            .2
            .as_deref()
            .unwrap()
            .ends_with("now the active version"),
        "{:?}",
        published[1].2
    );
    assert!(published[1]
        .3
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["what"] == "last_name → profile.lastName"));

    let listed = ok(&h, &h.a, "GET", "/rule-templates?published=true", None).await;
    let guest = |l: &Value| {
        l["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["template_key"] == "rt_guest")
            .cloned()
            .unwrap()
    };
    assert_eq!(
        guest(&listed)["version"],
        2,
        "publishing a newer version makes it active"
    );

    // Roll back to v1, with a reason; it is what new uploads now get.
    let viewer = h.user(&h.a, "viewer@org-a.test", "viewer").await;
    let (code, _) = h
        .call(
            &viewer,
            "POST",
            &format!("/rule-templates/{v1_id}/activate"),
            Some(json!({"reason": "x"})),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{v1_id}/activate"),
            Some(json!({"reason": "  "})),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "a reason is required");
    let activated = ok(
        &h,
        &h.a,
        "POST",
        &format!("/rule-templates/{v1_id}/activate"),
        Some(json!({"reason": "v2 upper-cases names the CRS rejects"})),
    )
    .await;
    assert_eq!(activated["active"]["version"], 1);
    assert_eq!(
        guest(&ok(&h, &h.a, "GET", "/rule-templates?published=true", None).await)["id"],
        v1_id
    );
    let active = migration_api::template_versions::active_for_key(&h.db, h.a.id, "rt_guest")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((active.id, active.version), (v1_id, 1));
    let act = entries(&h, h.a.id, "rule_template", "activate").await;
    assert_eq!(act.len(), 1);
    assert_eq!(
        act[0].2.as_deref(),
        Some("Made Guests v1 the active version (was v2)")
    );
    assert_eq!(
        act[0].3,
        json!([
            {"what": "Active version", "before": "v2", "after": "v1"},
            {"what": "Reason given", "before": null, "after": "v2 upper-cases names the CRS rejects"}
        ])
    );
    let (code, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{v1_id}/activate"),
            Some(json!({"reason": "again"})),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "already active");

    // The Versions list: newest first, badges, author, changes, jobs.
    let versions = ok(
        &h,
        &h.a,
        "GET",
        &format!("/rule-templates/{v1_id}/versions"),
        None,
    )
    .await;
    assert_eq!(versions["active"]["version"], 1);
    assert_eq!(
        versions["active"]["reason"],
        "v2 upper-cases names the CRS rejects"
    );
    let items = versions["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        (items[0]["version"].clone(), items[0]["active"].clone()),
        (json!(2), json!(false))
    );
    assert_eq!(
        (items[1]["version"].clone(), items[1]["active"].clone()),
        (json!(1), json!(true))
    );
    assert_eq!(items[0]["summary"], "1 mapping change, speed changed");
    assert_eq!(items[1]["summary"], "First version: 2 fields");
    assert_eq!(items[0]["created_by"], "admin@org-a.test");
    assert!(items[0]["published_at"].is_string());
    assert_eq!(items[0]["jobs_count"], 0);

    // A newer publish takes over again; an older draft published later does not.
    let v3 = ok(&h, &h.a, "POST", &format!("/rule-templates/{v1_id}/versions"),
        Some(json!({"name": "Guests", "schema_json": guest_template(json!({"$from": "last_name"}), Some(4))}))).await;
    ok(
        &h,
        &h.a,
        "POST",
        &format!("/rule-templates/{}/publish", v3["id"]),
        None,
    )
    .await;
    assert_eq!(
        migration_api::template_versions::active_for_key(&h.db, h.a.id, "rt_guest")
            .await
            .unwrap()
            .unwrap()
            .version,
        3
    );

    // The template's Activity tab covers every version.
    let feed = ok(
        &h,
        &viewer,
        "GET",
        &format!("/rule-templates/{v1_id}/activity?page_size=50"),
        None,
    )
    .await;
    let actions: Vec<&str> = feed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "publish",
            "create_version",
            "activate",
            "publish",
            "create_version",
            "publish",
            "create"
        ]
    );
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn run_again_reuses_the_source_in_a_new_audited_job() {
    let h = setup().await;
    let up = h.upload(&h.a, "customers.csv").await;
    let first = ok(
        &h,
        &h.a,
        "POST",
        "/jobs",
        Some(h.job_body(&h.a, up["source_ref"].clone())),
    )
    .await;
    let first_id = first["id"].as_i64().unwrap();
    let v2: i64 = sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
         VALUES ($1, 'rt_customers', 2, 'Customers', '{}'::jsonb, true) RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();

    let operator = h.user(&h.a, "riya@org-a.test", "operator").await;
    let viewer = h.user(&h.a, "viewer@org-a.test", "viewer").await;
    let (code, _) = h
        .call(
            &viewer,
            "POST",
            &format!("/jobs/{first_id}/rerun"),
            Some(json!({})),
        )
        .await;
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "the same roles as starting a job"
    );
    let (code, _) = h
        .call(
            &h.b,
            "POST",
            &format!("/jobs/{first_id}/rerun"),
            Some(json!({})),
        )
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    let rerun = ok(
        &h,
        &operator,
        "POST",
        &format!("/jobs/{first_id}/rerun"),
        Some(json!({"rule_template_id": h.a.template_id, "execution_mode": "test"})),
    )
    .await;
    assert_eq!(rerun["rerun_of"], first_id);
    assert!(rerun["warning"]
        .as_str()
        .unwrap()
        .contains("will be sent again"));
    let second = &rerun["job"];
    let second_id = second["id"].as_i64().unwrap();
    assert_ne!(second_id, first_id);
    assert_eq!(
        second["source_ref"]["source_id"], first["source_ref"]["source_id"],
        "same source, no re-upload"
    );
    assert_eq!(second["source_ref"]["key"], first["source_ref"]["key"]);
    assert_eq!(second["campaign_id"], first["campaign_id"]);
    assert_eq!(second["execution_mode"], "test");
    assert_eq!(
        second["rule_template_version"], 1,
        "the job's own version by default"
    );

    let third = ok(
        &h,
        &h.a,
        "POST",
        &format!("/jobs/{first_id}/rerun"),
        Some(json!({"rule_template_id": v2})),
    )
    .await;
    assert_eq!(third["job"]["rule_template_version"], 2);
    assert_eq!(third["job"]["execution_mode"], "standard");
    let starts = h.workflow_starts().await;
    assert_eq!(starts.len(), 3, "each run starts its own workflow");
    assert_eq!(starts[2]["input"]["ruleTemplateId"], v2);
    assert_eq!(
        starts[2]["input"]["sourceRef"]["source_id"],
        first["source_ref"]["source_id"]
    );

    let audit = entries(&h, h.a.id, "job", "rerun").await;
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0].0, Some(second_id.to_string()));
    assert_eq!(audit[0].1["rerun_of"], first_id);
    assert_eq!(
        audit[0].2.as_deref(),
        Some(
            format!("Ran job #{first_id} again as job #{second_id} with Customers v1 (test run)")
                .as_str()
        )
    );
    let who: Option<String> = sqlx::query_scalar(
        "SELECT actor_email FROM audit_log WHERE action = 'rerun' ORDER BY id LIMIT 1",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(who.as_deref(), Some("riya@org-a.test"));

    // The original job's Activity links to its re-runs.
    let feed = ok(
        &h,
        &viewer,
        "GET",
        &format!("/jobs/{first_id}/activity"),
        None,
    )
    .await;
    let actions: Vec<&str> = feed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["rerun", "rerun", "create"]);

    // An auditor's view of one campaign: its jobs' entries, nothing else.
    let campaign = first["campaign_id"].as_i64().unwrap();
    let in_campaign = ok(
        &h,
        &h.a,
        "GET",
        &format!("/activity?campaign_id={campaign}"),
        None,
    )
    .await;
    assert_eq!(in_campaign["total"], 3, "{in_campaign}");
    let elsewhere = ok(&h, &h.a, "GET", "/activity?campaign_id=999999", None).await;
    assert_eq!(elsewhere["total"], 0);

    // Only published versions of the same template.
    let other: i64 = sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
         VALUES ($1, 'rt_other', 1, 'Other', '{}'::jsonb, true) RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let draft: i64 = sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
         VALUES ($1, 'rt_customers', 3, 'Customers', '{}'::jsonb, false) RETURNING id",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    for (tpl, why) in [(other, "not a version of"), (draft, "not published")] {
        let (code, body) = h
            .call(
                &h.a,
                "POST",
                &format!("/jobs/{first_id}/rerun"),
                Some(json!({"rule_template_id": tpl})),
            )
            .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]["message"].as_str().unwrap().contains(why),
            "{body}"
        );
    }
    let (code, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{first_id}/rerun"),
            Some(json!({"execution_mode": "fast"})),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);

    // The Versions page lists the jobs per version and per template.
    let per_version = ok(&h, &h.a, "GET", &format!("/rule-templates/{v2}/jobs"), None).await;
    assert_eq!(per_version["total"], 1);
    assert_eq!(per_version["items"][0]["filename"], "customers.csv");
    let per_template = ok(
        &h,
        &h.a,
        "GET",
        &format!("/rule-templates/{v2}/jobs?scope=template&page_size=2"),
        None,
    )
    .await;
    assert_eq!(per_template["total"], 3);
    assert_eq!(per_template["items"].as_array().unwrap().len(), 2);
}
