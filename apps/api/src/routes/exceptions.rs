//! Exception queue across jobs (roadmap R12, ADR 0006).
//!
//! An exception is derived, never stored: a `failed` or `unresolved` row, or
//! a `missing`, `mismatched` or `unverifiable` row in the job's current
//! reconciliation (published and still describing the job's outcomes).
//! `row_exception_states` holds only what operators did about it: who it is
//! assigned to and whether it was marked resolved, with a reason. A
//! resolution applies to the evidence it was made against (kind and the row's
//! attempt count), so a later retry or a different discrepancy reopens it.
//!
//! Marking an exception resolved is a recorded decision. It does not retry
//! the row, confirm an unknown outcome as not applied, or touch the
//! destination; those stay with the row retry API.

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::security::audit::record_audit_with;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/exceptions", get(list_exceptions))
        .route("/exceptions/assignees", get(list_assignees))
        .route("/exceptions/:job_id/:row_index", get(get_exception))
        .route("/exceptions/:job_id/:row_index/assign", post(assign))
        .route("/exceptions/:job_id/:row_index/resolve", post(resolve))
        .route("/exceptions/:job_id/:row_index/reopen", post(reopen))
}

pub const KINDS: [&str; 6] = [
    "failed",
    "unresolved",
    "blocked",
    "mismatched",
    "missing",
    "unverifiable",
];

/// Candidate exceptions for an organization, optionally one job ($2) and one
/// row ($3). Each branch uses an index: failing row statuses
/// (job_rows_status_row_idx, migration 0021) and discrepancies of the current reconciliation run
/// (reconciliation_rows_verdict_idx). Reconciliation verdicts count only
/// while the run still describes the job's outcomes.
pub(crate) const BASE: &str = "
WITH cur AS (
  SELECT j.id AS job_id, run.id AS run_id, run.revision
  FROM jobs j
  LEFT JOIN reconciliation_runs run
    ON run.job_id = j.id AND run.revision = j.reconciliation_revision
   AND run.status = 'completed' AND run.outcome_revision = j.outcome_revision
  WHERE j.org_id = $1 AND ($2::bigint IS NULL OR j.id = $2)
),
cand AS (
  SELECT r.job_id, r.row_index, r.status::text AS row_status, r.attempts, r.last_error, r.row_json,
         r.updated_at, r.status::text AS kind, cur.revision AS reconciliation_revision,
         rr.verdict, rr.basis, rr.reason AS reconciliation_reason, rr.destination_id
  FROM cur
  JOIN job_rows r ON r.job_id = cur.job_id
   AND r.status IN ('failed'::row_status, 'unresolved'::row_status, 'blocked'::row_status)
  LEFT JOIN reconciliation_rows rr
    ON rr.job_id = cur.job_id AND rr.run_id = cur.run_id AND rr.row_index = r.row_index
  WHERE ($3::bigint IS NULL OR r.row_index = $3)
  UNION ALL
  SELECT r.job_id, r.row_index, r.status::text, r.attempts, r.last_error, r.row_json,
         r.updated_at, rr.verdict, cur.revision, rr.verdict, rr.basis, rr.reason, rr.destination_id
  FROM cur
  JOIN reconciliation_rows rr
    ON rr.job_id = cur.job_id AND rr.run_id = cur.run_id
   AND rr.verdict IN ('missing', 'mismatched', 'unverifiable')
  JOIN job_rows r ON r.job_id = rr.job_id AND r.row_index = rr.row_index
   AND r.status NOT IN ('failed'::row_status, 'unresolved'::row_status, 'blocked'::row_status)
  WHERE ($3::bigint IS NULL OR rr.row_index = $3)
)
SELECT c.job_id, c.row_index, c.kind, c.row_status, c.attempts, c.last_error, c.row_json, c.updated_at,
       c.reconciliation_revision, c.verdict, c.basis, c.reconciliation_reason, c.destination_id,
       j.status::text AS job_status, j.rule_template_id, j.rule_template_version, t.name AS template_name,
       CASE WHEN s.state = 'resolved' AND s.kind = c.kind AND s.row_attempts = c.attempts
            THEN 'resolved' ELSE 'open' END AS state,
       s.assignee_id, a.email::text AS assignee_email,
       s.resolution_reason, s.resolved_by, rb.email::text AS resolved_by_email, s.resolved_at,
       COALESCE(s.version, 0) AS version
FROM cand c
JOIN jobs j ON j.id = c.job_id
LEFT JOIN rule_templates t ON t.id = j.rule_template_id
LEFT JOIN row_exception_states s ON s.job_id = c.job_id AND s.row_index = c.row_index
LEFT JOIN users a ON a.id = s.assignee_id
LEFT JOIN users rb ON rb.id::text = s.resolved_by
";

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ExceptionRow {
    pub job_id: i64,
    pub row_index: i64,
    pub kind: String,
    pub row_status: String,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub row_json: Option<Value>,
    pub updated_at: DateTime<Utc>,
    pub reconciliation_revision: Option<i64>,
    pub verdict: Option<String>,
    pub basis: Option<String>,
    pub reconciliation_reason: Option<String>,
    pub destination_id: Option<String>,
    pub job_status: String,
    pub rule_template_id: i64,
    pub rule_template_version: i32,
    pub template_name: Option<String>,
    pub state: String,
    pub assignee_id: Option<i64>,
    pub assignee_email: Option<String>,
    pub resolution_reason: Option<String>,
    pub resolved_by: Option<String>,
    pub resolved_by_email: Option<String>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub version: i32,
}

#[derive(Deserialize, Default)]
pub struct ListQuery {
    pub kind: Option<String>,
    /// `open` (default), `resolved` or `all`.
    pub state: Option<String>,
    pub job_id: Option<i64>,
    /// `me`, `unassigned`, or a user id.
    pub assignee: Option<String>,
    pub limit: Option<i64>,
    /// `{job_id}:{row_index}` from the previous page.
    pub cursor: Option<String>,
    /// One cause group (`GET /exceptions/groups` key). With `group` or
    /// `page` the list is paged by offset: `{items, total, page, page_size}`.
    pub group: Option<String>,
    /// `open` (default), `mine` or `resolved`; used with `group` / `page`.
    pub scope: Option<String>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

struct Filters {
    kind: Option<String>,
    state: Option<String>,
    assignee_id: Option<i64>,
    unassigned: bool,
}

fn filters(q: &ListQuery, me: &str) -> ApiResult<Filters> {
    let kind = match q.kind.as_deref() {
        None | Some("") | Some("all") => None,
        Some(k) if KINDS.contains(&k) => Some(k.to_string()),
        Some(k) => {
            return Err(ApiError::BadRequest(format!(
                "kind {k:?} is not one of {}",
                KINDS.join(", ")
            )))
        }
    };
    let state = match q.state.as_deref() {
        None | Some("") | Some("open") => Some("open".to_string()),
        Some("resolved") => Some("resolved".to_string()),
        Some("all") => None,
        Some(s) => {
            return Err(ApiError::BadRequest(format!(
                "state {s:?} is not open, resolved or all"
            )))
        }
    };
    let (assignee_id, unassigned) = match q.assignee.as_deref() {
        None | Some("") | Some("all") => (None, false),
        Some("unassigned") => (None, true),
        Some("me") => (
            Some(me.parse::<i64>().map_err(|_| ApiError::Unauthorized)?),
            false,
        ),
        Some(id) => (
            Some(id.parse::<i64>().map_err(|_| {
                ApiError::BadRequest(format!(
                    "assignee {id:?} is not me, unassigned or a user id"
                ))
            })?),
            false,
        ),
    };
    Ok(Filters {
        kind,
        state,
        assignee_id,
        unassigned,
    })
}

fn parse_cursor(cursor: Option<&str>) -> ApiResult<(Option<i64>, Option<i64>)> {
    let Some(c) = cursor.filter(|c| !c.is_empty()) else {
        return Ok((None, None));
    };
    let bad = || ApiError::BadRequest(format!("cursor {c:?} is not job_id:row_index"));
    let (j, r) = c.split_once(':').ok_or_else(bad)?;
    Ok((
        Some(j.parse().map_err(|_| bad())?),
        Some(r.parse().map_err(|_| bad())?),
    ))
}

async fn list_exceptions(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    if q.group.is_some() || q.page.is_some() {
        return crate::routes::exception_groups::list_page(&state, &claims, &q).await;
    }
    let f = filters(&q, &claims.sub)?;
    let (cursor_job, cursor_row) = parse_cursor(q.cursor.as_deref())?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let items: Vec<ExceptionRow> = sqlx::query_as(&format!(
        "SELECT * FROM ({BASE}) x
         WHERE ($4::text IS NULL OR x.kind = $4)
           AND ($5::text IS NULL OR x.state = $5)
           AND ($6::bigint IS NULL OR x.assignee_id = $6)
           AND (NOT $7 OR x.assignee_id IS NULL)
           AND ($8::bigint IS NULL OR x.job_id < $8 OR (x.job_id = $8 AND x.row_index > $9))
         ORDER BY x.job_id DESC, x.row_index ASC
         LIMIT $10"
    ))
    .bind(claims.org)
    .bind(q.job_id)
    .bind(None::<i64>)
    .bind(&f.kind)
    .bind(&f.state)
    .bind(f.assignee_id)
    .bind(f.unassigned)
    .bind(cursor_job)
    .bind(cursor_row.unwrap_or(-1))
    .bind(limit)
    .fetch_all(&state.db)
    .await?;

    // Counts by kind and state under the same job/assignee filters.
    let counts: Vec<(String, String, i64)> = sqlx::query_as(&format!(
        "SELECT x.kind, x.state, count(*) FROM ({BASE}) x
         WHERE ($4::bigint IS NULL OR x.assignee_id = $4)
           AND (NOT $5 OR x.assignee_id IS NULL)
         GROUP BY x.kind, x.state"
    ))
    .bind(claims.org)
    .bind(q.job_id)
    .bind(None::<i64>)
    .bind(f.assignee_id)
    .bind(f.unassigned)
    .fetch_all(&state.db)
    .await?;
    let mut by_state = json!({"open": {}, "resolved": {}});
    for kind in KINDS {
        by_state["open"][kind] = json!(0);
        by_state["resolved"][kind] = json!(0);
    }
    for (kind, st, n) in counts {
        by_state[st.as_str()][kind.as_str()] = json!(n);
    }

    let next = (items.len() as i64 == limit)
        .then(|| {
            items
                .last()
                .map(|e| format!("{}:{}", e.job_id, e.row_index))
        })
        .flatten();
    Ok(Json(
        json!({"items": items, "next_cursor": next, "counts": by_state}),
    ))
}

async fn current_exception(
    state: &AppState,
    org: i64,
    job_id: i64,
    row_index: i64,
) -> ApiResult<Option<ExceptionRow>> {
    Ok(sqlx::query_as(BASE)
        .bind(org)
        .bind(job_id)
        .bind(row_index)
        .fetch_optional(&state.db)
        .await?)
}

/// The current exception for a row of a job the caller's organization owns.
async fn owned_exception(
    state: &AppState,
    org: i64,
    job_id: i64,
    row_index: i64,
) -> ApiResult<ExceptionRow> {
    let owned: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id = $1 AND org_id = $2)")
            .bind(job_id)
            .bind(org)
            .fetch_one(&state.db)
            .await?;
    if !owned {
        return Err(ApiError::NotFound);
    }
    current_exception(state, org, job_id, row_index)
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(format!(
                "row {row_index} of job {job_id} has no exception: it is not failed, unresolved or blocked, \
                 and the job's current reconciliation reports no discrepancy for it"
            ))
        })
}

async fn get_exception(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((job_id, row_index)): Path<(i64, i64)>,
) -> ApiResult<Json<ExceptionRow>> {
    Ok(Json(
        owned_exception(&state, claims.org, job_id, row_index).await?,
    ))
}

async fn list_assignees(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    let users: Vec<(i64, Option<String>, String)> = sqlx::query_as(
        "SELECT id, email::text, role::text FROM users
         WHERE org_id = $1 AND NOT disabled AND role IN ('admin', 'editor', 'operator')
         ORDER BY email",
    )
    .bind(claims.org)
    .fetch_all(&state.db)
    .await?;
    let items: Vec<Value> = users
        .into_iter()
        .map(|(id, email, role)| json!({"id": id, "email": email, "role": role}))
        .collect();
    Ok(Json(json!({"items": items})))
}

/// The saved state of a row's exception, locked for the action.
#[derive(Debug, sqlx::FromRow)]
struct Saved {
    kind: String,
    row_attempts: i32,
    state: String,
    assignee_id: Option<i64>,
    resolution_reason: Option<String>,
    resolved_by: Option<String>,
    resolved_at: Option<DateTime<Utc>>,
    version: i32,
}

impl Saved {
    fn resolved_for(&self, ex: &ExceptionRow) -> bool {
        self.state == "resolved" && self.kind == ex.kind && self.row_attempts == ex.attempts
    }

    fn json(&self) -> Value {
        json!({
            "kind": self.kind, "row_attempts": self.row_attempts, "state": self.state,
            "assignee_id": self.assignee_id, "resolution_reason": self.resolution_reason,
            "resolved_by": self.resolved_by, "resolved_at": self.resolved_at, "version": self.version,
        })
    }
}

/// Opens a transaction holding the row's exception state locked, after
/// checking the caller acted on the version they saw.
async fn lock_state(
    state: &AppState,
    org: i64,
    ex: &ExceptionRow,
    expected_version: Option<i32>,
) -> ApiResult<(sqlx::Transaction<'static, sqlx::Postgres>, Saved)> {
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "INSERT INTO row_exception_states (job_id, row_index, org_id, kind, row_attempts)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (job_id, row_index) DO NOTHING",
    )
    .bind(ex.job_id)
    .bind(ex.row_index)
    .bind(org)
    .bind(&ex.kind)
    .bind(ex.attempts)
    .execute(&mut *tx)
    .await?;
    let saved: Saved = sqlx::query_as(
        "SELECT kind, row_attempts, state, assignee_id, resolution_reason, resolved_by, resolved_at, version
         FROM row_exception_states WHERE job_id = $1 AND row_index = $2 FOR UPDATE",
    )
    .bind(ex.job_id)
    .bind(ex.row_index)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(v) = expected_version {
        if v != saved.version {
            return Err(ApiError::Conflict(format!(
                "row {} of job {} was changed by someone else (version {v}, now {}); reload and try again",
                ex.row_index, ex.job_id, saved.version
            )));
        }
    }
    Ok((tx, saved))
}

#[derive(Deserialize)]
pub struct ResolveBody {
    pub reason: String,
    /// The `version` the operator saw; a different current version is 409.
    pub version: Option<i32>,
}

const MAX_REASON: usize = 2000;

pub(crate) fn reason_of(reason: &str) -> ApiResult<String> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(ApiError::BadRequest("a reason is required".into()));
    }
    if reason.chars().count() > MAX_REASON {
        return Err(ApiError::BadRequest(format!(
            "reason is longer than {MAX_REASON} characters"
        )));
    }
    Ok(reason.to_string())
}

async fn resolve(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((job_id, row_index)): Path<(i64, i64)>,
    Json(body): Json<ResolveBody>,
) -> ApiResult<Json<ExceptionRow>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    let reason = reason_of(&body.reason)?;
    let ex = owned_exception(&state, claims.org, job_id, row_index).await?;
    let (mut tx, saved) = lock_state(&state, claims.org, &ex, body.version).await?;
    if saved.resolved_for(&ex) {
        return Err(ApiError::Conflict(format!(
            "row {row_index} of job {job_id} is already resolved (by user {}, {})",
            saved.resolved_by.as_deref().unwrap_or("unknown"),
            saved
                .resolved_at
                .map(|t| t.to_rfc3339())
                .unwrap_or_default()
        )));
    }
    sqlx::query(
        "UPDATE row_exception_states
         SET state = 'resolved', kind = $3, row_attempts = $4, resolution_reason = $5,
             resolved_by = $6, resolved_at = now(), version = version + 1, updated_at = now()
         WHERE job_id = $1 AND row_index = $2",
    )
    .bind(job_id)
    .bind(row_index)
    .bind(&ex.kind)
    .bind(ex.attempts)
    .bind(&reason)
    .bind(&claims.sub)
    .execute(&mut *tx)
    .await?;
    record_audit_with(
        &mut *tx,
        claims.org,
        &claims.sub,
        "job_row_exception",
        Some(format!("{job_id}:{row_index}")),
        "resolve",
        Some(&saved.json()),
        Some(&json!({
            "kind": ex.kind, "row_status": ex.row_status, "row_attempts": ex.attempts,
            "reconciliation_revision": ex.reconciliation_revision, "reason": reason,
        })),
    )
    .await?;
    tx.commit().await?;
    refreshed(&state, claims.org, job_id, row_index).await
}

#[derive(Deserialize)]
pub struct ReopenBody {
    pub reason: String,
    pub version: Option<i32>,
}

async fn reopen(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((job_id, row_index)): Path<(i64, i64)>,
    Json(body): Json<ReopenBody>,
) -> ApiResult<Json<ExceptionRow>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    let reason = reason_of(&body.reason)?;
    let ex = owned_exception(&state, claims.org, job_id, row_index).await?;
    let (mut tx, saved) = lock_state(&state, claims.org, &ex, body.version).await?;
    if !saved.resolved_for(&ex) {
        return Err(ApiError::Conflict(format!(
            "row {row_index} of job {job_id} is not resolved"
        )));
    }
    sqlx::query(
        "UPDATE row_exception_states
         SET state = 'open', version = version + 1, updated_at = now()
         WHERE job_id = $1 AND row_index = $2",
    )
    .bind(job_id)
    .bind(row_index)
    .execute(&mut *tx)
    .await?;
    record_audit_with(
        &mut *tx,
        claims.org,
        &claims.sub,
        "job_row_exception",
        Some(format!("{job_id}:{row_index}")),
        "reopen",
        Some(&saved.json()),
        Some(&json!({"kind": ex.kind, "reason": reason})),
    )
    .await?;
    tx.commit().await?;
    refreshed(&state, claims.org, job_id, row_index).await
}

#[derive(Deserialize)]
pub struct AssignBody {
    /// A user of the organization, or null to unassign.
    pub assignee_id: Option<i64>,
    pub version: Option<i32>,
}

async fn assign(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((job_id, row_index)): Path<(i64, i64)>,
    Json(body): Json<AssignBody>,
) -> ApiResult<Json<ExceptionRow>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    if let Some(uid) = body.assignee_id {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id = $1 AND org_id = $2 AND NOT disabled
                            AND role IN ('admin', 'editor', 'operator'))",
        )
        .bind(uid)
        .bind(claims.org)
        .fetch_one(&state.db)
        .await?;
        if !ok {
            return Err(ApiError::BadRequest(format!(
                "user {uid} cannot be assigned: not an active admin, editor or operator of this organization"
            )));
        }
    }
    let ex = owned_exception(&state, claims.org, job_id, row_index).await?;
    let (mut tx, saved) = lock_state(&state, claims.org, &ex, body.version).await?;
    sqlx::query(
        "UPDATE row_exception_states
         SET assignee_id = $3, assigned_by = $4, assigned_at = now(), version = version + 1, updated_at = now()
         WHERE job_id = $1 AND row_index = $2",
    )
    .bind(job_id)
    .bind(row_index)
    .bind(body.assignee_id)
    .bind(&claims.sub)
    .execute(&mut *tx)
    .await?;
    record_audit_with(
        &mut *tx,
        claims.org,
        &claims.sub,
        "job_row_exception",
        Some(format!("{job_id}:{row_index}")),
        "assign",
        Some(&json!({"assignee_id": saved.assignee_id, "version": saved.version})),
        Some(&json!({"assignee_id": body.assignee_id, "kind": ex.kind})),
    )
    .await?;
    tx.commit().await?;
    refreshed(&state, claims.org, job_id, row_index).await
}

async fn refreshed(
    state: &AppState,
    org: i64,
    job_id: i64,
    row_index: i64,
) -> ApiResult<Json<ExceptionRow>> {
    current_exception(state, org, job_id, row_index)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_default_to_open_and_validate() {
        let f = filters(&ListQuery::default(), "7").unwrap();
        assert_eq!(f.state.as_deref(), Some("open"));
        assert!(f.kind.is_none() && f.assignee_id.is_none() && !f.unassigned);
        let q = ListQuery {
            kind: Some("mismatched".into()),
            state: Some("all".into()),
            assignee: Some("me".into()),
            ..Default::default()
        };
        let f = filters(&q, "7").unwrap();
        assert_eq!(f.kind.as_deref(), Some("mismatched"));
        assert!(f.state.is_none());
        assert_eq!(f.assignee_id, Some(7));
        for bad in [
            ListQuery {
                kind: Some("broken".into()),
                ..Default::default()
            },
            ListQuery {
                state: Some("closed".into()),
                ..Default::default()
            },
            ListQuery {
                assignee: Some("bob".into()),
                ..Default::default()
            },
        ] {
            assert!(filters(&bad, "7").is_err());
        }
    }

    #[test]
    fn cursor_round_trips() {
        assert_eq!(parse_cursor(None).unwrap(), (None, None));
        assert_eq!(parse_cursor(Some("12:40")).unwrap(), (Some(12), Some(40)));
        assert!(parse_cursor(Some("12")).is_err());
        assert!(parse_cursor(Some("a:b")).is_err());
    }

    #[test]
    fn reasons_are_required_and_bounded() {
        assert!(reason_of("  ").is_err());
        assert_eq!(reason_of("  fixed upstream ").unwrap(), "fixed upstream");
        assert!(reason_of(&"x".repeat(MAX_REASON + 1)).is_err());
    }
}
