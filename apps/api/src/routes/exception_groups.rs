//! Exceptions grouped by cause, and bulk actions on a cause (WS2, DEF-010).
//!
//! A cause is the exception kind plus a normalized error: the HTTP status
//! and the destination's message with identifiers and numbers replaced (SQL
//! `exception_cause`, migration 0021). Fixing a cause once (a template fix
//! and a retry, or a reasoned resolution) replaces handling records one by
//! one.
//!
//! * `GET /exceptions/groups?scope=open|mine|resolved`
//! * `GET /exceptions?group=<key>&scope=&page=&page_size=` (paged records)
//! * `POST /exceptions/bulk`: retry, assign or resolve a group or a
//!   selection, with the single-row rules: optimistic versions for listed
//!   items, a reason for every resolution, and retries only of `failed`
//!   and `blocked` rows (a blocked row sent nothing; its retry checks its
//!   parent record again, ADR 0009). `unresolved` rows are never retried in
//!   bulk; whether their last call was applied needs an operator decision
//!   per row.
//!
//! Retries of one job share one workflow id, so one runs per job at a time.
//! A bulk retry covering every failed row of a job starts one
//! `RetryFailedRowsWorkflow`; any other selection is queued in
//! `row_retry_queue` and the drainer started by `spawn_retry_drainer` sends
//! each row through the same `RetryRowWorkflow` as the job page's "Retry
//! this row", one row per job at a time.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::routes::exceptions::{reason_of, ExceptionRow, ListQuery, BASE};
use crate::routes::jobs::{retry_workflow_id, start_never_reached_bridge};
use crate::security::audit::record_audit_with;
use crate::security::Claims;
use crate::state::AppState;
use crate::temporal::WorkflowAlreadyRunning;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/exceptions/groups", get(groups))
        .route("/exceptions/bulk", post(bulk))
}

/// Most records one bulk action applies to.
pub const MAX_BULK: usize = 50_000;
/// Row keys per audit record of a bulk action.
const AUDIT_CHUNK: usize = 5_000;
/// How often queued retries are sent.
const DRAIN_EVERY: Duration = Duration::from_secs(1);
/// Advisory lock held while one API replica drains the retry queue.
const DRAIN_LOCK_KEY: i64 = 0x4d50_5753_5254_5251; // "MPWSRTRQ"

/// Exceptions with the text their cause is derived from (`err`). Binds $1
/// org, $2 job (or NULL), $3 row (or NULL).
fn with_err() -> String {
    format!(
        "SELECT b.*, CASE WHEN b.kind IN ('failed', 'unresolved', 'blocked') THEN b.last_error
                     ELSE b.reconciliation_reason END AS err
         FROM ({BASE}) b"
    )
}

/// The scope filter on a `with_err()` row aliased `x`; `$me` is the
/// caller's user id.
fn scope_sql(scope: Option<&str>, me: &str) -> ApiResult<String> {
    Ok(match scope.unwrap_or("open") {
        "" | "open" => "x.state = 'open'".into(),
        "mine" => {
            let id: i64 = me.parse().map_err(|_| ApiError::Unauthorized)?;
            format!("x.state = 'open' AND x.assignee_id = {id}")
        }
        "resolved" => "x.state = 'resolved'".into(),
        "all" => "TRUE".into(),
        s => {
            return Err(ApiError::BadRequest(format!(
                "scope {s:?} is not open, mine, resolved or all"
            )))
        }
    })
}

fn http_status(cause: &str) -> Option<u16> {
    let head = cause.split(" · ").next()?;
    (head.len() == 3)
        .then(|| head.parse().ok())
        .flatten()
        .filter(|c| (100..600).contains(c))
}

/// Title, suggested fix and main action of a cause.
pub fn advise(kind: &str, cause: &str) -> (String, &'static str, &'static str) {
    let none = cause == "no error recorded";
    let prefixed = |p: &str| {
        if none {
            p.to_string()
        } else {
            format!("{p} · {cause}")
        }
    };
    match kind {
        "blocked" => (
            prefixed("Waiting for a parent record"),
            "These records were not sent: the parent record they reference by business key ($lookup) is absent, failed or unresolved in this campaign. Migrate or fix the parent, then Retry: each record looks its parent up again. Records whose parent is confirmed during the job are retried automatically at its end.",
            "retry",
        ),
        "unresolved" => (
            prefixed("Outcome unknown"),
            "The call may have reached the destination and its answer is unknown. Check the destination for each record; bulk retry skips these so nothing is sent twice.",
            "open_job",
        ),
        "mismatched" => (
            prefixed("Mismatch after reconciliation"),
            "The destination holds a different value than was sent (often edited there after the migration). Review and resolve with a reason, or correct and re-send from the job.",
            "resolve",
        ),
        "missing" => (
            prefixed("Missing in the destination"),
            "Reconciliation did not find these records in the destination. Check the destination, then resolve with a reason or run the records again.",
            "resolve",
        ),
        "unverifiable" => (
            prefixed("Could not verify"),
            "Reconciliation could not establish what the destination holds. Reconcile again with read-back, or resolve with a reason.",
            "resolve",
        ),
        _ => {
            let title = cause.to_string();
            let lower = cause.to_ascii_lowercase();
            let (fix, action) = match http_status(cause) {
                Some(429) => (
                    "The destination throttled these calls and the retries ran out. Retrying is safe: each record keeps its idempotency key.",
                    "retry",
                ),
                Some(s) if s >= 500 => (
                    "The destination failed or was unavailable. Once it is healthy, retry: each record keeps its idempotency key.",
                    "retry",
                ),
                Some(401) | Some(403) => (
                    "The destination refused the credentials. Fix the destination credentials, then retry these records.",
                    "open_template",
                ),
                Some(404) => (
                    "The destination path was not found. Check the template's URL and path parameters, publish, then retry.",
                    "open_template",
                ),
                Some(409) => (
                    "The destination reports the record already exists. Add a lookup of the existing record to the template, then retry; or resolve them as duplicates.",
                    "open_template",
                ),
                Some(_) => (
                    "The destination rejected the data. Fix the template's mapping or the source values, publish, then retry these records; or resolve them with a reason.",
                    "open_template",
                ),
                None if ["render", "missing field", "$from", "python", "mapping", "template"]
                    .iter()
                    .any(|w| lower.contains(w)) =>
                {
                    (
                        "The request could not be built from these records. Fix the template's mapping or Python step, publish, then retry.",
                        "open_template",
                    )
                }
                None if ["timeout", "timed out", "connection", "unreachable", "reset"]
                    .iter()
                    .any(|w| lower.contains(w)) =>
                {
                    (
                        "The destination did not answer. Once it is reachable, retry: each record keeps its idempotency key.",
                        "retry",
                    )
                }
                None => (
                    "Open a record to read the destination's response, fix the cause, then retry these records.",
                    "retry",
                ),
            };
            (title, fix, action)
        }
    }
}

#[derive(Deserialize, Default)]
pub struct GroupsQuery {
    pub scope: Option<String>,
    pub job_id: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct GroupRow {
    kind: String,
    cause: String,
    key: String,
    n: i64,
    job_ids: Vec<i64>,
    job_count: i64,
    latest: chrono::DateTime<chrono::Utc>,
}

async fn groups(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<GroupsQuery>,
) -> ApiResult<Json<Value>> {
    let scope = scope_sql(q.scope.as_deref(), &claims.sub)?;
    let rows: Vec<GroupRow> = sqlx::query_as(&format!(
        "SELECT kind, cause, left(md5(kind || '|' || cause), 16) AS key, count(*) AS n,
                (array_agg(DISTINCT job_id ORDER BY job_id DESC))[1:10] AS job_ids,
                count(DISTINCT job_id) AS job_count, max(updated_at) AS latest
         FROM (SELECT x.kind, x.job_id, x.updated_at, exception_cause(x.err) AS cause
               FROM ({}) x WHERE {scope}) g
         GROUP BY kind, cause
         ORDER BY n DESC, latest DESC
         LIMIT 500",
        with_err()
    ))
    .bind(claims.org)
    .bind(q.job_id)
    .bind(None::<i64>)
    .fetch_all(&state.db)
    .await?;

    // Scope totals for the chips.
    let me: i64 = claims.sub.parse().unwrap_or(-1);
    let (open, mine, resolved): (i64, i64, i64) = sqlx::query_as(&format!(
        "SELECT count(*) FILTER (WHERE x.state = 'open'),
                count(*) FILTER (WHERE x.state = 'open' AND x.assignee_id = $4),
                count(*) FILTER (WHERE x.state = 'resolved')
         FROM ({BASE}) x"
    ))
    .bind(claims.org)
    .bind(q.job_id)
    .bind(None::<i64>)
    .bind(me)
    .fetch_one(&state.db)
    .await?;

    let mut ids: Vec<i64> = rows.iter().flat_map(|r| r.job_ids.clone()).collect();
    ids.sort_unstable();
    ids.dedup();
    let jobs: Vec<(i64, Option<String>, i64)> = sqlx::query_as(
        "SELECT j.id, t.name, j.rule_template_id FROM jobs j
         LEFT JOIN rule_templates t ON t.id = j.rule_template_id
         WHERE j.org_id = $1 AND j.id = ANY($2)",
    )
    .bind(claims.org)
    .bind(&ids)
    .fetch_all(&state.db)
    .await?;
    let names: HashMap<i64, (Option<String>, i64)> =
        jobs.into_iter().map(|(id, n, t)| (id, (n, t))).collect();

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let (title, fix, action) = advise(&r.kind, &r.cause);
            let jobs: Vec<Value> = r
                .job_ids
                .iter()
                .map(|id| {
                    let (name, tpl) = names.get(id).cloned().unwrap_or((None, 0));
                    json!({"id": id, "name": name, "template_id": tpl})
                })
                .collect();
            json!({
                "key": r.key,
                "kind": r.kind,
                "cause": r.cause,
                "title": title,
                "http_status": http_status(&r.cause),
                "count": r.n,
                "job_count": r.job_count,
                "jobs": jobs,
                "latest_at": r.latest,
                "suggested_fix": fix,
                "primary_action": action,
                "retryable": r.kind == "failed" || r.kind == "blocked",
            })
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "counts": {"open": open, "mine": mine, "resolved": resolved},
    })))
}

/// `GET /exceptions?group=…&page=…`: one page of a group (or of all
/// exceptions in the scope), newest job first.
pub(crate) async fn list_page(
    state: &AppState,
    claims: &Claims,
    q: &ListQuery,
) -> ApiResult<Json<Value>> {
    let scope = scope_sql(q.scope.as_deref(), &claims.sub)?;
    let size = q.page_size.or(q.limit).unwrap_or(25).clamp(1, 200);
    let page = q.page.unwrap_or(1).max(1);
    let filter = format!(
        "FROM ({}) x WHERE {scope}
           AND ($4::text IS NULL OR exception_group_key(x.kind, x.err) = $4)",
        with_err()
    );
    let total: i64 = sqlx::query_scalar(&format!("SELECT count(*) {filter}"))
        .bind(claims.org)
        .bind(q.job_id)
        .bind(None::<i64>)
        .bind(&q.group)
        .fetch_one(&state.db)
        .await?;
    let items: Vec<ExceptionRow> = sqlx::query_as(&format!(
        "SELECT x.job_id, x.row_index, x.kind, x.row_status, x.attempts, x.last_error, x.row_json,
                x.updated_at, x.reconciliation_revision, x.verdict, x.basis, x.reconciliation_reason,
                x.destination_id, x.job_status, x.rule_template_id, x.rule_template_version,
                x.template_name, x.state, x.assignee_id, x.assignee_email, x.resolution_reason,
                x.resolved_by, x.resolved_by_email, x.resolved_at, x.version
         {filter}
         ORDER BY x.job_id DESC, x.row_index ASC
         LIMIT $5 OFFSET $6"
    ))
    .bind(claims.org)
    .bind(q.job_id)
    .bind(None::<i64>)
    .bind(&q.group)
    .bind(size)
    .bind((page - 1) * size)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": size,
        "group": q.group,
    })))
}

// ---------------------------------------------------------------------------
// Bulk actions
// ---------------------------------------------------------------------------

#[derive(Deserialize, Clone)]
pub struct BulkItem {
    pub job_id: i64,
    pub row_index: i64,
    /// The exception's `version` the operator saw; a different current
    /// version skips the item as a conflict.
    pub version: Option<i32>,
}

#[derive(Deserialize)]
pub struct BulkBody {
    /// A group key from `GET /exceptions/groups` (all its records in
    /// `scope`), or…
    pub group: Option<String>,
    /// …the selected records.
    pub items: Option<Vec<BulkItem>>,
    /// Scope of a group: `open` (default), `mine`, `resolved`, `all`.
    pub scope: Option<String>,
    /// `retry`, `assign` or `resolve`.
    pub action: String,
    /// For `assign`: a user of the organization, or null to unassign.
    pub assignee_id: Option<i64>,
    /// For `resolve`: required, recorded with each resolution.
    pub reason: Option<String>,
}

#[derive(Default)]
struct Outcome {
    applied: Vec<(i64, i64)>,
    skipped: Vec<Value>,
    conflicts: Vec<Value>,
}

impl Outcome {
    fn skip(&mut self, e: (i64, i64), reason: impl Into<String>) {
        self.skipped
            .push(json!({"job_id": e.0, "row_index": e.1, "reason": reason.into()}));
    }
}

async fn load_targets(
    state: &AppState,
    claims: &Claims,
    body: &BulkBody,
) -> ApiResult<(
    Vec<ExceptionRow>,
    HashMap<(i64, i64), Option<i32>>,
    Vec<(i64, i64)>,
)> {
    let cols = "x.job_id, x.row_index, x.kind, x.row_status, x.attempts, x.last_error, x.row_json,
                x.updated_at, x.reconciliation_revision, x.verdict, x.basis, x.reconciliation_reason,
                x.destination_id, x.job_status, x.rule_template_id, x.rule_template_version,
                x.template_name, x.state, x.assignee_id, x.assignee_email, x.resolution_reason,
                x.resolved_by, x.resolved_by_email, x.resolved_at, x.version";
    match (&body.group, &body.items) {
        (Some(group), None) => {
            let scope = scope_sql(body.scope.as_deref(), &claims.sub)?;
            let rows: Vec<ExceptionRow> = sqlx::query_as(&format!(
                "SELECT {cols} FROM ({}) x
                 WHERE {scope} AND exception_group_key(x.kind, x.err) = $4
                 ORDER BY x.job_id, x.row_index LIMIT $5",
                with_err()
            ))
            .bind(claims.org)
            .bind(None::<i64>)
            .bind(None::<i64>)
            .bind(group)
            .bind((MAX_BULK + 1) as i64)
            .fetch_all(&state.db)
            .await?;
            if rows.len() > MAX_BULK {
                return Err(ApiError::BadRequest(format!(
                    "this group has more than {MAX_BULK} records; act on one job at a time"
                )));
            }
            Ok((rows, HashMap::new(), Vec::new()))
        }
        (None, Some(items)) => {
            if items.is_empty() {
                return Err(ApiError::BadRequest("items is empty".into()));
            }
            if items.len() > MAX_BULK {
                return Err(ApiError::BadRequest(format!(
                    "at most {MAX_BULK} items per request"
                )));
            }
            let jobs: Vec<i64> = items.iter().map(|i| i.job_id).collect();
            let rows_idx: Vec<i64> = items.iter().map(|i| i.row_index).collect();
            let rows: Vec<ExceptionRow> = sqlx::query_as(&format!(
                "SELECT {cols} FROM ({}) x
                 JOIN unnest($4::bigint[], $5::bigint[]) AS sel(job_id, row_index)
                   ON sel.job_id = x.job_id AND sel.row_index = x.row_index
                 ORDER BY x.job_id, x.row_index",
                with_err()
            ))
            .bind(claims.org)
            .bind(None::<i64>)
            .bind(None::<i64>)
            .bind(&jobs)
            .bind(&rows_idx)
            .fetch_all(&state.db)
            .await?;
            let versions: HashMap<(i64, i64), Option<i32>> = items
                .iter()
                .map(|i| ((i.job_id, i.row_index), i.version))
                .collect();
            let found: std::collections::HashSet<(i64, i64)> =
                rows.iter().map(|r| (r.job_id, r.row_index)).collect();
            let missing: Vec<(i64, i64)> = items
                .iter()
                .map(|i| (i.job_id, i.row_index))
                .filter(|k| !found.contains(k))
                .collect();
            Ok((rows, versions, missing))
        }
        _ => Err(ApiError::BadRequest(
            "give either group or items, not both".into(),
        )),
    }
}

/// Audit records of a bulk action: one per job, listing its rows (in chunks
/// of AUDIT_CHUNK) so each row's history is traceable from its job.
async fn audit_bulk(
    conn: &mut sqlx::PgConnection,
    claims: &Claims,
    action: &str,
    request_id: &str,
    group: (Option<&str>, Option<&str>),
    by_job: &BTreeMap<i64, Vec<i64>>,
    extra: &Value,
) -> ApiResult<()> {
    for (job, rows) in by_job {
        for chunk in rows.chunks(AUDIT_CHUNK) {
            let mut after = json!({
                "request_id": request_id,
                "group": group.0,
                "group_title": group.1,
                "rows": chunk,
            });
            if let (Some(a), Some(e)) = (after.as_object_mut(), extra.as_object()) {
                a.extend(e.clone());
            }
            record_audit_with(
                &mut *conn,
                claims.org,
                &claims.sub,
                "job",
                Some(job.to_string()),
                &format!("exceptions_bulk_{action}"),
                None,
                Some(&after),
            )
            .await?;
        }
    }
    Ok(())
}

fn by_job(keys: &[(i64, i64)]) -> BTreeMap<i64, Vec<i64>> {
    let mut m: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for (j, r) in keys {
        m.entry(*j).or_default().push(*r);
    }
    m
}

async fn bulk(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(body): Json<BulkBody>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor", "operator"])?;
    let action = body.action.as_str();
    if !matches!(action, "retry" | "assign" | "resolve") {
        return Err(ApiError::BadRequest(format!(
            "action {action:?} is not retry, assign or resolve"
        )));
    }
    if action == "retry" {
        crate::security::license::require_licensed()?;
    }
    let reason = match action {
        "resolve" => Some(reason_of(body.reason.as_deref().unwrap_or(""))?),
        _ => None,
    };
    if action == "assign" {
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
    }

    let (targets, versions, missing) = load_targets(&state, &claims, &body).await?;
    let group_title = body.group.as_ref().and_then(|_| {
        targets.first().map(|t| {
            let err = if matches!(t.kind.as_str(), "failed" | "unresolved" | "blocked") {
                t.last_error.clone()
            } else {
                t.reconciliation_reason.clone()
            };
            (t.kind.clone(), err)
        })
    });
    let group_title: Option<String> = match group_title {
        Some((kind, err)) => {
            let cause: String = sqlx::query_scalar("SELECT exception_cause($1)")
                .bind(err)
                .fetch_one(&state.db)
                .await?;
            Some(advise(&kind, &cause).0)
        }
        None => None,
    };
    let request_id = uuid::Uuid::new_v4();
    let mut out = Outcome::default();
    for k in &missing {
        out.skip(
            *k,
            "no exception: the row is not failed, unresolved or blocked and has no discrepancy",
        );
    }

    let started_jobs = match action {
        "retry" => {
            retry(
                &state,
                &claims,
                &targets,
                &versions,
                request_id,
                &body,
                group_title.as_deref(),
                &mut out,
            )
            .await?
        }
        _ => {
            mark(
                &state,
                &claims,
                &targets,
                &versions,
                action,
                reason.as_deref(),
                body.assignee_id,
                request_id,
                (body.group.as_deref(), group_title.as_deref()),
                &mut out,
            )
            .await?;
            Vec::new()
        }
    };

    let skipped_total = out.skipped.len();
    out.skipped.truncate(200);
    Ok(Json(json!({
        "request_id": request_id,
        "action": action,
        "requested": targets.len() + missing.len(),
        "applied": out.applied.len(),
        "started_jobs": started_jobs,
        "queued": if action == "retry" { out.applied.len() as i64 - started_jobs.iter().map(|s| s["rows"].as_i64().unwrap_or(0)).sum::<i64>() } else { 0 },
        "skipped_total": skipped_total,
        "skipped": out.skipped,
        "conflicts": out.conflicts,
    })))
}

/// Assign or resolve, set-based and in one transaction, with the per-row
/// rules of `exceptions::assign` / `exceptions::resolve`.
#[allow(clippy::too_many_arguments)]
async fn mark(
    state: &AppState,
    claims: &Claims,
    targets: &[ExceptionRow],
    versions: &HashMap<(i64, i64), Option<i32>>,
    action: &str,
    reason: Option<&str>,
    assignee: Option<i64>,
    request_id: uuid::Uuid,
    group: (Option<&str>, Option<&str>),
    out: &mut Outcome,
) -> ApiResult<()> {
    let mut tx = state.db.begin().await?;
    let jobs: Vec<i64> = targets.iter().map(|t| t.job_id).collect();
    let rows: Vec<i64> = targets.iter().map(|t| t.row_index).collect();
    let kinds: Vec<String> = targets.iter().map(|t| t.kind.clone()).collect();
    let attempts: Vec<i32> = targets.iter().map(|t| t.attempts).collect();
    sqlx::query(
        "INSERT INTO row_exception_states (job_id, row_index, org_id, kind, row_attempts)
         SELECT j, r, $3, k, a FROM unnest($1::bigint[], $2::bigint[], $4::text[], $5::int[]) AS u(j, r, k, a)
         ON CONFLICT (job_id, row_index) DO NOTHING",
    )
    .bind(&jobs)
    .bind(&rows)
    .bind(claims.org)
    .bind(&kinds)
    .bind(&attempts)
    .execute(&mut *tx)
    .await?;
    let current: Vec<(i64, i64, i32)> = sqlx::query_as(
        "SELECT s.job_id, s.row_index, s.version FROM row_exception_states s
         JOIN unnest($1::bigint[], $2::bigint[]) AS u(j, r) ON s.job_id = u.j AND s.row_index = u.r
         ORDER BY s.job_id, s.row_index
         FOR UPDATE OF s",
    )
    .bind(&jobs)
    .bind(&rows)
    .fetch_all(&mut *tx)
    .await?;
    let now_version: HashMap<(i64, i64), i32> =
        current.into_iter().map(|(j, r, v)| ((j, r), v)).collect();

    let mut keep: Vec<&ExceptionRow> = Vec::new();
    for t in targets {
        let k = (t.job_id, t.row_index);
        let saved = now_version.get(&k).copied().unwrap_or(0);
        if let Some(Some(v)) = versions.get(&k) {
            if *v != saved {
                out.conflicts.push(json!({
                    "job_id": k.0, "row_index": k.1, "version": v, "current_version": saved,
                    "reason": "changed by someone else; reload and try again",
                }));
                continue;
            }
        }
        if action == "resolve" && t.state == "resolved" {
            out.skip(k, "already resolved");
            continue;
        }
        keep.push(t);
    }
    let kj: Vec<i64> = keep.iter().map(|t| t.job_id).collect();
    let kr: Vec<i64> = keep.iter().map(|t| t.row_index).collect();
    let kk: Vec<String> = keep.iter().map(|t| t.kind.clone()).collect();
    let ka: Vec<i32> = keep.iter().map(|t| t.attempts).collect();
    if action == "resolve" {
        sqlx::query(
            "UPDATE row_exception_states s
             SET state = 'resolved', kind = u.k, row_attempts = u.a, resolution_reason = $5,
                 resolved_by = $6, resolved_at = now(), version = s.version + 1, updated_at = now()
             FROM unnest($1::bigint[], $2::bigint[], $3::text[], $4::int[]) AS u(j, r, k, a)
             WHERE s.job_id = u.j AND s.row_index = u.r",
        )
        .bind(&kj)
        .bind(&kr)
        .bind(&kk)
        .bind(&ka)
        .bind(reason)
        .bind(&claims.sub)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "UPDATE row_exception_states s
             SET assignee_id = $3, assigned_by = $4, assigned_at = now(),
                 version = s.version + 1, updated_at = now()
             FROM unnest($1::bigint[], $2::bigint[]) AS u(j, r)
             WHERE s.job_id = u.j AND s.row_index = u.r",
        )
        .bind(&kj)
        .bind(&kr)
        .bind(assignee)
        .bind(&claims.sub)
        .execute(&mut *tx)
        .await?;
    }
    let keys: Vec<(i64, i64)> = keep.iter().map(|t| (t.job_id, t.row_index)).collect();
    let extra = match action {
        "resolve" => json!({"reason": reason}),
        _ => json!({"assignee_id": assignee}),
    };
    audit_bulk(
        &mut *tx,
        claims,
        action,
        &request_id.to_string(),
        group,
        &by_job(&keys),
        &extra,
    )
    .await?;
    tx.commit().await?;
    out.applied = keys;
    Ok(())
}

/// Starts or queues retries of the `failed` rows among `targets`.
#[allow(clippy::too_many_arguments)]
async fn retry(
    state: &AppState,
    claims: &Claims,
    targets: &[ExceptionRow],
    versions: &HashMap<(i64, i64), Option<i32>>,
    request_id: uuid::Uuid,
    body: &BulkBody,
    group_title: Option<&str>,
    out: &mut Outcome,
) -> ApiResult<Vec<Value>> {
    let mut per_job: BTreeMap<i64, Vec<&ExceptionRow>> = BTreeMap::new();
    for t in targets {
        let k = (t.job_id, t.row_index);
        if let Some(Some(v)) = versions.get(&k) {
            if *v != t.version {
                out.conflicts.push(json!({
                    "job_id": k.0, "row_index": k.1, "version": v, "current_version": t.version,
                    "reason": "changed by someone else; reload and try again",
                }));
                continue;
            }
        }
        match t.kind.as_str() {
            "failed" | "blocked" => per_job.entry(t.job_id).or_default().push(t),
            "unresolved" => out.skip(
                k,
                "unresolved: the destination may already have applied it; check it and retry the row from the job",
            ),
            _ => out.skip(k, "a reconciliation discrepancy, not a failed delivery"),
        }
    }

    let mut started = Vec::new();
    let mut queued: Vec<(i64, i64, i32)> = Vec::new();
    for (job_id, rows) in &per_job {
        let job: Option<(Option<String>, String, i64, i32, i64)> = sqlx::query_as(
            "SELECT temporal_workflow_id, status::text, rule_template_id, rule_template_version,
                    (SELECT count(*) FROM job_rows WHERE job_id = $1
                       AND status IN ('failed'::row_status, 'blocked'::row_status))
             FROM jobs WHERE id = $1 AND org_id = $2",
        )
        .bind(job_id)
        .bind(claims.org)
        .fetch_optional(&state.db)
        .await?;
        let Some((Some(workflow_id), status, tpl, tpl_version, failed_total)) = job else {
            rows.iter()
                .for_each(|t| out.skip((t.job_id, t.row_index), "job has no workflow"));
            continue;
        };
        if matches!(status.as_str(), "pending" | "running" | "paused") {
            rows.iter().for_each(|t| {
                out.skip(
                    (t.job_id, t.row_index),
                    format!("job {job_id} is {status}; retry rows after it finishes"),
                )
            });
            continue;
        }
        let keys: Vec<(i64, i64)> = rows.iter().map(|t| (t.job_id, t.row_index)).collect();
        if rows.len() as i64 == failed_total {
            let start = state
                .temporal
                .start_workflow(
                    &retry_workflow_id(&workflow_id),
                    "RetryFailedRowsWorkflow",
                    &json!({
                        "orgId": claims.org,
                        "jobId": job_id,
                        "ruleTemplateId": tpl,
                        "ruleTemplateVersion": tpl_version,
                        "fromStart": false,
                    }),
                )
                .await;
            match start {
                Ok(_) => {
                    started
                        .push(json!({"job_id": job_id, "rows": rows.len(), "mode": "all_failed"}));
                    let mut conn = state.db.acquire().await?;
                    audit_bulk(
                        &mut conn,
                        claims,
                        "retry",
                        &request_id.to_string(),
                        (body.group.as_deref(), group_title),
                        &by_job(&keys),
                        &json!({"mode": "all_failed"}),
                    )
                    .await?;
                    out.applied.extend(keys);
                    continue;
                }
                Err(e) if e.downcast_ref::<WorkflowAlreadyRunning>().is_some() => {
                    // A retry of this job is running: queue the rows.
                }
                Err(e) => return Err(ApiError::External(format!("temporal: {e}"))),
            }
        }
        queued.extend(rows.iter().map(|t| (t.job_id, t.row_index, t.attempts)));
    }

    if !queued.is_empty() {
        let mut tx = state.db.begin().await?;
        let qj: Vec<i64> = queued.iter().map(|q| q.0).collect();
        let qr: Vec<i64> = queued.iter().map(|q| q.1).collect();
        let qa: Vec<i32> = queued.iter().map(|q| q.2).collect();
        sqlx::query(
            "INSERT INTO row_retry_queue (job_id, row_index, org_id, request_id, requested_by, row_attempts)
             SELECT j, r, $4, $5, $6, a FROM unnest($1::bigint[], $2::bigint[], $3::int[]) AS u(j, r, a)
             ON CONFLICT (job_id, row_index) DO UPDATE SET
               status = 'queued', reason = NULL, request_id = EXCLUDED.request_id,
               requested_by = EXCLUDED.requested_by, row_attempts = EXCLUDED.row_attempts,
               queued_at = now(), updated_at = now()",
        )
        .bind(&qj)
        .bind(&qr)
        .bind(&qa)
        .bind(claims.org)
        .bind(request_id)
        .bind(&claims.sub)
        .execute(&mut *tx)
        .await?;
        let keys: Vec<(i64, i64)> = queued.iter().map(|q| (q.0, q.1)).collect();
        audit_bulk(
            &mut *tx,
            claims,
            "retry",
            &request_id.to_string(),
            (body.group.as_deref(), group_title),
            &by_job(&keys),
            &json!({"mode": "queued"}),
        )
        .await?;
        tx.commit().await?;
        out.applied.extend(keys);
    }
    Ok(started)
}

// ---------------------------------------------------------------------------
// Retry queue drainer
// ---------------------------------------------------------------------------

/// Sends queued bulk retries, one row per job at a time.
pub fn spawn_retry_drainer(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(DRAIN_EVERY);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(e) = drain_tick(&state).await {
                tracing::warn!(error = %e, "retry queue drain failed");
            }
        }
    });
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DrainStats {
    pub started: usize,
    pub skipped: u64,
    pub waiting: usize,
    pub failed: usize,
    pub locked_out: bool,
}

type QueueHead = (
    i64,
    i64,
    i64,
    String,
    uuid::Uuid,
    Option<String>,
    String,
    i64,
    i32,
);

/// One pass over the queue: rows whose record changed since they were
/// queued are skipped; each finished job's lowest queued row is started.
pub async fn drain_tick(state: &AppState) -> ApiResult<DrainStats> {
    let mut stats = DrainStats::default();
    let mut tx = state.db.begin().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(DRAIN_LOCK_KEY)
        .fetch_one(&mut *tx)
        .await?;
    if !locked {
        stats.locked_out = true;
        return Ok(stats);
    }
    stats.skipped = sqlx::query(
        "UPDATE row_retry_queue q
         SET status = 'skipped', updated_at = now(),
             reason = CASE WHEN r.row_index IS NULL THEN 'the row no longer exists'
                           ELSE 'the row changed after it was queued (now ' || r.status::text || ')' END
         FROM row_retry_queue q2
         LEFT JOIN job_rows r ON r.job_id = q2.job_id AND r.row_index = q2.row_index
         WHERE q.job_id = q2.job_id AND q.row_index = q2.row_index AND q.status = 'queued'
           AND (r.row_index IS NULL OR r.status NOT IN ('failed'::row_status, 'blocked'::row_status)
                OR r.attempts <> q.row_attempts)",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let heads: Vec<QueueHead> = sqlx::query_as(
        "SELECT DISTINCT ON (q.job_id) q.job_id, q.row_index, q.org_id, q.requested_by, q.request_id,
                j.temporal_workflow_id, j.status::text, j.rule_template_id, j.rule_template_version
         FROM row_retry_queue q JOIN jobs j ON j.id = q.job_id
         WHERE q.status = 'queued'
         ORDER BY q.job_id, q.row_index
         LIMIT 200",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (job_id, row_index, org, by, request_id, workflow_id, status, tpl, tpl_version) in heads {
        if matches!(status.as_str(), "pending" | "running" | "paused") {
            stats.waiting += 1;
            continue;
        }
        let Some(workflow_id) = workflow_id else {
            set_status(
                &mut tx,
                job_id,
                row_index,
                "failed",
                Some("job has no workflow"),
            )
            .await?;
            stats.failed += 1;
            continue;
        };
        let start = state
            .temporal
            .start_workflow(
                &retry_workflow_id(&workflow_id),
                "RetryRowWorkflow",
                &json!({
                    "orgId": org,
                    "jobId": job_id,
                    "ruleTemplateId": tpl,
                    "ruleTemplateVersion": tpl_version,
                    "sourceRef": {},
                    "retryRow": {
                        "jobId": job_id,
                        "rowIndex": row_index,
                        "fromStart": false,
                        "confirmNotApplied": false,
                    },
                }),
            )
            .await;
        match start {
            Ok(_) => {
                set_status(&mut tx, job_id, row_index, "started", None).await?;
                record_audit_with(
                    &mut *tx,
                    org,
                    &by,
                    "job_row",
                    Some(format!("{job_id}:{row_index}")),
                    "retry",
                    Some(&json!({"status": "failed"})),
                    Some(&json!({"from_start": false, "confirm_not_applied": false, "bulk_request_id": request_id})),
                )
                .await?;
                stats.started += 1;
            }
            Err(e) if e.downcast_ref::<WorkflowAlreadyRunning>().is_some() => stats.waiting += 1,
            Err(e) if start_never_reached_bridge(&e) => stats.waiting += 1,
            Err(e) => {
                set_status(&mut tx, job_id, row_index, "failed", Some(&e.to_string())).await?;
                stats.failed += 1;
            }
        }
    }
    tx.commit().await?;
    Ok(stats)
}

async fn set_status(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    job_id: i64,
    row_index: i64,
    status: &str,
    reason: Option<&str>,
) -> ApiResult<()> {
    sqlx::query(
        "UPDATE row_retry_queue SET status = $3, reason = $4, updated_at = now()
         WHERE job_id = $1 AND row_index = $2",
    )
    .bind(job_id)
    .bind(row_index)
    .bind(status)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advice_follows_kind_and_status() {
        let (t, _, a) = advise("failed", "429 · too many requests");
        assert_eq!((t.as_str(), a), ("429 · too many requests", "retry"));
        assert_eq!(
            advise("failed", "422 · email <email> already registered").2,
            "open_template"
        );
        assert_eq!(advise("failed", "503").2, "retry");
        assert_eq!(
            advise("failed", "render: missing field email").2,
            "open_template"
        );
        let (t, _, a) = advise("unresolved", "no error recorded");
        assert_eq!((t.as_str(), a), ("Outcome unknown", "open_job"));
        assert_eq!(
            advise("mismatched", "phone differs").0,
            "Mismatch after reconciliation · phone differs"
        );
        assert_eq!(http_status("422 · x"), Some(422));
        assert_eq!(http_status("abc · x"), None);
    }

    #[test]
    fn scopes() {
        assert_eq!(scope_sql(None, "7").unwrap(), "x.state = 'open'");
        assert!(scope_sql(Some("mine"), "7")
            .unwrap()
            .contains("assignee_id = 7"));
        assert!(scope_sql(Some("mine"), "x").is_err());
        assert!(scope_sql(Some("nope"), "7").is_err());
    }
}
