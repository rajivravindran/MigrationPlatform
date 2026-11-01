//! DEF-013: destination credentials page API (metadata, used-by, paging),
//! OAuth2 client-credentials templates and `POST /destinations/test`.
//! Run with: `cargo test --test destination_credentials -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, ResponseTemplate};

const VALUE: &str = "cl1ent-s3cret-value";

fn template(name: &str, auth: Value) -> Value {
    json!({
        "name": name,
        "schema_json": {
            "id": "rt_dc", "version": 1, "name": name,
            "source": {"type": "csv", "schema": [{"name": "id", "type": "string"}]},
            "preprocess": [],
            "steps": [{
                "name": "create",
                "mapping": {"payload": {"id": {"$from": "id"}}},
                "destination": {"type": "http", "method": "POST", "url": "https://api.example.com/v1/c", "auth": auth}
            }]
        }
    })
}

fn legacy_template(name: &str, secret: &str) -> Value {
    json!({
        "name": name,
        "schema_json": {
            "id": "rt_dc_legacy", "version": 1, "name": name,
            "source": {"type": "csv", "schema": [{"name": "id", "type": "string"}]},
            "preprocess": [],
            "mapping": {"payload": {"id": {"$from": "id"}}},
            "destination": {"type": "http", "method": "POST", "url": "https://api.example.com/v1/c",
                            "auth": {"type": "bearer", "secretRef": secret}}
        }
    })
}

fn oauth2(secret: &str) -> Value {
    json!({"type": "oauth2_client", "tokenUrl": "https://login.example.com/oauth/token",
           "clientId": "svc", "secretRef": secret, "scope": "contacts.write"})
}

fn item<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == name)
        .unwrap_or_else(|| panic!("{name} not listed: {list}"))
}

#[tokio::test]
#[ignore] // requires docker
async fn secrets_list_metadata_used_by_and_paging() {
    let h = setup().await;
    let editor = h.user(&h.a, "editor@org-a.test", "editor").await;
    let second_admin = h.user(&h.a, "ops@org-a.test", "admin").await;

    let (status, body) = h
        .call(
            &h.a,
            "PUT",
            "/secrets/crm_client",
            Some(json!({"value": VALUE, "label": "CRM OAuth2 client secret"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["label"], "CRM OAuth2 client secret");
    assert_eq!(body["kind"], "destination");
    assert_eq!(body["updated_by_email"], "admin@org-a.test");
    for name in ["billing_token", "unused_token"] {
        let (status, _) = h
            .call(
                &h.a,
                "PUT",
                &format!("/secrets/{name}"),
                Some(json!({"value": VALUE})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    // Two versions of one template (OAuth2), one legacy single-destination
    // template, and another org's template naming the same secret.
    let (status, v1) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(template("CRM contacts", oauth2("crm_client"))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "oauth2 template saves: {v1}");
    let key = v1["template_key"].as_str().unwrap().to_string();
    let (status, v2) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{}/versions", v1["id"]),
            Some(template("CRM contacts", oauth2("crm_client"))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v2}");
    assert_eq!(v2["template_key"], key.as_str());
    let (status, legacy) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(legacy_template("Billing", "billing_token")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            "/rule-templates",
            Some(template("Org B", oauth2("crm_client"))),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Rotation by another admin records who rotated it and keeps the label.
    let (status, rotated) = h
        .call(
            &second_admin,
            "PUT",
            "/secrets/crm_client",
            Some(json!({"value": "rotated-value"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rotated["updated_by_email"], "ops@org-a.test");
    assert_eq!(rotated["label"], "CRM OAuth2 client secret");

    // Editors may list (designer dropdown) but not change secrets.
    let (status, list) = h.call(&editor, "GET", "/secrets", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], 3);
    assert!(!list.to_string().contains(VALUE), "a value was returned");
    let crm = item(&list, "crm_client");
    assert_eq!(
        crm["used_by"],
        json!([{"template_id": v2["id"], "name": "CRM contacts", "version": 2}]),
        "newest version per template, this org only"
    );
    assert_eq!(
        item(&list, "billing_token")["used_by"],
        json!([{"template_id": legacy["id"], "name": "Billing", "version": 1}])
    );
    assert_eq!(item(&list, "unused_token")["used_by"], json!([]));
    assert!(item(&list, "unused_token").get("label").is_none());
    let (status, _) = h
        .call(
            &editor,
            "PUT",
            "/secrets/crm_client",
            Some(json!({"value": "x"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Server-side paging and search.
    let (_, page) = h.call(&h.a, "GET", "/secrets?limit=2&offset=2", None).await;
    assert_eq!(page["total"], 3);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["name"], "unused_token");
    let (_, found) = h.call(&h.a, "GET", "/secrets?q=oauth2", None).await;
    assert_eq!(found["total"], 1, "label search");
    assert_eq!(found["items"][0]["name"], "crm_client");

    // Revoke records who revoked it; revoked secrets can be hidden.
    let (status, revoked) = h.call(&h.a, "DELETE", "/secrets/unused_token", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!revoked["revoked_at"].is_null());
    assert_eq!(revoked["updated_by_email"], "admin@org-a.test");
    let (_, active) = h
        .call(&h.a, "GET", "/secrets?include_revoked=false", None)
        .await;
    assert_eq!(active["total"], 2);

    // Clearing the label with an empty string.
    let (_, cleared) = h
        .call(
            &h.a,
            "PUT",
            "/secrets/crm_client",
            Some(json!({"value": "v3-value", "label": ""})),
        )
        .await;
    assert!(cleared.get("label").is_none(), "{cleared}");

    let audit: Vec<(Option<Value>,)> = sqlx::query_as("SELECT after_json FROM audit_log")
        .fetch_all(&h.db)
        .await
        .unwrap();
    let dump = format!("{audit:?}");
    assert!(
        !dump.contains(VALUE) && !dump.contains("rotated-value") && !dump.contains("v3-value"),
        "audit log holds a secret value"
    );
}

#[tokio::test]
#[ignore] // requires docker
async fn oauth2_templates_validate_on_save() {
    let h = setup().await;
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(template("ok", oauth2("crm_client"))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved = &body["schema_json"]["steps"][0]["destination"]["auth"];
    assert_eq!(saved, &oauth2("crm_client"), "auth fields kept as written");

    for (auth, needle) in [
        (
            json!({"type": "oauth2_client", "clientId": "svc", "secretRef": "s"}),
            "tokenUrl",
        ),
        (
            json!({"type": "oauth2_client", "tokenUrl": "https://idp/t", "secretRef": "s"}),
            "clientId",
        ),
        (
            json!({"type": "oauth2_client", "tokenUrl": "http://idp.example.com/t", "clientId": "svc", "secretRef": "s"}),
            "https",
        ),
    ] {
        let (status, body) = h
            .call(&h.a, "POST", "/rule-templates", Some(template("bad", auth)))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.to_string().contains(needle), "{needle}: {body}");
    }
}

#[tokio::test]
#[ignore] // requires docker
async fn test_connection_goes_through_the_bridge_and_is_audited() {
    let h = setup().await;
    Mock::given(method("POST"))
        .and(path("/v1/destinations/test"))
        .and(body_partial_json(json!({
            "orgId": h.a.id,
            "destination": {"url": "https://api.example.com/v1/c?api=1", "method": "POST",
                            "auth": {"type": "bearer", "secretRef": "crm_token"},
                            "headers": {"X-Tenant": "acme"}}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": false, "status": 401, "message": "Credentials rejected (status 401)",
            "details": {"method": "HEAD", "host": "api.example.com"}
        })))
        .expect(1)
        .mount(&h.mocks)
        .await;

    let req = json!({"destination": {
        "url": "https://api.example.com/v1/c?api=1", "method": "POST",
        "auth": {"type": "bearer", "secretRef": "crm_token"},
        "headers": {"X-Tenant": "acme", "X-Row": {"$from": "id"}}
    }});
    let viewer = h.user(&h.a, "viewer@org-a.test", "viewer").await;
    let operator = h.user(&h.a, "operator@org-a.test", "operator").await;
    for who in [&viewer, &operator] {
        let (status, _) = h
            .call(who, "POST", "/destinations/test", Some(req.clone()))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let editor = h.user(&h.a, "editor@org-a.test", "editor").await;
    let (status, body) = h
        .call(&editor, "POST", "/destinations/test", Some(req))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"ok": false, "status": 401, "message": "Credentials rejected (status 401)",
               "details": {"method": "HEAD", "host": "api.example.com"}})
    );

    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/destinations/test",
            Some(json!({"destination": {"url": "ftp://x/y"}})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/destinations/test",
            Some(json!({"destination": {"url": "https://x/y",
                "auth": {"type": "oauth2_client", "secretRef": "s", "clientId": "c"}}})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("tokenUrl"));

    let (entity_id, after): (Option<String>, Value) = sqlx::query_as(
        "SELECT entity_id, after_json FROM audit_log WHERE org_id = $1 AND entity = 'destination' AND action = 'test_connection'",
    )
    .bind(h.a.id)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(entity_id.as_deref(), Some("api.example.com"));
    assert_eq!(
        after,
        json!({"target": "https://api.example.com/v1/c", "auth_type": "bearer",
               "secret_ref": "crm_token", "ok": false, "status": 401}),
        "audited without the query string or any value"
    );
}
