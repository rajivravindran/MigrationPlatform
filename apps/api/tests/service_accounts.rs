//! Route-level tests for service accounts and API keys (BL-009): creating
//! an account and a key, using the key as a bearer credential on the
//! existing REST API, and the refusals: revoked, expired and disabled keys,
//! a key whose role or scopes do not allow the call, another organization,
//! and machine sessions that try to manage keys.
//! Run with: `cargo test --test service_accounts -- --ignored`

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use serde_json::{json, Value};

/// Calls the API with a bearer credential (a key or a token).
async fn with_bearer(
    h: &Harness,
    bearer: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {bearer}"));
    let body = match body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    h.send(req.body(body).unwrap()).await
}

async fn create_account(h: &Harness, org: &Org, name: &str, role: &str) -> Value {
    let (status, body) = h
        .call(
            org,
            "POST",
            "/service-accounts",
            Some(json!({"name": name, "role": role, "description": "for tests"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn issue_key(
    h: &Harness,
    org: &Org,
    account: i64,
    scopes: &[&str],
    days: Option<i64>,
) -> Value {
    let (status, body) = h
        .call(
            org,
            "POST",
            &format!("/service-accounts/{account}/keys"),
            Some(json!({"name": "k", "scopes": scopes, "expires_in_days": days})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn key_authenticates_as_the_account_with_its_role_and_scopes() {
    let h = setup().await;
    let account = create_account(&h, &h.a, "ci agent", "editor").await;
    assert_eq!(account["role"], "editor");
    assert_eq!(account["key_count"], 0);
    let account_id = account["id"].as_i64().unwrap();

    let issued = issue_key(
        &h,
        &h.a,
        account_id,
        &["templates:write", "jobs:read"],
        Some(30),
    )
    .await;
    let key = issued["key"].as_str().unwrap().to_string();
    assert!(key.starts_with("mpk_"), "{key}");
    assert_eq!(issued["key_prefix"], key[..14]);
    assert!(issued["expires_at"].is_string());
    assert!(
        issued.get("key_hash").is_none(),
        "the hash is never returned"
    );

    // The key is a bearer credential on the existing API.
    let (status, me) = with_bearer(&h, &key, "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["kind"], "service");
    assert_eq!(me["role"], "editor");
    assert_eq!(me["org_id"], h.a.id);
    assert_eq!(me["service_account"], "ci agent");
    assert!(me["email"].is_null());
    assert_eq!(me["api_key_id"], issued["id"]);

    let (status, list) = with_bearer(&h, &key, "GET", "/rule-templates", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["items"].as_array().unwrap().len(),
        1,
        "only org A's templates"
    );
    assert_eq!(list["items"][0]["org_id"], h.a.id);

    // A write within scope and role works, and is audited as the account.
    let (status, created) = with_bearer(
        &h,
        &key,
        "POST",
        "/rule-templates",
        Some(json!({"name": "By agent", "schema_json": {
            "id": "rt_agent", "version": 1, "name": "By agent",
            "source": {"type": "csv", "schema": [{"name": "email", "type": "string"}]},
            "preprocess": [],
            "mapping": {"payload": {"email": {"$from": "email"}}},
            "destination": {"type": "http", "method": "POST", "url": "https://example.test/v1"}
        }})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let actor_name: Option<String> = sqlx::query_scalar(
        "SELECT actor_name FROM audit_log WHERE org_id = $1 AND entity = 'rule_template' AND entity_id = $2 ORDER BY id DESC LIMIT 1",
    )
    .bind(h.a.id)
    .bind(created["id"].as_i64().unwrap().to_string())
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(
        actor_name.as_deref(),
        Some("ci agent"),
        "Activity names the service account"
    );

    // Out of scope: 403 with the scope named, before the handler runs.
    let (status, body) =
        with_bearer(&h, &key, "POST", "/dry-run", Some(json!({"template": {}}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("dry_run"));
    let (status, _) = with_bearer(&h, &key, "POST", "/jobs/1/pause", None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "jobs:read does not cover jobs:write"
    );

    // Routes not in the scope map need "*".
    let (status, _) = with_bearer(&h, &key, "GET", "/secrets", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // last_used_at is recorded.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let (status, detail) = h
        .call(
            &h.a,
            "GET",
            &format!("/service-accounts/{account_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert!(detail["keys"][0]["last_used_at"].is_string(), "{detail}");
    assert!(detail["last_used_at"].is_string());
    assert_eq!(detail["active_key_count"], 1);

    // Audit entries for the account and the key exist and never hold the key.
    let entries: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT entity, action, after_json FROM audit_log WHERE org_id = $1 AND entity IN ('service_account', 'api_key') ORDER BY id",
    )
    .bind(h.a.id)
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(entries[0].0, "service_account");
    assert_eq!(entries[0].1, "create");
    assert_eq!(entries[1].0, "api_key");
    assert_eq!(entries[1].1, "create");
    assert_eq!(entries[1].2["key_prefix"], issued["key_prefix"]);
    assert!(!entries[1].2.to_string().contains(&key));
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn role_of_the_account_limits_the_key() {
    let h = setup().await;
    let account = create_account(&h, &h.a, "watcher", "viewer").await;
    let account_id = account["id"].as_i64().unwrap();
    let issued = issue_key(&h, &h.a, account_id, &["*"], None).await;
    let key = issued["key"].as_str().unwrap();

    // Every scope, but the viewer role refuses template creation.
    let (status, _) = with_bearer(&h, key, "GET", "/rule-templates", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = with_bearer(
        &h,
        key,
        "POST",
        "/rule-templates",
        Some(json!({"name": "x", "schema_json": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Raising the role takes effect on the next request (no new key needed).
    let (status, updated) = h
        .call(
            &h.a,
            "PATCH",
            &format!("/service-accounts/{account_id}"),
            Some(json!({"role": "operator"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["role"], "operator");
    let (_, me) = with_bearer(&h, key, "GET", "/auth/me", None).await;
    assert_eq!(me["role"], "operator");
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn revoked_expired_and_disabled_keys_are_refused() {
    let h = setup().await;
    let account = create_account(&h, &h.a, "bot", "editor").await;
    let account_id = account["id"].as_i64().unwrap();

    // Revoked.
    let issued = issue_key(&h, &h.a, account_id, &["*"], None).await;
    let key = issued["key"].as_str().unwrap().to_string();
    let key_id = issued["id"].as_i64().unwrap();
    let (status, _) = with_bearer(&h, &key, "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, revoked) = h
        .call(
            &h.a,
            "DELETE",
            &format!("/service-accounts/{account_id}/keys/{key_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert!(revoked["revoked_at"].is_string());
    let (status, _) = with_bearer(&h, &key, "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a revoked key is refused");
    let (status, again) = h
        .call(
            &h.a,
            "DELETE",
            &format!("/service-accounts/{account_id}/keys/{key_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "revoking twice is a no-op: {again}");

    // Expired: issue with a lifetime, then move expires_at into the past.
    let issued = issue_key(&h, &h.a, account_id, &["*"], Some(1)).await;
    let key = issued["key"].as_str().unwrap().to_string();
    sqlx::query("UPDATE api_keys SET expires_at = now() - interval '1 minute' WHERE id = $1")
        .bind(issued["id"].as_i64().unwrap())
        .execute(&h.db)
        .await
        .unwrap();
    let (status, _) = with_bearer(&h, &key, "GET", "/auth/me", None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "an expired key is refused"
    );

    // Disabled account: its live key stops at once; no new key can be issued.
    let issued = issue_key(&h, &h.a, account_id, &["*"], None).await;
    let key = issued["key"].as_str().unwrap().to_string();
    let (status, _) = with_bearer(&h, &key, "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = h
        .call(
            &h.a,
            "PATCH",
            &format!("/service-accounts/{account_id}"),
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = with_bearer(&h, &key, "GET", "/auth/me", None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a disabled account's key is refused"
    );
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/service-accounts/{account_id}/keys"),
            Some(json!({"name": "k2", "scopes": ["*"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = h
        .call(
            &h.a,
            "PATCH",
            &format!("/service-accounts/{account_id}"),
            Some(json!({"disabled": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = with_bearer(&h, &key, "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::OK, "enabling restores the key");

    // Wrong secret with a real prefix, and garbage, are 401.
    let forged = format!("{}_{}", &key[..14], "x".repeat(40));
    let (status, _) = with_bearer(&h, &forged, "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = with_bearer(&h, "mpk_nonsense", "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn organizations_and_roles_are_isolated() {
    let h = setup().await;
    let account = create_account(&h, &h.a, "shared-name", "editor").await;
    let account_id = account["id"].as_i64().unwrap();
    let issued = issue_key(&h, &h.a, account_id, &["*"], None).await;
    let key_id = issued["id"].as_i64().unwrap();
    let key = issued["key"].as_str().unwrap();

    // Org B's admin cannot see, change, key or revoke org A's account.
    let (status, _) = h
        .call(
            &h.b,
            "GET",
            &format!("/service-accounts/{account_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, list) = h.call(&h.b, "GET", "/service-accounts", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["total"], 0, "{list}");
    let (status, _) = h
        .call(
            &h.b,
            "PATCH",
            &format!("/service-accounts/{account_id}"),
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            &format!("/service-accounts/{account_id}/keys"),
            Some(json!({"name": "steal", "scopes": ["*"]})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h
        .call(
            &h.b,
            "DELETE",
            &format!("/service-accounts/{account_id}/keys/{key_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = with_bearer(&h, key, "GET", "/auth/me", None).await;
    assert_eq!(status, StatusCode::OK, "org B's attempts changed nothing");

    // The same name is fine in another organization; twice in one is 409.
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            "/service-accounts",
            Some(json!({"name": "shared-name", "role": "viewer"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/service-accounts",
            Some(json!({"name": "shared-name", "role": "viewer"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Org A's key sees org A only: it cannot read org B's template.
    let (status, _) = with_bearer(
        &h,
        key,
        "GET",
        &format!("/rule-templates/{}", h.b.template_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Only admins manage accounts; editors are refused.
    let editor = h.user(&h.a, "ed@org-a.test", "editor").await;
    let (status, _) = h.call(&editor, "GET", "/service-accounts", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = h
        .call(
            &editor,
            "POST",
            "/service-accounts",
            Some(json!({"name": "mine", "role": "admin"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A key never manages keys, even with the admin role and every scope.
    let admin_bot = create_account(&h, &h.a, "admin-bot", "admin").await;
    let admin_key = issue_key(&h, &h.a, admin_bot["id"].as_i64().unwrap(), &["*"], None).await;
    let admin_key = admin_key["key"].as_str().unwrap();
    let (status, body) = with_bearer(&h, admin_key, "GET", "/service-accounts", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = with_bearer(
        &h,
        admin_key,
        "POST",
        &format!("/service-accounts/{account_id}/keys"),
        Some(json!({"name": "self", "scopes": ["*"]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Bad requests: unknown scope, no scope, bad role, bad lifetime.
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            &format!("/service-accounts/{account_id}/keys"),
            Some(json!({"name": "k", "scopes": ["jobs:everything"]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/service-accounts/{account_id}/keys"),
            Some(json!({"name": "k", "scopes": []})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/service-accounts/{account_id}/keys"),
            Some(json!({"name": "k", "scopes": ["*"], "expires_in_days": 0})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/service-accounts",
            Some(json!({"name": "root", "role": "superuser"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The scope catalogue is served for the settings page.
    let (status, scopes) = h.call(&h.a, "GET", "/service-accounts/scopes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(scopes["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["scope"] == "*"));
}

fn valid_template(key: &str) -> Value {
    json!({
        "id": key, "version": 1, "name": "Customers",
        "source": {"type": "csv", "schema": [{"name": "email", "type": "string"}, {"name": "name", "type": "string"}]},
        "preprocess": [],
        "mapping": {"payload": {"email": {"$from": "email"}}},
        "destination": {"type": "http", "method": "POST", "url": "https://example.test/v1/customers"}
    })
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn api_keys_start_live_jobs_only_on_human_approved_versions() {
    let h = setup().await;
    let account = create_account(&h, &h.a, "runner", "editor").await;
    let issued = issue_key(
        &h,
        &h.a,
        account["id"].as_i64().unwrap(),
        &["files:write", "jobs:write", "templates:write"],
        None,
    )
    .await;
    // The key acts through the same harness helpers as a person.
    let bot = Org {
        id: h.a.id,
        token: issued["key"].as_str().unwrap().to_string(),
        template_id: h.a.template_id,
    };
    let up = h.upload(&bot, "customers.csv").await;
    let source = json!({"source_id": up["source_id"]});

    // The seeded version was published without a person's publish record.
    let (status, body) = h
        .call(
            &bot,
            "POST",
            "/jobs",
            Some(h.job_body(&bot, source.clone())),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("execution_mode"));
    assert_eq!(h.job_count(&h.a).await, 0, "nothing was created");

    // A test execution is allowed.
    let mut test_body = h.job_body(&bot, source.clone());
    test_body["execution_mode"] = json!("test");
    let (status, job) = h.call(&bot, "POST", "/jobs", Some(test_body)).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["execution_mode"], "test");

    // A version the service account published itself is still not approved.
    let (status, v2) = h
        .call(
            &bot,
            "POST",
            &format!("/rule-templates/{}/versions", h.a.template_id),
            Some(json!({"name": "Customers", "schema_json": valid_template("rt_customers")})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v2}");
    let v2_id = v2["id"].as_i64().unwrap();
    let (status, _) = h
        .call(
            &bot,
            "POST",
            &format!("/rule-templates/{v2_id}/publish"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let live = json!({"rule_template_id": v2_id, "source_ref": source});
    let (status, _) = h.call(&bot, "POST", "/jobs", Some(live.clone())).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "self-published is not human-approved"
    );

    // Once a person publishes it (again), the key may run it live.
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{v2_id}/publish"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, job) = h.call(&bot, "POST", "/jobs", Some(live)).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["execution_mode"], "standard");

    // Re-running as live follows the same rule: the seeded version is refused.
    assert_eq!(h.job_count(&h.a).await, 2);
    let first: i64 = sqlx::query_scalar("SELECT min(id) FROM jobs WHERE org_id = $1")
        .bind(h.a.id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    let (status, body) = h
        .call(
            &bot,
            "POST",
            &format!("/jobs/{first}/rerun"),
            Some(json!({"execution_mode": "standard"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A person making a key-published version the active one approves it.
    let mut v3_json = valid_template("rt_customers");
    v3_json["name"] = json!("Customers v3");
    let (status, v3) = h
        .call(
            &bot,
            "POST",
            &format!("/rule-templates/{}/versions", h.a.template_id),
            Some(json!({"name": "Customers v3", "schema_json": v3_json})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v3}");
    let v3_id = v3["id"].as_i64().unwrap();
    let (status, _) = h
        .call(
            &bot,
            "POST",
            &format!("/rule-templates/{v3_id}/publish"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let live_v3 = json!({"rule_template_id": v3_id, "source_ref": {"source_id": up["source_id"]}});
    let (status, _) = h.call(&bot, "POST", "/jobs", Some(live_v3.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Publishing the newest version made v3 active automatically, which is
    // not a person's approval. A person rolls back to v2, then makes v3
    // active again after reviewing it.
    for (id, reason) in [
        (v2_id, "roll back while reviewing v3"),
        (v3_id, "reviewed the agent's test run"),
    ] {
        let (status, body) = h
            .call(
                &h.a,
                "POST",
                &format!("/rule-templates/{id}/activate"),
                Some(json!({ "reason": reason })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, job) = h.call(&bot, "POST", "/jobs", Some(live_v3)).await;
    assert_eq!(status, StatusCode::OK, "{job}");

    // People are not affected by the rule.
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/jobs",
            Some(h.job_body(&h.a, json!({"source_id": up["source_id"]}))),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

/// Routes merged after BL-009: read views take a read scope; data keys,
/// destination credentials and the dependency judgements stay with people.
#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn later_routes_have_scopes_and_key_management_is_person_only() {
    let h = setup().await;
    // An admin account with every scope: the strongest key there is.
    let admin = create_account(&h, &h.a, "strong agent", "admin").await;
    let issued = issue_key(&h, &h.a, admin["id"].as_i64().unwrap(), &["*"], None).await;
    let strong = issued["key"].as_str().unwrap().to_string();
    // The signed-in admin creates a data key and a credential to aim at.
    let (s, _) = h
        .call(&h.a, "POST", "/crypto-keys", Some(json!({"name": "pii"})))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = h
        .call(&h.a, "PUT", "/secrets/crm.key", Some(json!({"value": "v"})))
        .await;
    assert!(s.is_success());

    for (method, uri, body) in [
        ("GET", "/crypto-keys", None),
        ("GET", "/crypto-keys/pii", None),
        ("POST", "/crypto-keys", Some(json!({"name": "mine"}))),
        ("POST", "/crypto-keys/pii/rotate", None),
        ("DELETE", "/crypto-keys/pii", None),
        ("GET", "/secrets", None),
        ("GET", "/secrets/crm.key", None),
        ("PUT", "/secrets/crm.key", Some(json!({"value": "stolen"}))),
        ("DELETE", "/secrets/crm.key", None),
        (
            "POST",
            "/dependencies/completions/1/reopen",
            Some(json!({"reason": "x"})),
        ),
        (
            "POST",
            "/dependencies/claims/1/acknowledge",
            Some(json!({"note": "x"})),
        ),
    ] {
        let (status, out) = with_bearer(&h, &strong, method, uri, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {out}");
        assert!(
            out["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("signed-in person"),
            "{method} {uri}: {out}"
        );
    }
    // Nothing changed: the key is current and the credential intact.
    let (s, key) = h.call(&h.a, "GET", "/crypto-keys/pii", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(key["current_version"], 1, "{key}");
    assert!(key["revoked_at"].is_null(), "{key}");
    let (s, secret) = h.call(&h.a, "GET", "/secrets/crm.key", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(secret["revoked_at"].is_null(), "{secret}");

    // Read views: the dependency graph with batches:read, business keys
    // with jobs:read; neither scope opens the other.
    let viewer = create_account(&h, &h.a, "reporter", "viewer").await;
    let viewer_id = viewer["id"].as_i64().unwrap();
    let plans = issue_key(&h, &h.a, viewer_id, &["batches:read"], None).await;
    let plans = plans["key"].as_str().unwrap();
    let jobs = issue_key(&h, &h.a, viewer_id, &["jobs:read"], None).await;
    let jobs = jobs["key"].as_str().unwrap();

    let (s, out) = with_bearer(&h, plans, "GET", "/dependencies", None).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (s, out) = with_bearer(&h, jobs, "GET", "/business-keys", None).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (s, out) = with_bearer(&h, jobs, "GET", "/business-keys/entities", None).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (s, out) = with_bearer(&h, plans, "GET", "/business-keys", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{out}");
    assert!(out["error"]["message"]
        .as_str()
        .unwrap()
        .contains("jobs:read"));
    let (s, out) = with_bearer(&h, jobs, "GET", "/dependencies", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{out}");
    assert!(out["error"]["message"]
        .as_str()
        .unwrap()
        .contains("batches:read"));

    // A signed-in person is unaffected.
    let (s, _) = h.call(&h.a, "GET", "/crypto-keys", None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = h.call(&h.a, "GET", "/dependencies", None).await;
    assert_eq!(s, StatusCode::OK);
}
