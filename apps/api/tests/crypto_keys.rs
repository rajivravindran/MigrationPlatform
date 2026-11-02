//! BL-005: data keys for `$crypto` field steps — create, rotate (versioned),
//! revoke, role negatives, used-by, audit without material, and template
//! validation of `$crypto` nodes.
//! Run with: `cargo test --test crypto_keys -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};

fn template(name: &str, payload: Value) -> Value {
    json!({
        "name": name,
        "schema_json": {
            "id": "rt_ck", "version": 1, "name": name,
            "source": {"type": "csv", "schema": [{"name": "id", "type": "string"}, {"name": "aadhaar", "type": "string"}]},
            "preprocess": [],
            "steps": [{
                "name": "create",
                "mapping": {"payload": payload},
                "destination": {"type": "http", "method": "POST", "url": "https://api.example.com/v1/c"}
            }]
        }
    })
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
async fn keys_create_rotate_revoke_with_roles_and_audit() {
    let h = setup().await;
    let editor = h.user(&h.a, "editor@org-a.test", "editor").await;
    let operator = h.user(&h.a, "operator@org-a.test", "operator").await;
    let second_admin = h.user(&h.a, "ops@org-a.test", "admin").await;

    // Create: admin only.
    for who in [&editor, &operator] {
        let (status, _) = h
            .call(
                who,
                "POST",
                "/crypto-keys",
                Some(json!({"name": "pii-field-key"})),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, created) = h
        .call(
            &h.a,
            "POST",
            "/crypto-keys",
            Some(json!({"name": "pii-field-key", "label": "Aadhaar field key"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["current_version"], 1);
    assert_eq!(created["label"], "Aadhaar field key");
    assert_eq!(created["updated_by_email"], "admin@org-a.test");
    assert_eq!(created["token_count"], 0);
    assert_eq!(created["versions"].as_array().unwrap().len(), 1);
    assert_eq!(created["versions"][0]["version"], 1);
    assert_eq!(
        created["versions"][0]["created_by_email"],
        "admin@org-a.test"
    );
    assert!(created.get("ciphertext").is_none() && created.get("material").is_none());

    // Duplicate name, bad name.
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/crypto-keys",
            Some(json!({"name": "pii-field-key"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/crypto-keys",
            Some(json!({"name": "bad name"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/crypto-keys",
            Some(json!({"name": "mrn-vault"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Key material is wrapped with the master key, one version row each.
    let (versions, lookups): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM crypto_key_versions),
                (SELECT count(*) FROM crypto_keys WHERE length(lookup_ciphertext) > 32)",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!((versions, lookups), (2, 2));

    // A template naming the key (standalone node and pipeline step).
    let (status, tpl) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(template(
                "Patients",
                json!({
                    "id": {"$from": "id"},
                    "aadhaar": {"$crypto": {"op": "encrypt", "keyRef": "pii-field-key", "alg": "aes-gcm", "$from": "aadhaar"}},
                    "mrn": {"$from": "id", "$steps": [{"fn": "builtin.trim"}, {"$crypto": {"op": "tokenize", "keyRef": "mrn-vault", "format": "token"}}]}
                }),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tpl}");
    let (status, _) = h
        .call(
            &h.b,
            "POST",
            "/rule-templates",
            Some(template(
                "Org B",
                json!({"a": {"$crypto": {"op": "encrypt", "keyRef": "pii-field-key", "$from": "aadhaar"}}}),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Rotate by another admin: version 2 current, version 1 kept.
    let (status, _) = h
        .call(&editor, "POST", "/crypto-keys/pii-field-key/rotate", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, rotated) = h
        .call(
            &second_admin,
            "POST",
            "/crypto-keys/pii-field-key/rotate",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(rotated["current_version"], 2);
    assert_eq!(rotated["updated_by_email"], "ops@org-a.test");
    assert_eq!(rotated["label"], "Aadhaar field key");
    let versions = rotated["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["version"], 2);
    assert_eq!(versions[0]["created_by_email"], "ops@org-a.test");
    assert_eq!(versions[1]["version"], 1);
    let (status, _) = h.call(&h.a, "POST", "/crypto-keys/nope/rotate", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Editors list (designer dropdown), operators do not; used_by is per org.
    let (status, _) = h.call(&operator, "GET", "/crypto-keys", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, list) = h.call(&editor, "GET", "/crypto-keys", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], 2);
    assert_eq!(
        item(&list, "pii-field-key")["used_by"],
        json!([{"template_id": tpl["id"], "name": "Patients", "version": 1}])
    );
    assert_eq!(
        item(&list, "mrn-vault")["used_by"],
        json!([{"template_id": tpl["id"], "name": "Patients", "version": 1}])
    );
    let (_, found) = h.call(&h.a, "GET", "/crypto-keys?q=aadhaar", None).await;
    assert_eq!(found["total"], 1, "label search");
    let (_, page) = h
        .call(&h.a, "GET", "/crypto-keys?limit=1&offset=1", None)
        .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["name"], "pii-field-key");
    let (status, one) = h.call(&editor, "GET", "/crypto-keys/mrn-vault", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["current_version"], 1);
    let (status, _) = h.call(&h.b, "GET", "/crypto-keys/mrn-vault", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "other organization");

    // Revoke: admin only; no rotate afterwards; hidden on request.
    let (status, _) = h
        .call(&editor, "DELETE", "/crypto-keys/mrn-vault", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, revoked) = h.call(&h.a, "DELETE", "/crypto-keys/mrn-vault", None).await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert!(!revoked["revoked_at"].is_null());
    let (status, _) = h.call(&h.a, "DELETE", "/crypto-keys/mrn-vault", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "already revoked");
    let (status, _) = h
        .call(&h.a, "POST", "/crypto-keys/mrn-vault/rotate", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/crypto-keys",
            Some(json!({"name": "mrn-vault"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "a revoked name stays taken");
    let (_, active) = h
        .call(&h.a, "GET", "/crypto-keys?include_revoked=false", None)
        .await;
    assert_eq!(active["total"], 1);
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crypto_key_versions v JOIN crypto_keys k ON k.id = v.key_id WHERE k.name = 'mrn-vault'",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(kept, 1, "material is kept on revoke");

    // Audit: create / rotate / revoke with metadata, never material.
    let audit: Vec<(String, Option<Value>)> = sqlx::query_as(
        "SELECT action, after_json FROM audit_log WHERE entity = 'crypto_key' AND org_id = $1 ORDER BY id",
    )
    .bind(h.a.id)
    .fetch_all(&h.db)
    .await
    .unwrap();
    let actions: Vec<&str> = audit.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(actions, ["create", "create", "rotate", "revoke"]);
    assert_eq!(
        audit[2].1,
        Some(json!({"name": "pii-field-key", "label": "Aadhaar field key", "version": 2}))
    );
    let wrapped: Vec<(Vec<u8>,)> = sqlx::query_as("SELECT ciphertext FROM crypto_key_versions")
        .fetch_all(&h.db)
        .await
        .unwrap();
    let dump = format!("{audit:?}");
    for (ct,) in wrapped {
        let b64 = base64_std(&ct);
        assert!(!dump.contains(&b64), "audit log holds key material");
    }
}

#[tokio::test]
#[ignore] // requires docker
async fn crypto_nodes_validate_on_save() {
    let h = setup().await;
    // Shape errors are reported by the JSON Schema (instance path names the
    // $crypto node); ordering is checked after it.
    for (payload, needle) in [
        (
            json!({"a": {"$crypto": {"op": "hash", "keyRef": "k", "$from": "aadhaar"}}}),
            "/a/$crypto/op",
        ),
        (
            json!({"a": {"$crypto": {"op": "encrypt", "$from": "aadhaar"}}}),
            "keyRef",
        ),
        (
            json!({"a": {"$crypto": {"op": "encrypt", "keyRef": "../k", "$from": "aadhaar"}}}),
            "/a/$crypto/keyRef",
        ),
        (
            json!({"a": {"$crypto": {"op": "encrypt", "keyRef": "k"}}}),
            "/a/$crypto",
        ),
        (
            json!({"a": {"$crypto": {"op": "encrypt", "keyRef": "k", "$from": "aadhaar", "$fromResponse": "create", "path": "$.x"}}}),
            "/a/$crypto",
        ),
        (
            json!({"a": {"$crypto": {"op": "encrypt", "keyRef": "k", "alg": "rsa", "$from": "aadhaar"}}}),
            "/a/$crypto/alg",
        ),
        (
            json!({"a": {"$crypto": {"op": "tokenize", "keyRef": "k", "format": "digits", "$from": "aadhaar"}}}),
            "/a/$crypto/format",
        ),
        (
            json!({"a": {"$from": "id", "$steps": [{"$crypto": {"op": "encrypt", "keyRef": "k"}}, {"fn": "builtin.trim"}]}}),
            "last step",
        ),
        (
            json!({"a": {"$from": "id", "$steps": [{"$crypto": {"op": "encrypt", "keyRef": "k", "$from": "id"}}]}}),
            "/a/$steps/0/$crypto",
        ),
    ] {
        let (status, body) = h
            .call(
                &h.a,
                "POST",
                "/rule-templates",
                Some(template("bad", payload.clone())),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{payload}: {body}"
        );
        assert!(body.to_string().contains(needle), "{needle}: {body}");
    }

    // A decrypt reading an earlier step's response, used in a path param.
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(json!({
                "name": "chain",
                "schema_json": {
                    "id": "rt_ck2", "version": 1, "name": "chain",
                    "source": {"type": "csv", "schema": [{"name": "id", "type": "string"}]},
                    "preprocess": [],
                    "steps": [
                        {"name": "stepA", "mapping": {"payload": {"id": {"$from": "id"}}},
                         "destination": {"type": "http", "method": "POST", "url": "https://a.example.com/v1/x"}},
                        {"name": "stepB", "mapping": {"payload": {"ok": {"$literal": "1"}}},
                         "destination": {"type": "http", "method": "PUT", "url": "https://b.example.com/v1/{accountId}",
                             "pathParams": {"accountId": {"$crypto": {"op": "decrypt", "keyRef": "partner-wrap", "$fromResponse": "stepA", "path": "$.encryptedId", "persistDecrypted": false}}}}}
                    ]
                }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // ... but not one reading a later step, and not in a lookup.
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(json!({
                "name": "chain",
                "schema_json": {
                    "id": "rt_ck3", "version": 1, "name": "chain",
                    "source": {"type": "csv", "schema": [{"name": "id", "type": "string"}]},
                    "preprocess": [],
                    "steps": [{"name": "stepA", "mapping": {"payload": {"id": {"$from": "id"}}},
                        "destination": {"type": "http", "method": "POST", "url": "https://a.example.com/v1/x",
                            "delivery": {"mode": "lookup", "lookup": {"url": "https://a.example.com/v1/x/{id}", "foundPath": "$.id",
                                "pathParams": {"id": {"$crypto": {"op": "encrypt", "keyRef": "k", "$from": "id"}}}}}}}]
                }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("delivery.lookup"), "{body}");
}

fn base64_std(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}
