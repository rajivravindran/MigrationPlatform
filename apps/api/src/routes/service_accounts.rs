//! Service accounts and API keys (BL-009): the admin API behind
//! Settings → Service accounts. Administrators only, and only signed-in
//! people: a key can never create, change or revoke keys, so a leaked key
//! cannot make itself permanent.

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_person, require_role, AuthUser};
use crate::security::api_keys::SCOPES;
use crate::security::Claims;
use crate::service_accounts::{self as sa, AccountUpdate, Actor};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/service-accounts", get(list_accounts).post(create_account))
        .route("/service-accounts/scopes", get(list_scopes))
        .route(
            "/service-accounts/:id",
            get(get_account).patch(update_account),
        )
        .route(
            "/service-accounts/:id/keys",
            get(list_keys).post(create_key),
        )
        .route(
            "/service-accounts/:id/keys/:key_id",
            axum::routing::delete(revoke_key),
        )
}

fn admin_person(claims: &Claims) -> ApiResult<Actor> {
    require_role(claims, &["admin"])?;
    require_person(claims)?;
    let id: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    Ok(Actor::User(id))
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub q: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

async fn list_accounts(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    admin_person(&claims)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let (items, total) =
        sa::list_accounts(&state.db, claims.org, q.q.as_deref(), limit, offset).await?;
    Ok(Json(
        json!({"items": items, "total": total, "limit": limit, "offset": offset}),
    ))
}

async fn list_scopes(AuthUser(claims): AuthUser) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    let items: Vec<Value> = SCOPES
        .iter()
        .map(|(scope, description)| json!({"scope": scope, "description": description}))
        .collect();
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
pub struct CreateAccount {
    pub name: String,
    pub role: String,
    pub description: Option<String>,
}

async fn create_account(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<CreateAccount>,
) -> ApiResult<Json<sa::ServiceAccount>> {
    let actor = admin_person(&claims)?;
    Ok(Json(
        sa::create_account(
            &state.db,
            claims.org,
            &req.name,
            &req.role,
            req.description.as_deref(),
            &actor,
        )
        .await?,
    ))
}

async fn get_account(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    admin_person(&claims)?;
    let account = sa::get_account(&state.db, claims.org, id).await?;
    let keys = sa::list_keys(&state.db, claims.org, id).await?;
    let mut v = serde_json::to_value(&account)?;
    v["keys"] = serde_json::to_value(&keys)?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct UpdateAccount {
    /// `null` clears the description; omitted keeps it.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub description: Option<Option<String>>,
    pub role: Option<String>,
    pub disabled: Option<bool>,
}

fn deserialize_double_option<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(d).map(Some)
}

async fn update_account(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<UpdateAccount>,
) -> ApiResult<Json<sa::ServiceAccount>> {
    let actor = admin_person(&claims)?;
    Ok(Json(
        sa::update_account(
            &state.db,
            claims.org,
            id,
            AccountUpdate {
                description: req.description,
                role: req.role,
                disabled: req.disabled,
            },
            &actor,
        )
        .await?,
    ))
}

async fn list_keys(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    admin_person(&claims)?;
    let keys = sa::list_keys(&state.db, claims.org, id).await?;
    Ok(Json(json!({"items": keys})))
}

#[derive(Deserialize)]
pub struct CreateKey {
    pub name: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    pub expires_in_days: Option<i64>,
}

async fn create_key(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<CreateKey>,
) -> ApiResult<Json<sa::IssuedKey>> {
    let actor = admin_person(&claims)?;
    Ok(Json(
        sa::issue_key(
            &state.db,
            claims.org,
            id,
            &req.name,
            &req.scopes,
            req.expires_in_days,
            &actor,
        )
        .await?,
    ))
}

async fn revoke_key(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, key_id)): Path<(i64, i64)>,
) -> ApiResult<Json<sa::ApiKey>> {
    let actor = admin_person(&claims)?;
    Ok(Json(
        sa::revoke_key(&state.db, claims.org, id, key_id, &actor).await?,
    ))
}
