//! Edit a failed row's source values in a test execution and retry just that
//! row (UX-04 / BL-004). Rules live in `crate::row_corrections`; this module
//! owns persistence, authorization and dispatch.
//!
//! - `GET  /jobs/:id/rows/:row/inputs` — input revisions of the row.
//! - `POST /jobs/:id/rows/:row/inputs` — save a correction as a new revision.
//! - `POST /jobs/:id/rows/:row/preview` — payloads a retry would send, from a
//!   stored revision or from unsaved values, with the job's bound template.
//! - `POST /jobs/:id/rows/:row/inputs/:revision/retry` — retry the row from
//!   that revision; idempotent per `request_id`.
//! - `GET  /jobs/:id/rows/:row/attempts` — retry requests and ledger attempts.
//!
//! Corrections are refused for executions not submitted as `test`.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::routes::jobs::{retry_workflow_id, start_never_reached_bridge};
use crate::row_corrections::{
    apply_edits, declared_fields, has_preprocess, plan_retry, FieldError, PersistedStep, RetryMode,
    RetryPlan, EXECUTION_TEST, NO_CHANGE,
};
use crate::security::audit::record_audit;
use crate::state::AppState;
use crate::temporal::WorkflowAlreadyRunning;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/jobs/:id/rows/:row_index/inputs",
            get(list_inputs).post(save_input),
        )
        .route("/jobs/:id/rows/:row_index/preview", post(preview))
        .route(
            "/jobs/:id/rows/:row_index/inputs/:revision/retry",
            post(retry_revision),
        )
        .route("/jobs/:id/rows/:row_index/attempts", get(list_attempts))
}

const EDIT_ROLES: &[&str] = &["admin", "editor", "operator"];

#[derive(sqlx::FromRow)]
struct JobRef {
    temporal_workflow_id: Option<String>,
    status: String,
    execution_mode: String,
    rule_template_id: i64,
    rule_template_version: i32,
}

impl JobRef {
    fn active(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "running" | "paused")
    }

    fn require_test(&self) -> ApiResult<()> {
        if self.execution_mode == EXECUTION_TEST {
            return Ok(());
        }
        Err(ApiError::ForbiddenBecause(
            "source values can only be corrected in a test execution; this execution was not submitted as a test".into(),
        ))
    }
}

async fn load_job(state: &AppState, org: i64, id: i64) -> ApiResult<JobRef> {
    sqlx::query_as(
        "SELECT temporal_workflow_id, status::text AS status, execution_mode, rule_template_id, rule_template_version
         FROM jobs WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)
}

#[derive(sqlx::FromRow, Serialize)]
struct RowRef {
    status: String,
    attempts: i32,
    last_error: Option<String>,
    row_json: Option<Value>,
    payload_json: Option<Value>,
    response_json: Option<Value>,
    input_revision: Option<i32>,
    updated_at: DateTime<Utc>,
}

impl RowRef {
    /// Why this row cannot be corrected, if it cannot.
    fn not_correctable(&self) -> Option<String> {
        if !matches!(self.status.as_str(), "failed" | "unresolved") {
            return Some(format!(
                "only failed or unresolved rows can be corrected; this row is {}",
                self.status
            ));
        }
        if !self.row_json.as_ref().is_some_and(Value::is_object) {
            return Some("the source record was not retained for this row".into());
        }
        None
    }
}

async fn load_row(state: &AppState, job_id: i64, row_index: i64) -> ApiResult<RowRef> {
    sqlx::query_as(
        "SELECT status::text AS status, attempts, last_error, row_json, payload_json, response_json, input_revision, updated_at
         FROM job_rows WHERE job_id = $1 AND row_index = $2",
    )
    .bind(job_id)
    .bind(row_index)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)
}

/// The template version the job is bound to (the orchestrator loads the same).
async fn bound_template(state: &AppState, org: i64, job: &JobRef) -> ApiResult<Value> {
    let tpl: Option<Value> = sqlx::query_scalar(
        "SELECT schema_json FROM rule_templates WHERE id = $1 AND org_id = $2 AND version = $3",
    )
    .bind(job.rule_template_id)
    .bind(org)
    .bind(job.rule_template_version)
    .fetch_optional(&state.db)
    .await?;
    tpl.ok_or_else(|| {
        ApiError::Conflict(format!(
            "template {} version {} bound to this execution no longer exists",
            job.rule_template_id, job.rule_template_version
        ))
    })
}

#[derive(sqlx::FromRow, Serialize, Clone)]
struct RevisionRow {
    revision: i32,
    base_revision: Option<i32>,
    row_json: Value,
    changed_fields: Vec<String>,
    note: Option<String>,
    created_by: Option<i64>,
    created_by_email: Option<String>,
    created_at: Option<DateTime<Utc>>,
}

async fn stored_revisions(
    state: &AppState,
    job_id: i64,
    row_index: i64,
) -> ApiResult<Vec<RevisionRow>> {
    Ok(sqlx::query_as(
        "SELECT r.revision, r.base_revision, r.row_json, r.changed_fields, r.note, r.created_by,
                u.email AS created_by_email, r.created_at
         FROM job_row_input_revisions r LEFT JOIN users u ON u.id = r.created_by
         WHERE r.job_id = $1 AND r.row_index = $2 ORDER BY r.revision",
    )
    .bind(job_id)
    .bind(row_index)
    .fetch_all(&state.db)
    .await?)
}

/// Stored revisions, or the record as read when nothing was corrected yet.
fn revisions_or_original(stored: Vec<RevisionRow>, row: &RowRef) -> Vec<RevisionRow> {
    if !stored.is_empty() || row.row_json.is_none() {
        return stored;
    }
    vec![RevisionRow {
        revision: 0,
        base_revision: None,
        row_json: row.row_json.clone().unwrap_or(Value::Null),
        changed_fields: Vec::new(),
        note: None,
        created_by: None,
        created_by_email: None,
        created_at: None,
    }]
}

fn revision_map(revisions: &[RevisionRow]) -> BTreeMap<i32, Map<String, Value>> {
    revisions
        .iter()
        .filter_map(|r| Some((r.revision, r.row_json.as_object()?.clone())))
        .collect()
}

#[derive(sqlx::FromRow, Serialize)]
struct StepEvidence {
    step_index: i32,
    step_name: String,
    status: String,
    attempts: i32,
    request_url: Option<String>,
    request_json: Option<Value>,
    response_status: Option<i32>,
    response_json: Option<Value>,
    last_error: Option<String>,
    input_revision: Option<i32>,
    updated_at: DateTime<Utc>,
}

async fn step_evidence(
    state: &AppState,
    job_id: i64,
    row_index: i64,
) -> ApiResult<Vec<StepEvidence>> {
    Ok(sqlx::query_as(
        "SELECT step_index, step_name, status::text AS status, attempts, request_url, request_json,
                response_status, response_json, last_error, input_revision, updated_at
         FROM job_row_steps WHERE job_id = $1 AND row_index = $2 ORDER BY step_index",
    )
    .bind(job_id)
    .bind(row_index)
    .fetch_all(&state.db)
    .await?)
}

fn persisted_steps(evidence: &[StepEvidence]) -> Vec<PersistedStep> {
    evidence
        .iter()
        .map(|s| PersistedStep {
            step_name: s.step_name.clone(),
            status: s.status.clone(),
            request_url: s.request_url.clone(),
            request_json: s.request_json.clone(),
            response_json: s.response_json.clone(),
            input_revision: s.input_revision,
        })
        .collect()
}

/// Whether the row's last destination effect is unknown, so a retry needs
/// the operator's explicit recovery decision (ADR 0003).
#[derive(Serialize, Default)]
struct Recovery {
    required: bool,
    reason: Option<String>,
    /// A call for this row holds a live lease: nothing may be dispatched.
    in_flight: bool,
}

async fn recovery_state(
    state: &AppState,
    job_id: i64,
    row_index: i64,
    row: &RowRef,
) -> ApiResult<Recovery> {
    let ops: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT step_name, state, COALESCE(lease_until > now(), false)
         FROM operations
         WHERE job_id = $1 AND row_index = $2 AND state IN ('unknown', 'unresolved', 'sending')
         ORDER BY step_index",
    )
    .bind(job_id)
    .bind(row_index)
    .fetch_all(&state.db)
    .await?;
    let mut rec = Recovery::default();
    let mut ambiguous = Vec::new();
    for (step, op_state, live) in ops {
        if op_state == "sending" && live {
            rec.in_flight = true;
        } else {
            ambiguous.push(step);
        }
    }
    if row.status == "unresolved" || !ambiguous.is_empty() {
        rec.required = true;
        rec.reason = Some(if ambiguous.is_empty() {
            "the last outcome of this row is unresolved: the destination may already have applied it".into()
        } else {
            format!(
                "the outcome of {} is unknown: the destination may already have applied it",
                ambiguous.join(", ")
            )
        });
    }
    Ok(rec)
}

fn field_errors(errors: Vec<FieldError>) -> ApiError {
    let summary = errors
        .iter()
        .map(|e| {
            if e.field.is_empty() {
                e.message.clone()
            } else {
                format!("{}: {}", e.field, e.message)
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    ApiError::ValidationDetails(summary, json!({ "fields": errors }))
}

fn plan_error(plan: &RetryPlan) -> ApiError {
    ApiError::ValidationDetails(
        format!(
            "the corrected record cannot be sent: {}",
            plan.errors.join("; ")
        ),
        json!({ "plan": plan }),
    )
}

/* ----- GET inputs ----- */

async fn list_inputs(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, row_index)): Path<(i64, i64)>,
) -> ApiResult<Json<Value>> {
    let job = load_job(&state, claims.org, id).await?;
    let row = load_row(&state, id, row_index).await?;
    let template = bound_template(&state, claims.org, &job).await?;
    let revisions = revisions_or_original(stored_revisions(&state, id, row_index).await?, &row);
    let latest = revisions.last().map(|r| r.revision).unwrap_or(0);

    let not_editable = if job.execution_mode != EXECUTION_TEST {
        Some("not a test execution".to_string())
    } else {
        row.not_correctable()
    };
    let fields: Vec<Value> = declared_fields(&template)
        .into_iter()
        .map(|(name, kind)| json!({"name": name, "type": kind}))
        .collect();
    Ok(Json(json!({
        "job_id": id,
        "row_index": row_index,
        "execution_mode": job.execution_mode,
        "row_status": row.status,
        "editable": not_editable.is_none(),
        "not_editable_reason": not_editable,
        "retry_blocked_reason": job.active().then(|| format!("the execution is {}; retry after it finishes", job.status)),
        "current_revision": row.input_revision.unwrap_or(0),
        "latest_revision": latest,
        "template": {"id": job.rule_template_id, "version": job.rule_template_version},
        "preprocessed": has_preprocess(&template),
        "declared_fields": fields,
        "revisions": revisions,
    })))
}

/* ----- POST inputs (save a correction) ----- */

#[derive(Deserialize)]
pub struct SaveInput {
    pub base_revision: i32,
    pub values: Map<String, Value>,
    #[serde(default)]
    pub note: Option<String>,
}

async fn save_input(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, row_index)): Path<(i64, i64)>,
    Json(req): Json<SaveInput>,
) -> ApiResult<impl IntoResponse> {
    require_role(&claims, EDIT_ROLES)?;
    let job = load_job(&state, claims.org, id).await?;
    job.require_test()?;
    let row = load_row(&state, id, row_index).await?;
    if let Some(reason) = row.not_correctable() {
        return Err(ApiError::Conflict(reason));
    }
    let note = req
        .note
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    if note.as_ref().is_some_and(|n| n.len() > 2000) {
        return Err(ApiError::BadRequest(
            "note is longer than 2000 characters".into(),
        ));
    }
    let template = bound_template(&state, claims.org, &job).await?;
    let user: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;

    let mut tx = state.db.begin().await?;
    // The record as read becomes revision 0 before anything can replace it.
    sqlx::query(
        "INSERT INTO job_row_input_revisions (job_id, row_index, revision, base_revision, row_json)
         SELECT job_id, row_index, 0, NULL, row_json FROM job_rows
         WHERE job_id = $1 AND row_index = $2 AND row_json IS NOT NULL
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(row_index)
    .execute(&mut *tx)
    .await?;
    let (latest, base_json): (i32, Value) = sqlx::query_as(
        "SELECT r.revision, b.row_json
         FROM job_row_input_revisions r
         JOIN job_row_input_revisions b ON b.job_id = r.job_id AND b.row_index = r.row_index AND b.revision = $3
         WHERE r.job_id = $1 AND r.row_index = $2 ORDER BY r.revision DESC LIMIT 1",
    )
    .bind(id)
    .bind(row_index)
    .bind(req.base_revision)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::Conflict(format!(
            "revision {} does not exist for this row",
            req.base_revision
        ))
    })?;
    if latest != req.base_revision {
        return Err(ApiError::Conflict(format!(
            "revision {} is no longer the latest (revision {latest} was saved since); reload and edit again",
            req.base_revision
        )));
    }
    let base = base_json.as_object().cloned().unwrap_or_default();
    let (next, changed) =
        apply_edits(&base, &req.values, &declared_fields(&template)).map_err(field_errors)?;
    let revision = latest + 1;
    let saved: RevisionRow = match sqlx::query_as(
        "INSERT INTO job_row_input_revisions (job_id, row_index, revision, base_revision, row_json, changed_fields, note, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         RETURNING revision, base_revision, row_json, changed_fields, note, created_by, NULL::text AS created_by_email, created_at",
    )
    .bind(id)
    .bind(row_index)
    .bind(revision)
    .bind(latest)
    .bind(Value::Object(next.clone()))
    .bind(&changed)
    .bind(&note)
    .bind(user)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(r) => r,
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(ApiError::Conflict(format!(
                "another correction was saved as revision {revision}; reload and edit again"
            )))
        }
        Err(e) => return Err(e.into()),
    };
    tx.commit().await?;

    let before: Map<String, Value> = changed
        .iter()
        .map(|f| (f.clone(), base.get(f).cloned().unwrap_or(Value::Null)))
        .collect();
    let after: Map<String, Value> = changed
        .iter()
        .map(|f| (f.clone(), next.get(f).cloned().unwrap_or(Value::Null)))
        .collect();
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "job_row",
        Some(format!("{id}:{row_index}")),
        "correct_input",
        Some(&json!({"revision": latest, "values": before})),
        Some(&json!({"revision": revision, "values": after, "note": note})),
    )
    .await?;

    let revisions = stored_revisions(&state, id, row_index).await?;
    let evidence = step_evidence(&state, id, row_index).await?;
    let plan = plan_retry(
        &template,
        &next,
        &persisted_steps(&evidence),
        &revision_map(&revisions),
        RetryMode::Resume,
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({"revision": saved, "preview": plan})),
    ))
}

/* ----- POST preview ----- */

#[derive(Deserialize, Default)]
pub struct PreviewRequest {
    /// A stored revision to preview (default: the latest).
    #[serde(default)]
    pub revision: Option<i32>,
    /// Unsaved values applied to `base_revision` (default: the latest).
    #[serde(default)]
    pub values: Option<Map<String, Value>>,
    #[serde(default)]
    pub base_revision: Option<i32>,
    #[serde(default)]
    pub mode: Option<String>,
}

async fn preview(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, row_index)): Path<(i64, i64)>,
    body: Option<Json<PreviewRequest>>,
) -> ApiResult<Json<Value>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let mode = RetryMode::parse(req.mode.as_deref())?;
    let job = load_job(&state, claims.org, id).await?;
    job.require_test()?;
    let row = load_row(&state, id, row_index).await?;
    if let Some(reason) = row.not_correctable() {
        return Err(ApiError::Conflict(reason));
    }
    let template = bound_template(&state, claims.org, &job).await?;
    let revisions = revisions_or_original(stored_revisions(&state, id, row_index).await?, &row);
    let by_revision = revision_map(&revisions);
    let latest = revisions.last().map(|r| r.revision).unwrap_or(0);

    let (record, revision, errors) = match req.values {
        Some(values) => {
            let base_rev = req.base_revision.unwrap_or(latest);
            let base = by_revision.get(&base_rev).ok_or_else(|| {
                ApiError::BadRequest(format!("revision {base_rev} does not exist for this row"))
            })?;
            match apply_edits(base, &values, &declared_fields(&template)) {
                Ok((next, _)) => (Some(next), None, Vec::new()),
                // An unchanged record previews as the base revision.
                Err(errs) if errs.len() == 1 && errs[0].message == NO_CHANGE => {
                    (Some(base.clone()), Some(base_rev), Vec::new())
                }
                Err(errs) => (None, None, errs),
            }
        }
        None => {
            let rev = req.revision.unwrap_or(latest);
            let rec = by_revision.get(&rev).cloned().ok_or_else(|| {
                ApiError::BadRequest(format!("revision {rev} does not exist for this row"))
            })?;
            (Some(rec), Some(rev), Vec::new())
        }
    };
    let recovery = recovery_state(&state, id, row_index, &row).await?;
    let plan = match &record {
        Some(rec) => {
            let evidence = step_evidence(&state, id, row_index).await?;
            Some(plan_retry(
                &template,
                rec,
                &persisted_steps(&evidence),
                &by_revision,
                mode,
            ))
        }
        None => None,
    };
    let dispatchable = errors.is_empty()
        && plan.as_ref().is_some_and(RetryPlan::dispatchable)
        && !job.active()
        && !recovery.in_flight;
    Ok(Json(json!({
        "valid": errors.is_empty() && plan.as_ref().is_some_and(|p| p.errors.is_empty()),
        "field_errors": errors,
        "input_revision": revision,
        "record": record,
        "template": {"id": job.rule_template_id, "version": job.rule_template_version},
        "preprocessed": has_preprocess(&template),
        "mode": mode,
        "plan": plan,
        "recovery": recovery,
        "dispatchable": dispatchable,
    })))
}

/* ----- POST retry from a revision ----- */

#[derive(Deserialize)]
pub struct RetryRevisionRequest {
    /// Client-chosen idempotency key for this retry request.
    pub request_id: String,
    #[serde(default)]
    pub mode: Option<String>,
    /// `not_applied`: the operator checked the destination and the row's
    /// ambiguous operation had no effect. Required, and only accepted, when
    /// the row's last outcome is unresolved or unknown.
    #[serde(default)]
    pub recovery_decision: Option<String>,
}

#[derive(sqlx::FromRow, Serialize)]
struct RetryRow {
    id: i64,
    row_index: i64,
    request_id: String,
    input_revision: i32,
    mode: String,
    recovery_decision: Option<String>,
    reused_steps: Vec<String>,
    prior_evidence: Value,
    status: String,
    last_error: Option<String>,
    payload_json: Option<Value>,
    response_json: Option<Value>,
    requested_by: Option<i64>,
    requested_by_email: Option<String>,
    requested_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

const RETRY_COLS: &str = "r.id, r.row_index, r.request_id, r.input_revision, r.mode, r.recovery_decision, r.reused_steps, r.prior_evidence, r.status, r.last_error, r.payload_json, r.response_json, r.requested_by, u.email AS requested_by_email, r.requested_at, r.finished_at";

async fn retry_by_request(
    state: &AppState,
    job_id: i64,
    row_index: i64,
    request_id: &str,
) -> ApiResult<Option<RetryRow>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {RETRY_COLS} FROM job_row_retries r LEFT JOIN users u ON u.id = r.requested_by
         WHERE r.job_id = $1 AND r.row_index = $2 AND r.request_id = $3"
    ))
    .bind(job_id)
    .bind(row_index)
    .bind(request_id)
    .fetch_optional(&state.db)
    .await?)
}

fn valid_request_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

fn retry_input(org: i64, job_id: i64, job: &JobRef, retry: &RetryRow) -> Value {
    json!({
        "orgId": org,
        "jobId": job_id,
        "ruleTemplateId": job.rule_template_id,
        "ruleTemplateVersion": job.rule_template_version,
        "sourceRef": {},
        "retryRow": {
            "jobId": job_id,
            "rowIndex": retry.row_index,
            "fromStart": retry.mode == "restart",
            "confirmNotApplied": retry.recovery_decision.as_deref() == Some("not_applied"),
            "inputRevision": retry.input_revision,
            "reuseSteps": retry.reused_steps,
            "retryId": retry.id,
            // One generation per request: a resubmitted request that starts
            // a new run cannot spend its resend/confirm permission twice.
            "generation": format!("row-retry-{}", retry.id),
        },
    })
}

enum Started {
    Yes,
    AlreadyRunning,
    Refused(String),
    Unknown(String),
}

async fn start_retry(state: &AppState, workflow_id: &str, input: &Value) -> Started {
    match state
        .temporal
        .start_workflow(&retry_workflow_id(workflow_id), "RetryRowWorkflow", input)
        .await
    {
        Ok(_) => Started::Yes,
        Err(e) if e.downcast_ref::<WorkflowAlreadyRunning>().is_some() => Started::AlreadyRunning,
        Err(e) if start_never_reached_bridge(&e) => Started::Refused(e.to_string()),
        Err(e) => Started::Unknown(e.to_string()),
    }
}

async fn mark_not_started(state: &AppState, retry_id: i64, reason: &str) -> ApiResult<()> {
    sqlx::query(
        "UPDATE job_row_retries SET status = 'not_started', last_error = $2, finished_at = now()
         WHERE id = $1 AND status = 'queued'",
    )
    .bind(retry_id)
    .bind(reason)
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn retry_revision(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, row_index, revision)): Path<(i64, i64, i32)>,
    Json(req): Json<RetryRevisionRequest>,
) -> ApiResult<impl IntoResponse> {
    require_role(&claims, EDIT_ROLES)?;
    crate::security::license::require_licensed()?;
    if !valid_request_id(&req.request_id) {
        return Err(ApiError::BadRequest(
            "request_id must be 1-128 characters of letters, digits, '-', '_', '.' or ':'".into(),
        ));
    }
    let mode = RetryMode::parse(req.mode.as_deref())?;
    let decision = match req.recovery_decision.as_deref() {
        None => None,
        Some("not_applied") => Some("not_applied"),
        Some(other) => {
            return Err(ApiError::BadRequest(format!(
                "recovery_decision must be \"not_applied\", not {other:?}"
            )))
        }
    };
    let job = load_job(&state, claims.org, id).await?;
    job.require_test()?;
    let Some(workflow_id) = job.temporal_workflow_id.clone() else {
        return Err(ApiError::Conflict(
            "the execution has no workflow to retry under".into(),
        ));
    };

    // A repeated submission returns the request it already created. A request
    // whose start was never confirmed is started again with the same input
    // and generation, so the ledger cannot apply its decision twice.
    if let Some(existing) = retry_by_request(&state, id, row_index, &req.request_id).await? {
        if existing.input_revision != revision
            || existing.mode != mode.as_str()
            || existing.recovery_decision.as_deref() != decision
        {
            return Err(ApiError::Conflict(format!(
                "request_id {} was already used for a different retry of this row",
                req.request_id
            )));
        }
        if existing.status == "queued" && !job.active() {
            if let Started::Unknown(e) = start_retry(
                &state,
                &workflow_id,
                &retry_input(claims.org, id, &job, &existing),
            )
            .await
            {
                return Err(ApiError::External(format!(
                    "temporal: {e}; resubmit the same request_id to try again"
                )));
            }
        }
        let current = retry_by_request(&state, id, row_index, &req.request_id)
            .await?
            .unwrap_or(existing);
        return Ok((
            StatusCode::OK,
            Json(json!({"retry": current, "duplicate": true})),
        ));
    }

    if job.active() {
        return Err(ApiError::Conflict(format!(
            "the execution is {}; retry rows after it finishes",
            job.status
        )));
    }
    let row = load_row(&state, id, row_index).await?;
    if let Some(reason) = row.not_correctable() {
        return Err(ApiError::Conflict(reason));
    }
    let recovery = recovery_state(&state, id, row_index, &row).await?;
    if recovery.in_flight {
        return Err(ApiError::Conflict(
            "a destination call for this row is still in flight; retry once it finishes".into(),
        ));
    }
    match (recovery.required, decision) {
        (true, None) => {
            return Err(ApiError::Conflict(format!(
                "{}. Check the destination, then retry with recovery_decision \"not_applied\" if it did not apply it",
                recovery.reason.unwrap_or_default()
            )))
        }
        (false, Some(_)) => {
            return Err(ApiError::BadRequest(
                "this row's last outcome is known; no recovery decision is needed".into(),
            ))
        }
        _ => {}
    }

    // Revision 0 is the record as read; it may not have been stored yet.
    if revision == 0 {
        sqlx::query(
            "INSERT INTO job_row_input_revisions (job_id, row_index, revision, base_revision, row_json)
             SELECT job_id, row_index, 0, NULL, row_json FROM job_rows
             WHERE job_id = $1 AND row_index = $2 AND row_json IS NOT NULL
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(row_index)
        .execute(&state.db)
        .await?;
    }
    let revisions = stored_revisions(&state, id, row_index).await?;
    let by_revision = revision_map(&revisions);
    let record = by_revision
        .get(&revision)
        .ok_or_else(|| ApiError::NotFound)?;
    let template = bound_template(&state, claims.org, &job).await?;
    let evidence = step_evidence(&state, id, row_index).await?;
    let plan = plan_retry(
        &template,
        record,
        &persisted_steps(&evidence),
        &by_revision,
        mode,
    );
    if !plan.errors.is_empty() {
        return Err(plan_error(&plan));
    }
    if !plan.dispatchable() {
        return Err(ApiError::Conflict(
            plan.resume_blocked_reason
                .clone()
                .unwrap_or_else(|| "this retry cannot be dispatched".into()),
        ));
    }

    let user: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    let prior = json!({"row": &row, "steps": &evidence});
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO job_row_retries (job_id, row_index, request_id, input_revision, mode, recovery_decision, reused_steps, prior_evidence, requested_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (job_id, row_index, request_id) DO NOTHING
         RETURNING id",
    )
    .bind(id)
    .bind(row_index)
    .bind(&req.request_id)
    .bind(revision)
    .bind(mode.as_str())
    .bind(decision)
    .bind(&plan.reuse_steps)
    .bind(&prior)
    .bind(user)
    .fetch_optional(&state.db)
    .await?;
    let Some(retry_id) = inserted else {
        // A concurrent submission of the same request won the insert.
        let existing = retry_by_request(&state, id, row_index, &req.request_id)
            .await?
            .ok_or(ApiError::NotFound)?;
        return Ok((
            StatusCode::OK,
            Json(json!({"retry": existing, "duplicate": true})),
        ));
    };
    let retry = retry_by_request(&state, id, row_index, &req.request_id)
        .await?
        .ok_or(ApiError::NotFound)?;

    let started = start_retry(
        &state,
        &workflow_id,
        &retry_input(claims.org, id, &job, &retry),
    )
    .await;
    let outcome = match &started {
        Started::Yes => "started",
        Started::AlreadyRunning => "not_started",
        Started::Refused(_) => "not_started",
        Started::Unknown(_) => "start_unknown",
    };
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "job_row",
        Some(format!("{id}:{row_index}")),
        "correction_retry",
        Some(&json!({"status": row.status, "input_revision": row.input_revision.unwrap_or(0)})),
        Some(&json!({
            "retry_id": retry_id,
            "request_id": req.request_id,
            "input_revision": revision,
            "mode": mode.as_str(),
            "recovery_decision": decision,
            "reused_steps": plan.reuse_steps,
            "dispatch": outcome,
        })),
    )
    .await?;
    match started {
        Started::Yes => {}
        Started::AlreadyRunning => {
            mark_not_started(
                &state,
                retry_id,
                "another retry of this execution is running",
            )
            .await?;
            return Err(ApiError::Conflict(
                "a retry of this job is already running".into(),
            ));
        }
        Started::Refused(e) => {
            mark_not_started(&state, retry_id, &format!("workflow start refused: {e}")).await?;
            return Err(ApiError::External(format!("temporal: {e}")));
        }
        Started::Unknown(e) => {
            return Err(ApiError::External(format!(
                "temporal: {e}; the retry stays queued. Resubmit the same request_id to try again"
            )));
        }
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"retry": retry, "duplicate": false, "plan": plan})),
    ))
}

/* ----- GET attempts ----- */

#[derive(sqlx::FromRow, Serialize)]
struct LedgerAttempt {
    attempt_id: String,
    step_index: i32,
    step_name: Option<String>,
    attempt_no: i32,
    started_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    outcome: Option<String>,
    http_status: Option<i32>,
    error: Option<String>,
}

async fn list_attempts(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, row_index)): Path<(i64, i64)>,
) -> ApiResult<Json<Value>> {
    let job = load_job(&state, claims.org, id).await?;
    let retries: Vec<RetryRow> = sqlx::query_as(&format!(
        "SELECT {RETRY_COLS} FROM job_row_retries r LEFT JOIN users u ON u.id = r.requested_by
         WHERE r.job_id = $1 AND r.row_index = $2 ORDER BY r.id DESC"
    ))
    .bind(id)
    .bind(row_index)
    .fetch_all(&state.db)
    .await?;
    let operations: Vec<LedgerAttempt> = sqlx::query_as(
        "SELECT a.attempt_id, a.step_index, o.step_name, a.attempt_no, a.started_at, a.finished_at,
                a.outcome, a.http_status, a.error
         FROM operation_attempts a
         LEFT JOIN operations o
           ON o.job_id = a.job_id AND o.row_index = a.row_index AND o.step_index = a.step_index
         WHERE a.job_id = $1 AND a.row_index = $2
         ORDER BY a.started_at DESC, a.step_index DESC
         LIMIT 200",
    )
    .bind(id)
    .bind(row_index)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({
        "execution_mode": job.execution_mode,
        "retries": retries,
        "operations": operations,
    })))
}

#[cfg(test)]
mod tests {
    use super::valid_request_id;

    #[test]
    fn request_ids_are_bounded_tokens() {
        assert!(valid_request_id("3f2b9c1e-0a4d-4c55-9a51-1f2e3d4c5b6a"));
        assert!(valid_request_id("ui:row-4.1"));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id("has space"));
        assert!(!valid_request_id(&"a".repeat(129)));
    }
}
