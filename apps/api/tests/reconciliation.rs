//! Route-level tests for business reconciliation, evidence bundles and the
//! exception queue (R11, R12; ADR 0006). The orchestrator's workflow is not
//! run here: its results are seeded the way FinalizeReconciliation records
//! them, and the Go integration test covers the classification itself.
//! Run with: `cargo test --test reconciliation -- --ignored`

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const VERIFY_TEMPLATE: &str = r#"{
  "id": "rt_customers", "version": 1, "name": "Customers",
  "source": {"type": "csv"}, "preprocess": [],
  "mapping": {"payload": {"email": {"$from": "email"}}},
  "destination": {"type": "http", "method": "POST", "url": "https://crm.test/customers"},
  "reconciliation": {
    "idPath": "$.id",
    "verify": {"url": "https://crm.test/customers/{id}",
               "pathParams": {"id": {"$fromResponse": "main", "path": "$.id"}},
               "foundPath": "$.id"}
  }
}"#;

/// A finished job with five rows: 0 and 1 succeeded, 2 failed, 3 unresolved,
/// 4 succeeded (attempted three times).
async fn seed_job(h: &Harness, org: &Org, status: &str) -> i64 {
    let job: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id)
         VALUES ($1, $2, 1, '{\"type\":\"upload\",\"filename\":\"customers.csv\"}'::jsonb, $3::job_status, $4) RETURNING id",
    )
    .bind(org.id)
    .bind(org.template_id)
    .bind(status)
    .bind(format!("mig-{}", uuid::Uuid::new_v4()))
    .fetch_one(&h.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO job_rows (job_id, row_index, status, attempts, last_error, row_json, response_json) VALUES
         ($1, 0, 'succeeded', 1, NULL, '{\"email\":\"a@x.test\"}', '{\"id\":\"c-0\"}'),
         ($1, 1, 'succeeded', 1, NULL, '{\"email\":\"b@x.test\"}', '{\"id\":\"c-1\"}'),
         ($1, 2, 'failed', 2, 'status 422: invalid email', '{\"email\":\"bad\"}', NULL),
         ($1, 3, 'unresolved', 1, 'outcome unknown: timeout', '{\"email\":\"d@x.test\"}', NULL),
         ($1, 4, 'succeeded', 3, NULL, '{\"email\":\"e@x.test\"}', '{\"id\":\"c-4\"}')",
    )
    .bind(job)
    .execute(&h.db)
    .await
    .unwrap();
    job
}

/// Records a completed, published run the way FinalizeReconciliation does.
async fn seed_completed_run(h: &Harness, org: &Org, job: i64, revision: i64) -> i64 {
    let run: i64 = sqlx::query_scalar(
        "INSERT INTO reconciliation_runs (org_id, job_id, revision, outcome_revision, mode, status, verdict, counts_json, started_at, finished_at)
         SELECT $1, $2, $3, outcome_revision, 'readback', 'completed', 'discrepancies',
                '{\"expected\":5,\"matched\":2,\"missing\":1,\"mismatched\":1,\"unverifiable\":1}'::jsonb, now(), now()
         FROM jobs WHERE id = $2 RETURNING id",
    )
    .bind(org.id)
    .bind(job)
    .bind(revision)
    .fetch_one(&h.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO reconciliation_rows (job_id, run_id, row_index, row_status, verdict, basis, destination_id, http_status, reason, detail_json, checked_at) VALUES
         ($1, $2, 0, 'succeeded', 'matched', 'readback', 'c-0', 200, 'verified at the destination', NULL, '2026-10-22T10:00:00Z'),
         ($1, $2, 1, 'succeeded', 'mismatched', 'readback', 'c-1', 200, 'destination record differs at $.email',
              '{\"compare\":[{\"path\":\"$.email\",\"ok\":false}]}', '2026-10-22T10:00:01Z'),
         ($1, $2, 2, 'failed', 'missing', 'outcome', NULL, NULL, 'destination rejected the record', NULL, '2026-10-22T10:00:02Z'),
         ($1, $2, 3, 'unresolved', 'unverifiable', 'outcome', NULL, NULL, 'destination outcome is unknown', NULL, '2026-10-22T10:00:03Z'),
         ($1, $2, 4, 'succeeded', 'matched', 'readback', 'c-4', 200, 'verified at the destination', NULL, '2026-10-22T10:00:04Z')",
    )
    .bind(job)
    .bind(run)
    .execute(&h.db)
    .await
    .unwrap();
    sqlx::query("UPDATE jobs SET reconciliation_revision = $2 WHERE id = $1")
        .bind(job)
        .bind(revision)
        .execute(&h.db)
        .await
        .unwrap();
    run
}

async fn download(
    h: &Harness,
    org: &Org,
    uri: &str,
) -> (StatusCode, Vec<u8>, axum::http::HeaderMap) {
    let req = Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {}", org.token))
        .body(Body::empty())
        .unwrap();
    let resp = h.router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, bytes, headers)
}

fn viewer(h: &Harness, org: &Org) -> Org {
    Org {
        id: org.id,
        token: h.jwt.issue(999_999, org.id, "viewer").unwrap(),
        template_id: org.template_id,
    }
}

#[tokio::test]
#[ignore] // requires docker
async fn starting_a_reconciliation_is_guarded_and_audited() {
    let h = setup().await;
    let running = seed_job(&h, &h.a, "running").await;
    let (st, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{running}/reconciliations"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");

    let job = seed_job(&h, &h.a, "failed").await;
    // The template this job ran declares no verification call.
    let (st, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{job}/reconciliations"),
            Some(json!({"verify": true})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let (st, _) = h
        .call(
            &viewer(&h, &h.a),
            "POST",
            &format!("/jobs/{job}/reconciliations"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = h
        .call(&h.b, "POST", &format!("/jobs/{job}/reconciliations"), None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "another organization's job");

    let (st, body) = h
        .call(&h.a, "POST", &format!("/jobs/{job}/reconciliations"), None)
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["revision"], 1);
    assert_eq!(body["mode"], "receipt");
    let starts = h.workflow_starts().await;
    let start = starts
        .iter()
        .find(|s| s["workflowType"] == "ReconcileJobWorkflow")
        .expect("reconciliation workflow started");
    assert_eq!(start["input"]["runId"], body["run_id"]);
    assert_eq!(
        start["workflowId"],
        format!("reconcile-{}-{job}", h.a.id),
        "one reconciliation per job at a time"
    );

    // With a verification call declared, read-back runs get the next revision.
    sqlx::query("UPDATE rule_templates SET schema_json = $2::jsonb WHERE id = $1")
        .bind(h.a.template_id)
        .bind(VERIFY_TEMPLATE)
        .execute(&h.db)
        .await
        .unwrap();
    let (st, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{job}/reconciliations"),
            Some(json!({"verify": true})),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["revision"], 2);
    assert_eq!(body["mode"], "readback");
    // Temporal accepted the new run, so the earlier pending one is closed.
    let statuses: Vec<(i64, String)> = sqlx::query_as(
        "SELECT revision, status FROM reconciliation_runs WHERE job_id = $1 ORDER BY revision",
    )
    .bind(job)
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(
        statuses,
        vec![(1, "failed".to_string()), (2, "pending".to_string())]
    );

    let (st, list) = h
        .call(&h.a, "GET", &format!("/jobs/{job}/reconciliations"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["verify_available"], true);
    assert_eq!(list["items"].as_array().unwrap().len(), 2);

    let audits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE entity = 'job' AND entity_id = $1 AND action = 'reconcile'",
    )
    .bind(job.to_string())
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(audits, 2);
}

#[tokio::test]
#[ignore] // requires docker
async fn evidence_is_sealed_repeatable_and_fenced_by_revision() {
    let h = setup().await;
    let job = seed_job(&h, &h.a, "failed").await;
    let (st, _, _) = download(&h, &h.a, &format!("/jobs/{job}/evidence")).await;
    assert_eq!(st, StatusCode::CONFLICT, "no reconciliation yet");
    let run = seed_completed_run(&h, &h.a, job, 1).await;

    let (st, list) = h
        .call(&h.a, "GET", &format!("/jobs/{job}/reconciliations"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["items"][0]["freshness"], "current");

    let (st, csv1, headers) = download(&h, &h.a, &format!("/jobs/{job}/evidence?format=csv")).await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&csv1));
    let digest = hex::encode(Sha256::digest(&csv1));
    assert_eq!(headers["x-evidence-sha256"], digest.as_str());
    assert_eq!(headers["x-evidence-current"], "true");
    let text = String::from_utf8(csv1.clone()).unwrap();
    assert_eq!(
        text.lines().count(),
        6,
        "header + one line per admitted row"
    );
    assert!(
        text.contains("unverifiable"),
        "unresolved cases are retained"
    );
    let sealed: Option<String> =
        sqlx::query_scalar("SELECT evidence_sha256 FROM reconciliation_runs WHERE id = $1")
            .bind(run)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(sealed.as_deref(), Some(digest.as_str()));

    let (st, csv2, _) = download(
        &h,
        &h.a,
        &format!("/jobs/{job}/reconciliations/1/evidence?format=csv"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(csv1, csv2, "evidence generation is repeatable");

    let (st, bundle, _) = download(&h, &h.a, &format!("/jobs/{job}/evidence")).await;
    assert_eq!(st, StatusCode::OK);
    let bundle: Value = serde_json::from_slice(&bundle).unwrap();
    assert_eq!(bundle["integrity"]["rows_csv_sha256"], digest);
    assert_eq!(bundle["integrity"]["sealed_sha256"], digest);
    assert_eq!(bundle["rows"].as_array().unwrap().len(), 5);
    assert_eq!(bundle["discrepancy_rows"], json!([1, 2, 3]));
    assert_eq!(bundle["reconciliation"]["current"], true);
    assert_eq!(bundle["job"]["source"]["filename"], "customers.csv");

    let (st, _, _) = download(&h, &h.b, &format!("/jobs/{job}/evidence")).await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "another organization cannot download"
    );
    let (st, _, _) = download(
        &h,
        &viewer(&h, &h.a),
        &format!("/jobs/{job}/evidence?format=csv"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "viewers may read evidence");

    // A row retry after the reconciliation: current evidence is fenced.
    sqlx::query("UPDATE job_rows SET status = 'succeeded', attempts = 3, response_json = '{\"id\":\"c-2\"}' WHERE job_id = $1 AND row_index = 2")
        .bind(job)
        .execute(&h.db)
        .await
        .unwrap();
    let (st, body, _) = download(&h, &h.a, &format!("/jobs/{job}/evidence")).await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let (st, csv3, headers) = download(
        &h,
        &h.a,
        &format!("/jobs/{job}/reconciliations/1/evidence?format=csv"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "an explicit revision stays downloadable"
    );
    assert_eq!(headers["x-evidence-current"], "false");
    assert_eq!(csv3, csv1);

    // Stored rows changed after completion: the seal refuses the evidence.
    sqlx::query("UPDATE reconciliation_rows SET verdict = 'matched' WHERE job_id = $1 AND run_id = $2 AND row_index = 1")
        .bind(job)
        .bind(run)
        .execute(&h.db)
        .await
        .unwrap();
    let (st, body, _) = download(
        &h,
        &h.a,
        &format!("/jobs/{job}/reconciliations/1/evidence?format=csv"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&body)
    );

    let (st, _, _) = download(
        &h,
        &h.a,
        &format!("/jobs/{job}/reconciliations/1/evidence?format=xml"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore] // requires docker
async fn exception_queue_lists_resolves_and_reopens() {
    let h = setup().await;
    let job = seed_job(&h, &h.a, "failed").await;

    // Before reconciliation: only failing row statuses.
    let (st, body) = h.call(&h.a, "GET", "/exceptions", None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let kinds: Vec<(i64, String)> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["row_index"].as_i64().unwrap(),
                e["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(kinds, vec![(2, "failed".into()), (3, "unresolved".into())]);

    seed_completed_run(&h, &h.a, job, 1).await;
    let (_, body) = h.call(&h.a, "GET", "/exceptions", None).await;
    let kinds: Vec<(i64, String)> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["row_index"].as_i64().unwrap(),
                e["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            (1, "mismatched".into()),
            (2, "failed".into()),
            (3, "unresolved".into())
        ],
        "a row appears once, under its row status when it failed"
    );
    assert_eq!(body["counts"]["open"]["mismatched"], 1);
    let (_, filtered) = h
        .call(&h.a, "GET", "/exceptions?kind=mismatched", None)
        .await;
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        filtered["items"][0]["reconciliation_reason"],
        "destination record differs at $.email"
    );
    let (_, other) = h.call(&h.b, "GET", "/exceptions", None).await;
    assert!(
        other["items"].as_array().unwrap().is_empty(),
        "organizations are isolated"
    );

    let uri = format!("/exceptions/{job}/1/resolve");
    let (st, _) = h
        .call(&h.a, "POST", &uri, Some(json!({"reason": "  "})))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a reason is required");
    let (st, _) = h
        .call(
            &viewer(&h, &h.a),
            "POST",
            &uri,
            Some(json!({"reason": "ok"})),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "viewers cannot mutate");
    let (st, _) = h
        .call(&h.b, "POST", &uri, Some(json!({"reason": "ok"})))
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/exceptions/{job}/0/resolve"),
            Some(json!({"reason": "ok"})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "a matched row has no exception");

    let (st, resolved) = h
        .call(
            &h.a,
            "POST",
            &uri,
            Some(json!({"reason": "CRM normalizes email case; accepted", "version": 0})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["state"], "resolved");
    assert_eq!(resolved["version"], 1);
    // A second operator acting on what they saw before: refused.
    let (st, body) = h
        .call(
            &h.a,
            "POST",
            &uri,
            Some(json!({"reason": "dup", "version": 0})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let (st, _) = h
        .call(&h.a, "POST", &uri, Some(json!({"reason": "dup"})))
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "already resolved");
    let (_, open) = h.call(&h.a, "GET", "/exceptions", None).await;
    assert_eq!(open["items"].as_array().unwrap().len(), 2);
    let (_, done) = h
        .call(&h.a, "GET", "/exceptions?state=resolved", None)
        .await;
    assert_eq!(
        done["items"][0]["resolution_reason"],
        "CRM normalizes email case; accepted"
    );
    assert_eq!(done["items"][0]["resolved_by_email"], "admin@org-a.test");

    // Resolving changed nothing about the row itself.
    let (status, attempts): (String, i32) = sqlx::query_as(
        "SELECT status::text, attempts FROM job_rows WHERE job_id = $1 AND row_index = 1",
    )
    .bind(job)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!((status.as_str(), attempts), ("succeeded", 1));

    // Assign the unresolved row; filter by assignee.
    let me: i64 = sqlx::query_scalar("SELECT id FROM users WHERE org_id = $1")
        .bind(h.a.id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    let (st, assigned) = h
        .call(
            &h.a,
            "POST",
            &format!("/exceptions/{job}/3/assign"),
            Some(json!({"assignee_id": me})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{assigned}");
    assert_eq!(assigned["assignee_email"], "admin@org-a.test");
    let (_, mine) = h.call(&h.a, "GET", "/exceptions?assignee=me", None).await;
    assert_eq!(mine["items"].as_array().unwrap().len(), 1);
    let (st, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/exceptions/{job}/3/assign"),
            Some(json!({"assignee_id": 424242})),
        )
        .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "only users of the organization"
    );

    // Reopen with a reason.
    let (st, reopened) = h
        .call(
            &h.a,
            "POST",
            &format!("/exceptions/{job}/1/reopen"),
            Some(json!({"reason": "CRM confirmed a real difference"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["state"], "open");

    // Resolve the failed row, then a retry fails it again: new evidence reopens it.
    let (st, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/exceptions/{job}/2/resolve"),
            Some(json!({"reason": "source fixed; will retry"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    sqlx::query("UPDATE job_rows SET attempts = 3, last_error = 'status 422: still invalid' WHERE job_id = $1 AND row_index = 2")
        .bind(job)
        .execute(&h.db)
        .await
        .unwrap();
    let (_, row2) = h
        .call(&h.a, "GET", &format!("/exceptions/{job}/2"), None)
        .await;
    assert_eq!(
        row2["state"], "open",
        "a later attempt reopens the exception"
    );
    // The retry changed row outcomes, so the reconciliation no longer
    // describes the job: its discrepancies leave the queue until it is rerun.
    let (_, after) = h.call(&h.a, "GET", "/exceptions?state=all", None).await;
    let rows: Vec<i64> = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["row_index"].as_i64().unwrap())
        .collect();
    assert_eq!(rows, vec![2, 3]);

    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_log WHERE entity = 'job_row_exception' ORDER BY id",
    )
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(actions, vec!["resolve", "assign", "reopen", "resolve"]);
}
