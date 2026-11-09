//! Full-source preflight: validate a whole uploaded file against an exact
//! template version without calling the destination.
//!
//! `POST /preflight` records a `preflight_runs` row and starts the
//! orchestrator's `PreflightWorkflow`, which scans every record (parse
//! errors with row/line numbers, columns, required values, declared types),
//! evaluates rows through the same ingest, preprocessing, rendering and
//! Python sandbox path as a job, and writes the summary back. Clients poll
//! `GET /preflight/:id`.

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::routes::fixtures::load_fixture;
use crate::security::audit::record_audit;
use crate::sources;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/preflight", get(list_preflights).post(create_preflight))
        .route("/preflight/:id", get(get_preflight))
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PreflightRow {
    pub id: i64,
    pub org_id: i64,
    pub rule_template_id: i64,
    pub rule_template_version: i32,
    pub source_id: Option<i64>,
    pub source_ref: Value,
    pub fixture_id: Option<i64>,
    pub evaluate_rows: Option<i64>,
    pub status: String,
    pub summary: Option<Value>,
    pub last_error: Option<String>,
    pub temporal_workflow_id: Option<String>,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

const COLS: &str = "id, org_id, rule_template_id, rule_template_version, source_id, source_ref, fixture_id, evaluate_rows, status, summary, last_error, temporal_workflow_id, created_by, created_at, updated_at, finished_at";

#[derive(Deserialize)]
pub struct PreflightCreate {
    pub rule_template_id: i64,
    pub source_ref: Value,
    /// Saved fixture whose step responses stand in for destination replies.
    pub fixture_id: Option<i64>,
    /// Evaluate mappings/Python on at most this many rows (default: all).
    pub evaluate_rows: Option<i64>,
}

async fn create_preflight(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<PreflightCreate>,
) -> ApiResult<Json<PreflightRow>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    if state.temporal.is_stub() {
        return Err(ApiError::External(
            "preflight needs the orchestrator; the bridge is not configured".into(),
        ));
    }
    if req.evaluate_rows.is_some_and(|n| n <= 0) {
        return Err(ApiError::BadRequest(
            "evaluate_rows must be a positive number of rows".into(),
        ));
    }
    let (version, key): (i32, String) = sqlx::query_as(
        "SELECT version, template_key FROM rule_templates WHERE id = $1 AND org_id = $2",
    )
    .bind(req.rule_template_id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| ApiError::BadRequest("template not found".into()))?;

    let source_req = sources::parse_source_request(&req.source_ref)?;
    let source = sources::resolve_object(&state.db, claims.org, &source_req).await?;
    let responses = match req.fixture_id {
        Some(id) => {
            let f = load_fixture(&state.db, claims.org, id).await?;
            if f.template_key != key {
                return Err(ApiError::BadRequest(format!(
                    "fixture {id} belongs to another template"
                )));
            }
            f.responses
        }
        None => json!({}),
    };

    let source_ref = source.source_ref();
    let workflow_id = format!("preflight-{}-{}", claims.org, uuid::Uuid::new_v4());
    let created_by: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    let row: PreflightRow = sqlx::query_as(&format!(
        "INSERT INTO preflight_runs
           (org_id, rule_template_id, rule_template_version, source_id, source_ref, fixture_id,
            evaluate_rows, status, temporal_workflow_id, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', $8, $9)
         RETURNING {COLS}"
    ))
    .bind(claims.org)
    .bind(req.rule_template_id)
    .bind(version)
    .bind(source.id)
    .bind(&source_ref)
    .bind(req.fixture_id)
    .bind(req.evaluate_rows)
    .bind(&workflow_id)
    .bind(created_by)
    .fetch_one(&state.db)
    .await?;

    let input = json!({
        "orgId": claims.org,
        "preflightId": row.id,
        "ruleTemplateId": req.rule_template_id,
        "ruleTemplateVersion": version,
        "sourceRef": source_ref,
        "responses": responses,
        "evaluateRows": req.evaluate_rows.unwrap_or(0),
    });
    let row: PreflightRow = match state
        .temporal
        .start_workflow(&workflow_id, "PreflightWorkflow", &input)
        .await
    {
        Ok(_) => {
            sqlx::query_as(&format!(
                "UPDATE preflight_runs SET
                   status = CASE WHEN status = 'pending' THEN 'running' ELSE status END,
                   updated_at = now()
                 WHERE id = $1 RETURNING {COLS}"
            ))
            .bind(row.id)
            .fetch_one(&state.db)
            .await?
        }
        Err(e) => {
            sqlx::query(
                "UPDATE preflight_runs SET status = 'failed', last_error = $2,
                   finished_at = now(), updated_at = now()
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(row.id)
            .bind(format!("could not start preflight: {e}"))
            .execute(&state.db)
            .await?;
            return Err(ApiError::External(format!("temporal: {e}")));
        }
    };

    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "preflight",
        Some(row.id.to_string()),
        "create",
        None,
        Some(&serde_json::to_value(&row)?),
    )
    .await?;
    Ok(Json(row))
}

async fn get_preflight(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<PreflightRow>> {
    let row: Option<PreflightRow> = sqlx::query_as(&format!(
        "SELECT {COLS} FROM preflight_runs WHERE id = $1 AND org_id = $2"
    ))
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?;
    row.map(Json).ok_or(ApiError::NotFound)
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub rule_template_id: Option<i64>,
    pub source_id: Option<i64>,
    pub limit: Option<i64>,
}

/// Recent preflights, newest first. Summaries omit the issue list; fetch
/// one preflight for its issues.
async fn list_preflights(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    let cols = COLS.replace("summary,", "summary - 'issues' AS summary,");
    let items: Vec<PreflightRow> = sqlx::query_as(&format!(
        "SELECT {cols} FROM preflight_runs
         WHERE org_id = $1
           AND ($2::bigint IS NULL OR rule_template_id = $2)
           AND ($3::bigint IS NULL OR source_id = $3)
         ORDER BY id DESC LIMIT $4"
    ))
    .bind(claims.org)
    .bind(q.rule_template_id)
    .bind(q.source_id)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({"items": items})))
}
