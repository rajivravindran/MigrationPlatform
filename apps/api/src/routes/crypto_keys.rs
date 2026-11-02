//! Organization data keys (BL-005): the keys `$crypto` field steps name in
//! `keyRef`. Key material is generated here, wrapped with the platform
//! master key like a destination secret, and never returned: the API only
//! ever reports metadata and version numbers. The orchestrator unwraps a
//! version inside the CallEndpoint activity when a row needs it.
//!
//! Lifecycle: create (version 1), rotate (a new current version; earlier
//! versions stay readable so existing ciphertexts and tokens still
//! decrypt), revoke (every use fails from then on; material is kept so a
//! later recovery remains possible, there is no un-revoke in this
//! version). Every change is audited with metadata only.

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_person, require_role, AuthUser};
use crate::security::audit::record_audit;
use crate::state::AppState;

const MAX_LABEL_CHARS: usize = 120;
const MAX_PAGE: i64 = 200;
/// Versions a key may accumulate; rotation past this is refused so the
/// vault and history stay bounded.
const MAX_VERSIONS: i32 = 1000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/crypto-keys", get(list_keys).post(create_key))
        .route("/crypto-keys/:name", get(get_key).delete(revoke_key))
        .route("/crypto-keys/:name/rotate", post(rotate_key))
}

/// Metadata of a data key. Never carries material.
#[derive(Serialize, sqlx::FromRow)]
pub struct KeyMeta {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub current_version: i32,
    /// `[{version, created_at, created_by_email}]`, newest first.
    pub versions: Value,
    /// Tokens held in the vault for this key.
    pub token_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_by_email: Option<String>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// `[{template_id, name, version}]`: per template key, the newest
    /// version with a `$crypto` step naming this key.
    pub used_by: Value,
}

#[derive(Deserialize)]
pub struct CreateKey {
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Case-insensitive substring of the name or label.
    pub q: Option<String>,
    /// `false` hides revoked keys. Default: include them.
    pub include_revoked: Option<bool>,
}

/// Same pattern as `secretRef` and the template schema's `keyRef`.
pub(crate) fn validate_name(name: &str) -> ApiResult<()> {
    let ok = (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "key name must be 1-128 characters of A-Z, a-z, 0-9, '_', '.', '-'".into(),
        ))
    }
}

fn normalize_label(label: Option<String>) -> ApiResult<Option<String>> {
    let Some(label) = label else {
        return Ok(None);
    };
    let label = label.trim().to_string();
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(ApiError::BadRequest(format!(
            "label must be at most {MAX_LABEL_CHARS} characters"
        )));
    }
    Ok((!label.is_empty()).then_some(label))
}

fn actor_id(sub: &str) -> Option<i64> {
    sub.parse().ok()
}

/// 32 random bytes from the OS CSPRNG.
fn random_key() -> [u8; 32] {
    let mut out = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut out);
    out
}

const META_COLUMNS: &str = "k.name, k.label, k.current_version,
    (SELECT COALESCE(jsonb_agg(jsonb_build_object(
            'version', v.version, 'created_at', v.created_at, 'created_by_email', cu.email)
            ORDER BY v.version DESC), '[]'::jsonb)
       FROM crypto_key_versions v LEFT JOIN users cu ON cu.id = v.created_by
      WHERE v.key_id = k.id) AS versions,
    (SELECT count(*) FROM crypto_tokens t WHERE t.key_id = k.id) AS token_count,
    k.created_at, k.updated_at, u.email AS updated_by_email, k.revoked_at";

/// Templates with a `"keyRef": "<k.name>"` member anywhere in the schema
/// (payload, path, query, headers, pipelines), newest version per template
/// key. jsonb's text form is canonical (`"key": value`) and key names need
/// no escaping, so a substring match is exact; it also works on Postgres
/// versions without SQL/JSON path.
const USED_BY: &str = "COALESCE((
    SELECT jsonb_agg(jsonb_build_object('template_id', t.id, 'name', t.name, 'version', t.version)
                     ORDER BY t.name, t.id)
    FROM (
        SELECT DISTINCT ON (rt.template_key) rt.id, rt.name, rt.version
        FROM rule_templates rt
        WHERE rt.org_id = k.org_id
          AND strpos(rt.schema_json::text, '\"keyRef\": ' || to_jsonb(k.name)::text) > 0
        ORDER BY rt.template_key, rt.version DESC
    ) t), '[]'::jsonb) AS used_by";

async fn fetch_meta<'e, E: sqlx::PgExecutor<'e>>(
    db: E,
    org: i64,
    name: &str,
) -> ApiResult<Option<KeyMeta>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {META_COLUMNS}, {USED_BY}
         FROM crypto_keys k LEFT JOIN users u ON u.id = k.updated_by
         WHERE k.org_id = $1 AND k.name = $2"
    ))
    .bind(org)
    .bind(name)
    .fetch_optional(db)
    .await?)
}

/// `GET /crypto-keys` → `{items: [KeyMeta], total}`.
async fn list_keys(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    require_person(&claims)?;
    let limit = q.limit.map(|l| l.clamp(1, MAX_PAGE));
    let offset = q.offset.unwrap_or(0).max(0);
    let pattern =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                format!(
                    "%{}%",
                    s.replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                )
            });
    let include_revoked = q.include_revoked.unwrap_or(true);
    let filter = "k.org_id = $1
        AND ($2::text IS NULL OR k.name ILIKE $2 OR k.label ILIKE $2)
        AND ($3 OR k.revoked_at IS NULL)";
    let total: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM crypto_keys k WHERE {filter}"
    ))
    .bind(claims.org)
    .bind(&pattern)
    .bind(include_revoked)
    .fetch_one(&state.db)
    .await?;
    let items: Vec<KeyMeta> = sqlx::query_as(&format!(
        "SELECT {META_COLUMNS}, {USED_BY}
         FROM crypto_keys k LEFT JOIN users u ON u.id = k.updated_by
         WHERE {filter}
         ORDER BY k.name
         LIMIT $4 OFFSET $5"
    ))
    .bind(claims.org)
    .bind(&pattern)
    .bind(include_revoked)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({ "items": items, "total": total })))
}

async fn get_key(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(name): Path<String>,
) -> ApiResult<Json<KeyMeta>> {
    require_role(&claims, &["admin", "editor"])?;
    require_person(&claims)?;
    validate_name(&name)?;
    fetch_meta(&state.db, claims.org, &name)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// `POST /crypto-keys` `{name, label?}`: a new key with version 1. The
/// name is taken for good: a revoked key keeps it.
async fn create_key(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<CreateKey>,
) -> ApiResult<Json<KeyMeta>> {
    require_role(&claims, &["admin"])?;
    require_person(&claims)?;
    let name = req.name.trim().to_string();
    validate_name(&name)?;
    let label = normalize_label(req.label)?;

    let dek = random_key();
    let lookup = random_key();
    let (dek_ct, dek_nonce) = state.master_key.encrypt(&dek)?;
    let (lookup_ct, lookup_nonce) = state.master_key.encrypt(&lookup)?;

    let mut tx = state.db.begin().await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM crypto_keys WHERE org_id = $1 AND name = $2)",
    )
    .bind(claims.org)
    .bind(&name)
    .fetch_one(&mut *tx)
    .await?;
    if exists {
        return Err(ApiError::Conflict(format!(
            "key {name:?} already exists; rotate it or choose another name"
        )));
    }
    let key_id: i64 = sqlx::query_scalar(
        "INSERT INTO crypto_keys (org_id, name, label, lookup_ciphertext, lookup_nonce, updated_by)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(claims.org)
    .bind(&name)
    .bind(&label)
    .bind(&lookup_ct)
    .bind(&lookup_nonce)
    .bind(actor_id(&claims.sub))
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO crypto_key_versions (key_id, version, ciphertext, nonce, created_by)
         VALUES ($1, 1, $2, $3, $4)",
    )
    .bind(key_id)
    .bind(&dek_ct)
    .bind(&dek_nonce)
    .bind(actor_id(&claims.sub))
    .execute(&mut *tx)
    .await?;
    let meta = fetch_meta(&mut *tx, claims.org, &name)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;

    // Metadata only: never material.
    let after = json!({"name": name, "label": meta.label, "version": 1});
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "crypto_key",
        Some(name.clone()),
        "create",
        None,
        Some(&after),
    )
    .await?;
    tracing::info!(org = claims.org, key = %name, "data key created");
    Ok(Json(meta))
}

/// `POST /crypto-keys/{name}/rotate`: a new current version. Earlier
/// versions stay readable.
async fn rotate_key(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(name): Path<String>,
) -> ApiResult<Json<KeyMeta>> {
    require_role(&claims, &["admin"])?;
    require_person(&claims)?;
    validate_name(&name)?;
    let dek = random_key();
    let (dek_ct, dek_nonce) = state.master_key.encrypt(&dek)?;

    let mut tx = state.db.begin().await?;
    let current: Option<(i64, i32, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT id, current_version, revoked_at FROM crypto_keys
         WHERE org_id = $1 AND name = $2 FOR UPDATE",
    )
    .bind(claims.org)
    .bind(&name)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((key_id, version, revoked_at)) = current else {
        return Err(ApiError::NotFound);
    };
    if revoked_at.is_some() {
        return Err(ApiError::Conflict(format!(
            "key {name:?} is revoked; create a key with another name"
        )));
    }
    if version >= MAX_VERSIONS {
        return Err(ApiError::Conflict(format!(
            "key {name:?} has reached {MAX_VERSIONS} versions"
        )));
    }
    let next = version + 1;
    sqlx::query(
        "INSERT INTO crypto_key_versions (key_id, version, ciphertext, nonce, created_by)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(key_id)
    .bind(next)
    .bind(&dek_ct)
    .bind(&dek_nonce)
    .bind(actor_id(&claims.sub))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE crypto_keys SET current_version = $2, updated_at = now(), updated_by = $3 WHERE id = $1",
    )
    .bind(key_id)
    .bind(next)
    .bind(actor_id(&claims.sub))
    .execute(&mut *tx)
    .await?;
    let meta = fetch_meta(&mut *tx, claims.org, &name)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;

    let after = json!({"name": name, "label": meta.label, "version": next});
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "crypto_key",
        Some(name.clone()),
        "rotate",
        None,
        Some(&after),
    )
    .await?;
    tracing::info!(org = claims.org, key = %name, version = next, "data key rotated");
    Ok(Json(meta))
}

/// `DELETE /crypto-keys/{name}`: revoke. Every `$crypto` step naming the
/// key fails from now on, before anything is sent.
async fn revoke_key(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(name): Path<String>,
) -> ApiResult<Json<KeyMeta>> {
    require_role(&claims, &["admin"])?;
    require_person(&claims)?;
    validate_name(&name)?;
    let revoked = sqlx::query(
        "UPDATE crypto_keys SET revoked_at = now(), updated_at = now(), updated_by = $3
         WHERE org_id = $1 AND name = $2 AND revoked_at IS NULL",
    )
    .bind(claims.org)
    .bind(&name)
    .bind(actor_id(&claims.sub))
    .execute(&state.db)
    .await?;
    if revoked.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    let meta = fetch_meta(&state.db, claims.org, &name)
        .await?
        .ok_or(ApiError::NotFound)?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "crypto_key",
        Some(name.clone()),
        "revoke",
        None,
        None,
    )
    .await?;
    tracing::info!(org = claims.org, key = %name, "data key revoked");
    Ok(Json(meta))
}

#[cfg(test)]
mod tests {
    use super::{normalize_label, random_key, validate_name};

    #[test]
    fn key_names_are_restricted() {
        for ok in ["pii-field-key", "mrn.vault_2", "A"] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        let long = "x".repeat(129);
        for bad in ["", "../etc", "a b", "k/ey", "名前", long.as_str()] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn labels_are_trimmed_and_bounded() {
        assert_eq!(normalize_label(None).unwrap(), None);
        assert_eq!(normalize_label(Some("  ".into())).unwrap(), None);
        assert_eq!(
            normalize_label(Some(" PII ".into())).unwrap(),
            Some("PII".into())
        );
        assert!(normalize_label(Some("x".repeat(121))).is_err());
    }

    #[test]
    fn keys_are_random() {
        assert_ne!(random_key(), random_key());
        assert_ne!(random_key(), [0u8; 32]);
    }
}
