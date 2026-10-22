//! Business reconciliation runs and evidence bundles (roadmap R11, ADR 0006).
//!
//! A run compares the records a finished job admitted with what the
//! destination is observed to hold. The orchestrator's
//! `ReconcileJobWorkflow` does the work; this module starts runs, reads their
//! results and builds the evidence bundle. Evidence is generated from the
//! run's stored rows, which are immutable once the run completes: the first
//! generation records the SHA-256 of the rows (the seal) and every later
//! generation must reproduce it. Current evidence is fenced by revision: it is
//! served only for the job's published run, and only while the job's row
//! outcomes are still the ones that run read.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::routes::jobs::start_never_reached_bridge;
use crate::rule_template_types::RuleTemplate;
use crate::security::audit::record_audit;
use crate::state::AppState;
use crate::temporal::WorkflowAlreadyRunning;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/jobs/:id/reconciliations", get(list_runs).post(start_run))
        .route("/jobs/:id/reconciliations/:revision", get(get_run))
        .route(
            "/jobs/:id/reconciliations/:revision/rows",
            get(list_run_rows),
        )
        .route(
            "/jobs/:id/reconciliations/:revision/evidence",
            get(download_run_evidence),
        )
        .route("/jobs/:id/evidence", get(download_current_evidence))
}

const RUN_COLS: &str = "id, job_id, revision, outcome_revision, mode, status, verdict, counts_json, config_json, error, evidence_sha256, evidence_sealed_at, requested_by, created_at, started_at, finished_at";

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RunRow {
    pub id: i64,
    pub job_id: i64,
    pub revision: i64,
    pub outcome_revision: i64,
    pub mode: String,
    pub status: String,
    pub verdict: Option<String>,
    pub counts_json: Value,
    pub config_json: Option<Value>,
    pub error: Option<String>,
    pub evidence_sha256: Option<String>,
    pub evidence_sealed_at: Option<DateTime<Utc>>,
    pub requested_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// What the job looks like now, for freshness and fencing.
#[derive(Debug, Clone, sqlx::FromRow)]
struct JobFence {
    status: String,
    outcome_revision: i64,
    reconciliation_revision: i64,
    rule_template_id: i64,
    rule_template_version: i32,
    source_ref: Value,
    last_error: Option<String>,
    totals_json: Value,
}

async fn job_fence(state: &AppState, org: i64, id: i64) -> ApiResult<JobFence> {
    sqlx::query_as(
        "SELECT status::text AS status, outcome_revision, reconciliation_revision, rule_template_id,
                rule_template_version, source_ref, last_error, totals_json
         FROM jobs WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)
}

/// How a completed run relates to the job now: `current` (published and the
/// outcomes it read are unchanged), `outdated` (row outcomes changed since),
/// `superseded` (a later revision is published). Unfinished and failed runs
/// have no freshness.
fn freshness(run: &RunRow, job: &JobFence) -> Option<&'static str> {
    match run.status.as_str() {
        "completed" => Some(if run.revision != job.reconciliation_revision {
            "superseded"
        } else if run.outcome_revision != job.outcome_revision {
            "outdated"
        } else {
            "current"
        }),
        "stale" => Some("outdated"),
        _ => None,
    }
}

fn run_json(run: &RunRow, job: &JobFence) -> Value {
    let mut v = serde_json::to_value(run).unwrap_or_else(|_| json!({}));
    v["freshness"] = json!(freshness(run, job));
    v["current"] = json!(freshness(run, job) == Some("current"));
    v
}

/// The template version the job ran, if it parses as a current template.
async fn job_template(
    state: &AppState,
    org: i64,
    job: &JobFence,
) -> ApiResult<Option<RuleTemplate>> {
    let schema: Option<Value> = sqlx::query_scalar(
        "SELECT schema_json FROM rule_templates WHERE id = $1 AND org_id = $2 AND version = $3",
    )
    .bind(job.rule_template_id)
    .bind(org)
    .bind(job.rule_template_version)
    .fetch_optional(&state.db)
    .await?;
    Ok(schema.and_then(|s| serde_json::from_value(s).ok()))
}

fn verify_available(tpl: Option<&RuleTemplate>) -> bool {
    tpl.and_then(|t| t.reconciliation.as_ref())
        .is_some_and(|r| r.verify.is_some())
}

fn reconcile_workflow_id(org: i64, job_id: i64) -> String {
    format!("reconcile-{org}-{job_id}")
}

#[derive(Deserialize, Default)]
pub struct StartRun {
    /// Run the template's read-only verification call (read-back mode).
    #[serde(default)]
    pub verify: bool,
}

async fn start_run(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    body: Option<Json<StartRun>>,
) -> ApiResult<impl IntoResponse> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    let opts = body.map(|Json(b)| b).unwrap_or_default();
    if opts.verify {
        // Read-back contacts the destination, like any other job work.
        crate::security::license::require_licensed()?;
    }
    let job = job_fence(&state, claims.org, id).await?;
    if matches!(job.status.as_str(), "pending" | "running" | "paused") {
        return Err(ApiError::Conflict(format!(
            "job {id} is {}; reconcile it after it finishes",
            job.status
        )));
    }
    let tpl = job_template(&state, claims.org, &job).await?;
    if opts.verify && !verify_available(tpl.as_ref()) {
        return Err(ApiError::BadRequest(format!(
            "template version {} declares no reconciliation.verify; run a receipt reconciliation or add a verification call",
            job.rule_template_version
        )));
    }
    let mode = if opts.verify { "readback" } else { "receipt" };

    let inserted: Result<(i64, i64), sqlx::Error> = sqlx::query_as(
        "INSERT INTO reconciliation_runs (org_id, job_id, revision, outcome_revision, mode, requested_by)
         SELECT $1, $2, COALESCE(MAX(revision), 0) + 1, $3, $4, $5
         FROM reconciliation_runs WHERE job_id = $2
         RETURNING id, revision",
    )
    .bind(claims.org)
    .bind(id)
    .bind(job.outcome_revision)
    .bind(mode)
    .bind(&claims.sub)
    .fetch_one(&state.db)
    .await;
    let (run_id, revision) = match inserted {
        Ok(v) => v,
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(ApiError::Conflict(format!(
                "a reconciliation of job {id} was requested at the same moment; reload"
            )))
        }
        Err(e) => return Err(e.into()),
    };

    let workflow_id = reconcile_workflow_id(claims.org, id);
    let fail_run = |message: String| {
        let db = state.db.clone();
        async move {
            sqlx::query(
                "UPDATE reconciliation_runs SET status = 'failed', error = $2, finished_at = now()
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(run_id)
            .bind(message)
            .execute(&db)
            .await
        }
    };
    match state
        .temporal
        .start_workflow(
            &workflow_id,
            "ReconcileJobWorkflow",
            &json!({"runId": run_id}),
        )
        .await
    {
        Ok(_) => {}
        Err(e) if e.downcast_ref::<WorkflowAlreadyRunning>().is_some() => {
            fail_run("another reconciliation of this job is running".into()).await?;
            return Err(ApiError::Conflict(format!(
                "a reconciliation of job {id} is already running"
            )));
        }
        Err(e) if start_never_reached_bridge(&e) => {
            fail_run(format!("workflow start failed: {e}")).await?;
            return Err(ApiError::External(format!("temporal: {e}")));
        }
        Err(e) => {
            // The start may have happened; the run stays pending and the
            // workflow, if it exists, moves it on.
            tracing::warn!(job_id = id, run_id, error = %e, "reconciliation start outcome unknown");
            return Err(ApiError::External(format!(
                "temporal: {e}; reconciliation revision {revision} may still start"
            )));
        }
    }
    // Temporal accepted a workflow under this job's single reconciliation
    // id, so no earlier run of the job is still executing.
    sqlx::query(
        "UPDATE reconciliation_runs SET status = 'failed', finished_at = now(),
           error = 'superseded: its workflow is no longer running'
         WHERE job_id = $1 AND id <> $2 AND status IN ('pending', 'running')",
    )
    .bind(id)
    .bind(run_id)
    .execute(&state.db)
    .await?;

    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "job",
        Some(id.to_string()),
        "reconcile",
        None,
        Some(
            &json!({"revision": revision, "mode": mode, "workflow_id": workflow_id,
                     "outcome_revision": job.outcome_revision}),
        ),
    )
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "job_id": id,
            "run_id": run_id,
            "revision": revision,
            "mode": mode,
            "outcome_revision": job.outcome_revision,
            "workflow_id": workflow_id,
        })),
    ))
}

async fn list_runs(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let job = job_fence(&state, claims.org, id).await?;
    let runs: Vec<RunRow> = sqlx::query_as(&format!(
        "SELECT {RUN_COLS} FROM reconciliation_runs WHERE job_id = $1 AND org_id = $2
         ORDER BY revision DESC LIMIT 100"
    ))
    .bind(id)
    .bind(claims.org)
    .fetch_all(&state.db)
    .await?;
    let tpl = job_template(&state, claims.org, &job).await?;
    Ok(Json(json!({
        "items": runs.iter().map(|r| run_json(r, &job)).collect::<Vec<_>>(),
        "current_revision": job.reconciliation_revision,
        "outcome_revision": job.outcome_revision,
        "job_status": job.status,
        "verify_available": verify_available(tpl.as_ref()),
        "identity_step": tpl.as_ref().and_then(RuleTemplate::identity_step),
    })))
}

async fn load_run(state: &AppState, org: i64, id: i64, revision: i64) -> ApiResult<RunRow> {
    sqlx::query_as(&format!(
        "SELECT {RUN_COLS} FROM reconciliation_runs WHERE job_id = $1 AND org_id = $2 AND revision = $3"
    ))
    .bind(id)
    .bind(org)
    .bind(revision)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)
}

async fn get_run(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, revision)): Path<(i64, i64)>,
) -> ApiResult<Json<Value>> {
    let job = job_fence(&state, claims.org, id).await?;
    let run = load_run(&state, claims.org, id, revision).await?;
    Ok(Json(run_json(&run, &job)))
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RecRow {
    pub row_index: i64,
    pub row_status: String,
    pub verdict: String,
    pub basis: String,
    pub destination_id: Option<String>,
    pub http_status: Option<i32>,
    pub reason: Option<String>,
    pub detail_json: Option<Value>,
    pub checked_at: DateTime<Utc>,
}

const REC_ROW_COLS: &str = "row_index, row_status, verdict, basis, destination_id, http_status, reason, detail_json, checked_at";

#[derive(Deserialize)]
pub struct RunRowsQuery {
    pub verdict: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<i64>,
}

async fn list_run_rows(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, revision)): Path<(i64, i64)>,
    Query(q): Query<RunRowsQuery>,
) -> ApiResult<Json<Value>> {
    let run = load_run(&state, claims.org, id, revision).await?;
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    let items: Vec<RecRow> = sqlx::query_as(&format!(
        "SELECT {REC_ROW_COLS} FROM reconciliation_rows
         WHERE job_id = $1 AND run_id = $2 AND row_index > $3 AND ($4::text IS NULL OR verdict = $4)
         ORDER BY row_index ASC LIMIT $5"
    ))
    .bind(id)
    .bind(run.id)
    .bind(q.cursor.unwrap_or(-1))
    .bind(q.verdict)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    let next = (items.len() as i64 == limit)
        .then(|| items.last().map(|r| r.row_index))
        .flatten();
    Ok(Json(json!({"items": items, "next_cursor": next})))
}

#[derive(Deserialize, Default)]
pub struct EvidenceQuery {
    /// `json` (default) or `csv`.
    pub format: Option<String>,
}

async fn download_run_evidence(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, revision)): Path<(i64, i64)>,
    Query(q): Query<EvidenceQuery>,
) -> ApiResult<Response> {
    evidence(&state, claims.org, id, Some(revision), q.format.as_deref()).await
}

async fn download_current_evidence(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<EvidenceQuery>,
) -> ApiResult<Response> {
    evidence(&state, claims.org, id, None, q.format.as_deref()).await
}

pub(crate) const EVIDENCE_CSV_HEADER: [&str; 9] = [
    "row_index",
    "row_status",
    "verdict",
    "basis",
    "destination_id",
    "http_status",
    "reason",
    "detail",
    "checked_at",
];

/// The rows section as CSV: the sealed, byte-for-byte reproducible part of
/// the evidence.
pub(crate) fn rows_csv(rows: &[RecRow]) -> ApiResult<Vec<u8>> {
    let mut wtr = csv::Writer::from_writer(Vec::new());
    wtr.write_record(EVIDENCE_CSV_HEADER)
        .map_err(|e| ApiError::External(e.to_string()))?;
    for r in rows {
        wtr.write_record([
            r.row_index.to_string(),
            r.row_status.clone(),
            r.verdict.clone(),
            r.basis.clone(),
            r.destination_id.clone().unwrap_or_default(),
            r.http_status.map(|s| s.to_string()).unwrap_or_default(),
            r.reason.clone().unwrap_or_default(),
            r.detail_json
                .as_ref()
                .map(Value::to_string)
                .unwrap_or_default(),
            r.checked_at.to_rfc3339(),
        ])
        .map_err(|e| ApiError::External(e.to_string()))?;
    }
    wtr.into_inner()
        .map_err(|e| ApiError::External(e.to_string()))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

async fn load_all_rows(state: &AppState, job_id: i64, run_id: i64) -> ApiResult<Vec<RecRow>> {
    const PAGE: i64 = 5000;
    let mut out: Vec<RecRow> = Vec::new();
    let mut after = -1i64;
    loop {
        let page: Vec<RecRow> = sqlx::query_as(&format!(
            "SELECT {REC_ROW_COLS} FROM reconciliation_rows
             WHERE job_id = $1 AND run_id = $2 AND row_index > $3
             ORDER BY row_index ASC LIMIT $4"
        ))
        .bind(job_id)
        .bind(run_id)
        .bind(after)
        .bind(PAGE)
        .fetch_all(&state.db)
        .await?;
        let n = page.len() as i64;
        if let Some(last) = page.last() {
            after = last.row_index;
        }
        out.extend(page);
        if n < PAGE {
            return Ok(out);
        }
    }
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct ResolutionRecord {
    row_index: i64,
    kind: String,
    row_attempts: i32,
    state: String,
    assignee_email: Option<String>,
    resolution_reason: Option<String>,
    resolved_by: Option<String>,
    resolved_by_email: Option<String>,
    resolved_at: Option<DateTime<Utc>>,
    version: i32,
}

async fn evidence(
    state: &AppState,
    org: i64,
    id: i64,
    revision: Option<i64>,
    format: Option<&str>,
) -> ApiResult<Response> {
    let format = match format.unwrap_or("json") {
        f @ ("json" | "csv") => f,
        other => {
            return Err(ApiError::BadRequest(format!(
                "format {other:?} is not supported; use json or csv"
            )))
        }
    };
    let job = job_fence(state, org, id).await?;
    let requested_current = revision.is_none();
    let revision = match revision {
        Some(r) => r,
        None => {
            if job.reconciliation_revision == 0 {
                return Err(ApiError::Conflict(format!(
                    "job {id} has no completed reconciliation; reconcile it first"
                )));
            }
            job.reconciliation_revision
        }
    };
    let run = load_run(state, org, id, revision).await?;
    if !matches!(run.status.as_str(), "completed" | "stale") {
        return Err(ApiError::Conflict(format!(
            "reconciliation revision {revision} is {}; evidence exists once it completes",
            run.status
        )));
    }
    let fresh = freshness(&run, &job);
    if requested_current && fresh != Some("current") {
        // The F5 fence for evidence: never present an older revision's
        // results as describing the job's current outcomes.
        return Err(ApiError::Conflict(format!(
            "row outcomes changed after reconciliation revision {revision} (outcome revision {}, now {}); \
             reconcile again to export current evidence, or download revision {revision} explicitly",
            run.outcome_revision, job.outcome_revision
        )));
    }

    let rows = load_all_rows(state, id, run.id).await?;
    let csv_bytes = rows_csv(&rows)?;
    let digest = sha256_hex(&csv_bytes);

    // Seal on first generation; every later generation must reproduce it.
    // A stale run is never sealed: it is evidence of what was read, not of
    // a published reconciliation.
    let (sealed, sealed_at): (Option<String>, Option<DateTime<Utc>>) = if run.status == "completed"
    {
        sqlx::query(
            "UPDATE reconciliation_runs SET evidence_sha256 = $2, evidence_sealed_at = now()
             WHERE id = $1 AND evidence_sha256 IS NULL",
        )
        .bind(run.id)
        .bind(&digest)
        .execute(&state.db)
        .await?;
        sqlx::query_as(
            "SELECT evidence_sha256, evidence_sealed_at FROM reconciliation_runs WHERE id = $1",
        )
        .bind(run.id)
        .fetch_one(&state.db)
        .await?
    } else {
        (None, None)
    };
    if let Some(seal) = &sealed {
        if seal != &digest {
            tracing::error!(
                job_id = id,
                revision,
                seal,
                digest,
                "reconciliation evidence no longer matches its seal"
            );
            return Err(ApiError::Conflict(format!(
                "reconciliation revision {revision} no longer matches its sealed evidence (sha256 {seal}); \
                 its stored rows changed after completion. Reconcile again and investigate"
            )));
        }
    }

    let current = fresh == Some("current");
    let headers = [
        ("x-reconciliation-revision", revision.to_string()),
        ("x-evidence-sha256", digest.clone()),
        ("x-evidence-current", current.to_string()),
    ];
    if format == "csv" {
        return Ok(attachment(
            format!("job-{id}-reconciliation-r{revision}.csv"),
            "text/csv; charset=utf-8",
            csv_bytes,
            &headers,
        ));
    }

    let resolutions: Vec<ResolutionRecord> = sqlx::query_as(
        "SELECT s.row_index, s.kind, s.row_attempts, s.state, a.email::text AS assignee_email,
                s.resolution_reason, s.resolved_by, rb.email::text AS resolved_by_email, s.resolved_at, s.version
         FROM row_exception_states s
         LEFT JOIN users a ON a.id = s.assignee_id
         LEFT JOIN users rb ON rb.id::text = s.resolved_by
         WHERE s.job_id = $1 AND s.org_id = $2
         ORDER BY s.row_index",
    )
    .bind(id)
    .bind(org)
    .fetch_all(&state.db)
    .await?;
    let resolutions_digest = sha256_hex(&serde_json::to_vec(&resolutions)?);
    let open_discrepancies: Vec<i64> = rows
        .iter()
        .filter(|r| r.verdict != "matched")
        .map(|r| r.row_index)
        .collect();

    let bundle = json!({
        "bundle_version": 1,
        "generated_at": Utc::now().to_rfc3339(),
        "job": {
            "id": id,
            "status": job.status,
            "rule_template_id": job.rule_template_id,
            "rule_template_version": job.rule_template_version,
            "source": crate::job_source::summarize_source(&job.source_ref, None, None, None, None),
            "last_error": job.last_error,
            "totals": job.totals_json,
            "outcome_revision_now": job.outcome_revision,
        },
        "reconciliation": {
            "revision": run.revision,
            "mode": run.mode,
            "status": run.status,
            "verdict": run.verdict,
            "counts": run.counts_json,
            "config": run.config_json,
            "outcome_revision": run.outcome_revision,
            "requested_by": run.requested_by,
            "created_at": run.created_at,
            "started_at": run.started_at,
            "finished_at": run.finished_at,
            "freshness": fresh,
            "current": current,
            "basis_note": "receipt: the destination's recorded response, not read back; readback: verified by the template's read-only call; outcome: the row's recorded outcome alone",
        },
        "rows": rows,
        "discrepancy_rows": open_discrepancies,
        "resolutions": resolutions,
        "integrity": {
            "algorithm": "sha256",
            "rows_csv_sha256": digest,
            "rows": rows.len(),
            "sealed_sha256": sealed,
            "sealed_at": sealed_at,
            "resolutions_sha256": resolutions_digest,
            "signature": Value::Null,
            "note": "rows_csv_sha256 is the SHA-256 of this revision's CSV evidence (format=csv), sealed when evidence was first generated. Checksums detect change; they are not a cryptographic signature.",
        },
    });
    let bytes = serde_json::to_vec_pretty(&bundle)?;
    Ok(attachment(
        format!("job-{id}-reconciliation-r{revision}.json"),
        "application/json",
        bytes,
        &headers,
    ))
}

fn attachment(
    filename: String,
    content_type: &'static str,
    bytes: Vec<u8>,
    extra: &[(&'static str, String)],
) -> Response {
    let mut resp = (StatusCode::OK, Body::from(bytes)).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    for (k, v) in extra {
        if let Ok(v) = HeaderValue::from_str(v) {
            h.insert(HeaderName::from_static(k), v);
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(i: i64, verdict: &str) -> RecRow {
        RecRow {
            row_index: i,
            row_status: "succeeded".into(),
            verdict: verdict.into(),
            basis: "receipt".into(),
            destination_id: Some(format!("d-{i}")),
            http_status: None,
            reason: Some("ok, \"quoted\"".into()),
            detail_json: Some(json!({"b": 1, "a": [1, 2]})),
            checked_at: DateTime::parse_from_rfc3339("2026-10-22T10:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        }
    }

    #[test]
    fn rows_csv_is_reproducible_and_hash_detects_change() {
        let rows = vec![row(0, "matched"), row(1, "missing")];
        let a = rows_csv(&rows).unwrap();
        let b = rows_csv(&rows).unwrap();
        assert_eq!(a, b);
        assert_eq!(sha256_hex(&a), sha256_hex(&b));
        let text = String::from_utf8(a.clone()).unwrap();
        assert!(text.starts_with("row_index,row_status,verdict,basis,destination_id"));
        assert!(text.contains("\"ok, \"\"quoted\"\"\""));
        let mut changed = rows.clone();
        changed[1].verdict = "matched".into();
        assert_ne!(sha256_hex(&a), sha256_hex(&rows_csv(&changed).unwrap()));
    }

    fn fence(outcome: i64, published: i64) -> JobFence {
        JobFence {
            status: "succeeded".into(),
            outcome_revision: outcome,
            reconciliation_revision: published,
            rule_template_id: 1,
            rule_template_version: 1,
            source_ref: json!({}),
            last_error: None,
            totals_json: json!({}),
        }
    }

    fn run(revision: i64, outcome: i64, status: &str) -> RunRow {
        RunRow {
            id: revision,
            job_id: 1,
            revision,
            outcome_revision: outcome,
            mode: "receipt".into(),
            status: status.into(),
            verdict: None,
            counts_json: json!({}),
            config_json: None,
            error: None,
            evidence_sha256: None,
            evidence_sealed_at: None,
            requested_by: None,
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
        }
    }

    #[test]
    fn freshness_is_fenced_by_both_revisions() {
        assert_eq!(
            freshness(&run(2, 10, "completed"), &fence(10, 2)),
            Some("current")
        );
        assert_eq!(
            freshness(&run(2, 10, "completed"), &fence(11, 2)),
            Some("outdated")
        );
        assert_eq!(
            freshness(&run(1, 10, "completed"), &fence(10, 2)),
            Some("superseded")
        );
        assert_eq!(
            freshness(&run(3, 9, "stale"), &fence(10, 2)),
            Some("outdated")
        );
        assert_eq!(freshness(&run(3, 10, "running"), &fence(10, 2)), None);
    }
}
