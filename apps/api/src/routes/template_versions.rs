//! Template versions, the active version and their jobs (DEF-016).
//!
//! * `GET  /rule-templates/{id}/versions` — every version of the template,
//!   with Draft/Published/Active, author, readable changes from the version
//!   before it and how many jobs ran it.
//! * `POST /rule-templates/{id}/activate` `{reason}` — make that published
//!   version the active one (admin, editor). Recorded in Activity.
//! * `GET  /rule-templates/{id}/jobs?scope=version|template` — jobs that ran
//!   this version (or any version of the template) with their files, paged;
//!   the Versions page lists them and offers their files for Run again.

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::ApiResult;
use crate::middleware::auth::{require_role, AuthUser};
use crate::state::AppState;
use crate::template_versions::{self, VersionList};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/rule-templates/:id/activate", post(activate))
        .route("/rule-templates/:id/jobs", get(version_jobs))
}

/// `GET /rule-templates/{id}/versions` (mounted by the templates router,
/// which owns the POST on the same path).
pub async fn list_versions(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<VersionList>> {
    Ok(Json(
        template_versions::list(&state.db, claims.org, id).await?,
    ))
}

#[derive(Deserialize)]
pub struct ActivateRequest {
    #[serde(default)]
    pub reason: String,
}

async fn activate(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<ActivateRequest>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    let active =
        template_versions::activate(&state.db, claims.org, &claims.sub, id, &req.reason).await?;
    Ok(Json(json!({ "active": active })))
}

#[derive(Deserialize)]
pub struct JobsQuery {
    /// `version` (default): jobs of this version; `template`: any version.
    pub scope: Option<String>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

async fn version_jobs(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<JobsQuery>,
) -> ApiResult<Json<Value>> {
    let all = q.scope.as_deref() == Some("template");
    let page = q.page.unwrap_or(1).max(1);
    let page_size = q.page_size.unwrap_or(10).clamp(1, 100);
    let (items, total) =
        template_versions::jobs(&state.db, claims.org, id, all, page, page_size).await?;
    Ok(Json(
        json!({ "items": items, "total": total, "page": page, "page_size": page_size }),
    ))
}
