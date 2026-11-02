//! Run again (DEF-016): `POST /jobs/{id}/rerun`.
//!
//! Starts a new job on the same source as job `{id}` — the file is not
//! uploaded again — in the same campaign, with the job's own template
//! version or any other published version of the same template. The new job
//! gets its own idempotency keys, so records the earlier job already sent
//! are sent again unless the destination de-duplicates them; the response
//! says so. Same roles as starting a job.

use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::activity::Change;
use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::security::audit::{record, AuditEntry};
use crate::sources;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/jobs/:id/rerun", post(rerun_job))
}

#[derive(Deserialize)]
pub struct RerunRequest {
    /// Any published version of the job's template; the job's own version
    /// when omitted.
    #[serde(default)]
    pub rule_template_id: Option<i64>,
    /// `standard` (default) or `test`.
    #[serde(default)]
    pub execution_mode: Option<String>,
    /// Intake band for the new job (BL-007); the original job's band when
    /// omitted. Either way it is the new job's own choice: neither job's
    /// band changes afterwards.
    #[serde(default)]
    pub priority: Option<Value>,
}

#[derive(sqlx::FromRow)]
struct Original {
    rule_template_id: i64,
    rule_template_version: i32,
    template_key: String,
    template_name: String,
    source_ref: Value,
    campaign_id: i64,
    status: String,
    priority: i16,
}

/// The warning shown before and returned after a re-run.
pub fn duplicate_warning(job_id: i64) -> String {
    format!(
        "Records already sent by job #{job_id} will be sent again. Idempotency keys are per job, \
         so the destination ignores the duplicates only if it de-duplicates on its own keys; \
         a test run first is recommended."
    )
}

async fn rerun_job(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<RerunRequest>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    crate::security::license::require_licensed()?;
    let execution_mode =
        crate::row_corrections::parse_execution_mode(req.execution_mode.as_deref())?;

    let original: Original = sqlx::query_as(
        "SELECT j.rule_template_id, j.rule_template_version, t.template_key, t.name AS template_name,
                j.source_ref, j.campaign_id, j.status::text AS status, j.priority
           FROM jobs j JOIN rule_templates t ON t.id = j.rule_template_id
          WHERE j.id = $1 AND j.org_id = $2",
    )
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)?;
    let priority =
        crate::priority::decide_for_request(req.priority.as_ref(), Some((id, original.priority)))?;

    let template_id = req.rule_template_id.unwrap_or(original.rule_template_id);
    if template_id != original.rule_template_id {
        let key: Option<String> = sqlx::query_scalar(
            "SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2",
        )
        .bind(template_id)
        .bind(claims.org)
        .fetch_optional(&state.db)
        .await?;
        match key {
            Some(k) if k == original.template_key => {}
            Some(_) => {
                return Err(ApiError::BadRequest(format!(
                    "template {template_id} is not a version of {}; run again uses a version of the same template",
                    original.template_name
                )))
            }
            None => {
                return Err(ApiError::BadRequest(format!(
                    "template {template_id} not found"
                )))
            }
        }
    }
    let binding =
        crate::admission::admit_template(&state.db, claims.org, template_id, None).await?;
    crate::service_accounts::require_human_approval_for_live(
        &state.db,
        &claims,
        template_id,
        execution_mode,
    )
    .await?;
    let campaign =
        crate::routes::campaigns::admit_campaign(&state.db, claims.org, Some(original.campaign_id))
            .await?;

    let source_req = sources::parse_source_request(&original.source_ref).map_err(|e| {
        ApiError::BadRequest(format!(
            "job {id}'s source cannot be read again ({e}); upload the file instead"
        ))
    })?;
    let resolved = sources::resolve(&state.db, claims.org, &source_req).await?;
    if let sources::ResolvedSource::Object(src) = &resolved {
        let template_type: String = sqlx::query_scalar(
            "SELECT COALESCE(schema_json->'source'->>'type', '') FROM rule_templates WHERE id = $1",
        )
        .bind(binding.id)
        .fetch_one(&state.db)
        .await?;
        let filename = src.filename.clone().unwrap_or_default();
        let format = src
            .format
            .clone()
            .unwrap_or_else(|| sources::format_from_filename(&filename).to_string());
        if let Some(msg) = crate::routes::plans::format_mismatch(&template_type, &format, &filename)
        {
            return Err(ApiError::BadRequest(msg));
        }
    }
    let source_ref = resolved.source_ref();
    let created_by: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    let workflow_id = format!("mig-{}-{}", claims.org, uuid::Uuid::new_v4());

    let mut tx = state.db.begin().await?;
    let new_id: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status,
                           temporal_workflow_id, created_by, campaign_id, execution_mode,
                           priority, priority_source, priority_reason)
         VALUES ($1, $2, $3, $4, 'pending'::job_status, $5, $6, $7, $8, $9, $10, $11)
         RETURNING id",
    )
    .bind(claims.org)
    .bind(binding.id)
    .bind(binding.version)
    .bind(&source_ref)
    .bind(&workflow_id)
    .bind(created_by)
    .bind(campaign.id)
    .bind(execution_mode)
    .bind(priority.band)
    .bind(priority.source)
    .bind(&priority.reason)
    .fetch_one(&mut *tx)
    .await?;

    let filename = source_ref
        .get("filename")
        .and_then(Value::as_str)
        .map(str::to_string);
    let run_type = if execution_mode == "test" {
        "Test run"
    } else {
        "Full run"
    };
    let after = json!({
        "rerun_of": id,
        "job_id": new_id,
        "rule_template_id": binding.id,
        "rule_template_version": binding.version,
        "execution_mode": execution_mode,
        "priority": crate::priority::label(priority.band),
        "priority_source": priority.source,
        "campaign_id": campaign.id,
        "source_ref": source_ref,
        "original_status": original.status,
    });
    let before = json!({
        "job_id": id,
        "rule_template_id": original.rule_template_id,
        "rule_template_version": original.rule_template_version,
    });
    let mut changes = vec![
        Change::new("Run of", None, Some(format!("job #{id}"))),
        Change::new(
            "Template",
            Some(format!("v{} (job #{id})", original.rule_template_version)),
            Some(format!("{} v{}", original.template_name, binding.version)),
        ),
        Change::new("Run type", None, Some(run_type.into())),
        Change::new(
            "Priority",
            Some(crate::priority::label(original.priority)),
            Some(crate::priority::label(priority.band)),
        ),
    ];
    if let Some(f) = &filename {
        changes.insert(
            1,
            Change::new("File", None, Some(format!("{f} (not uploaded again)"))),
        );
    }
    record(
        &mut *tx,
        AuditEntry {
            org_id: claims.org,
            actor: &claims.sub,
            entity: "job",
            entity_id: Some(new_id.to_string()),
            action: "rerun",
            before: Some(&before),
            after: Some(&after),
            summary: Some(format!(
                "Ran job #{id} again as job #{new_id} with {} v{} ({})",
                original.template_name,
                binding.version,
                run_type.to_lowercase()
            )),
            changes: Some(changes),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;

    let input = json!({
        "orgId": claims.org,
        "jobId": new_id,
        "ruleTemplateId": binding.id,
        "ruleTemplateVersion": binding.version,
        "sourceRef": source_ref,
    });
    let task_state = state.clone();
    let job = tokio::spawn(async move {
        crate::routes::jobs::start_job(&task_state, new_id, &workflow_id, &input).await
    })
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("job start task: {e}")))??;
    metrics::counter!("jobs_created_total").increment(1);

    Ok(Json(json!({
        "job": job,
        "rerun_of": id,
        "warning": duplicate_warning(id),
    })))
}
