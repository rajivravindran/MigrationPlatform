//! Migration campaigns and the installation identity (product plan P1).
//!
//! A campaign is an organization-scoped, named body of migration work. Jobs,
//! batches (packages), plans and plan runs record the campaign they were
//! submitted to and the installation environment they ran in; dependency
//! completion is scoped to both. Every organization has a default campaign
//! that holds work submitted without one, including everything recorded
//! before campaigns existed.

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};

use crate::error::{ApiError, ApiResult};
use crate::installation::Installation;
use crate::middleware::auth::{require_role, AuthUser};
use crate::security::audit::record_audit;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/installation", get(get_installation))
        .route("/campaigns", get(list_campaigns).post(create_campaign))
        .route("/campaigns/:id", get(get_campaign))
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct CampaignRow {
    pub id: i64,
    pub org_id: i64,
    pub campaign_key: String,
    pub name: String,
    pub description: Option<String>,
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const CAMPAIGN_COLS: &str =
    "id, org_id, campaign_key, name, description, is_default, created_at, updated_at";

/// The campaign an execution is admitted into: the one the caller named,
/// which must belong to the caller's organization, or the organization's
/// default campaign when none is named.
pub async fn admit_campaign(
    db: &PgPool,
    org: i64,
    requested: Option<i64>,
) -> ApiResult<CampaignRow> {
    let row: Option<CampaignRow> = match requested {
        Some(id) => {
            sqlx::query_as(&format!(
                "SELECT {CAMPAIGN_COLS} FROM campaigns WHERE id = $1 AND org_id = $2"
            ))
            .bind(id)
            .bind(org)
            .fetch_optional(db)
            .await?
        }
        None => {
            // Resolve (and on first use create) the default before reading
            // it: a row the function inserts is not visible to a scan that
            // calls it in its own WHERE clause.
            let id: i64 = sqlx::query_scalar("SELECT org_default_campaign($1)")
                .bind(org)
                .fetch_one(db)
                .await?;
            sqlx::query_as(&format!(
                "SELECT {CAMPAIGN_COLS} FROM campaigns WHERE id = $1"
            ))
            .bind(id)
            .fetch_optional(db)
            .await?
        }
    };
    row.ok_or_else(|| {
        ApiError::BadRequest(format!(
            "campaign {} not found",
            requested.unwrap_or_default()
        ))
    })
}

/// Derives a campaign key from its name: lower-case letters and digits with
/// single dashes, at most 64 characters.
pub fn key_from_name(name: &str) -> String {
    let mut key = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            key.push(c.to_ascii_lowercase());
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
    }
    let key: String = key.trim_end_matches('-').chars().take(64).collect();
    key.trim_end_matches('-').to_string()
}

fn valid_key(key: &str) -> bool {
    let b = key.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
}

async fn get_installation(
    State(state): State<AppState>,
    AuthUser(_claims): AuthUser,
) -> ApiResult<Json<Installation>> {
    let row: Option<Installation> =
        sqlx::query_as("SELECT installation_id, environment, configured_at FROM installation")
            .fetch_optional(&state.db)
            .await?;
    row.map(Json).ok_or(ApiError::NotFound)
}

#[derive(Serialize, FromRow)]
struct CampaignSummary {
    #[sqlx(flatten)]
    #[serde(flatten)]
    campaign: CampaignRow,
    jobs: i64,
    batches: i64,
    plans: i64,
}

async fn list_campaigns(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    // The default campaign always exists, so the list is never empty.
    sqlx::query("SELECT org_default_campaign($1)")
        .bind(claims.org)
        .execute(&state.db)
        .await?;
    let items: Vec<CampaignSummary> = sqlx::query_as(
        "SELECT c.id, c.org_id, c.campaign_key, c.name, c.description, c.is_default, c.created_at, c.updated_at,
           (SELECT count(*) FROM jobs j WHERE j.campaign_id = c.id) AS jobs,
           (SELECT count(*) FROM batches b WHERE b.campaign_id = c.id) AS batches,
           (SELECT count(DISTINCT p.plan_key) FROM plans p WHERE p.campaign_id = c.id) AS plans
         FROM campaigns c WHERE c.org_id = $1
         ORDER BY c.is_default DESC, c.created_at DESC, c.id DESC",
    )
    .bind(claims.org)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({ "items": items })))
}

async fn get_campaign(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<CampaignRow>> {
    let row: Option<CampaignRow> = sqlx::query_as(&format!(
        "SELECT {CAMPAIGN_COLS} FROM campaigns WHERE id = $1 AND org_id = $2"
    ))
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?;
    row.map(Json).ok_or(ApiError::NotFound)
}

#[derive(Debug, Deserialize)]
pub struct CampaignCreate {
    pub name: String,
    /// Stable identifier; derived from the name when omitted.
    #[serde(default)]
    pub campaign_key: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

async fn create_campaign(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<CampaignCreate>,
) -> ApiResult<Json<CampaignRow>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    let name = req.name.trim();
    if name.is_empty() || name.len() > 200 {
        return Err(ApiError::BadRequest(
            "name the campaign (at most 200 characters)".into(),
        ));
    }
    let key = match req.campaign_key.as_deref().map(str::trim) {
        Some(k) if !k.is_empty() => k.to_string(),
        _ => key_from_name(name),
    };
    if !valid_key(&key) {
        return Err(ApiError::BadRequest(format!(
            "campaign key {key:?}: use lower-case letters, digits, '.', '_' or '-', starting with a letter or digit (at most 64)"
        )));
    }
    if key == "default" {
        return Err(ApiError::BadRequest(
            "the key \"default\" is reserved for the organization's default campaign".into(),
        ));
    }
    let created_by: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    // Make sure the default exists first so its reserved key is taken by it.
    sqlx::query("SELECT org_default_campaign($1)")
        .bind(claims.org)
        .execute(&state.db)
        .await?;
    let row: Option<CampaignRow> = sqlx::query_as(&format!(
        "INSERT INTO campaigns (org_id, campaign_key, name, description, created_by)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (org_id, campaign_key) DO NOTHING
         RETURNING {CAMPAIGN_COLS}"
    ))
    .bind(claims.org)
    .bind(&key)
    .bind(name)
    .bind(
        req.description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty()),
    )
    .bind(created_by)
    .fetch_optional(&state.db)
    .await?;
    let Some(row) = row else {
        return Err(ApiError::Conflict(format!(
            "a campaign with key {key:?} already exists"
        )));
    };
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "campaign",
        Some(row.id.to_string()),
        "create",
        None,
        Some(&serde_json::to_value(&row)?),
    )
    .await?;
    Ok(Json(row))
}

#[cfg(test)]
mod tests {
    use super::{key_from_name, valid_key};

    #[test]
    fn derives_keys_from_names() {
        assert_eq!(key_from_name("Billing wave 1"), "billing-wave-1");
        assert_eq!(key_from_name("  EU / UK cut-over!  "), "eu-uk-cut-over");
        assert_eq!(key_from_name("***"), "");
        assert_eq!(key_from_name(&"x".repeat(80)).len(), 64);
    }

    #[test]
    fn validates_keys() {
        assert!(valid_key("wave-1"));
        assert!(valid_key("2026.q4_cutover"));
        assert!(!valid_key(""));
        assert!(!valid_key("Wave"));
        assert!(!valid_key("-wave"));
        assert!(!valid_key("a/b"));
        assert!(!valid_key(&"a".repeat(65)));
    }
}
