//! Campaigns and installation environment (product plan P1).
//!
//! Real router, real Postgres (testcontainers, or TEST_DATABASE_URL), wiremock
//! for S3 and the Temporal bridge. Run with:
//! `cargo test --test campaigns -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};

async fn default_campaign(h: &Harness, org: &Org) -> Value {
    let (status, list) = h.call(org, "GET", "/campaigns", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["is_default"] == true)
        .cloned()
        .expect("default campaign is always listed")
}

#[tokio::test]
#[ignore] // requires docker or TEST_DATABASE_URL
async fn installation_environment_is_recorded_and_cannot_be_relabelled() {
    let h = setup().await;
    let (status, inst) = h.call(&h.a, "GET", "/installation", None).await;
    assert_eq!(status, StatusCode::OK, "{inst}");
    assert_eq!(inst["environment"], "uat");

    // Restarting with no configured value keeps the recorded environment;
    // a different configured value is refused.
    let kept = migration_api::installation::ensure(&h.db, None)
        .await
        .unwrap();
    assert_eq!(kept.environment, "uat");
    let err = migration_api::installation::ensure(&h.db, Some("production"))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("belongs to a uat installation"),
        "{err}"
    );
    assert!(migration_api::installation::ensure(&h.db, Some("staging"))
        .await
        .is_err());

    // Rows written before the environment was recorded are stamped with it.
    sqlx::query("ALTER TABLE jobs DISABLE TRIGGER jobs_environment")
        .execute(&h.db)
        .await
        .unwrap();
    let legacy: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, temporal_workflow_id)
         VALUES ($1, $2, 1, '{}', 'legacy-wf') RETURNING id",
    )
    .bind(h.a.id)
    .bind(h.a.template_id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE jobs ENABLE TRIGGER jobs_environment")
        .execute(&h.db)
        .await
        .unwrap();
    migration_api::installation::ensure(&h.db, Some("uat"))
        .await
        .unwrap();
    let env: Option<String> = sqlx::query_scalar("SELECT environment FROM jobs WHERE id = $1")
        .bind(legacy)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(env.as_deref(), Some("uat"));
}

#[tokio::test]
#[ignore] // requires docker or TEST_DATABASE_URL
async fn campaigns_are_org_scoped_and_validated() {
    let h = setup().await;
    let default = default_campaign(&h, &h.a).await;
    assert_eq!(default["campaign_key"], "default");

    let (status, wave) = h
        .call(
            &h.a,
            "POST",
            "/campaigns",
            Some(json!({"name": "Billing wave 1", "description": "Q4"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{wave}");
    assert_eq!(wave["campaign_key"], "billing-wave-1");
    assert_eq!(wave["is_default"], false);

    let (status, dup) = h
        .call(
            &h.a,
            "POST",
            "/campaigns",
            Some(json!({"name": "Again", "campaign_key": "billing-wave-1"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{dup}");
    for bad in [
        json!({"name": "x", "campaign_key": "default"}),
        json!({"name": "x", "campaign_key": "Bad Key"}),
        json!({"name": "  "}),
    ] {
        let (status, body) = h.call(&h.a, "POST", "/campaigns", Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    // Org B sees neither org A's campaign nor can it submit into it.
    let wave_id = wave["id"].as_i64().unwrap();
    let (status, _) = h
        .call(&h.b, "GET", &format!("/campaigns/{wave_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, list_b) = h.call(&h.b, "GET", "/campaigns", None).await;
    assert!(list_b["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["org_id"] == h.b.id));
    let up = h.upload(&h.b, "b.csv").await;
    let mut body = h.job_body(&h.b, json!({"source_id": up["source_id"]}));
    body["campaign_id"] = json!(wave_id);
    let (status, err) = h.call(&h.b, "POST", "/jobs", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(h.job_count(&h.b).await, 0, "nothing created");
}

#[tokio::test]
#[ignore] // requires docker or TEST_DATABASE_URL
async fn submissions_record_campaign_and_environment() {
    let h = setup().await;
    let default = default_campaign(&h, &h.a).await;
    let (_, wave) = h
        .call(&h.a, "POST", "/campaigns", Some(json!({"name": "Wave"})))
        .await;
    let wave_id = wave["id"].as_i64().unwrap();

    // A job submitted into a campaign, and one with no campaign.
    let up = h.upload(&h.a, "customers.csv").await;
    let mut body = h.job_body(&h.a, json!({"source_id": up["source_id"]}));
    body["campaign_id"] = json!(wave_id);
    let (status, job) = h.call(&h.a, "POST", "/jobs", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["campaign_id"], wave_id);
    assert_eq!(job["environment"], "uat");
    let (status, plain) = h
        .call(
            &h.a,
            "POST",
            "/jobs",
            Some(h.job_body(&h.a, json!({"source_id": up["source_id"]}))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert_eq!(plain["campaign_id"], default["id"]);

    let (_, detail) = h
        .call(&h.a, "GET", &format!("/jobs/{}", job["id"]), None)
        .await;
    assert_eq!(detail["campaign_name"], "Wave");
    let (_, listed) = h
        .call(&h.a, "GET", &format!("/jobs?campaign_id={wave_id}"), None)
        .await;
    let ids: Vec<&Value> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| &j["id"])
        .collect();
    assert_eq!(ids, vec![&job["id"]], "list filters by campaign");

    // A package submitted into a campaign.
    let archive = h.upload(&h.a, "wave-1.zip").await;
    let (status, batch) = h
        .call(
            &h.a,
            "POST",
            "/batches",
            Some(
                json!({"source_ref": {"source_id": archive["source_id"]}, "campaign_id": wave_id}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["campaign_id"], wave_id);
    assert_eq!(batch["campaign_name"], "Wave");
    assert_eq!(batch["environment"], "uat");
    assert!(
        batch["binding_json"].is_null(),
        "bound at admission, not at submission"
    );

    // A plan belongs to a campaign; its runs cannot be moved to another.
    let (status, created) = h
        .call(
            &h.a,
            "POST",
            "/plans",
            Some(json!({"name": "Billing", "campaign_id": wave_id, "steps": [
                {"step_key": "accounts"},
                {"step_key": "contacts", "depends_on": ["accounts"], "dependency_version": "2"}
            ]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let plan = &created["plan"];
    assert_eq!(plan["campaign_id"], wave_id);
    assert_eq!(plan["campaign_name"], "Wave");
    assert_eq!(plan["environment"], "uat");
    assert_eq!(created["steps"][0]["dependency_version"], "1");
    assert_eq!(created["steps"][1]["dependency_version"], "2");
    let plan_id = plan["id"].as_i64().unwrap();
    let (status, _) = h
        .call(&h.a, "POST", &format!("/plans/{plan_id}/publish"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    // The harness uploads identical bytes for every file; re-register them
    // as a CSV (the archive upload above re-labelled the same object).
    let csv = h.upload(&h.a, "accounts.csv").await;
    let mut run = json!({"source_ref": {"source_id": csv["source_id"]}, "step_key": "accounts",
        "rule_template_id": h.a.template_id, "campaign_id": default["id"]});
    let (status, err) = h
        .call(
            &h.a,
            "POST",
            &format!("/plans/{plan_id}/runs"),
            Some(run.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    run["campaign_id"] = json!(wave_id);
    let (status, ok) = h
        .call(&h.a, "POST", &format!("/plans/{plan_id}/runs"), Some(run))
        .await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    assert_eq!(ok["run"]["campaign_id"], wave_id, "{ok}");
    assert_eq!(ok["run"]["environment"], "uat");

    // Revising keeps the campaign; the plan list filters by it.
    let (_, revised) = h
        .call(&h.a, "POST", &format!("/plans/{plan_id}/revise"), None)
        .await;
    assert_eq!(revised["plan"]["campaign_id"], wave_id);
    let (_, in_default) = h
        .call(
            &h.a,
            "GET",
            &format!("/plans?campaign_id={}", default["id"]),
            None,
        )
        .await;
    assert_eq!(in_default["items"].as_array().unwrap().len(), 0);
    let (_, in_wave) = h
        .call(&h.a, "GET", &format!("/plans?campaign_id={wave_id}"), None)
        .await;
    assert_eq!(in_wave["items"].as_array().unwrap().len(), 1);

    let (_, campaigns) = h.call(&h.a, "GET", "/campaigns", None).await;
    let w = campaigns["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == wave_id)
        .unwrap()
        .clone();
    assert_eq!(
        (w["jobs"].clone(), w["batches"].clone(), w["plans"].clone()),
        (json!(1), json!(1), json!(1))
    );
}
