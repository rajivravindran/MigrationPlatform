//! Destination secrets (ADR 0003 §5): credentials that rule templates may
//! reference by name through `destination.auth.secretRef` (for OAuth2
//! client credentials, the client secret). Values are write-only: they are
//! encrypted at rest, never returned, and never written to the audit log.

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_person, require_role, AuthUser};
use crate::security::audit::record_audit;
use crate::state::AppState;

const MAX_SECRET_BYTES: usize = 8 * 1024;
const MAX_LABEL_CHARS: usize = 120;
const MAX_PAGE: i64 = 200;

pub fn router() -> Router<AppState> {
    Router::new().route("/secrets", get(list_secrets)).route(
        "/secrets/:name",
        get(get_secret).put(put_secret).delete(revoke_secret),
    )
}

/// Metadata of a destination secret. Never carries the value.
#[derive(Serialize, sqlx::FromRow)]
pub struct SecretMeta {
    pub name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Who last created, rotated or revoked it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_by_email: Option<String>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// A list entry: metadata plus the templates that reference the secret.
#[derive(Serialize, sqlx::FromRow)]
pub struct SecretListItem {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub meta: SecretMeta,
    /// `[{template_id, name, version}]`: per template key, the newest
    /// version whose destination auth names this secret.
    pub used_by: Value,
}

#[derive(Deserialize)]
pub struct PutSecret {
    pub value: String,
    /// Optional free-text type hint; omitted keeps the current one, an
    /// empty string clears it.
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// Page size; omitted returns every secret (designer dropdowns).
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Case-insensitive substring of the name or label.
    pub q: Option<String>,
    /// `false` hides revoked secrets. Default: include them.
    pub include_revoked: Option<bool>,
}

/// Same pattern as the template schema's `auth.secretRef`.
fn validate_name(name: &str) -> ApiResult<()> {
    let ok = (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "secret name must be 1-128 characters of A-Z, a-z, 0-9, '_', '.', '-'".into(),
        ))
    }
}

fn normalize_label(label: Option<String>) -> ApiResult<Option<Option<String>>> {
    let Some(label) = label else {
        return Ok(None);
    };
    let label = label.trim().to_string();
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(ApiError::BadRequest(format!(
            "label must be at most {MAX_LABEL_CHARS} characters"
        )));
    }
    Ok(Some((!label.is_empty()).then_some(label)))
}

fn actor_id(sub: &str) -> Option<i64> {
    sub.parse().ok()
}

const META_COLUMNS: &str = "s.name, s.kind, s.label, s.created_at, s.updated_at,
    u.email AS updated_by_email, s.revoked_at";

/// Templates whose destination auth (single-destination or any step)
/// names `s.name`, newest version per template key.
const USED_BY: &str = "COALESCE((
    SELECT jsonb_agg(jsonb_build_object('template_id', t.id, 'name', t.name, 'version', t.version)
                     ORDER BY t.name, t.id)
    FROM (
        SELECT DISTINCT ON (rt.template_key) rt.id, rt.name, rt.version
        FROM rule_templates rt
        WHERE rt.org_id = s.org_id
          AND (rt.schema_json #>> '{destination,auth,secretRef}' = s.name
               OR EXISTS (
                   SELECT 1 FROM jsonb_array_elements(
                       CASE WHEN jsonb_typeof(rt.schema_json -> 'steps') = 'array'
                            THEN rt.schema_json -> 'steps' ELSE '[]'::jsonb END) st
                   WHERE st #>> '{destination,auth,secretRef}' = s.name))
        ORDER BY rt.template_key, rt.version DESC
    ) t), '[]'::jsonb) AS used_by";

/// `GET /secrets` → `{items: [SecretListItem], total}`. Without `limit`
/// every secret is returned (existing callers); with it the page is
/// server-side.
async fn list_secrets(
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
    let filter = "s.org_id = $1 AND s.kind = 'destination'
        AND ($2::text IS NULL OR s.name ILIKE $2 OR s.label ILIKE $2)
        AND ($3 OR s.revoked_at IS NULL)";

    let total: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM secrets s WHERE {filter}"))
        .bind(claims.org)
        .bind(&pattern)
        .bind(include_revoked)
        .fetch_one(&state.db)
        .await?;
    let items: Vec<SecretListItem> = sqlx::query_as(&format!(
        "SELECT {META_COLUMNS}, {USED_BY}
         FROM secrets s LEFT JOIN users u ON u.id = s.updated_by
         WHERE {filter}
         ORDER BY s.name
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

async fn fetch_meta<'e, E: sqlx::PgExecutor<'e>>(
    db: E,
    org: i64,
    name: &str,
) -> ApiResult<Option<SecretMeta>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {META_COLUMNS} FROM secrets s LEFT JOIN users u ON u.id = s.updated_by
         WHERE s.org_id = $1 AND s.name = $2 AND s.kind = 'destination'"
    ))
    .bind(org)
    .bind(name)
    .fetch_optional(db)
    .await?)
}

async fn get_secret(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(name): Path<String>,
) -> ApiResult<Json<SecretMeta>> {
    require_role(&claims, &["admin", "editor"])?;
    require_person(&claims)?;
    validate_name(&name)?;
    fetch_meta(&state.db, claims.org, &name)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// Create or rotate. A revoked secret becomes active again with the new
/// value. A name already used by an internal (connector or LLM) secret is
/// refused, so a template can never be pointed at one.
async fn put_secret(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(name): Path<String>,
    Json(req): Json<PutSecret>,
) -> ApiResult<Json<SecretMeta>> {
    require_role(&claims, &["admin"])?;
    require_person(&claims)?;
    validate_name(&name)?;
    if req.value.is_empty() || req.value.len() > MAX_SECRET_BYTES {
        return Err(ApiError::BadRequest(format!(
            "secret value must be 1-{MAX_SECRET_BYTES} bytes"
        )));
    }
    let label = normalize_label(req.label)?;
    let (ct, nonce) = state.master_key.encrypt(req.value.as_bytes())?;
    let mut tx = state.db.begin().await?;
    let previous: Option<(String, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT kind, revoked_at FROM secrets WHERE org_id = $1 AND name = $2 FOR UPDATE",
    )
    .bind(claims.org)
    .bind(&name)
    .fetch_optional(&mut *tx)
    .await?;
    if matches!(&previous, Some((kind, _)) if kind != "destination") {
        return Err(ApiError::Conflict(format!(
            "secret name {name:?} is used by a connector or LLM credential; choose another name"
        )));
    }
    sqlx::query(
        "INSERT INTO secrets (org_id, name, ciphertext, nonce, kind, label, updated_by)
         VALUES ($1, $2, $3, $4, 'destination', $5, $6)
         ON CONFLICT (org_id, name) DO UPDATE SET
             ciphertext = EXCLUDED.ciphertext, nonce = EXCLUDED.nonce,
             label = CASE WHEN $7 THEN EXCLUDED.label ELSE secrets.label END,
             updated_by = EXCLUDED.updated_by,
             revoked_at = NULL, updated_at = now()",
    )
    .bind(claims.org)
    .bind(&name)
    .bind(&ct)
    .bind(&nonce)
    .bind(label.clone().flatten())
    .bind(actor_id(&claims.sub))
    .bind(label.is_some())
    .execute(&mut *tx)
    .await?;
    let meta = fetch_meta(&mut *tx, claims.org, &name)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;

    let action = match previous {
        None => "create",
        Some((_, Some(_))) => "reactivate",
        Some(_) => "rotate",
    };
    // Metadata only: never the value.
    let after = json!({"name": name, "label": meta.label});
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "destination_secret",
        Some(name.clone()),
        action,
        None,
        Some(&after),
    )
    .await?;
    tracing::info!(org = claims.org, secret = %name, action, "destination secret updated");
    Ok(Json(meta))
}

/// Revoke: calls that reference the secret fail without sending, and the
/// ciphertext is erased.
async fn revoke_secret(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(name): Path<String>,
) -> ApiResult<Json<SecretMeta>> {
    require_role(&claims, &["admin"])?;
    require_person(&claims)?;
    validate_name(&name)?;
    let revoked = sqlx::query(
        "UPDATE secrets SET revoked_at = now(), updated_at = now(), updated_by = $3,
             ciphertext = ''::bytea, nonce = ''::bytea
         WHERE org_id = $1 AND name = $2 AND kind = 'destination' AND revoked_at IS NULL",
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
        "destination_secret",
        Some(name.clone()),
        "revoke",
        None,
        None,
    )
    .await?;
    tracing::info!(org = claims.org, secret = %name, "destination secret revoked");
    Ok(Json(meta))
}

#[cfg(test)]
mod tests {
    use super::{normalize_label, validate_name};

    #[test]
    fn secret_names_are_restricted() {
        for ok in ["crm_token", "crm.token-2", "A"] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        let long = "x".repeat(129);
        for bad in ["", "../etc", "a b", "tok/en", "名前", long.as_str()] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn labels_are_trimmed_bounded_and_clearable() {
        assert_eq!(normalize_label(None).unwrap(), None);
        assert_eq!(normalize_label(Some("  ".into())).unwrap(), Some(None));
        assert_eq!(
            normalize_label(Some(" CRM bearer ".into())).unwrap(),
            Some(Some("CRM bearer".into()))
        );
        assert!(normalize_label(Some("x".repeat(121))).is_err());
    }
}
