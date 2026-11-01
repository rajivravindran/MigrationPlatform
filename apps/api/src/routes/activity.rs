//! Activity (audit trail) read API (DEF-015).
//!
//! * `GET /activity` — the organization's trail, newest first, filtered and
//!   paged (admin).
//! * `GET /activity/export.csv` — the same filters as CSV, streamed (admin).
//! * `GET /activity/actors` — people who appear in the trail, for the "Who"
//!   filter (admin).
//! * `GET /activity/verify` — re-checks the tamper-evident hash chain
//!   (admin).
//! * `GET /jobs/{id}/activity`, `GET /rule-templates/{id}/activity`,
//!   `GET /releases/{id}/activity` — one object's trail, for anyone who can
//!   see the object.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, QueryBuilder};

use crate::activity::{describe, Change};
use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::security::audit;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/activity", get(list_activity))
        .route("/activity/export.csv", get(export_csv))
        .route("/activity/actors", get(list_actors))
        .route("/activity/verify", get(verify))
        // The job page's Activity tab reads `GET /jobs/:id/activity` from
        // `jobs_live` (audit rows, lifecycle and reconciliation events in
        // words); the audit trail's own job feed, with before/after
        // changes, lives beside it.
        .route("/jobs/:id/audit", get(job_activity))
        .route("/rule-templates/:id/activity", get(template_activity))
        .route("/releases/:id/activity", get(release_activity))
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ActivityQuery {
    /// A user id, or text matched against the actor's name and email.
    pub actor: Option<String>,
    /// One entity or a comma-separated list (`job,job_row`).
    pub entity: Option<String>,
    pub entity_id: Option<String>,
    /// One action or a comma-separated list.
    pub action: Option<String>,
    /// RFC 3339 time or `YYYY-MM-DD` (start of that day, UTC).
    pub from: Option<String>,
    /// RFC 3339 time or `YYYY-MM-DD` (the whole day is included).
    pub to: Option<String>,
    /// Free text over the summary, item, action and actor.
    pub q: Option<String>,
    /// Only the campaign itself and the jobs (and their records) in it.
    pub campaign_id: Option<i64>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

/// Which object's trail a request reads.
#[derive(Debug, Clone)]
enum Scope {
    All,
    Job(i64),
    Templates(Vec<String>),
    Release { id: String, digest: Option<String> },
}

fn parse_time(s: &str, end_of_day: bool) -> ApiResult<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| {
        ApiError::BadRequest(format!("{s:?} is not a date (YYYY-MM-DD) or RFC 3339 time"))
    })?;
    let d = if end_of_day {
        d.succ_opt().unwrap_or(d)
    } else {
        d
    };
    Ok(d.and_hms_opt(0, 0, 0).unwrap().and_utc())
}

fn list_param(v: &Option<String>) -> Vec<String> {
    v.as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Appends ` WHERE …` for the organization, scope and filters.
fn push_where(
    qb: &mut QueryBuilder<'_, Postgres>,
    org: i64,
    scope: &Scope,
    f: &ActivityQuery,
) -> ApiResult<()> {
    qb.push(" WHERE a.org_id = ").push_bind(org);
    match scope {
        Scope::All => {}
        Scope::Job(id) => {
            let id = id.to_string();
            qb.push(" AND ((a.entity = 'job' AND a.entity_id = ")
                .push_bind(id.clone())
                .push(") OR (a.entity IN ('job_row', 'job_row_exception') AND a.entity_id LIKE ")
                .push_bind(format!("{id}:%"))
                .push(") OR (a.entity = 'job' AND a.action = 'rerun' AND a.after_json->>'rerun_of' = ")
                .push_bind(id)
                .push("))");
        }
        Scope::Templates(ids) => {
            qb.push(" AND a.entity = 'rule_template' AND a.entity_id = ANY(")
                .push_bind(ids.clone())
                .push(")");
        }
        Scope::Release { id, digest } => {
            qb.push(" AND a.entity = 'release' AND (a.entity_id = ")
                .push_bind(id.clone());
            if let Some(d) = digest {
                qb.push(" OR a.entity_id = ").push_bind(d.clone());
            }
            qb.push(")");
        }
    }
    if let Some(actor) = f.actor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if actor.chars().all(|c| c.is_ascii_digit()) {
            qb.push(" AND a.actor = ").push_bind(actor.to_string());
        } else {
            let like = format!("%{}%", escape_like(actor));
            qb.push(" AND (a.actor_email ILIKE ")
                .push_bind(like.clone())
                .push(" OR a.actor_name ILIKE ")
                .push_bind(like)
                .push(")");
        }
    }
    let entities = list_param(&f.entity);
    if !entities.is_empty() {
        qb.push(" AND a.entity = ANY(")
            .push_bind(entities)
            .push(")");
    }
    if let Some(eid) = f
        .entity_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        qb.push(" AND a.entity_id = ").push_bind(eid.to_string());
    }
    let actions = list_param(&f.action);
    if !actions.is_empty() {
        qb.push(" AND a.action = ANY(").push_bind(actions).push(")");
    }
    if let Some(campaign) = f.campaign_id {
        qb.push(" AND ((a.entity = 'campaign' AND a.entity_id = ")
            .push_bind(campaign.to_string())
            .push(") OR (a.entity IN ('job', 'job_row', 'job_row_exception') AND split_part(a.entity_id, ':', 1) IN (SELECT id::text FROM jobs WHERE org_id = ")
            .push_bind(org)
            .push(" AND campaign_id = ")
            .push_bind(campaign)
            .push(")))");
    }
    if let Some(from) = f.from.as_deref().filter(|s| !s.trim().is_empty()) {
        qb.push(" AND a.ts >= ").push_bind(parse_time(from, false)?);
    }
    if let Some(to) = f.to.as_deref().filter(|s| !s.trim().is_empty()) {
        let inclusive_day = NaiveDate::parse_from_str(to.trim(), "%Y-%m-%d").is_ok();
        let t = parse_time(to, true)?;
        qb.push(if inclusive_day {
            " AND a.ts < "
        } else {
            " AND a.ts <= "
        })
        .push_bind(t);
    }
    if let Some(q) = f.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let q = q.trim_start_matches('#');
        let like = format!("%{}%", escape_like(q));
        qb.push(" AND (a.summary ILIKE ")
            .push_bind(like.clone())
            .push(" OR a.entity_id = ")
            .push_bind(q.to_string())
            .push(" OR a.action ILIKE ")
            .push_bind(like.clone())
            .push(" OR a.actor_email ILIKE ")
            .push_bind(like.clone())
            .push(" OR a.actor_name ILIKE ")
            .push_bind(like.clone())
            .push(" OR a.after_json::text ILIKE ")
            .push_bind(like)
            .push(")");
    }
    Ok(())
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

const COLS: &str = "a.id, a.ts, a.actor, a.actor_name, a.actor_email, a.actor_role, a.entity, a.entity_id,
                    a.action, a.before_json, a.after_json, a.summary, a.changes, a.ip, a.seq, a.hash";

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    ts: DateTime<Utc>,
    actor: String,
    actor_name: Option<String>,
    actor_email: Option<String>,
    actor_role: Option<String>,
    entity: String,
    entity_id: Option<String>,
    action: String,
    before_json: Option<Value>,
    after_json: Option<Value>,
    summary: Option<String>,
    changes: Option<Value>,
    ip: Option<String>,
    seq: i64,
    hash: String,
}

#[derive(Debug, Serialize)]
pub struct Actor {
    pub id: Option<i64>,
    pub name: String,
    pub email: Option<String>,
    pub role: Option<String>,
    /// `user`, `system` (the platform itself), `cli` (migration-admin) or
    /// `anonymous` (e.g. a failed sign-in).
    pub kind: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Item {
    pub id: i64,
    pub ts: DateTime<Utc>,
    pub actor: Actor,
    pub entity: String,
    pub entity_id: Option<String>,
    pub action: String,
    pub summary: String,
    pub changes: Vec<Change>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    pub seq: i64,
    pub hash: String,
}

impl Row {
    fn into_item(self) -> Item {
        let stored: Option<Vec<Change>> = self
            .changes
            .clone()
            .and_then(|c| serde_json::from_value(c).ok());
        let (summary, changes) = match (self.summary.clone(), stored) {
            (Some(s), Some(c)) => (s, c),
            (s, c) => {
                let d = describe(
                    &self.entity,
                    &self.action,
                    self.entity_id.as_deref(),
                    self.before_json.as_ref(),
                    self.after_json.as_ref(),
                );
                (s.unwrap_or(d.summary), c.unwrap_or(d.changes))
            }
        };
        let id = self.actor.parse::<i64>().ok();
        let kind = match (id, self.actor.as_str()) {
            (Some(_), _) => "user",
            (None, "system") => "system",
            (None, a) if a == "cli" || a.starts_with("cli:") => "cli",
            _ => "anonymous",
        };
        let name = self
            .actor_name
            .clone()
            .unwrap_or_else(|| self.actor.clone());
        Item {
            id: self.id,
            ts: self.ts,
            actor: Actor {
                id,
                name,
                email: self.actor_email,
                role: self.actor_role,
                kind,
            },
            entity: self.entity,
            entity_id: self.entity_id,
            action: self.action,
            summary,
            changes,
            ip: self.ip,
            seq: self.seq,
            hash: self.hash,
        }
    }
}

async fn page(db: &PgPool, org: i64, scope: Scope, f: &ActivityQuery) -> ApiResult<Value> {
    let page = f.page.unwrap_or(1).max(1);
    let page_size = f.page_size.unwrap_or(25).clamp(1, 200);

    let mut count = QueryBuilder::<Postgres>::new("SELECT count(*) FROM audit_log a");
    push_where(&mut count, org, &scope, f)?;
    let total: i64 = count.build_query_scalar().fetch_one(db).await?;

    let mut qb = QueryBuilder::<Postgres>::new(format!("SELECT {COLS} FROM audit_log a"));
    push_where(&mut qb, org, &scope, f)?;
    qb.push(" ORDER BY a.ts DESC, a.id DESC LIMIT ")
        .push_bind(page_size)
        .push(" OFFSET ")
        .push_bind((page - 1) * page_size);
    let rows: Vec<Row> = qb.build_query_as().fetch_all(db).await?;
    let items: Vec<Item> = rows.into_iter().map(Row::into_item).collect();
    Ok(json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
        "retention_days": audit::retention_days(),
    }))
}

async fn list_activity(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(f): Query<ActivityQuery>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    Ok(Json(page(&state.db, claims.org, Scope::All, &f).await?))
}

async fn job_activity(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Query(f): Query<ActivityQuery>,
) -> ApiResult<Json<Value>> {
    let exists: Option<i64> =
        sqlx::query_scalar("SELECT id FROM jobs WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(claims.org)
            .fetch_optional(&state.db)
            .await?;
    exists.ok_or(ApiError::NotFound)?;
    Ok(Json(page(&state.db, claims.org, Scope::Job(id), &f).await?))
}

async fn template_activity(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Query(f): Query<ActivityQuery>,
) -> ApiResult<Json<Value>> {
    // Every version of the template, so the feed is the template's history.
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT t.id FROM rule_templates t
          WHERE t.org_id = $2 AND t.template_key =
                (SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2)",
    )
    .bind(id)
    .bind(claims.org)
    .fetch_all(&state.db)
    .await?;
    if ids.is_empty() {
        // Deleted drafts keep their history under their own id.
        let audited: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM audit_log WHERE org_id = $1 AND entity = 'rule_template' AND entity_id = $2 LIMIT 1",
        )
        .bind(claims.org)
        .bind(id.to_string())
        .fetch_optional(&state.db)
        .await?;
        audited.ok_or(ApiError::NotFound)?;
    }
    let mut ids: Vec<String> = ids.into_iter().map(|i| i.to_string()).collect();
    if !ids.contains(&id.to_string()) {
        ids.push(id.to_string());
    }
    Ok(Json(
        page(&state.db, claims.org, Scope::Templates(ids), &f).await?,
    ))
}

async fn release_activity(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Query(f): Query<ActivityQuery>,
) -> ApiResult<Json<Value>> {
    let digest: Option<Option<String>> =
        sqlx::query_scalar("SELECT digest FROM releases WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(claims.org)
            .fetch_optional(&state.db)
            .await?;
    let digest = digest.ok_or(ApiError::NotFound)?;
    Ok(Json(
        page(
            &state.db,
            claims.org,
            Scope::Release {
                id: id.to_string(),
                digest,
            },
            &f,
        )
        .await?,
    ))
}

async fn list_actors(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    let rows: Vec<(String, Option<String>, Option<String>, i64)> = sqlx::query_as(
        "SELECT actor, max(actor_name), max(actor_email), count(*)
           FROM audit_log WHERE org_id = $1
          GROUP BY actor ORDER BY max(actor_name) NULLS LAST, actor LIMIT 500",
    )
    .bind(claims.org)
    .fetch_all(&state.db)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|(actor, name, email, n)| {
            json!({"actor": actor, "name": name.unwrap_or_else(|| actor.clone()), "email": email, "entries": n})
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

async fn verify(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<audit::ChainReport>> {
    require_role(&claims, &["admin"])?;
    Ok(Json(audit::verify_chain(&state.db, claims.org).await?))
}

fn changes_text(changes: &[Change]) -> String {
    changes
        .iter()
        .map(|c| {
            format!(
                "{}: {} -> {}",
                c.what,
                c.before.as_deref().unwrap_or("-"),
                c.after.as_deref().unwrap_or("-")
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

const CSV_CHUNK: i64 = 1000;

async fn export_csv(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(f): Query<ActivityQuery>,
) -> ApiResult<impl IntoResponse> {
    require_role(&claims, &["admin"])?;
    // Validate the filters before the response starts.
    push_where(
        &mut QueryBuilder::<Postgres>::new(""),
        claims.org,
        &Scope::All,
        &f,
    )?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    let db = state.db.clone();
    let org = claims.org;
    tokio::spawn(async move {
        let header = "id,time,actor,actor_email,actor_role,entity,entity_id,action,summary,changes,ip,seq,hash\n";
        if tx.send(Ok(header.as_bytes().to_vec())).await.is_err() {
            return;
        }
        let mut last_id: Option<i64> = None;
        loop {
            let mut qb = QueryBuilder::<Postgres>::new(format!("SELECT {COLS} FROM audit_log a"));
            if let Err(e) = push_where(&mut qb, org, &Scope::All, &f) {
                let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                return;
            }
            if let Some(id) = last_id {
                qb.push(" AND a.id < ").push_bind(id);
            }
            qb.push(" ORDER BY a.id DESC LIMIT ").push_bind(CSV_CHUNK);
            let rows: Vec<Row> = match qb.build_query_as().fetch_all(&db).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!(error = %e, "activity export failed");
                    let _ = tx.send(Err(std::io::Error::other("export failed"))).await;
                    return;
                }
            };
            let n = rows.len() as i64;
            let mut w = csv::WriterBuilder::new()
                .has_headers(false)
                .from_writer(Vec::new());
            for row in rows {
                last_id = Some(row.id);
                let item = row.into_item();
                let _ = w.write_record([
                    item.id.to_string(),
                    item.ts.to_rfc3339(),
                    item.actor.name,
                    item.actor.email.unwrap_or_default(),
                    item.actor.role.unwrap_or_default(),
                    item.entity,
                    item.entity_id.unwrap_or_default(),
                    item.action,
                    item.summary,
                    changes_text(&item.changes),
                    item.ip.unwrap_or_default(),
                    item.seq.to_string(),
                    item.hash,
                ]);
            }
            let bytes = w.into_inner().unwrap_or_default();
            if !bytes.is_empty() && tx.send(Ok(bytes)).await.is_err() {
                return;
            }
            if n < CSV_CHUNK {
                return;
            }
        }
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    let filename = format!("activity-{}.csv", Utc::now().format("%Y%m%d-%H%M%S"));
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                    .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?,
            ),
        ],
        Body::from_stream(stream),
    ))
}
