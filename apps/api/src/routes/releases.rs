//! Release promotion endpoints (docs/promotion.md): export a digest-addressed
//! bundle, verify and import one with provenance, approve or reject it, and
//! activate it for future executions. Approval and activation are admin
//! decisions enforced here, never only in the UI.

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::releases::store::{self, Actor, ExportRequest};
use crate::security::Claims;
use crate::state::AppState;

/// Bundles carry definitions and small synthetic fixtures only.
const MAX_BUNDLE_BYTES: usize = 16 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/releases", get(list))
        .route("/releases/installation", get(installation))
        .route("/releases/export", post(export))
        .route(
            "/releases/verify",
            post(verify).layer(DefaultBodyLimit::max(MAX_BUNDLE_BYTES)),
        )
        .route(
            "/releases/import",
            post(import).layer(DefaultBodyLimit::max(MAX_BUNDLE_BYTES)),
        )
        .route("/releases/:id", get(detail))
        .route("/releases/:id/bundle", get(bundle))
        .route("/releases/:id/approve", post(approve))
        .route("/releases/:id/reject", post(reject))
        .route("/releases/:id/activate", post(activate))
        .route("/release-bindings", get(list_bindings))
        .route(
            "/release-bindings/:kind/:name",
            put(put_binding).delete(delete_binding),
        )
}

async fn actor(state: &AppState, claims: &Claims) -> ApiResult<Actor> {
    let id: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    Actor::load(&state.db, claims.org, id).await
}

async fn installation(
    State(state): State<AppState>,
    AuthUser(_claims): AuthUser,
) -> ApiResult<Json<store::Installation>> {
    Ok(Json(store::installation(&state.cfg)))
}

async fn list(State(state): State<AppState>, AuthUser(claims): AuthUser) -> ApiResult<Json<Value>> {
    let items = store::list_releases(&state.db, claims.org).await?;
    let exports = store::list_exports(&state.db, claims.org).await?;
    Ok(Json(json!({
        "installation": store::installation(&state.cfg),
        "items": items,
        "exports": exports,
    })))
}

async fn export(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<ExportRequest>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    let actor = actor(&state, &claims).await?;
    let bundle = store::export_bundle(
        &state.db,
        &state.master_key,
        &state.cfg,
        claims.org,
        &actor,
        &req,
    )
    .await?;
    Ok(Json(bundle))
}

#[derive(Deserialize)]
struct BundleBody {
    bundle: Value,
    #[serde(default)]
    commit: Option<String>,
}

async fn verify(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(body): Json<BundleBody>,
) -> ApiResult<Json<store::Preview>> {
    require_role(&claims, &["admin", "editor"])?;
    Ok(Json(
        store::preview(&state.db, claims.org, &body.bundle).await?,
    ))
}

async fn import(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(body): Json<BundleBody>,
) -> ApiResult<Json<store::ImportOutcome>> {
    require_role(&claims, &["admin"])?;
    let actor = actor(&state, &claims).await?;
    Ok(Json(
        store::import_bundle(
            &state.db,
            &state.cfg,
            claims.org,
            &actor,
            &body.bundle,
            body.commit.as_deref(),
        )
        .await?,
    ))
}

async fn detail(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        store::release_detail(&state.db, claims.org, id).await?,
    ))
}

async fn bundle(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    Ok(Json(store::load_bundle(&state.db, claims.org, id).await?))
}

#[derive(Deserialize, Default)]
struct Decision {
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    evidence: Option<String>,
}

async fn approve(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    body: Option<Json<Decision>>,
) -> ApiResult<Json<store::ReleaseRow>> {
    require_role(&claims, &["admin"])?;
    let actor = actor(&state, &claims).await?;
    let d = body.map(|Json(d)| d).unwrap_or_default();
    Ok(Json(
        store::decide(
            &state.db,
            &state.cfg,
            claims.org,
            &actor,
            id,
            true,
            d.note.as_deref(),
            d.evidence.as_deref(),
        )
        .await?,
    ))
}

async fn reject(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    body: Option<Json<Decision>>,
) -> ApiResult<Json<store::ReleaseRow>> {
    require_role(&claims, &["admin"])?;
    let actor = actor(&state, &claims).await?;
    let d = body.map(|Json(d)| d).unwrap_or_default();
    Ok(Json(
        store::decide(
            &state.db,
            &state.cfg,
            claims.org,
            &actor,
            id,
            false,
            d.note.as_deref(),
            None,
        )
        .await?,
    ))
}

async fn activate(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    let actor = actor(&state, &claims).await?;
    let items = store::activate(&state.db, &state.cfg, claims.org, &actor, id).await?;
    Ok(Json(json!({
        "release": store::load_release(&state.db, claims.org, id).await?,
        "items": items,
    })))
}

async fn list_bindings(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        json!({"items": store::list_bindings(&state.db, claims.org).await?}),
    ))
}

#[derive(Deserialize)]
struct BindingBody {
    local_value: String,
}

async fn put_binding(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((kind, name)): Path<(String, String)>,
    Json(body): Json<BindingBody>,
) -> ApiResult<Json<store::BindingRow>> {
    require_role(&claims, &["admin"])?;
    let actor = actor(&state, &claims).await?;
    Ok(Json(
        store::put_binding(
            &state.db,
            claims.org,
            &actor,
            &kind,
            &name,
            &body.local_value,
        )
        .await?,
    ))
}

async fn delete_binding(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((kind, name)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    let actor = actor(&state, &claims).await?;
    store::delete_binding(&state.db, claims.org, &actor, &kind, &name).await?;
    Ok(Json(json!({"deleted": true})))
}
