//! Python library (DEF-006): plug-and-play transformation functions shared
//! by an organization's templates.
//!
//! `POST /python-modules` takes the text of a `.py` file and stores it as a
//! new immutable version of the named module, after checking syntax, the
//! sandbox restrictions and the import allowlist. Each public function
//! `def f(value, row, **settings)` becomes a step a designer can add to a
//! field pipeline; parameters after `value` and `row` become its settings.
//! Templates pin a version (`{"lib": {"module", "version", "function"}}`)
//! and the transform worker loads that version's source when a job runs.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::python_library::{self, Function, Inspection};
use crate::security::audit::record_audit;
use crate::state::AppState;

const INSPECT_TIMEOUT_SECS: u64 = 60;
const MAX_PAGE: i64 = 200;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/python-modules", get(list_modules).post(upload_module))
        .route("/python-modules/:name", get(get_module))
        .route("/python-modules/:name/versions/:version", get(get_version))
}

#[derive(Deserialize)]
pub struct UploadRequest {
    pub name: String,
    pub source: String,
    /// Optional explicit version (`3`, `1.2`, `1.2.0`); default is the next one.
    pub version: Option<String>,
    pub filename: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct VersionRow {
    pub version: String,
    pub sha256: String,
    pub functions: Value,
    pub imports: Value,
    pub filename: Option<String>,
    pub created_at: DateTime<Utc>,
    pub created_by: Option<i64>,
    pub created_by_email: Option<String>,
    pub release_id: Option<i64>,
}

/// Which templates use a module (latest and published versions only).
#[derive(Debug, Serialize)]
pub struct UsedBy {
    pub template_id: i64,
    pub template_key: String,
    pub template_name: String,
    pub template_version: i32,
    pub published: bool,
    pub module_versions: Vec<String>,
    pub functions: Vec<String>,
}

/// Validate source: the transform worker's inspection when the bridge is
/// configured and answers, otherwise the API's own checks. Returns the
/// inspection and any warning about which checker ran.
pub async fn inspect_source(state: &AppState, source: &str) -> (Inspection, Option<String>) {
    let local = python_library::inspect(source);
    if state.temporal.is_stub() {
        return (local, None);
    }
    let workflow_id = format!("pymod-inspect-{}", uuid::Uuid::new_v4());
    match state
        .temporal
        .execute_workflow(
            &workflow_id,
            "InspectPythonModuleWorkflow",
            &json!({"source": source}),
            INSPECT_TIMEOUT_SECS,
        )
        .await
    {
        Ok(Some(v)) => match serde_json::from_value::<Inspection>(v) {
            Ok(worker) => (worker, None),
            Err(e) => {
                tracing::warn!(error = %e, "unexpected inspection result from the transform worker");
                (local, Some(unchecked_warning()))
            }
        },
        Ok(None) => (local, None),
        Err(e) => {
            tracing::warn!(error = %e, "python module inspection by the transform worker failed");
            (local, Some(unchecked_warning()))
        }
    }
}

fn unchecked_warning() -> String {
    "The transform worker could not be reached, so the module was checked by the API only; \
     run a preview to confirm it before publishing a template that uses it."
        .to_string()
}

fn sha256_hex(source: &str) -> String {
    hex::encode(Sha256::digest(source.as_bytes()))
}

async fn upload_module(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<UploadRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_role(&claims, &["admin", "editor"])?;
    let created_by: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    if !python_library::valid_name(&req.name) {
        return Err(ApiError::BadRequest(
            "module name must start with a letter and use only letters, digits and _ (max 64)"
                .into(),
        ));
    }
    if let Some(v) = &req.version {
        if !python_library::valid_version(v) {
            return Err(ApiError::BadRequest(
                "version must look like 3, 1.2 or 1.2.0".into(),
            ));
        }
    }
    if req.source.trim().is_empty() {
        return Err(ApiError::BadRequest("source is empty".into()));
    }
    let (inspection, warning) = inspect_source(&state, &req.source).await;
    if !inspection.ok {
        return Err(ApiError::ValidationDetails(
            format!(
                "module {} cannot be used: {}",
                req.name,
                inspection.errors.join("; ")
            ),
            json!({"errors": inspection.errors}),
        ));
    }
    let sha = sha256_hex(&req.source);
    let mut tx = state.db.begin().await?;
    let module_id: i64 = sqlx::query_scalar(
        "INSERT INTO python_modules (org_id, name, description, created_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (org_id, name) DO UPDATE
           SET updated_at = now(),
               description = COALESCE(EXCLUDED.description, python_modules.description)
         RETURNING id",
    )
    .bind(claims.org)
    .bind(&req.name)
    .bind(&req.description)
    .bind(created_by)
    .fetch_one(&mut *tx)
    .await?;
    // Serialize uploads of one module so "next version" is unambiguous.
    sqlx::query("SELECT id FROM python_modules WHERE id = $1 FOR UPDATE")
        .bind(module_id)
        .execute(&mut *tx)
        .await?;
    let existing: Vec<(String, String)> =
        sqlx::query_as("SELECT version, sha256 FROM python_module_versions WHERE module_id = $1")
            .bind(module_id)
            .fetch_all(&mut *tx)
            .await?;
    let latest = existing
        .iter()
        .map(|(v, _)| v.as_str())
        .max_by(|a, b| python_library::cmp_versions(a, b));
    if req.version.is_none() {
        if let Some((v, _)) = existing.iter().find(|(_, s)| *s == sha) {
            // Re-importing identical code is not a new version.
            tx.rollback().await?;
            let body = version_body(&state.db, claims.org, &req.name, v).await?;
            return Ok((StatusCode::OK, Json(with_warning(body, warning, true))));
        }
    }
    let version = req
        .version
        .clone()
        .unwrap_or_else(|| python_library::next_version(latest));
    if let Some((_, s)) = existing.iter().find(|(v, _)| *v == version) {
        if *s == sha {
            tx.rollback().await?;
            let body = version_body(&state.db, claims.org, &req.name, &version).await?;
            return Ok((StatusCode::OK, Json(with_warning(body, warning, true))));
        }
        return Err(ApiError::Conflict(format!(
            "{}@{version} already exists with different code; versions are immutable, upload it as a new version",
            req.name
        )));
    }
    sqlx::query(
        "INSERT INTO python_module_versions
           (module_id, version, source, sha256, functions, imports, filename, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(module_id)
    .bind(&version)
    .bind(&req.source)
    .bind(&sha)
    .bind(serde_json::to_value(&inspection.functions)?)
    .bind(serde_json::to_value(&inspection.imports)?)
    .bind(&req.filename)
    .bind(created_by)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let after = json!({
        "name": req.name, "version": version, "sha256": sha,
        "functions": inspection.functions.iter().map(|f| &f.name).collect::<Vec<_>>(),
        "filename": req.filename,
    });
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "python_module",
        Some(format!("{}@{version}", req.name)),
        "create_version",
        None,
        Some(&after),
    )
    .await?;
    let body = version_body(&state.db, claims.org, &req.name, &version).await?;
    Ok((
        StatusCode::CREATED,
        Json(with_warning(body, warning, false)),
    ))
}

fn with_warning(mut body: Value, warning: Option<String>, unchanged: bool) -> Value {
    body["warnings"] = json!(warning.into_iter().collect::<Vec<_>>());
    body["unchanged"] = json!(unchanged);
    body
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub q: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct ModuleSummaryRow {
    name: String,
    description: Option<String>,
    updated_at: DateTime<Utc>,
    version_count: i64,
    latest_version: Option<String>,
    latest_functions: Option<Value>,
    latest_created_at: Option<DateTime<Utc>>,
}

async fn list_modules(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = q.limit.unwrap_or(50).clamp(1, MAX_PAGE);
    let offset = q.offset.unwrap_or(0).max(0);
    let pattern =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace('%', "\\%").replace('_', "\\_")));
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM python_modules m
          WHERE m.org_id = $1
            AND ($2::text IS NULL OR m.name ILIKE $2 OR EXISTS (
                  SELECT 1 FROM python_module_versions v, jsonb_array_elements(v.functions) f
                   WHERE v.module_id = m.id AND f->>'name' ILIKE $2))",
    )
    .bind(claims.org)
    .bind(&pattern)
    .fetch_one(&state.db)
    .await?;
    // "Latest" is the most recently uploaded version.
    let rows: Vec<ModuleSummaryRow> = sqlx::query_as(
        "SELECT m.name, m.description, m.updated_at,
                (SELECT count(*) FROM python_module_versions v WHERE v.module_id = m.id) AS version_count,
                lv.version AS latest_version, lv.functions AS latest_functions,
                lv.created_at AS latest_created_at
           FROM python_modules m
           LEFT JOIN LATERAL (
             SELECT version, functions, created_at FROM python_module_versions v
              WHERE v.module_id = m.id ORDER BY v.created_at DESC, v.id DESC LIMIT 1
           ) lv ON true
          WHERE m.org_id = $1
            AND ($2::text IS NULL OR m.name ILIKE $2 OR EXISTS (
                  SELECT 1 FROM python_module_versions v, jsonb_array_elements(v.functions) f
                   WHERE v.module_id = m.id AND f->>'name' ILIKE $2))
          ORDER BY m.name
          LIMIT $3 OFFSET $4",
    )
    .bind(claims.org)
    .bind(&pattern)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.db)
    .await?;
    let uses = used_by_all(&state.db, claims.org).await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let used: Vec<&UsedBy> = uses
                .get(&r.name)
                .map(|u| u.iter().collect())
                .unwrap_or_default();
            json!({
                "name": r.name,
                "description": r.description,
                "updated_at": r.updated_at,
                "version_count": r.version_count,
                "latest_version": r.latest_version,
                "latest_created_at": r.latest_created_at,
                "functions": r.latest_functions.unwrap_or_else(|| json!([])),
                "used_by_count": used.len(),
                "used_by": used,
            })
        })
        .collect();
    Ok(Json(
        json!({"items": items, "total": total, "limit": limit, "offset": offset}),
    ))
}

async fn get_module(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    let module: Option<(i64, Option<String>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, description, created_at FROM python_modules WHERE org_id = $1 AND name = $2",
    )
    .bind(claims.org)
    .bind(&name)
    .fetch_optional(&state.db)
    .await?;
    let Some((module_id, description, created_at)) = module else {
        return Err(ApiError::NotFound);
    };
    let mut versions: Vec<VersionRow> = sqlx::query_as(
        "SELECT v.version, v.sha256, v.functions, v.imports, v.filename, v.created_at,
                v.created_by, u.email AS created_by_email, v.release_id
           FROM python_module_versions v LEFT JOIN users u ON u.id = v.created_by
          WHERE v.module_id = $1",
    )
    .bind(module_id)
    .fetch_all(&state.db)
    .await?;
    versions.sort_by(|a, b| python_library::cmp_versions(&b.version, &a.version));
    let used_by = used_by_all(&state.db, claims.org)
        .await?
        .remove(&name)
        .unwrap_or_default();
    Ok(Json(json!({
        "name": name,
        "description": description,
        "created_at": created_at,
        "latest_version": versions.first().map(|v| v.version.clone()),
        "versions": versions,
        "used_by": used_by,
    })))
}

async fn get_version(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((name, version)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        version_body(&state.db, claims.org, &name, &version).await?,
    ))
}

/// One stored module version, as `GET /python-modules/{name}/versions/{v}` shows it.
#[derive(sqlx::FromRow)]
struct VersionSourceRow {
    source: String,
    sha256: String,
    functions: Value,
    imports: Value,
    filename: Option<String>,
    created_at: DateTime<Utc>,
    email: Option<String>,
}

async fn version_body(db: &PgPool, org: i64, name: &str, version: &str) -> ApiResult<Value> {
    let row: Option<VersionSourceRow> = sqlx::query_as(
        "SELECT v.source, v.sha256, v.functions, v.imports, v.filename, v.created_at, u.email
               FROM python_module_versions v
               JOIN python_modules m ON m.id = v.module_id
               LEFT JOIN users u ON u.id = v.created_by
              WHERE m.org_id = $1 AND m.name = $2 AND v.version = $3",
    )
    .bind(org)
    .bind(name)
    .bind(version)
    .fetch_optional(db)
    .await?;
    let Some(VersionSourceRow {
        source,
        sha256,
        functions,
        imports,
        filename,
        created_at,
        email,
    }) = row
    else {
        return Err(ApiError::NotFound);
    };
    Ok(json!({
        "name": name, "version": version, "source": source, "sha256": sha256,
        "functions": functions, "imports": imports, "filename": filename,
        "created_at": created_at, "created_by_email": email,
    }))
}

/// Templates using each module, keyed by module name. Only the latest
/// version of each template and its published versions count: older drafts
/// do not keep a module "in use". The SQL only pre-filters by text; the
/// `lib` references come from [`python_library::library_uses`].
pub async fn used_by_all(db: &PgPool, org: i64) -> ApiResult<BTreeMap<String, Vec<UsedBy>>> {
    let rows: Vec<(i64, String, i32, String, bool, Value)> = sqlx::query_as(
        "SELECT t.id, t.template_key, t.version, t.name, t.published, t.schema_json
           FROM rule_templates t
          WHERE t.org_id = $1
            -- Cheap pre-filter (Postgres 11 has no jsonpath); library_uses() does the
            -- exact extraction below, so a false positive only costs a parse.
            AND t.schema_json::text LIKE '%\"$steps\"%'
            AND t.schema_json::text LIKE '%\"lib\"%'
            AND (t.published OR t.version = (SELECT max(version) FROM rule_templates l
                                              WHERE l.org_id = t.org_id AND l.template_key = t.template_key))
          ORDER BY t.template_key, t.version DESC",
    )
    .bind(org)
    .fetch_all(db)
    .await?;
    let mut out: BTreeMap<String, Vec<UsedBy>> = BTreeMap::new();
    for (id, key, version, tname, published, def) in rows {
        let mut per_module: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
        for u in python_library::library_uses(&def) {
            let e = per_module.entry(u.module).or_default();
            if !e.0.contains(&u.version) {
                e.0.push(u.version);
            }
            if !e.1.contains(&u.function) {
                e.1.push(u.function);
            }
        }
        for (module, (versions, functions)) in per_module {
            out.entry(module).or_default().push(UsedBy {
                template_id: id,
                template_key: key.clone(),
                template_name: tname.clone(),
                template_version: version,
                published,
                module_versions: versions,
                functions,
            });
        }
    }
    Ok(out)
}

/// The function list stored for a version (used by release import checks).
pub fn functions_of(v: &Value) -> Vec<Function> {
    serde_json::from_value(v.clone()).unwrap_or_default()
}
