//! Reusable mapping-test fixtures: named sample rows plus representative
//! step responses (and optional expected payloads) saved with a template.
//!
//! Fixtures belong to the template key, so the same fixture can be re-run
//! against every version; `template_version` records the version a fixture
//! was last saved with. Running a fixture previews the stored template
//! version through the real transform path (see `dry_run`) and compares the
//! result with the expected payloads.

use axum::extract::{Path, State};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::PgPool;

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::routes::dry_run::{run_preview, PreviewSpec, MAX_PREVIEW_ROWS};
use crate::security::audit::record_audit;
use crate::state::AppState;

/// Upper bound on one fixture's stored JSON.
const MAX_FIXTURE_BYTES: usize = 1 << 20;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/rule-templates/:id/fixtures",
            get(list_fixtures).post(save_fixture),
        )
        .route(
            "/rule-templates/:id/fixtures/:fixture_id",
            delete(delete_fixture),
        )
        .route(
            "/rule-templates/:id/fixtures/:fixture_id/run",
            post(run_fixture),
        )
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Fixture {
    pub id: i64,
    pub template_key: String,
    pub template_version: i32,
    pub name: String,
    pub description: Option<String>,
    pub rows: Value,
    pub responses: Value,
    pub row_responses: Value,
    pub expected: Value,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const FIXTURE_COLS: &str = "id, template_key, template_version, name, description, rows, responses, row_responses, expected, created_by, created_at, updated_at";

/// Load a fixture owned by `org`.
pub async fn load_fixture(db: &PgPool, org: i64, id: i64) -> ApiResult<Fixture> {
    sqlx::query_as(&format!(
        "SELECT {FIXTURE_COLS} FROM template_fixtures WHERE id = $1 AND org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| ApiError::BadRequest(format!("fixture {id} not found")))
}

struct TemplateRef {
    key: String,
    version: i32,
    schema: Value,
}

async fn template_ref(db: &PgPool, org: i64, id: i64) -> ApiResult<TemplateRef> {
    let row: Option<(String, i32, Value)> = sqlx::query_as(
        "SELECT template_key, version, schema_json FROM rule_templates WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(db)
    .await?;
    let (key, version, schema) = row.ok_or(ApiError::NotFound)?;
    Ok(TemplateRef {
        key,
        version,
        schema,
    })
}

async fn list_fixtures(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let tpl = template_ref(&state.db, claims.org, id).await?;
    let items: Vec<Fixture> = sqlx::query_as(&format!(
        "SELECT {FIXTURE_COLS} FROM template_fixtures
         WHERE org_id = $1 AND template_key = $2 ORDER BY name"
    ))
    .bind(claims.org)
    .bind(&tpl.key)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
pub struct FixtureSave {
    pub name: String,
    pub description: Option<String>,
    pub rows: Vec<Value>,
    #[serde(default)]
    pub responses: Map<String, Value>,
    #[serde(default)]
    pub row_responses: Vec<Value>,
    #[serde(default)]
    pub expected: Vec<Value>,
}

fn validate_fixture(req: &FixtureSave) -> ApiResult<()> {
    let bad = |m: String| Err(ApiError::ValidationFailed(m));
    let name = req.name.trim();
    if name.is_empty() || name.len() > 120 {
        return bad("name must be 1-120 characters".into());
    }
    if req.rows.is_empty() || req.rows.len() > MAX_PREVIEW_ROWS {
        return bad(format!(
            "a fixture holds 1-{MAX_PREVIEW_ROWS} rows (got {})",
            req.rows.len()
        ));
    }
    if let Some(i) = req.rows.iter().position(|r| !r.is_object()) {
        return bad(format!("rows[{i}] must be a JSON object"));
    }
    for (field, items) in [
        ("row_responses", &req.row_responses),
        ("expected", &req.expected),
    ] {
        if items.len() > req.rows.len() {
            return bad(format!(
                "{field} has {} entries for {} rows",
                items.len(),
                req.rows.len()
            ));
        }
        if let Some(i) = items.iter().position(|v| !(v.is_object() || v.is_null())) {
            return bad(format!(
                "{field}[{i}] must be an object keyed by step name, or null"
            ));
        }
    }
    let size = serde_json::to_vec(&json!([
        req.rows,
        req.responses,
        req.row_responses,
        req.expected
    ]))?
    .len();
    if size > MAX_FIXTURE_BYTES {
        return bad(format!(
            "fixture is {size} bytes; the limit is {MAX_FIXTURE_BYTES}"
        ));
    }
    Ok(())
}

/// Create or replace (by name) a fixture for the template's key.
async fn save_fixture(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<FixtureSave>,
) -> ApiResult<Json<Fixture>> {
    require_role(&claims, &["admin", "editor"])?;
    validate_fixture(&req)?;
    let tpl = template_ref(&state.db, claims.org, id).await?;
    let created_by: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    let before: Option<Fixture> = sqlx::query_as(&format!(
        "SELECT {FIXTURE_COLS} FROM template_fixtures WHERE org_id = $1 AND template_key = $2 AND name = $3"
    ))
    .bind(claims.org)
    .bind(&tpl.key)
    .bind(req.name.trim())
    .fetch_optional(&state.db)
    .await?;
    let row: Fixture = sqlx::query_as(&format!(
        "INSERT INTO template_fixtures
           (org_id, template_key, template_version, name, description, rows, responses, row_responses, expected, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT (org_id, template_key, name) DO UPDATE SET
           template_version = EXCLUDED.template_version,
           description = EXCLUDED.description,
           rows = EXCLUDED.rows,
           responses = EXCLUDED.responses,
           row_responses = EXCLUDED.row_responses,
           expected = EXCLUDED.expected,
           updated_at = now()
         RETURNING {FIXTURE_COLS}"
    ))
    .bind(claims.org)
    .bind(&tpl.key)
    .bind(tpl.version)
    .bind(req.name.trim())
    .bind(&req.description)
    .bind(Value::Array(req.rows))
    .bind(Value::Object(req.responses))
    .bind(Value::Array(req.row_responses))
    .bind(Value::Array(req.expected))
    .bind(created_by)
    .fetch_one(&state.db)
    .await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "template_fixture",
        Some(row.id.to_string()),
        if before.is_some() { "update" } else { "create" },
        before
            .map(|b| serde_json::to_value(b))
            .transpose()?
            .as_ref(),
        Some(&serde_json::to_value(&row)?),
    )
    .await?;
    Ok(Json(row))
}

async fn delete_fixture(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, fixture_id)): Path<(i64, i64)>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    let tpl = template_ref(&state.db, claims.org, id).await?;
    let deleted: Option<Fixture> = sqlx::query_as(&format!(
        "DELETE FROM template_fixtures WHERE id = $1 AND org_id = $2 AND template_key = $3
         RETURNING {FIXTURE_COLS}"
    ))
    .bind(fixture_id)
    .bind(claims.org)
    .bind(&tpl.key)
    .fetch_optional(&state.db)
    .await?;
    let deleted = deleted.ok_or(ApiError::NotFound)?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "template_fixture",
        Some(fixture_id.to_string()),
        "delete",
        Some(&serde_json::to_value(&deleted)?),
        None,
    )
    .await?;
    Ok(Json(json!({"deleted": true})))
}

/// Preview the stored template version `:id` against a saved fixture and
/// compare the rendered payloads with the fixture's expectations.
async fn run_fixture(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path((id, fixture_id)): Path<(i64, i64)>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    let tpl = template_ref(&state.db, claims.org, id).await?;
    let fixture = load_fixture(&state.db, claims.org, fixture_id).await?;
    if fixture.template_key != tpl.key {
        return Err(ApiError::NotFound);
    }
    let mut body = run_preview(
        &state,
        claims.org,
        PreviewSpec::from_fixture(tpl.schema, &fixture),
    )
    .await?;
    body["fixture"] = json!({
        "id": fixture.id,
        "name": fixture.name,
        "saved_with_version": fixture.template_version,
    });
    body["template_version"] = json!(tpl.version);
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(rows: Vec<Value>) -> FixtureSave {
        FixtureSave {
            name: "happy path".into(),
            description: None,
            rows,
            responses: Map::new(),
            row_responses: vec![],
            expected: vec![],
        }
    }

    #[test]
    fn fixture_validation() {
        assert!(validate_fixture(&save(vec![json!({"a": 1})])).is_ok());
        assert!(validate_fixture(&save(vec![])).is_err());
        assert!(validate_fixture(&save(vec![json!([1])])).is_err());
        assert!(validate_fixture(&save(vec![json!({}); MAX_PREVIEW_ROWS + 1])).is_err());
        let mut f = save(vec![json!({})]);
        f.expected = vec![json!({}), json!({})];
        assert!(validate_fixture(&f).is_err(), "more expectations than rows");
        let mut f = save(vec![json!({})]);
        f.row_responses = vec![json!("x")];
        assert!(validate_fixture(&f).is_err());
        let mut f = save(vec![json!({})]);
        f.name = "  ".into();
        assert!(validate_fixture(&f).is_err());
    }
}
