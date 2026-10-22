//! Route-level tests for release promotion between separate installations
//! (P3, docs/promotion.md). Each installation is a separate harness with its
//! own database: Dev exports, UAT/Prod import, approve and activate.
//! Run with: `cargo test --test releases -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use migration_api::config::InstallationEnvironment;
use serde_json::{json, Value};

const DEV_SECRET: &str = "dev-crm-token-NEVER-EXPORT-4f1c";
const UAT_SECRET: &str = "uat-crm-token-NEVER-EXPORT-9a2b";

fn definition(base: &str, upper_expr: &str) -> Value {
    json!({
        "id": "rt_contacts", "version": 1, "name": "Contacts",
        "source": {"type": "csv", "schema": [
            {"name": "email", "type": "string"}, {"name": "name", "type": "string"}]},
        "preprocess": [],
        "mapping": {"payload": {
            "email": {"$from": "email"},
            "name": {"$from": "name"},
            "upper": {"$py": upper_expr}
        }},
        "destination": {
            "type": "http", "method": "POST", "url": format!("{base}/v1/contacts"),
            "auth": {"type": "bearer", "secretRef": "crm.key"},
            "idempotencyHeader": "Idempotency-Key",
            "delivery": {"mode": "idempotent"}
        }
    })
}

fn fixtures() -> Value {
    json!([{
        "template": "rt_contacts", "name": "two contacts",
        "rows": [{"email": "a@example.test", "name": "Ada"}, {"email": "b@example.test", "name": "Bo"}],
        "expected": [{"email": "a@example.test", "name": "Ada"}, {"email": "b@example.test", "name": "Bo"}]
    }])
}

async fn ok(h: &Harness, org: &Org, method: &str, uri: &str, body: Option<Value>) -> Value {
    let (status, body) = h.call(org, method, uri, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {uri}: {body}");
    body
}

/// Local configuration an installation needs before it can run the release.
async fn configure(h: &Harness, base: &str, secret: &str) {
    ok(
        h,
        &h.a,
        "PUT",
        "/secrets/crm.key",
        Some(json!({"value": secret})),
    )
    .await;
    ok(
        h,
        &h.a,
        "PUT",
        "/release-bindings/destination/crm",
        Some(json!({"local_value": base})),
    )
    .await;
}

/// Dev: a published template and a published plan whose step uses it.
/// Returns the plan key.
async fn design(dev: &Harness) -> String {
    configure(dev, "https://crm.dev.example.test", DEV_SECRET).await;
    let tpl = ok(
        dev,
        &dev.a,
        "POST",
        "/rule-templates",
        Some(json!({"template_key": "rt_contacts", "name": "Contacts",
                    "schema_json": definition("https://crm.dev.example.test", "row['name'].upper()")})),
    )
    .await;
    let id = tpl["id"].as_i64().unwrap();
    ok(
        dev,
        &dev.a,
        "POST",
        &format!("/rule-templates/{id}/publish"),
        None,
    )
    .await;
    let plan = ok(
        dev,
        &dev.a,
        "POST",
        "/plans",
        Some(json!({"name": "Wave 1", "steps": [
            {"step_key": "contacts", "default_template_key": "rt_contacts", "completion_rule": "strict",
             "file_pattern": "contacts_*.csv"}]})),
    )
    .await;
    let plan_id = plan["plan"]["id"].as_i64().expect("plan id");
    ok(
        dev,
        &dev.a,
        "POST",
        &format!("/plans/{plan_id}/publish"),
        None,
    )
    .await;
    plan["plan"]["plan_key"].as_str().unwrap().to_string()
}

async fn export(h: &Harness, plan_key: &str) -> Value {
    ok(
        h,
        &h.a,
        "POST",
        "/releases/export",
        Some(json!({"plans": [plan_key], "fixtures": fixtures(), "label": "wave 1", "commit": "abc1234"})),
    )
    .await
}

async fn release_count(h: &Harness) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM releases")
        .fetch_one(&h.db)
        .await
        .unwrap()
}

async fn latest_template(h: &Harness) -> (i32, Value, Option<i64>) {
    sqlx::query_as(
        "SELECT version, schema_json, release_id FROM rule_templates
         WHERE org_id = $1 AND template_key = 'rt_contacts' AND published ORDER BY version DESC LIMIT 1",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn dev_to_uat_round_trip_preserves_digest_and_excludes_secrets() {
    let dev = setup_installation(InstallationEnvironment::Development).await;
    let uat = setup_installation(InstallationEnvironment::Uat).await;
    let plan_key = design(&dev).await;

    let bundle = export(&dev, &plan_key).await;
    let digest = bundle["digest"].as_str().unwrap().to_string();
    assert_eq!(
        export(&dev, &plan_key).await["digest"],
        digest,
        "export is deterministic"
    );
    let text = bundle.to_string();
    assert!(
        !text.contains(DEV_SECRET),
        "secret value leaked into the bundle"
    );
    assert!(
        !text.contains("crm.dev.example.test"),
        "local base URL leaked"
    );
    assert_eq!(
        bundle["content"]["templates"][0]["definition"]["destination"]["url"],
        "binding://crm/v1/contacts"
    );
    assert_eq!(bundle["provenance"]["sourceEnvironment"], "development");
    assert_eq!(bundle["provenance"]["commit"], "abc1234");

    // UAT has no bindings yet: the import names every missing one.
    let (status, body) = uat
        .call(
            &uat.a,
            "POST",
            "/releases/import",
            Some(json!({"bundle": bundle})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("missing local bindings"), "{msg}");
    assert!(msg.contains("destination binding \"crm\""), "{msg}");
    assert!(msg.contains("secret \"crm.key\""), "{msg}");
    assert_eq!(release_count(&uat).await, 0);

    configure(&uat, "https://crm.uat.example.test/", UAT_SECRET).await;
    let preview = ok(
        &uat,
        &uat.a,
        "POST",
        "/releases/verify",
        Some(json!({"bundle": bundle})),
    )
    .await;
    assert_eq!(preview["ok"], true, "{preview}");

    let imported = ok(
        &uat,
        &uat.a,
        "POST",
        "/releases/import",
        Some(json!({"bundle": bundle, "commit": "def5678"})),
    )
    .await;
    let release = &imported["release"];
    let id = release["id"].as_i64().unwrap();
    assert_eq!(imported["already_imported"], false);
    assert_eq!(release["digest"], digest);
    assert_eq!(release["status"], "pending_approval");
    assert_eq!(release["commit_sha"], "def5678");
    assert_eq!(release["author"], "admin@org-a.test");
    assert_eq!(release["source_environment"], "development");

    // Re-importing the same digest is a no-op.
    let again = ok(
        &uat,
        &uat.a,
        "POST",
        "/releases/import",
        Some(json!({"bundle": bundle})),
    )
    .await;
    assert_eq!(again["already_imported"], true);
    assert_eq!(again["release"]["id"], id);
    assert_eq!(release_count(&uat).await, 1);

    // Activation needs a recorded approval in UAT.
    let (status, body) = uat
        .call(&uat.a, "POST", &format!("/releases/{id}/activate"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let viewer = uat.user(&uat.a, "viewer@org-a.test", "viewer").await;
    let (status, _) = uat
        .call(
            &viewer,
            "POST",
            &format!("/releases/{id}/approve"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let editor = uat.user(&uat.a, "editor@org-a.test", "editor").await;
    let (status, _) = uat
        .call(
            &editor,
            "POST",
            "/releases/import",
            Some(json!({"bundle": bundle})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let approved = ok(
        &uat,
        &uat.a,
        "POST",
        &format!("/releases/{id}/approve"),
        Some(json!({"note": "fixtures pass"})),
    )
    .await;
    assert_eq!(approved["status"], "approved");
    let activated = ok(
        &uat,
        &uat.a,
        "POST",
        &format!("/releases/{id}/activate"),
        None,
    )
    .await;
    assert_eq!(activated["items"]["templates"][0]["created"], true);

    // The installation-local values were resolved on import.
    let (_, def, release_id) = latest_template(&uat).await;
    assert_eq!(
        def["destination"]["url"],
        "https://crm.uat.example.test/v1/contacts"
    );
    assert_eq!(def["destination"]["auth"]["secretRef"], "crm.key");
    assert_eq!(release_id, Some(id));
    let plan_status: String = sqlx::query_scalar(
        "SELECT status FROM plans WHERE org_id = $1 AND plan_key = $2 ORDER BY version DESC LIMIT 1",
    )
    .bind(uat.a.id)
    .bind(&plan_key)
    .fetch_one(&uat.db)
    .await
    .unwrap();
    assert_eq!(plan_status, "published");

    // Activating again changes nothing; exporting from UAT reproduces the
    // same digest, so the same release identity moves on to Production.
    let again = ok(
        &uat,
        &uat.a,
        "POST",
        &format!("/releases/{id}/activate"),
        None,
    )
    .await;
    assert_eq!(again["items"]["templates"][0]["created"], false);
    assert_eq!(again["items"]["plans"][0]["created"], false);
    let uat_bundle = export(&uat, &plan_key).await;
    assert_eq!(uat_bundle["digest"], digest);
    assert!(!uat_bundle.to_string().contains(UAT_SECRET));

    let detail = ok(&uat, &uat.a, "GET", &format!("/releases/{id}"), None).await;
    assert_eq!(detail["approvals"][0]["decision"], "approved");
    assert_eq!(detail["approvals"][0]["approver_email"], "admin@org-a.test");
    assert_eq!(detail["activations"].as_array().unwrap().len(), 2);
    let stored = ok(&uat, &uat.a, "GET", &format!("/releases/{id}/bundle"), None).await;
    assert_eq!(stored["digest"], digest);

    // The stored bundle and approval history cannot be rewritten.
    let err = sqlx::query("UPDATE releases SET bundle_json = '{}'::jsonb WHERE id = $1")
        .bind(id)
        .execute(&uat.db)
        .await
        .expect_err("bundle is immutable");
    assert!(err.to_string().contains("immutable"), "{err}");
    let err = sqlx::query("DELETE FROM release_approvals")
        .execute(&uat.db)
        .await
        .expect_err("approvals are append-only");
    assert!(err.to_string().contains("append-only"), "{err}");
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn tampered_bundles_are_rejected_and_audited() {
    let dev = setup_installation(InstallationEnvironment::Development).await;
    let plan_key = design(&dev).await;
    let bundle = export(&dev, &plan_key).await;

    let mut tampered = bundle.clone();
    tampered["content"]["templates"][0]["definition"]["destination"]["url"] =
        json!("binding://crm/v1/elsewhere");
    let (status, body) = dev
        .call(
            &dev.a,
            "POST",
            "/releases/import",
            Some(json!({"bundle": tampered})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("digest mismatch"),
        "{body}"
    );

    let mut newer = bundle.clone();
    newer["formatVersion"] = json!(99);
    let (status, body) = dev
        .call(
            &dev.a,
            "POST",
            "/releases/import",
            Some(json!({"bundle": newer})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("format version 99"),
        "{body}"
    );
    assert_eq!(release_count(&dev).await, 0);
    let rejected: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE entity = 'release' AND action = 'import_rejected'",
    )
    .fetch_one(&dev.db)
    .await
    .unwrap();
    assert_eq!(rejected, 2);

    // The untouched bundle imports into its own installation (Dev needs no
    // approval) and activation reuses the identical published version.
    let imported = ok(
        &dev,
        &dev.a,
        "POST",
        "/releases/import",
        Some(json!({"bundle": bundle})),
    )
    .await;
    assert_eq!(imported["release"]["status"], "ready");
    let id = imported["release"]["id"].as_i64().unwrap();
    let activated = ok(
        &dev,
        &dev.a,
        "POST",
        &format!("/releases/{id}/activate"),
        None,
    )
    .await;
    assert_eq!(activated["items"]["templates"][0]["created"], false);
    assert_eq!(activated["items"]["templates"][0]["version"], 1);
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn activating_an_earlier_release_reverts_future_executions() {
    let dev = setup_installation(InstallationEnvironment::Development).await;
    let uat = setup_installation(InstallationEnvironment::Uat).await;
    let plan_key = design(&dev).await;
    let r1 = export(&dev, &plan_key).await;

    let latest: i64 = sqlx::query_scalar(
        "SELECT id FROM rule_templates WHERE org_id = $1 AND template_key = 'rt_contacts'",
    )
    .bind(dev.a.id)
    .fetch_one(&dev.db)
    .await
    .unwrap();
    let v2 = ok(
        &dev,
        &dev.a,
        "POST",
        &format!("/rule-templates/{latest}/versions"),
        Some(json!({"name": "Contacts",
                    "schema_json": definition("https://crm.dev.example.test", "row['name'].lower()")})),
    )
    .await;
    ok(
        &dev,
        &dev.a,
        "POST",
        &format!("/rule-templates/{}/publish", v2["id"]),
        None,
    )
    .await;
    let r2 = export(&dev, &plan_key).await;
    assert_ne!(r1["digest"], r2["digest"]);

    configure(&uat, "https://crm.uat.example.test", UAT_SECRET).await;
    let mut ids = Vec::new();
    for bundle in [&r1, &r2] {
        let imported = ok(
            &uat,
            &uat.a,
            "POST",
            "/releases/import",
            Some(json!({"bundle": bundle})),
        )
        .await;
        let id = imported["release"]["id"].as_i64().unwrap();
        ok(
            &uat,
            &uat.a,
            "POST",
            &format!("/releases/{id}/approve"),
            Some(json!({"note": "ok"})),
        )
        .await;
        ids.push(id);
    }
    ok(
        &uat,
        &uat.a,
        "POST",
        &format!("/releases/{}/activate", ids[1]),
        None,
    )
    .await;
    let (v, def, rel) = latest_template(&uat).await;
    assert_eq!(
        def["mapping"]["payload"]["upper"]["$py"],
        "row['name'].lower()"
    );
    assert_eq!(rel, Some(ids[1]));

    // Revert: select release 1 again. A new version is created; the version
    // release 2 produced stays in history for the executions that used it.
    ok(
        &uat,
        &uat.a,
        "POST",
        &format!("/releases/{}/activate", ids[0]),
        None,
    )
    .await;
    let (v_after, def, rel) = latest_template(&uat).await;
    assert_eq!(
        def["mapping"]["payload"]["upper"]["$py"],
        "row['name'].upper()"
    );
    assert_eq!(rel, Some(ids[0]));
    assert_eq!(v_after, v + 1);

    // Rejection blocks activation.
    let r3 = {
        let mut b = r1.clone();
        b["provenance"]["label"] = json!("same content, new label");
        b
    };
    let same = ok(
        &uat,
        &uat.a,
        "POST",
        "/releases/import",
        Some(json!({"bundle": r3})),
    )
    .await;
    assert_eq!(
        same["already_imported"], true,
        "identity is the content digest"
    );
    let (status, _) = uat
        .call(
            &uat.a,
            "POST",
            &format!("/releases/{}/reject", ids[1]),
            Some(json!({})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a rejection needs a reason"
    );
    ok(
        &uat,
        &uat.a,
        "POST",
        &format!("/releases/{}/reject", ids[1]),
        Some(json!({"note": "regression in UAT"})),
    )
    .await;
    let (status, _) = uat
        .call(
            &uat.a,
            "POST",
            &format!("/releases/{}/activate", ids[1]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn production_approval_needs_a_second_admin_and_uat_evidence() {
    let dev = setup_installation(InstallationEnvironment::Development).await;
    let prod = setup_installation(InstallationEnvironment::Production).await;
    let plan_key = design(&dev).await;
    let bundle = export(&dev, &plan_key).await;
    configure(&prod, "https://crm.example.com", "prod-crm-token-0000").await;

    let imported = ok(
        &prod,
        &prod.a,
        "POST",
        "/releases/import",
        Some(json!({"bundle": bundle})),
    )
    .await;
    let id = imported["release"]["id"].as_i64().unwrap();
    assert_eq!(imported["release"]["environment"], "production");

    let (status, body) = prod
        .call(
            &prod.a,
            "POST",
            &format!("/releases/{id}/approve"),
            Some(json!({"evidence": "UAT release 1 activation"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "importer approved own release: {body}"
    );

    let second = prod.user(&prod.a, "second-admin@org-a.test", "admin").await;
    let (status, _) = prod
        .call(
            &second,
            "POST",
            &format!("/releases/{id}/approve"),
            Some(json!({})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "production approval cites UAT evidence"
    );
    let approved = ok(
        &prod,
        &second,
        "POST",
        &format!("/releases/{id}/approve"),
        Some(json!({"evidence": "UAT release 1, job 42 reconciled", "note": "go"})),
    )
    .await;
    assert_eq!(approved["status"], "approved");
    ok(
        &prod,
        &prod.a,
        "POST",
        &format!("/releases/{id}/activate"),
        None,
    )
    .await;
    let (_, def, _) = latest_template(&prod).await;
    assert_eq!(
        def["destination"]["url"],
        "https://crm.example.com/v1/contacts"
    );

    // Revoking the secret makes a later activation fail rather than run with
    // a missing credential.
    ok(&prod, &prod.a, "DELETE", "/secrets/crm.key", None).await;
    let (status, body) = prod
        .call(&prod.a, "POST", &format!("/releases/{id}/activate"), None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("secret \"crm.key\""));
}
