//! Route-level tests for UX-04 / BL-004: correcting a failed row of a test
//! execution and retrying just that row. Run with:
//! `cargo test --test row_corrections -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};

fn chain_template() -> Value {
    json!({
        "id": "rt_customers", "version": 1, "name": "Customers",
        "source": {"type": "csv", "schema": [
            {"name": "email", "type": "string"},
            {"name": "age", "type": "integer"}
        ]},
        "preprocess": [],
        "steps": [
            {"name": "createContact",
             "mapping": {"payload": {"email": {"$from": "email"}}},
             "destination": {"type": "http", "method": "POST", "url": "http://api/contacts"}},
            {"name": "attachAddress",
             "mapping": {"payload": {
                 "city": {"$from": "city"},
                 "contactRef": {"$fromResponse": "createContact", "path": "$.data.id"}}},
             "destination": {"type": "http", "method": "POST",
                 "url": "http://api/contacts/{contactId}/addresses",
                 "pathParams": {"contactId": {"$fromResponse": "createContact", "path": "$.data.id"}}}}
        ]
    })
}

/// A finished job: row 0 failed at its second step, row 1 unresolved, row 2
/// succeeded.
async fn seed(h: &Harness, org: &Org, mode: &str) -> (i64, String) {
    sqlx::query("UPDATE rule_templates SET schema_json = $2 WHERE id = $1")
        .bind(org.template_id)
        .bind(chain_template())
        .execute(&h.db)
        .await
        .unwrap();
    let workflow_id = format!("mig-{}-{}", org.id, uuid::Uuid::new_v4());
    let job_id: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id, execution_mode)
         VALUES ($1, $2, 1, '{}'::jsonb, 'failed'::job_status, $3, $4) RETURNING id",
    )
    .bind(org.id)
    .bind(org.template_id)
    .bind(&workflow_id)
    .bind(mode)
    .fetch_one(&h.db)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO job_rows (job_id, row_index, status, attempts, last_error, row_json, payload_json, response_json) VALUES
         ($1, 0, 'failed', 1, 'step "attachAddress": status 422', '{"email":"a@b.test","city":"","age":"41"}', '{"city":""}', '{"error":"city required"}'),
         ($1, 1, 'unresolved', 1, 'outcome unknown: status 503', '{"email":"c@d.test","city":"Rome","age":"30"}', NULL, NULL),
         ($1, 2, 'succeeded', 1, NULL, '{"email":"e@f.test","city":"Oslo","age":"22"}', NULL, NULL)"#,
    )
    .bind(job_id)
    .execute(&h.db)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO job_row_steps (job_id, row_index, step_index, step_name, status, attempts, request_url, request_json, response_status, response_json, last_error) VALUES
         ($1, 0, 0, 'createContact', 'succeeded', 1, 'http://api/contacts', '{"email":"a@b.test"}', 201, '{"data":{"id":"c-1"}}', NULL),
         ($1, 0, 1, 'attachAddress', 'failed', 1, 'http://api/contacts/c-1/addresses', '{"city":"","contactRef":"c-1"}', 422, '{"error":"city required"}', 'status 422')"#,
    )
    .bind(job_id)
    .execute(&h.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations (job_id, row_index, step_index, step_name, operation_key, payload_sha256, state)
         VALUES ($1, 1, 0, 'createContact', 'k', 'p', 'unresolved')",
    )
    .bind(job_id)
    .execute(&h.db)
    .await
    .unwrap();
    (job_id, workflow_id)
}

async fn retry_starts(h: &Harness) -> Vec<Value> {
    h.workflow_starts()
        .await
        .into_iter()
        .filter(|s| s["workflowType"] == "RetryRowWorkflow" || s["input"]["retryRow"].is_object())
        .collect()
}

#[tokio::test]
#[ignore] // requires docker
async fn corrections_are_refused_outside_test_executions() {
    let h = setup().await;
    let (job, _) = seed(&h, &h.a, "standard").await;

    let (code, body) = h
        .call(&h.a, "GET", &format!("/jobs/{job}/rows/0/inputs"), None)
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["editable"], false);
    assert_eq!(body["execution_mode"], "standard");

    for (uri, payload) in [
        (
            format!("/jobs/{job}/rows/0/inputs"),
            json!({"base_revision": 0, "values": {"city": "Oslo"}}),
        ),
        (format!("/jobs/{job}/rows/0/preview"), json!({})),
        (
            format!("/jobs/{job}/rows/0/inputs/0/retry"),
            json!({"request_id": "r-1"}),
        ),
    ] {
        let (code, body) = h.call(&h.a, "POST", &uri, Some(payload)).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert!(body.to_string().contains("test execution"), "{body}");
    }
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM job_row_input_revisions")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(stored, 0);
    assert!(retry_starts(&h).await.is_empty());
}

#[tokio::test]
#[ignore] // requires docker
async fn submission_records_the_execution_mode() {
    let h = setup().await;
    let upload = h.upload(&h.a, "people.csv").await;
    let mut body = h.job_body(&h.a, upload["source_ref"].clone());
    body["execution_mode"] = json!("production");
    let (code, resp) = h.call(&h.a, "POST", "/jobs", Some(body.clone())).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{resp}");

    body["execution_mode"] = json!("test");
    let (code, resp) = h.call(&h.a, "POST", "/jobs", Some(body)).await;
    assert_eq!(code, StatusCode::OK, "{resp}");
    assert_eq!(resp["execution_mode"], "test");
    let (_, job) = h
        .call(&h.a, "GET", &format!("/jobs/{}", resp["id"]), None)
        .await;
    assert_eq!(job["execution_mode"], "test");
}

#[tokio::test]
#[ignore] // requires docker
async fn a_correction_is_a_new_audited_revision_and_retries_only_that_row() {
    let h = setup().await;
    let (job, workflow_id) = seed(&h, &h.a, "test").await;
    let inputs = format!("/jobs/{job}/rows/0/inputs");

    // Invalid edits are refused field by field, and nothing is stored.
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &inputs,
            Some(json!({"base_revision": 0, "values": {"nope": "x", "age": "forty"}})),
        )
        .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let fields: Vec<&str> = body["error"]["details"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["field"].as_str().unwrap())
        .collect();
    assert_eq!(fields, vec!["age", "nope"]);

    // Unsaved values preview with the bound template.
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{job}/rows/0/preview"),
            Some(json!({"values": {"city": "Oslo"}})),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["valid"], true);
    assert_eq!(body["dispatchable"], true);
    assert_eq!(body["template"]["version"], 1);
    assert_eq!(body["plan"]["steps"][0]["action"], "reuse");
    assert_eq!(
        body["plan"]["steps"][1]["payload"],
        json!({"city": "Oslo", "contactRef": "c-1"})
    );

    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &inputs,
            Some(json!({"base_revision": 0, "values": {"city": "Oslo"}, "note": "city was blank"})),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    assert_eq!(body["revision"]["revision"], 1);
    assert_eq!(body["revision"]["changed_fields"], json!(["city"]));
    assert_eq!(body["preview"]["reuse_steps"], json!(["createContact"]));

    // A stale base is refused.
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &inputs,
            Some(json!({"base_revision": 0, "values": {"city": "Bergen"}})),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");

    let (_, listed) = h.call(&h.a, "GET", &inputs, None).await;
    let revs = listed["revisions"].as_array().unwrap();
    assert_eq!(revs.len(), 2, "{listed}");
    assert_eq!(
        revs[0]["row_json"]["city"], "",
        "the record as read is kept"
    );
    assert_eq!(revs[1]["row_json"]["city"], "Oslo");
    assert_eq!(revs[1]["created_by_email"], "admin@org-a.test");
    let (action, before, after): (String, Value, Value) = sqlx::query_as(
        "SELECT action, before_json, after_json FROM audit_log WHERE entity = 'job_row' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(action, "correct_input");
    assert_eq!(before["values"], json!({"city": ""}));
    assert_eq!(after["values"], json!({"city": "Oslo"}));

    // Retry only row 0 from revision 1.
    let retry = format!("/jobs/{job}/rows/0/inputs/1/retry");
    let (code, body) = h
        .call(&h.a, "POST", &retry, Some(json!({"request_id": "req-1"})))
        .await;
    assert_eq!(code, StatusCode::ACCEPTED, "{body}");
    let retry_id = body["retry"]["id"].as_i64().unwrap();
    assert_eq!(body["retry"]["status"], "queued");
    assert_eq!(body["retry"]["prior_evidence"]["row"]["status"], "failed");
    let starts = retry_starts(&h).await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["workflowId"], format!("{workflow_id}-retry"));
    let rr = &starts[0]["input"]["retryRow"];
    assert_eq!(rr["rowIndex"], 0);
    assert_eq!(rr["inputRevision"], 1);
    assert_eq!(rr["reuseSteps"], json!(["createContact"]));
    assert_eq!(rr["fromStart"], false);
    assert_eq!(rr["retryId"], retry_id);
    assert_eq!(rr["generation"], format!("row-retry-{retry_id}"));

    // The new attempt is listed straight away, with the evidence it replaces.
    let (_, attempts) = h
        .call(&h.a, "GET", &format!("/jobs/{job}/rows/0/attempts"), None)
        .await;
    assert_eq!(attempts["retries"][0]["id"], retry_id);
    assert_eq!(
        attempts["retries"][0]["prior_evidence"]["steps"][1]["response_json"],
        json!({"error": "city required"})
    );

    // Resubmission after the outcome is recorded returns it, nothing starts.
    sqlx::query("UPDATE job_row_retries SET status = 'failed' WHERE id = $1")
        .bind(retry_id)
        .execute(&h.db)
        .await
        .unwrap();
    let (code, body) = h
        .call(&h.a, "POST", &retry, Some(json!({"request_id": "req-1"})))
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["duplicate"], true);
    assert_eq!(body["retry"]["id"], retry_id);
    assert_eq!(retry_starts(&h).await.len(), 1);
    // The same request id cannot be reused for a different retry.
    let (code, _) = h
        .call(
            &h.a,
            "POST",
            &retry,
            Some(json!({"request_id": "req-1", "mode": "restart"})),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT);

    // Other organizations see nothing.
    let (code, _) = h.call(&h.b, "GET", &inputs, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let (code, _) = h
        .call(&h.b, "POST", &retry, Some(json!({"request_id": "req-b"})))
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    // Rows that did not fail cannot be corrected.
    let (code, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{job}/rows/2/inputs"),
            Some(json!({"base_revision": 0, "values": {"city": "x"}})),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT);
}

#[tokio::test]
#[ignore] // requires docker
async fn edits_that_change_earlier_steps_need_a_restart() {
    let h = setup().await;
    let (job, _) = seed(&h, &h.a, "test").await;
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{job}/rows/0/inputs"),
            Some(json!({"base_revision": 0, "values": {"email": "fixed@b.test", "city": "Oslo"}})),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    assert_eq!(body["preview"]["resume_allowed"], false);

    let retry = format!("/jobs/{job}/rows/0/inputs/1/retry");
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &retry,
            Some(json!({"request_id": "r-resume"})),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("restart"), "{body}");
    assert!(retry_starts(&h).await.is_empty());

    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &retry,
            Some(json!({"request_id": "r-restart", "mode": "restart"})),
        )
        .await;
    assert_eq!(code, StatusCode::ACCEPTED, "{body}");
    let starts = retry_starts(&h).await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["input"]["retryRow"]["fromStart"], true);
    assert_eq!(starts[0]["input"]["retryRow"]["reuseSteps"], json!([]));
}

#[tokio::test]
#[ignore] // requires docker
async fn unresolved_rows_need_a_recovery_decision_and_running_jobs_wait() {
    let h = setup().await;
    let (job, _) = seed(&h, &h.a, "test").await;
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{job}/rows/1/inputs"),
            Some(json!({"base_revision": 0, "values": {"city": "Milan"}})),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    let retry = format!("/jobs/{job}/rows/1/inputs/1/retry");

    let (code, body) = h
        .call(&h.a, "POST", &retry, Some(json!({"request_id": "u-1"})))
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("recovery_decision"), "{body}");

    // A known outcome needs no decision.
    let (code, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/jobs/{job}/rows/0/inputs/0/retry"),
            Some(json!({"request_id": "f-1", "recovery_decision": "not_applied"})),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);

    sqlx::query("UPDATE jobs SET status = 'running'::job_status WHERE id = $1")
        .bind(job)
        .execute(&h.db)
        .await
        .unwrap();
    let (code, _) = h
        .call(
            &h.a,
            "POST",
            &retry,
            Some(json!({"request_id": "u-2", "recovery_decision": "not_applied"})),
        )
        .await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "nothing is dispatched while the job runs"
    );
    assert!(retry_starts(&h).await.is_empty());

    sqlx::query("UPDATE jobs SET status = 'failed'::job_status WHERE id = $1")
        .bind(job)
        .execute(&h.db)
        .await
        .unwrap();
    let (code, body) = h
        .call(
            &h.a,
            "POST",
            &retry,
            Some(json!({"request_id": "u-3", "recovery_decision": "not_applied"})),
        )
        .await;
    assert_eq!(code, StatusCode::ACCEPTED, "{body}");
    let starts = retry_starts(&h).await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["input"]["retryRow"]["confirmNotApplied"], true);
    let (action, after): (String, Value) = sqlx::query_as(
        "SELECT action, after_json FROM audit_log WHERE entity = 'job_row' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(action, "correction_retry");
    assert_eq!(after["recovery_decision"], "not_applied");
}
