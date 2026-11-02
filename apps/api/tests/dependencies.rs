//! Cross-package dependencies (product plan P4, ADR 0008): the coordinator
//! graph, history drilldown, evidence actions, plan graph versions and
//! package prerequisite evidence.
//!
//! Real router, real Postgres (testcontainers, or TEST_DATABASE_URL). Run with:
//! `cargo test --test dependencies -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};

struct Provided {
    batch: i64,
    stage: i64,
    job: i64,
}

/// A package file that provides `provides`, with its job, finishing as
/// `stage_status` (which fires the completion index).
async fn provider(
    h: &Harness,
    org: &Org,
    batch_key: &str,
    stage: &str,
    provides: Value,
    stage_status: &str,
    error: Option<&str>,
) -> Provided {
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM batches")
        .fetch_one(&h.db)
        .await
        .unwrap();
    let batch: i64 = sqlx::query_scalar(
        "INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, batch_key)
         VALUES ($1, '{}', 'running', $2, $3) RETURNING id",
    )
    .bind(org.id)
    .bind(format!("wf-{batch_key}-{n}"))
    .bind(batch_key)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let stage_id: i64 = sqlx::query_scalar(
        "INSERT INTO batch_stages (batch_id, stage_index, stage_key, file_path, template_key, status, provides)
         VALUES ($1, 0, $2, $2 || '.csv', 'rt_customers', 'pending', $3) RETURNING id",
    )
    .bind(batch)
    .bind(stage)
    .bind(&provides)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let job_status = if stage_status == "succeeded" {
        "succeeded"
    } else {
        "failed"
    };
    let job: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id,
            batch_id, batch_stage_id)
         VALUES ($1, $2, 1, '{}', $3::job_status, $4, $5, $6) RETURNING id",
    )
    .bind(org.id)
    .bind(org.template_id)
    .bind(job_status)
    .bind(format!("job-{batch}-{stage}"))
    .bind(batch)
    .bind(stage_id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE batch_stages SET status = $2::batch_status, job_id = $3, error_message = $4 WHERE id = $1",
    )
    .bind(stage_id)
    .bind(stage_status)
    .bind(job)
    .bind(error)
    .execute(&h.db)
    .await
    .unwrap();
    Provided {
        batch,
        stage: stage_id,
        job,
    }
}

/// A running package whose pending file requires `requires` (and provides `provides`).
async fn dependent(
    h: &Harness,
    org: &Org,
    batch_key: &str,
    stage: &str,
    requires: Value,
    provides: Value,
) -> (i64, i64) {
    let batch: i64 = sqlx::query_scalar(
        "INSERT INTO batches (org_id, source_ref, status, temporal_workflow_id, batch_key)
         VALUES ($1, '{}', 'running', $2, $3) RETURNING id",
    )
    .bind(org.id)
    .bind(format!("wf-dep-{batch_key}"))
    .bind(batch_key)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let stage_id: i64 = sqlx::query_scalar(
        "INSERT INTO batch_stages (batch_id, stage_index, stage_key, file_path, template_key, status, requires, provides)
         VALUES ($1, 0, $2, $2 || '.csv', 'rt_customers', 'pending', $3, $4) RETURNING id",
    )
    .bind(batch)
    .bind(stage)
    .bind(&requires)
    .bind(&provides)
    .fetch_one(&h.db)
    .await
    .unwrap();
    (batch, stage_id)
}

/// Records the claim the orchestrator makes at dispatch, with the same
/// database resolver it uses.
async fn claim(h: &Harness, batch: i64, stage: i64, key: &str, version: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO dependency_claims (org_id, campaign_id, environment, dependency_key, dependency_version,
            dependent_kind, batch_id, batch_stage_id, source, completion_id, provider_job_id, evidence_revision, completion_policy)
         SELECT b.org_id, b.campaign_id, b.environment, $3, $4, 'batch_stage', b.id, $2, 'history',
                r.completion_id, r.job_id, r.evidence_revision, 'execution'
         FROM batches b, dependency_resolve(b.org_id, b.campaign_id, b.environment, $3, $4, 'execution') r
         WHERE b.id = $1 AND r.outcome = 'selected'
         RETURNING id",
    )
    .bind(batch)
    .bind(stage)
    .bind(key)
    .bind(version)
    .fetch_one(&h.db)
    .await
    .expect("the requirement resolves")
}

fn node<'a>(graph: &'a Value, id: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id)
        .unwrap_or_else(|| panic!("no node {id} in {graph}"))
}

#[tokio::test]
#[ignore] // requires docker or TEST_DATABASE_URL
async fn graph_and_drilldown_link_the_exact_historical_executions() {
    let h = setup().await;
    let customers = json!([{"key": "customers", "version": "1"}]);
    let failed = provider(
        &h,
        &h.a,
        "wave-1",
        "customers",
        customers.clone(),
        "failed",
        Some("12 of 40 rows failed"),
    )
    .await;
    let first = provider(
        &h,
        &h.a,
        "wave-1",
        "customers",
        customers.clone(),
        "succeeded",
        None,
    )
    .await;
    let rerun = provider(
        &h,
        &h.a,
        "wave-1",
        "customers",
        customers.clone(),
        "succeeded",
        None,
    )
    .await;
    let (dep_batch, dep_stage) = dependent(
        &h,
        &h.a,
        "wave-2",
        "orders",
        customers.clone(),
        json!([{"key": "orders", "version": "1"}]),
    )
    .await;
    claim(&h, dep_batch, dep_stage, "customers", "1").await;
    // Something nobody provides yet, and a key only complete at another version.
    dependent(
        &h,
        &h.a,
        "wave-3",
        "invoices",
        json!([{"key": "billing", "version": "1"}, {"key": "customers", "version": "2"}]),
        json!([]),
    )
    .await;

    let (status, graph) = h.call(&h.a, "GET", "/dependencies", None).await;
    assert_eq!(status, StatusCode::OK, "{graph}");
    assert_eq!(graph["environment"], "uat");
    let c = node(&graph, "customers@1");
    assert_eq!(c["status"], "satisfied");
    assert_eq!(
        c["selected_job_id"], rerun.job,
        "the latest re-run of the one provider is selected"
    );
    assert_eq!(
        c["completions"], 2,
        "the failed attempt is not a completion"
    );
    assert_eq!(c["providers"], json!(["package:wave-1/customers"]));
    assert!(c["required_by"]
        .as_array()
        .unwrap()
        .contains(&json!("package wave-2/orders")));
    assert_eq!(node(&graph, "billing@1")["status"], "waiting");
    assert_eq!(node(&graph, "customers@2")["outcome"], "version_mismatch");
    let edges = graph["edges"].as_array().unwrap();
    assert!(
        edges.iter().any(|e| e["from"] == "customers@1"
            && e["to"] == "orders@1"
            && e["via"] == json!(["package wave-2/orders"])),
        "{edges:?}"
    );

    let (status, d) = h
        .call(
            &h.a,
            "GET",
            "/dependencies/node?key=customers&version=1",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["resolution"]["outcome"], "selected");
    assert_eq!(d["selected"]["job_id"], rerun.job);
    assert_eq!(d["selected"]["batch_id"], rerun.batch);
    assert_eq!(
        d["reconciled_resolution"]["outcome"],
        "awaiting_reconciliation"
    );
    // Every historical attempt, newest first, with the exact execution it was.
    let attempts = d["attempts"].as_array().unwrap();
    let jobs: Vec<i64> = attempts
        .iter()
        .map(|a| a["job_id"].as_i64().unwrap())
        .collect();
    assert_eq!(jobs, vec![rerun.job, first.job, failed.job], "{attempts:?}");
    let failed_attempt = attempts.iter().find(|a| a["job_id"] == failed.job).unwrap();
    assert_eq!(failed_attempt["status"], "failed");
    assert_eq!(failed_attempt["batch_id"], failed.batch);
    assert_eq!(failed_attempt["batch_stage_id"], failed.stage);
    assert!(
        failed_attempt["completion_id"].is_null(),
        "a failed attempt never completes"
    );
    let first_attempt = attempts.iter().find(|a| a["job_id"] == first.job).unwrap();
    assert!(first_attempt["completion_id"].is_i64());
    // Completions carry their evidence; the dependent names the exact evidence it ran on.
    let completions = d["completions"].as_array().unwrap();
    assert_eq!(completions.len(), 2);
    assert!(completions
        .iter()
        .all(|c| c["qualifies"] == true && c["evidence_revision"] == 1));
    let deps = d["dependents"].as_array().unwrap();
    let orders = deps.iter().find(|x| x["stage_key"] == "orders").unwrap();
    assert_eq!(orders["batch_id"], dep_batch);
    assert_eq!(orders["claim_state"], "satisfied");
    assert_eq!(orders["provider_job_id"], rerun.job);
    assert_eq!(orders["completion_id"], d["selected"]["id"]);
    assert!(d["errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "attempt"
            && e["job_id"] == failed.job
            && e["message"] == "12 of 40 rows failed"));

    let (_, other) = h
        .call(
            &h.a,
            "GET",
            "/dependencies/node?key=customers&version=2",
            None,
        )
        .await;
    assert_eq!(other["resolution"]["outcome"], "version_mismatch");
    assert_eq!(other["other_versions"], json!(["1"]));
    assert!(other["resolution"]["reason"]
        .as_str()
        .unwrap()
        .contains("complete only at version 1"));

    // Another organization sees none of it and cannot name org A's campaign.
    let (_, graph_b) = h.call(&h.b, "GET", "/dependencies", None).await;
    assert_eq!(graph_b["nodes"], json!([]));
    let campaign_a: i64 = sqlx::query_scalar("SELECT org_default_campaign($1)")
        .bind(h.a.id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    let (status, _) = h
        .call(
            &h.b,
            "GET",
            &format!("/dependencies?campaign_id={campaign_a}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore] // requires docker or TEST_DATABASE_URL
async fn reopening_a_completion_blocks_and_marks_started_dependents_affected() {
    let h = setup().await;
    let customers = json!([{"key": "customers", "version": "1"}]);
    let p = provider(
        &h,
        &h.a,
        "wave-1",
        "customers",
        customers.clone(),
        "succeeded",
        None,
    )
    .await;
    let (dep_batch, dep_stage) =
        dependent(&h, &h.a, "wave-2", "orders", customers.clone(), json!([])).await;
    let claim_id = claim(&h, dep_batch, dep_stage, "customers", "1").await;
    let completion: i64 =
        sqlx::query_scalar("SELECT id FROM dependency_completions WHERE batch_stage_id = $1")
            .bind(p.stage)
            .fetch_one(&h.db)
            .await
            .unwrap();
    let uri = format!("/dependencies/completions/{completion}/reopen");

    let viewer = h.user(&h.a, "viewer@org-a.test", "viewer").await;
    let (status, _) = h
        .call(&viewer, "POST", &uri, Some(json!({"reason": "x"})))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "viewers cannot act on evidence"
    );
    let (status, _) = h
        .call(&h.b, "POST", &uri, Some(json!({"reason": "x"})))
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another organization's completion"
    );
    let operator = h.user(&h.a, "operator@org-a.test", "operator").await;
    let (status, body) = h
        .call(&operator, "POST", &uri, Some(json!({"reason": "  "})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = h
        .call(
            &operator,
            "POST",
            &uri,
            Some(json!({"reason": "loaded into the wrong tenant"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["completion"]["execution_status"], "reopened");
    assert_eq!(body["completion"]["qualifies"], false);
    assert_eq!(body["completion"]["invalidated_by"], "operator@org-a.test");
    assert_eq!(body["completion"]["evidence_revision"], 2);
    assert_eq!(body["completion"]["affected"], 1);
    let (status, _) = h
        .call(&operator, "POST", &uri, Some(json!({"reason": "again"})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (_, graph) = h.call(&h.a, "GET", "/dependencies", None).await;
    let n = node(&graph, "customers@1");
    assert_eq!(n["status"], "blocked");
    assert_eq!(n["affected"], 1);
    assert!(n["reason"]
        .as_str()
        .unwrap()
        .contains("loaded into the wrong tenant"));

    let (_, d) = h
        .call(
            &h.a,
            "GET",
            "/dependencies/node?key=customers&version=1",
            None,
        )
        .await;
    let orders = &d["dependents"][0];
    assert_eq!(orders["claim_state"], "affected");
    assert!(orders["affected_reason"]
        .as_str()
        .unwrap()
        .contains("after this started"));
    assert!(d["errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "affected" && e["claim_id"] == claim_id));

    // The package page shows the evidence and that it was withdrawn since.
    let (_, batch) = h
        .call(&h.a, "GET", &format!("/batches/{dep_batch}"), None)
        .await;
    let pre = &batch["prerequisites"][0];
    assert_eq!(pre["state"], "affected");
    assert_eq!(pre["provider_job_id"], p.job);
    assert_eq!(pre["provider_batch_id"], p.batch);
    assert_eq!(pre["evidence_revision"], 1);
    assert_eq!(pre["current_evidence_revision"], 2);

    // Investigation is recorded, once.
    let ack = format!("/dependencies/claims/{claim_id}/acknowledge");
    let (status, _) = h
        .call(&viewer, "POST", &ack, Some(json!({"note": "x"})))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            &ack,
            Some(json!({"note": "orders re-pointed to the right tenant by hand"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["claim"]["state"], "acknowledged");
    let (status, _) = h
        .call(&h.a, "POST", &ack, Some(json!({"note": "again"})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE org_id = $1 AND entity IN ('dependency_completion', 'dependency_claim')",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(audits, 2);
}

async fn create_plan(
    h: &Harness,
    name: &str,
    steps: Value,
    policy: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({"name": name, "steps": steps});
    if let Some(p) = policy {
        body["completion_policy"] = json!(p);
    }
    h.call(&h.a, "POST", "/plans", Some(body)).await
}

#[tokio::test]
#[ignore] // requires docker or TEST_DATABASE_URL
async fn plan_publish_refuses_cross_plan_cycles_and_versions_are_frozen() {
    let h = setup().await;
    let (status, a) = create_plan(
        &h,
        "Accounts",
        json!([{"step_key": "accounts", "requires": [{"key": "orders", "version": "1"}]}]),
        Some("reconciled"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["plan"]["completion_policy"], "reconciled");
    let a_id = a["plan"]["id"].as_i64().unwrap();
    let (status, body) = h
        .call(&h.a, "POST", &format!("/plans/{a_id}/publish"), None)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "nothing provides orders yet, so there is no loop: {body}"
    );
    assert_eq!(body["requirements"][0]["outcome"], "missing");

    let (_, b) = create_plan(
        &h,
        "Orders",
        json!([{"step_key": "orders", "requires": [{"key": "accounts", "version": "1"}]}]),
        None,
    )
    .await;
    let b_id = b["plan"]["id"].as_i64().unwrap();
    let (status, body) = h
        .call(&h.a, "POST", &format!("/plans/{b_id}/publish"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("cross-package dependency cycle"), "{msg}");
    assert!(
        msg.contains("requires accounts@1, provided by plan "),
        "{msg}"
    );
    assert!(
        msg.contains("requires orders@1, provided by plan "),
        "{msg}"
    );

    // Invalid requirement shapes and policies.
    let (status, body) = create_plan(
        &h,
        "Self",
        json!([{"step_key": "accounts"}, {"step_key": "contacts", "requires": [{"key": "accounts", "version": "1"}]}]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("which is a step of this plan"));
    let (status, _) = create_plan(&h, "Bad", json!([{"step_key": "x"}]), Some("eventually")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A published version is frozen; a coordinator edit makes the next version.
    let (status, _) = h
        .call(
            &h.a,
            "PUT",
            &format!("/plans/{a_id}"),
            Some(json!({"name": "Accounts", "steps": [{"step_key": "accounts"}]})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let frozen = sqlx::query("UPDATE plan_steps SET requires = '[]' WHERE plan_id = $1")
        .bind(a_id)
        .execute(&h.db)
        .await;
    assert!(
        frozen.is_err(),
        "the database refuses changes to a published graph"
    );
    let (status, v2) = h
        .call(&h.a, "POST", &format!("/plans/{a_id}/revise"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{v2}");
    assert_eq!(v2["plan"]["version"], 2);
    assert_eq!(
        v2["plan"]["completion_policy"], "reconciled",
        "a revision keeps the policy"
    );
    let v2_id = v2["plan"]["id"].as_i64().unwrap();
    let (status, body) = h
        .call(
            &h.a,
            "PUT",
            &format!("/plans/{v2_id}"),
            Some(json!({"name": "Accounts", "completion_policy": "execution",
                "steps": [{"step_key": "accounts", "requires": [{"key": "orders", "version": "2"}]}]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, v1) = h.call(&h.a, "GET", &format!("/plans/{a_id}"), None).await;
    assert_eq!(
        v1["steps"][0]["requires"],
        json!([{"key": "orders", "version": "1"}]),
        "version 1 keeps its graph"
    );
    assert_eq!(v1["plan"]["completion_policy"], "reconciled");
    let (_, v2) = h.call(&h.a, "GET", &format!("/plans/{v2_id}"), None).await;
    assert_eq!(
        v2["steps"][0]["requires"],
        json!([{"key": "orders", "version": "2"}])
    );
    assert_eq!(v2["plan"]["completion_policy"], "execution");

    // Requirement status on the plan follows the completion index, under the
    // plan's policy.
    let p = provider(
        &h,
        &h.a,
        "wave-1",
        "orders",
        json!([{"key": "orders", "version": "1"}]),
        "succeeded",
        None,
    )
    .await;
    let (_, v1) = h.call(&h.a, "GET", &format!("/plans/{a_id}"), None).await;
    assert_eq!(
        v1["requirements"][0]["outcome"], "awaiting_reconciliation",
        "{}",
        v1["requirements"]
    );
    sqlx::query(
        "WITH r AS (INSERT INTO reconciliation_runs (org_id, job_id, revision, outcome_revision, mode, status)
                    VALUES ($1, $2, 1, 0, 'receipt', 'running') RETURNING id)
         UPDATE jobs SET reconciliation_revision = 1 WHERE id = $2",
    )
    .bind(h.a.id)
    .bind(p.job)
    .execute(&h.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE reconciliation_runs SET status = 'completed', verdict = 'clean' WHERE job_id = $1",
    )
    .bind(p.job)
    .execute(&h.db)
    .await
    .unwrap();
    let (_, v1) = h.call(&h.a, "GET", &format!("/plans/{a_id}"), None).await;
    assert_eq!(v1["requirements"][0]["outcome"], "selected");
    assert_eq!(v1["requirements"][0]["job_id"], p.job);
}
