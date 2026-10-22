//! Route-level tests for P2 truthful preview, fixtures and full-source
//! preflight. The orchestrator bridge is wiremock, so these assert what the
//! API sends to `PreviewWorkflow`/`PreflightWorkflow` and how it shapes the
//! results. Run with: `cargo test --test preview_preflight -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

fn template() -> Value {
    json!({
        "id": "rt_chain", "version": 1, "name": "chain",
        "source": {"type": "csv", "schema": [{"name": "email", "type": "string"}]},
        "preprocess": [],
        "steps": [
            {"name": "create", "mapping": {"payload": {"email": {"$from": "email"}, "score": {"$py": "len(row['email'])"}}},
             "destination": {"type": "http", "method": "POST", "url": "https://crm.test/c"}},
            {"name": "tag", "mapping": {"payload": {"id": {"$fromResponse": "create", "path": "$.id"}}},
             "destination": {"type": "http", "method": "POST", "url": "https://crm.test/t"}}
        ]
    })
}

/// What PreviewWorkflow would return for one row with a fixture for "create".
fn preview_result() -> Value {
    json!({
        "engine": "transform-worker",
        "python_evaluated": true,
        "rows": [{
            "index": 0, "input": {"email": "a@x"},
            "steps": [
                {"step": "create", "method": "POST", "url": "https://crm.test/c",
                 "payload": {"email": "a@x", "score": 3}, "response": {"id": "c1"}, "response_source": "fixture"},
                {"step": "tag", "method": "POST", "url": "https://crm.test/t",
                 "payload": {"id": "c1"}, "response_source": "none"}
            ]
        }]
    })
}

async fn mount_execute(h: &Harness, status: u16, body: Value) {
    Mock::given(method("POST"))
        .and(path("/v1/workflows/execute"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&h.mocks)
        .await;
}

async fn executes(h: &Harness) -> Vec<Value> {
    h.mocks
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path() == "/v1/workflows/execute")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

async fn seed_template(h: &Harness, org: &Org, key: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
         VALUES ($1, $2, 1, 'chain', $3, true) RETURNING id",
    )
    .bind(org.id)
    .bind(key)
    .bind(template())
    .fetch_one(&h.db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore] // requires docker
async fn dry_run_runs_preview_workflow_with_fixture_responses() {
    let h = setup().await;
    mount_execute(&h, 200, json!({"result": preview_result()})).await;

    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/dry-run",
            Some(json!({
                "template": template(),
                "rows": [{"email": "a@x"}],
                "responses": {"create": {"id": "c1"}},
                "expected": [{"create": {"email": "a@x", "score": 4}, "tag": {"id": "c1"}}]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["engine"], "transform-worker");
    assert_eq!(body["python_evaluated"], true);
    assert_eq!(body["rows"][0]["steps"][1]["payload"]["id"], "c1");
    assert_eq!(
        body["previews"][0]["steps"][0]["payload"]["score"], 3,
        "legacy previews keep the per-step shape"
    );
    assert_eq!(body["expectations"]["checked"], 2);
    assert_eq!(body["expectations"]["passed"], 1);
    assert_eq!(
        body["expectations"]["failed"][0]["mismatches"][0]["path"],
        "$.score"
    );

    let sent = executes(&h).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["workflowType"], "PreviewWorkflow");
    assert_eq!(sent[0]["input"]["responses"]["create"]["id"], "c1");
    assert_eq!(sent[0]["input"]["rows"][0]["email"], "a@x");
    assert!(
        h.workflow_starts().await.is_empty(),
        "a preview never starts a job workflow"
    );
}

#[tokio::test]
#[ignore] // requires docker
async fn dry_run_reports_preview_failures_and_invalid_input() {
    let h = setup().await;
    mount_execute(
        &h,
        422,
        json!({"error": "transform worker unavailable: no worker on task queue \"transforms\""}),
    )
    .await;
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/dry-run",
            Some(json!({"template": template(), "rows": [{"email": "a@x"}]})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body.to_string().contains("transform worker unavailable"),
        "{body}"
    );

    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/dry-run",
            Some(json!({"template": {"steps": []}, "rows": [{}]})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "invalid template");
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/dry-run",
            Some(json!({"template": template(), "rows": [[1, 2]]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "rows must be objects");
}

#[tokio::test]
#[ignore] // requires docker
async fn fixtures_are_saved_per_template_key_run_and_org_scoped() {
    let h = setup().await;
    mount_execute(&h, 200, json!({"result": preview_result()})).await;
    let tpl_a = seed_template(&h, &h.a, "rt_chain").await;

    let fixture = json!({
        "name": "happy path",
        "rows": [{"email": "a@x"}],
        "responses": {"create": {"id": "c1"}},
        "expected": [{"tag": {"id": "c1"}}]
    });
    let (status, saved) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{tpl_a}/fixtures"),
            Some(fixture.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["template_version"], 1);
    let fid = saved["id"].as_i64().unwrap();

    // Saving the same name replaces it.
    let mut changed = fixture.clone();
    changed["rows"] = json!([{"email": "b@x"}]);
    let (status, again) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{tpl_a}/fixtures"),
            Some(changed),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["id"], fid);
    assert_eq!(again["rows"][0]["email"], "b@x");

    let (status, list) = h
        .call(
            &h.a,
            "GET",
            &format!("/rule-templates/{tpl_a}/fixtures"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    let (status, run) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{tpl_a}/fixtures/{fid}/run"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["fixture"]["name"], "happy path");
    assert_eq!(run["expectations"]["passed"], 1);
    let sent = executes(&h).await;
    assert_eq!(sent[0]["input"]["template"]["id"], "rt_chain");
    assert_eq!(sent[0]["input"]["rows"][0]["email"], "b@x");

    // Org B sees nothing of org A's template or fixture.
    for (verb, uri) in [
        ("GET", format!("/rule-templates/{tpl_a}/fixtures")),
        (
            "POST",
            format!("/rule-templates/{tpl_a}/fixtures/{fid}/run"),
        ),
        ("DELETE", format!("/rule-templates/{tpl_a}/fixtures/{fid}")),
    ] {
        let (status, _) = h.call(&h.b, verb, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{verb} {uri}");
    }
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            "/dry-run",
            Some(json!({"template": template(), "fixture_id": fid})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "foreign fixture id");

    let (status, _) = h
        .call(
            &h.a,
            "DELETE",
            &format!("/rule-templates/{tpl_a}/fixtures/{fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_log WHERE org_id = $1 AND entity = 'template_fixture' ORDER BY id",
    )
    .bind(h.a.id)
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(actions, vec!["create", "update", "delete"]);
}

#[tokio::test]
#[ignore] // requires docker
async fn preflight_starts_workflow_for_a_registered_file_and_is_org_scoped() {
    let h = setup().await;
    let up = h.upload(&h.a, "customers.csv").await;
    let source_id = up["source_id"].as_i64().unwrap();

    let (status, pf) = h
        .call(
            &h.a,
            "POST",
            "/preflight",
            Some(json!({
                "rule_template_id": h.a.template_id,
                "source_ref": {"source_id": source_id},
                "evaluate_rows": 100
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{pf}");
    assert_eq!(pf["status"], "running");
    assert_eq!(pf["source_id"], source_id);
    let id = pf["id"].as_i64().unwrap();

    let starts = h.workflow_starts().await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["workflowType"], "PreflightWorkflow");
    let input = &starts[0]["input"];
    assert_eq!(input["preflightId"], id);
    assert_eq!(input["evaluateRows"], 100);
    assert_eq!(input["sourceRef"]["source_id"], source_id);
    assert_eq!(input["ruleTemplateVersion"], 1);
    assert_eq!(h.job_count(&h.a).await, 0, "preflight creates no job");

    // The workflow records its summary; the API serves it.
    sqlx::query(
        "UPDATE preflight_runs SET status = 'completed', summary = $2, finished_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(json!({"verdict": "failed", "records": 2, "issues": [{"kind": "type_mismatch"}]}))
    .execute(&h.db)
    .await
    .unwrap();
    let (status, got) = h.call(&h.a, "GET", &format!("/preflight/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["summary"]["verdict"], "failed");
    let (status, list) = h
        .call(
            &h.a,
            "GET",
            &format!("/preflight?source_id={source_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["items"][0]["id"], id);
    assert!(
        list["items"][0]["summary"].get("issues").is_none(),
        "list omits issues"
    );

    let (status, _) = h.call(&h.b, "GET", &format!("/preflight/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            "/preflight",
            Some(json!({"rule_template_id": h.b.template_id, "source_ref": {"source_id": source_id}})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "org B cannot read A's file"
    );
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            "/preflight",
            Some(json!({"rule_template_id": h.a.template_id, "source_ref": {"source_id": source_id}})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "org B cannot use A's template"
    );
    assert_eq!(h.workflow_starts().await.len(), 1);
}
