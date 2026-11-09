//! Route tests for business-key relationships (R10, ADR 0009): the
//! read-only business-key map, blocked rows on job pages and in the
//! exception queue (R12), retry of blocked rows, and template validation of
//! identity and `$lookup`. The orchestrator writes the map; it is seeded
//! here the way the ledger records it.
//! Run with: `cargo test --test relationships -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};

const GOLDEN: &str =
    include_str!("../../../packages/rule-schema/fixtures/golden_relationships.json");

async fn job(h: &Harness, org: &Org, campaign: Option<i64>, status: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id, campaign_id)
         VALUES ($1, $2, 1, '{}'::jsonb, $3::job_status, $4, $5) RETURNING id",
    )
    .bind(org.id)
    .bind(org.template_id)
    .bind(status)
    .bind(format!("mig-{}", uuid::Uuid::new_v4()))
    .bind(campaign)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

async fn campaign(h: &Harness, org: &Org, key: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO campaigns (org_id, campaign_key, name) VALUES ($1, $2, $2) RETURNING id",
    )
    .bind(org.id)
    .bind(key)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

/// Records a key the way the orchestrator does, in the job's scope.
async fn key(h: &Harness, job: i64, entity: &str, key: &str, state: &str, dest: Option<&str>) {
    sqlx::query(
        "INSERT INTO business_keys (org_id, campaign_id, entity, business_key, state, destination_id, reason, job_id, row_index, confirmed_at)
         SELECT org_id, campaign_id, $2, $3, $4, $5, CASE WHEN $4 = 'confirmed' THEN NULL ELSE 'status 422' END, id, 0,
                CASE WHEN $4 = 'confirmed' THEN now() END
         FROM jobs WHERE id = $1",
    )
    .bind(job)
    .bind(entity)
    .bind(key)
    .bind(state)
    .bind(dest)
    .execute(&h.db)
    .await
    .unwrap();
}

fn keys_of(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            format!(
                "{}/{}={}",
                i["entity"].as_str().unwrap(),
                i["business_key"].as_str().unwrap(),
                i["destination_id"]
                    .as_str()
                    .unwrap_or(i["state"].as_str().unwrap())
            )
        })
        .collect()
}

#[tokio::test]
#[ignore] // requires docker
async fn business_keys_never_cross_organizations_or_campaigns() {
    let h = setup().await;
    let a_default = job(&h, &h.a, None, "succeeded").await;
    let wave2 = campaign(&h, &h.a, "wave-2").await;
    let a_wave2 = job(&h, &h.a, Some(wave2), "succeeded").await;
    let b_default = job(&h, &h.b, None, "succeeded").await;
    key(&h, a_default, "customer", "C-1", "confirmed", Some("a-1")).await;
    key(&h, a_default, "customer", "C-2", "failed", None).await;
    key(&h, a_wave2, "customer", "C-1", "confirmed", Some("a2-1")).await;
    key(&h, b_default, "customer", "C-1", "confirmed", Some("b-1")).await;

    let (st, body) = h.call(&h.a, "GET", "/business-keys", None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        keys_of(&body),
        vec!["customer/C-1=a-1", "customer/C-2=failed"]
    );
    assert_eq!(body["items"][1]["reason"], "status 422");

    let (_, body) = h
        .call(
            &h.a,
            "GET",
            &format!("/business-keys?campaign_id={wave2}"),
            None,
        )
        .await;
    assert_eq!(keys_of(&body), vec!["customer/C-1=a2-1"]);
    let (_, body) = h.call(&h.b, "GET", "/business-keys", None).await;
    assert_eq!(keys_of(&body), vec!["customer/C-1=b-1"]);

    // Another organization's campaign is not found, not empty.
    let (st, _) = h
        .call(
            &h.b,
            "GET",
            &format!("/business-keys?campaign_id={wave2}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (_, body) = h
        .call(
            &h.a,
            "GET",
            "/business-keys?entity=customer&state=confirmed&key=C-1",
            None,
        )
        .await;
    assert_eq!(keys_of(&body), vec!["customer/C-1=a-1"]);
    let (st, _) = h.call(&h.a, "GET", "/business-keys?state=lost", None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (_, body) = h.call(&h.a, "GET", "/business-keys/entities", None).await;
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["entity"], "customer");
    assert_eq!(items[0]["total"], 2);
    assert_eq!(items[0]["confirmed"], 1);
    assert_eq!(items[0]["failed"], 1);
}

#[tokio::test]
#[ignore] // requires docker
async fn blocked_rows_are_exceptions_with_their_parent_reason_and_are_retried() {
    let h = setup().await;
    let j = job(&h, &h.a, None, "failed").await;
    let reason = "parent customer \"C-9\" is failed: status 422: invalid email";
    sqlx::query(
        "INSERT INTO job_rows (job_id, row_index, status, attempts, last_error, row_json) VALUES
         ($1, 0, 'succeeded', 1, NULL, '{\"sub\":\"S-0\"}'),
         ($1, 1, 'blocked', 1, $2, '{\"sub\":\"S-1\",\"customer\":\"C-9\"}'),
         ($1, 2, 'blocked', 1, $2, '{\"sub\":\"S-2\",\"customer\":\"C-9\"}'),
         ($1, 3, 'unresolved', 1, 'outcome unknown', '{\"sub\":\"S-3\"}')",
    )
    .bind(j)
    .bind(reason)
    .execute(&h.db)
    .await
    .unwrap();

    // Job records page: a blocked filter and count.
    let (st, body) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs/{j}/rows?status=blocked&page=1&page_size=10"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(body["counts"]["blocked"], 2, "{body}");

    // Exception queue: kind blocked, the parent reason, retryable.
    let (_, body) = h.call(&h.a, "GET", "/exceptions?kind=blocked", None).await;
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{body}");
    assert_eq!(items[0]["kind"], "blocked");
    assert_eq!(items[0]["last_error"], reason);
    assert_eq!(body["counts"]["open"]["blocked"], 2);
    let (_, groups) = h.call(&h.a, "GET", "/exceptions/groups", None).await;
    let blocked = groups["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["kind"] == "blocked")
        .expect("a blocked cause");
    assert_eq!(blocked["count"], 2);
    assert_eq!(blocked["retryable"], true);
    assert_eq!(blocked["primary_action"], "retry");
    assert!(
        blocked["title"]
            .as_str()
            .unwrap()
            .starts_with("Waiting for a parent record"),
        "{blocked}"
    );
    // Blocked records group by their parent's failure: the parent's error
    // is part of the reason, normalised like any other cause.
    assert_eq!(blocked["cause"], "422 · invalid email", "{blocked}");
    let (st, one) = h
        .call(&h.a, "GET", &format!("/exceptions/{j}/1"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(one["kind"], "blocked");

    // Another organization sees none of it.
    let (_, other) = h.call(&h.b, "GET", "/exceptions?kind=blocked", None).await;
    assert!(other["items"].as_array().unwrap().is_empty());

    // Bulk retry of the cause: every retryable row of the job is selected,
    // so the job retries them in one run; the unresolved row is untouched.
    let (st, out) = h
        .call(
            &h.a,
            "POST",
            "/exceptions/bulk",
            Some(json!({"action": "retry", "group": blocked["key"]})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["applied"], 2, "{out}");
    assert_eq!(out["started_jobs"][0]["job_id"], j);
    let starts = h.workflow_starts().await;
    assert_eq!(starts.len(), 1);
    assert!(
        starts[0].to_string().contains("RetryFailedRowsWorkflow"),
        "{}",
        starts[0]
    );
}

#[tokio::test]
#[ignore] // requires docker
async fn retry_all_counts_blocked_rows() {
    let h = setup().await;
    let j = job(&h, &h.a, None, "failed").await;
    sqlx::query(
        "INSERT INTO job_rows (job_id, row_index, status, attempts, last_error) VALUES
         ($1, 0, 'blocked', 1, 'parent customer \"C-1\" has not been migrated in this campaign (absent)')",
    )
    .bind(j)
    .execute(&h.db)
    .await
    .unwrap();
    let (st, body) = h
        .call(&h.a, "POST", &format!("/jobs/{j}/retry-failed"), None)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_ne!(
        body["retried"], 0,
        "a job with only blocked rows has something to retry: {body}"
    );
    assert_eq!(h.workflow_starts().await.len(), 1);
}

#[tokio::test]
#[ignore] // requires docker
async fn templates_with_identity_and_lookups_are_validated_on_save() {
    let h = setup().await;
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let (st, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(json!({"template_key": "subscriptions", "name": "Subscriptions", "schema_json": golden})),
        )
        .await;
    assert!(st.is_success(), "{st}: {body}");

    let mut bad = golden.clone();
    bad["steps"][0]["mapping"]["payload"]["customerId"] =
        json!({"$lookup": {"entity": "customer", "key": {"$fromResponse": "x", "path": "$.id"}}});
    let (st, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(json!({"template_key": "bad-lookup", "name": "Bad", "schema_json": bad})),
        )
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    let mut no_path = golden.clone();
    no_path["identity"] =
        json!({"entity": "subscription", "key": {"$from": "subscription_number"}});
    no_path.as_object_mut().unwrap().remove("reconciliation");
    let (st, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(
                json!({"template_key": "no-id-path", "name": "No id path", "schema_json": no_path}),
            ),
        )
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("idPath"), "{body}");
}
