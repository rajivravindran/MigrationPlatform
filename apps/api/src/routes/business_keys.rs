//! Read-only view of the business-key map (roadmap R10, ADR 0009).
//!
//! The orchestrator writes `business_keys`: a confirmed mapping only from the
//! operation ledger's receipt transaction, and failed / unresolved / blocked
//! claims with their reason. This module lets an operator see why a child
//! record is blocked and lets the designer offer the entities that exist.
//! Every query is scoped to the caller's organization and one campaign (the
//! named one, which must be the caller's, or the organization's default).
//!
//! * `GET /business-keys?entity=&key=&state=&campaign_id=&cursor=&limit=`
//! * `GET /business-keys/entities?campaign_id=`

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::FromRow;

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::AuthUser;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/business-keys", get(list_keys))
        .route("/business-keys/entities", get(list_entities))
}

const STATES: [&str; 5] = ["pending", "confirmed", "failed", "unresolved", "blocked"];

#[derive(Debug, Deserialize)]
pub struct KeysQuery {
    pub entity: Option<String>,
    /// Exact business key (composite keys are joined with `|`).
    pub key: Option<String>,
    pub state: Option<String>,
    pub campaign_id: Option<i64>,
    /// The last `business_key` of the previous page (with `entity` set).
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct KeyRow {
    pub entity: String,
    pub business_key: String,
    pub state: String,
    pub destination_id: Option<String>,
    pub reason: Option<String>,
    pub job_id: i64,
    pub row_index: i64,
    pub step_name: Option<String>,
    pub environment: Option<String>,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// The campaign a read is scoped to: the caller's named campaign or the
/// organization's default. Another organization's campaign is "not found".
async fn campaign_scope(state: &AppState, org: i64, requested: Option<i64>) -> ApiResult<i64> {
    let id: Option<i64> = match requested {
        Some(id) => {
            sqlx::query_scalar("SELECT id FROM campaigns WHERE id = $1 AND org_id = $2")
                .bind(id)
                .bind(org)
                .fetch_optional(&state.db)
                .await?
        }
        None => {
            sqlx::query_scalar("SELECT id FROM campaigns WHERE org_id = $1 AND is_default")
                .bind(org)
                .fetch_optional(&state.db)
                .await?
        }
    };
    match (id, requested) {
        (Some(id), _) => Ok(id),
        // No default campaign yet: nothing was ever mapped.
        (None, None) => Ok(0),
        (None, Some(_)) => Err(ApiError::NotFound),
    }
}

async fn list_keys(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<KeysQuery>,
) -> ApiResult<Json<Value>> {
    let campaign = campaign_scope(&state, claims.org, q.campaign_id).await?;
    if let Some(s) = q.state.as_deref() {
        if !STATES.contains(&s) {
            return Err(ApiError::BadRequest(format!(
                "state {s:?} is not one of {}",
                STATES.join(", ")
            )));
        }
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let rows: Vec<KeyRow> = sqlx::query_as(
        "SELECT entity, business_key, state, destination_id, reason, job_id, row_index, step_name,
                environment, confirmed_at, updated_at
         FROM business_keys
         WHERE org_id = $1 AND campaign_id = $2
           AND ($3::text IS NULL OR entity = $3)
           AND ($4::text IS NULL OR business_key = $4)
           AND ($5::text IS NULL OR state = $5)
           AND ($6::text IS NULL OR business_key > $6)
         ORDER BY entity, business_key
         LIMIT $7",
    )
    .bind(claims.org)
    .bind(campaign)
    .bind(q.entity.as_deref())
    .bind(q.key.as_deref())
    .bind(q.state.as_deref())
    .bind(q.cursor.as_deref().filter(|_| q.entity.is_some()))
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    let next = (rows.len() as i64 == limit && q.entity.is_some())
        .then(|| rows.last().map(|r| r.business_key.clone()))
        .flatten();
    Ok(Json(
        json!({"campaign_id": campaign, "items": rows, "next_cursor": next}),
    ))
}

#[derive(Debug, Serialize, FromRow)]
pub struct EntityRow {
    pub entity: String,
    pub total: i64,
    pub confirmed: i64,
    pub pending: i64,
    pub failed: i64,
    pub unresolved: i64,
    pub blocked: i64,
    pub updated_at: Option<DateTime<Utc>>,
}

async fn list_entities(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<KeysQuery>,
) -> ApiResult<Json<Value>> {
    let campaign = campaign_scope(&state, claims.org, q.campaign_id).await?;
    let rows: Vec<EntityRow> = sqlx::query_as(
        "SELECT entity, count(*) AS total,
                count(*) FILTER (WHERE state = 'confirmed') AS confirmed,
                count(*) FILTER (WHERE state = 'pending') AS pending,
                count(*) FILTER (WHERE state = 'failed') AS failed,
                count(*) FILTER (WHERE state = 'unresolved') AS unresolved,
                count(*) FILTER (WHERE state = 'blocked') AS blocked,
                max(updated_at) AS updated_at
         FROM business_keys WHERE org_id = $1 AND campaign_id = $2
         GROUP BY entity ORDER BY entity LIMIT 200",
    )
    .bind(claims.org)
    .bind(campaign)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({"campaign_id": campaign, "items": rows})))
}
