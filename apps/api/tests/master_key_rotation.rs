//! Master-key rotation: the re-wrap pass behind `migration-admin
//! rotate-secrets` (every wrapped value, batches, dry run, idempotence,
//! resume, activity entries, unreadable rows) and the API read path with
//! `MASTER_KEY_PREV`.
//! Run with: `cargo test --test master_key_rotation -- --ignored`

mod common;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::*;
use migration_api::security::key_rotation::{rewrap_all, RotationOptions};
use migration_api::security::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate};

/// The harness's MASTER_KEY: everything the routes store is wrapped with it.
const OLD: &str = "0123456789abcdef0123456789abcdef";
const NEW: &str = "the-new-master-key-the-new-master-key-0000";

fn rotating() -> MasterKey {
    MasterKey::from_env_value(NEW)
        .unwrap()
        .with_previous(OLD)
        .unwrap()
}

fn opts(dry_run: bool, batch_size: i64) -> RotationOptions {
    RotationOptions {
        dry_run,
        batch_size,
        operator: "rotation-test".into(),
    }
}

/// Every wrapped value, keyed by "table:row", with its stored bytes.
async fn wrapped(db: &PgPool) -> BTreeMap<String, (Vec<u8>, Vec<u8>)> {
    let mut out = BTreeMap::new();
    let rows: Vec<(i64, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT id, ciphertext, nonce FROM secrets")
            .fetch_all(db)
            .await
            .unwrap();
    for (id, ct, n) in rows {
        out.insert(format!("secrets:{id}"), (ct, n));
    }
    let rows: Vec<(i64, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT id, lookup_ciphertext, lookup_nonce FROM crypto_keys")
            .fetch_all(db)
            .await
            .unwrap();
    for (id, ct, n) in rows {
        out.insert(format!("crypto_keys:{id}"), (ct, n));
    }
    let rows: Vec<(i64, i32, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT key_id, version, ciphertext, nonce FROM crypto_key_versions")
            .fetch_all(db)
            .await
            .unwrap();
    for (id, v, ct, n) in rows {
        out.insert(format!("crypto_key_versions:{id}/{v}"), (ct, n));
    }
    out
}

fn open_all(
    key: &MasterKey,
    rows: &BTreeMap<String, (Vec<u8>, Vec<u8>)>,
) -> BTreeMap<String, Vec<u8>> {
    rows.iter()
        // A revoked credential's value is wiped; there is nothing to open.
        .filter(|(_, (ct, n))| !(ct.is_empty() && n.is_empty()))
        .map(|(k, (ct, n))| {
            let plain = key
                .decrypt(ct, n)
                .unwrap_or_else(|e| panic!("{k} does not open: {e}"));
            (k.clone(), plain)
        })
        .collect()
}

async fn ok(h: &Harness, org: &Org, method: &str, uri: &str, body: Value) -> Value {
    let (status, out) = h.call(org, method, uri, Some(body)).await;
    assert!(status.is_success(), "{method} {uri}: {status} {out}");
    out
}

#[tokio::test]
#[ignore] // requires docker (or TEST_DATABASE_URL)
async fn rotate_secrets_rewraps_every_wrapped_value_once() {
    let h = setup().await;
    // Wrapped material of every kind, through the real routes, under OLD:
    // destination credentials (one revoked), the LLM key, a data key with
    // two versions and its lookup key, and another organization's secret.
    ok(
        &h,
        &h.a,
        "PUT",
        "/secrets/crm.key",
        json!({"value": "crm-secret"}),
    )
    .await;
    ok(
        &h,
        &h.a,
        "PUT",
        "/secrets/old.key",
        json!({"value": "retired"}),
    )
    .await;
    let (s, _) = h.call(&h.a, "DELETE", "/secrets/old.key", None).await;
    assert!(s.is_success());
    ok(
        &h,
        &h.a,
        "PUT",
        "/llm-config",
        json!({"base_url": "https://llm.example.test/v1", "model": "m", "api_key": "sk-old"}),
    )
    .await;
    ok(&h, &h.a, "POST", "/crypto-keys", json!({"name": "pii-key"})).await;
    ok(&h, &h.a, "POST", "/crypto-keys/pii-key/rotate", json!({})).await;
    ok(
        &h,
        &h.b,
        "PUT",
        "/secrets/b.key",
        json!({"value": "b-secret"}),
    )
    .await;

    let before = wrapped(&h.db).await;
    let plain = open_all(&MasterKey::from_env_value(OLD).unwrap(), &before);
    let n_secrets = before.keys().filter(|k| k.starts_with("secrets:")).count() as u64;
    assert_eq!(n_secrets, 4, "{:?}", before.keys());

    // A previous, interrupted run already re-wrapped one secret.
    let id: i64 = sqlx::query_scalar("SELECT id FROM secrets WHERE name = 'crm.key'")
        .fetch_one(&h.db)
        .await
        .unwrap();
    let first = format!("secrets:{id}");
    let (ct, n) = rotating().encrypt(&plain[&first]).unwrap();
    sqlx::query("UPDATE secrets SET ciphertext = $1, nonce = $2 WHERE id = $3")
        .bind(&ct)
        .bind(&n)
        .bind(id)
        .execute(&h.db)
        .await
        .unwrap();

    // Dry run: counts, changes nothing, records nothing.
    let mid = wrapped(&h.db).await;
    let dry = rewrap_all(&h.db, &rotating(), &opts(true, 2))
        .await
        .unwrap();
    assert!(dry.dry_run && dry.previous_key_configured);
    assert_eq!(
        (
            dry.secrets.scanned,
            dry.secrets.current,
            dry.secrets.cleared,
            dry.secrets.rewrapped
        ),
        // The revoked credential was wiped when it was revoked.
        (n_secrets, 1, 1, n_secrets - 2)
    );
    assert_eq!((dry.data_keys.scanned, dry.data_keys.rewrapped), (2, 2));
    assert_eq!((dry.lookup_keys.scanned, dry.lookup_keys.rewrapped), (1, 1));
    assert_eq!((dry.unreadable(), dry.activity_entries), (0, 0));
    assert!(!dry.complete(), "values remain under the previous key");
    assert_eq!(wrapped(&h.db).await, mid, "a dry run changed stored values");

    // The real pass, two rows per batch.
    let run = rewrap_all(&h.db, &rotating(), &opts(false, 2))
        .await
        .unwrap();
    assert_eq!(run.secrets.rewrapped, n_secrets - 2);
    assert_eq!((run.secrets.current, run.secrets.cleared), (1, 1));
    assert_eq!(run.data_keys.rewrapped, 2);
    assert_eq!(run.lookup_keys.rewrapped, 1);
    assert!(run.complete(), "{run:?}");

    // Everything now opens with NEW alone, with the same plaintext.
    let after = wrapped(&h.db).await;
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        open_all(&MasterKey::from_env_value(NEW).unwrap(), &after),
        plain
    );
    assert!(MasterKey::from_env_value(OLD)
        .unwrap()
        .decrypt(&after[&first].0, &after[&first].1)
        .is_err());

    // Activity: one entry per organization and batch changed, no material.
    let entries: Vec<(i64, String, Value, String)> = sqlx::query_as(
        "SELECT org_id, summary, after_json, actor_name FROM audit_log
          WHERE entity = 'master_key' AND action = 'rewrap' ORDER BY id",
    )
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(entries.len() as u64, run.activity_entries);
    assert!(entries.iter().any(|e| e.0 == h.a.id) && entries.iter().any(|e| e.0 == h.b.id));
    let total: i64 = entries
        .iter()
        .map(|e| e.2["rewrapped"].as_i64().unwrap())
        .sum();
    assert_eq!(total as u64, run.rewrapped());
    for (_, summary, after_json, actor) in &entries {
        assert!(summary.starts_with("Re-wrapped "), "{summary}");
        assert_eq!(actor, "migration-admin (rotation-test)");
        let text = after_json.to_string();
        for secret in ["crm-secret", "b-secret", "sk-old", "retired"] {
            assert!(!text.contains(secret));
        }
    }
    let (s, chain) = h.call(&h.a, "GET", "/activity/verify", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(chain["ok"], true, "{chain}");

    // Idempotent: a second run finds nothing to do and records nothing.
    let again = rewrap_all(&h.db, &rotating(), &opts(false, 100))
        .await
        .unwrap();
    assert_eq!(again.rewrapped(), 0);
    assert_eq!(
        (again.secrets.current, again.secrets.cleared),
        (n_secrets - 1, 1)
    );
    assert_eq!(again.activity_entries, 0);
    assert!(again.complete());

    // A value under neither key is reported and left alone.
    let stray = MasterKey::from_env_value("a-third-key-a-third-key-a-third-key")
        .unwrap()
        .encrypt(b"lost")
        .unwrap();
    let stray_id: i64 = sqlx::query_scalar(
        "INSERT INTO secrets (org_id, name, ciphertext, nonce) VALUES ($1, 'stray', $2, $3) RETURNING id",
    )
    .bind(h.a.id)
    .bind(&stray.0)
    .bind(&stray.1)
    .fetch_one(&h.db)
    .await
    .unwrap();
    let check = rewrap_all(
        &h.db,
        &MasterKey::from_env_value(NEW).unwrap(),
        &opts(false, 3),
    )
    .await
    .unwrap();
    assert!(!check.previous_key_configured);
    assert_eq!(check.secrets.unreadable, vec![format!("secret {stray_id}")]);
    assert!(!check.complete());
    let kept: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM secrets WHERE id = $1")
        .bind(stray_id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(kept, stray.0);
}

/// The API reads values still wrapped with the old key while MASTER_KEY_PREV
/// is set, and stops once it is removed unless they were re-wrapped.
#[tokio::test]
#[ignore] // requires docker (or TEST_DATABASE_URL)
async fn api_reads_fall_back_to_master_key_prev() {
    let h = setup().await;
    ok(
        &h,
        &h.a,
        "PUT",
        "/llm-config",
        json!({"base_url": format!("{}/llm", h.mocks.uri()), "model": "m", "api_key": "sk-under-old-key"}),
    )
    .await;
    let template = json!({
        "id": "rt_llm", "version": 1, "name": "From the LLM",
        "source": {"type": "csv", "schema": [{"name": "email", "type": "string"}]},
        "preprocess": [],
        "steps": [{
            "name": "create",
            "mapping": {"payload": {"email": {"$from": "email"}}},
            "destination": {"type": "http", "method": "POST", "url": "https://api.example.com/v1/c"}
        }]
    });
    // The provider only answers the key stored under the old master key.
    Mock::given(method("POST"))
        .and(path("/llm/chat/completions"))
        .and(header("authorization", "Bearer sk-under-old-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{"message": {"content": template.to_string()}}]
        })))
        .mount(&h.mocks)
        .await;
    let ask = json!({"columns": ["email"], "sample_rows": [{"email": "a@example.test"}]});

    let new_only = h.router_with_master_key(MasterKey::from_env_value(NEW).unwrap());
    let with_prev = h.router_with_master_key(rotating());

    let (s, body) = h
        .call_on(
            &with_prev,
            &h.a,
            "POST",
            "/mapping-suggestions",
            Some(ask.clone()),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["template"]["id"], "rt_llm");

    let (s, _) = h
        .call_on(
            &new_only,
            &h.a,
            "POST",
            "/mapping-suggestions",
            Some(ask.clone()),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::INTERNAL_SERVER_ERROR,
        "without MASTER_KEY_PREV the old value must not open"
    );

    // Writes during the rotation use the new key.
    let (s, _) = h
        .call_on(
            &with_prev,
            &h.a,
            "PUT",
            "/secrets/fresh.key",
            Some(json!({"value": "fresh"})),
        )
        .await;
    assert!(s.is_success());
    let (ct, n): (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT ciphertext, nonce FROM secrets WHERE name = 'fresh.key'")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(
        MasterKey::from_env_value(NEW)
            .unwrap()
            .decrypt(&ct, &n)
            .unwrap(),
        b"fresh"
    );

    // After the re-wrap the new key alone is enough.
    let report = rewrap_all(&h.db, &rotating(), &opts(false, 50))
        .await
        .unwrap();
    assert!(report.complete() && report.rewrapped() >= 1, "{report:?}");
    let (s, body) = h
        .call_on(&new_only, &h.a, "POST", "/mapping-suggestions", Some(ask))
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
}
