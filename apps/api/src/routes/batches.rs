//! Batches: list/get archive batch runs (P2). Manual start from an existing MinIO object.

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::FromRow;

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::security::audit::record_audit;
use crate::sources;
use crate::state::AppState;

/// True when the bridge refused the connection, so no workflow can exist.
fn start_never_reached_bridge(e: &anyhow::Error) -> bool {
    e.downcast_ref::<reqwest::Error>()
        .is_some_and(reqwest::Error::is_connect)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/batches", get(list_batches).post(create_batch))
        .route("/batches/:id", get(get_batch))
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct BatchRow {
    pub id: i64,
    pub org_id: i64,
    pub schedule_id: Option<i64>,
    pub connector_id: Option<i64>,
    pub batch_key: Option<String>,
    pub source_ref: Value,
    pub status: String,
    pub on_stage_failure: String,
    pub manifest_json: Option<Value>,
    pub temporal_workflow_id: Option<String>,
    pub temporal_run_id: Option<String>,
    pub error_message: Option<String>,
    pub quarantine_ref: Option<Value>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Campaign the package was submitted to and the installation
    /// environment it ran in.
    pub campaign_id: i64,
    pub campaign_name: Option<String>,
    pub environment: Option<String>,
    /// Admission binding: manifest version (1 or 2; NULL before P1), the
    /// plan release a v2 manifest named, and the pinned form of every file.
    pub manifest_version: Option<i32>,
    pub plan_id: Option<i64>,
    pub binding_json: Option<Value>,
    /// Intake band (BL-007), fixed when the package is recorded; its stage
    /// jobs take it. `priority_source` is `null` for packages recorded
    /// before bands existed (they are P1).
    #[serde(serialize_with = "crate::priority::ser_band")]
    pub priority: i16,
    pub priority_source: Option<String>,
    pub priority_reason: Option<String>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct BatchStageRow {
    pub id: i64,
    pub batch_id: i64,
    pub stage_index: i32,
    pub stage_key: String,
    pub file_path: String,
    pub template_key: String,
    pub rule_template_id: Option<i64>,
    pub rule_template_version: Option<i32>,
    pub job_id: Option<i64>,
    pub status: String,
    pub on_stage_failure: Option<String>,
    pub depends_on: Vec<String>,
    /// Content digest verified at admission (NULL for stages admitted before P1).
    pub sha256: Option<String>,
    /// Digest of the bound template version's stored definition.
    pub template_digest: Option<String>,
    /// Declared dependency keys and versions (manifest v2).
    pub requires: Value,
    pub provides: Value,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub struct BatchDetail {
    #[serde(flatten)]
    pub batch: BatchRow,
    pub stages: Vec<BatchStageRow>,
    /// The evidence each stage was dispatched on for its declared
    /// requirements (P4, ADR 0008): which completion, provider execution
    /// and evidence revision, and whether that evidence was withdrawn since.
    pub prerequisites: Vec<crate::routes::dependencies::ClaimView>,
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub cursor: Option<i64>,
    pub limit: Option<i64>,
    pub status: Option<String>,
    /// Only packages recorded in this campaign.
    pub campaign_id: Option<i64>,
}

const BATCH_COLS: &str = "id, org_id, schedule_id, connector_id, batch_key, source_ref, status::text AS status, on_stage_failure, manifest_json, temporal_workflow_id, temporal_run_id, error_message, quarantine_ref, started_at, finished_at, created_at, updated_at, campaign_id, (SELECT c.name FROM campaigns c WHERE c.id = batches.campaign_id) AS campaign_name, environment, manifest_version, plan_id, binding_json, priority, priority_source, priority_reason";

const STAGE_COLS: &str = "id, batch_id, stage_index, stage_key, file_path, template_key, rule_template_id, rule_template_version, job_id, status::text AS status, on_stage_failure, depends_on, sha256, template_digest, requires, provides, error_message, created_at, updated_at";

async fn list_batches(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let cursor = q.cursor.unwrap_or(i64::MAX);
    let items: Vec<BatchRow> = sqlx::query_as(&format!(
        "SELECT {BATCH_COLS} FROM batches
         WHERE org_id = $1 AND id < $2
           AND ($3::text IS NULL OR status = $3::batch_status)
           AND ($4::bigint IS NULL OR campaign_id = $4)
         ORDER BY id DESC LIMIT $5"
    ))
    .bind(claims.org)
    .bind(cursor)
    .bind(&q.status)
    .bind(q.campaign_id)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({ "items": items })))
}

async fn get_batch(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<BatchDetail>> {
    let batch: BatchRow = sqlx::query_as(&format!(
        "SELECT {BATCH_COLS} FROM batches WHERE id = $1 AND org_id = $2"
    ))
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)?;

    let stages: Vec<BatchStageRow> = sqlx::query_as(&format!(
        "SELECT {STAGE_COLS} FROM batch_stages WHERE batch_id = $1 ORDER BY stage_index"
    ))
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let prerequisites = crate::routes::dependencies::claims_of_batch(&state.db, id).await?;

    Ok(Json(BatchDetail {
        batch,
        stages,
        prerequisites,
    }))
}

#[derive(Deserialize)]
pub struct BatchCreate {
    /// MinIO/S3 source for an archive (.tar.gz / .tgz / .zip).
    pub source_ref: Value,
    pub connector_id: Option<i64>,
    /// Campaign to record the package in; the organization's default when omitted.
    #[serde(default)]
    pub campaign_id: Option<i64>,
    /// The files to run and the template for each, in order (the Upload
    /// dialog). When it differs from the archive's manifest the API stores
    /// a rewritten package (`.zip`, v1 manifest) and runs that instead.
    #[serde(default)]
    pub stages: Option<Vec<crate::routes::template_match::StageChoice>>,
    /// Intake band for the package and its stage jobs (BL-007); P1 when
    /// omitted.
    #[serde(default)]
    pub priority: Option<Value>,
}

async fn create_batch(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<BatchCreate>,
) -> ApiResult<Json<BatchRow>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    crate::security::license::require_licensed()?;
    let priority = crate::priority::decide_for_request(req.priority.as_ref(), None)?;

    let source_req = sources::parse_source_request(&req.source_ref)?;
    let mut source = sources::resolve_object(&state.db, claims.org, &source_req).await?;
    if let Some(choices) = &req.stages {
        source = crate::routes::template_match::repack_package(
            &state,
            claims.org,
            claims.sub.parse().ok(),
            &source,
            choices,
        )
        .await?;
    }
    let archive_name = source.filename.as_deref().unwrap_or(&source.object_key);
    if sources::format_from_filename(archive_name) != "archive" {
        return Err(ApiError::BadRequest(
            "batch source must be .tar.gz, .tgz, or .zip".into(),
        ));
    }
    if let Some(connector_id) = req.connector_id {
        sources::require_connector(&state.db, claims.org, connector_id).await?;
    }
    let campaign =
        crate::routes::campaigns::admit_campaign(&state.db, claims.org, req.campaign_id).await?;
    let source_ref = source.source_ref();

    let workflow_id = format!("batch-{}-{}", claims.org, uuid::Uuid::new_v4().simple());

    let mut row: BatchRow = sqlx::query_as(&format!(
        "INSERT INTO batches (org_id, connector_id, source_ref, status, temporal_workflow_id, started_at, campaign_id,
                              priority, priority_source, priority_reason)
         VALUES ($1, $2, $3, 'pending'::batch_status, $4, now(), $5, $6, $7, $8)
         RETURNING {BATCH_COLS}"
    ))
    .bind(claims.org)
    .bind(req.connector_id)
    .bind(&source_ref)
    .bind(&workflow_id)
    .bind(campaign.id)
    .bind(priority.band)
    .bind(priority.source)
    .bind(&priority.reason)
    .fetch_one(&state.db)
    .await?;

    let start = state
        .temporal
        .start_workflow(
            &workflow_id,
            "BatchWorkflow",
            &json!({
                "orgId": claims.org,
                "batchId": row.id,
                "connectorId": req.connector_id,
                "sourceId": source.id,
                "bucket": source.bucket,
                "key": source.object_key,
                "filename": archive_name,
                "etag": source.etag.clone().unwrap_or_default(),
                "size": source.size_bytes.unwrap_or(0),
            }),
        )
        .await;

    // Same lifecycle contract as jobs (ADR 0004, architecture review A2):
    // only a refused connection proves nothing started, so only that marks
    // the batch failed; an ambiguous start leaves it pending for the
    // reconciler, and a successful start never overwrites a batch that a
    // fast workflow already finalized.
    let run_id = match start {
        Ok(run_id) => run_id,
        Err(e) if !start_never_reached_bridge(&e) => {
            tracing::warn!(batch_id = row.id, workflow_id, error = %e, "batch workflow start outcome unknown");
            return Err(ApiError::External(format!(
                "temporal: {e}; batch {} will be reconciled",
                row.id
            )));
        }
        Err(e) => {
            sqlx::query(
                "UPDATE batches SET status = 'failed'::batch_status, finished_at = now(),
                 error_message = $1, updated_at = now()
                 WHERE id = $2 AND status = 'pending'::batch_status",
            )
            .bind(format!("workflow start failed: {e}"))
            .bind(row.id)
            .execute(&state.db)
            .await?;
            return Err(ApiError::External(format!("temporal: {e}")));
        }
    };

    row = sqlx::query_as(&format!(
        "UPDATE batches SET
           status = CASE WHEN status = 'pending'::batch_status THEN 'running'::batch_status ELSE status END,
           temporal_run_id = $1, started_at = COALESCE(started_at, now()), updated_at = now()
         WHERE id = $2
         RETURNING {BATCH_COLS}"
    ))
    .bind(&run_id)
    .bind(row.id)
    .fetch_one(&state.db)
    .await?;

    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "batch",
        Some(row.id.to_string()),
        "create",
        None,
        Some(&serde_json::to_value(&row)?),
    )
    .await?;

    Ok(Json(row))
}
