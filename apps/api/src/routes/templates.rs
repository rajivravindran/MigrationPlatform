//! Rule-template CRUD with JSON Schema validation, version history, audit
//! logging, and draft/publish semantics.

use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use std::sync::LazyLock;

use jsonschema::JSONSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::RuleTemplateRow;
use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::rule_template_types::{AuthType, DeliveryMode, RuleTemplate};
use crate::security::audit::record_audit;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/rule-templates", get(list_templates).post(create_template))
        .route(
            "/rule-templates/:id",
            get(get_template).delete(delete_template),
        )
        .route(
            "/rule-templates/:id/versions",
            get(list_versions).post(create_version),
        )
        .route("/rule-templates/:id/publish", post(publish_template))
}

const RULE_SCHEMA: &str =
    include_str!("../../../../packages/rule-schema/schema/rule-template.schema.json");

static COMPILED_SCHEMA: LazyLock<JSONSchema> = LazyLock::new(|| {
    let schema_value: Value = serde_json::from_str(RULE_SCHEMA).expect("schema parse");
    JSONSchema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .compile(&schema_value)
        .expect("schema compile")
});

pub(crate) fn validate_template(body: &Value) -> ApiResult<RuleTemplate> {
    if let Err(errors) = COMPILED_SCHEMA.validate(body) {
        let errs: Vec<String> = errors
            .map(|e| format!("{}: {}", e.instance_path, e))
            .collect();
        return Err(ApiError::ValidationFailed(errs.join("; ")));
    }
    let tpl: RuleTemplate = serde_json::from_value(body.clone())
        .map_err(|e| ApiError::ValidationFailed(format!("shape: {e}")))?;
    validate_step_references(&tpl)?;
    validate_destinations(&tpl)?;
    validate_reconciliation(&tpl)?;
    Ok(tpl)
}

/// The reconciliation block names real steps, and its verification call is
/// a read: GET or HEAD, no body, and field comparisons only on a GET
/// (ADR 0006).
fn validate_reconciliation(tpl: &RuleTemplate) -> ApiResult<()> {
    let Some(rec) = &tpl.reconciliation else {
        return Ok(());
    };
    let steps: Vec<String> = tpl.execution_steps().into_iter().map(|s| s.name).collect();
    let fail = |msg: String| Err(ApiError::ValidationFailed(format!("reconciliation: {msg}")));
    if let Some(step) = &rec.step {
        if !steps.contains(step) {
            return fail(format!("step {step:?} is not a step of this template"));
        }
    }
    let Some(verify) = &rec.verify else {
        return Ok(());
    };
    let method = verify.method.as_deref().unwrap_or("GET");
    if method != "GET" && method != "HEAD" {
        return fail(format!(
            "verify.method {method:?} is not a read; use GET or HEAD"
        ));
    }
    if method == "HEAD" && verify.compare.as_ref().is_some_and(|c| !c.is_empty()) {
        return fail("verify.compare needs a response body; use GET".into());
    }
    if method == "HEAD" && verify.found_path.is_some() {
        return fail("verify.foundPath needs a response body; use GET".into());
    }
    let mut refs = Vec::new();
    collect_response_refs(&serde_json::to_value(verify)?, &mut refs);
    for r in refs {
        if !steps.contains(&r) {
            return fail(format!(
                "verify references response of step {r:?}, which is not a step of this template"
            ));
        }
    }
    Ok(())
}

/// Rules for what the runtime can execute safely: auth it can resolve and a
/// delivery policy that is complete (ADR 0003).
fn validate_destinations(tpl: &RuleTemplate) -> ApiResult<()> {
    for step in tpl.execution_steps() {
        let d = &step.destination;
        let fail = |msg: &str| {
            Err(ApiError::ValidationFailed(format!(
                "step {:?}: {msg}",
                step.name
            )))
        };
        if let Some(auth) = &d.auth {
            if auth.secret_ref.as_deref().unwrap_or("").is_empty() {
                return fail("auth requires secretRef naming a destination secret");
            }
            if auth.auth_type == AuthType::Oauth2Client {
                let token_url = auth.token_url.as_deref().unwrap_or("");
                if !(token_url.starts_with("https://") || token_url.starts_with("http://")) {
                    return fail("auth oauth2_client requires an absolute http(s) tokenUrl");
                }
                if auth.client_id.as_deref().unwrap_or("").trim().is_empty() {
                    return fail("auth oauth2_client requires clientId");
                }
            } else if auth.token_url.is_some()
                || auth.client_id.is_some()
                || auth.scope.is_some()
                || auth.audience.is_some()
            {
                return fail(
                    "tokenUrl, clientId, scope and audience are only used with oauth2_client",
                );
            }
        }
        if let Some(delivery) = &d.delivery {
            match delivery.mode {
                DeliveryMode::Idempotent
                    if d.idempotency_header.as_deref().unwrap_or("").is_empty() =>
                {
                    return fail("delivery mode idempotent requires idempotencyHeader");
                }
                DeliveryMode::Lookup if delivery.lookup.is_none() => {
                    return fail("delivery mode lookup requires delivery.lookup");
                }
                DeliveryMode::Idempotent | DeliveryMode::Manual if delivery.lookup.is_some() => {
                    return fail("delivery.lookup is only used with mode lookup");
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Cross-step rules the JSON Schema cannot express: step names must be
/// unique, and every `$fromResponse` must reference a *strictly earlier* step.
fn validate_step_references(tpl: &RuleTemplate) -> ApiResult<()> {
    let steps = tpl.execution_steps();
    let mut seen: Vec<&str> = Vec::with_capacity(steps.len());
    for step in &steps {
        if seen.contains(&step.name.as_str()) {
            return Err(ApiError::ValidationFailed(format!(
                "duplicate step name {:?}",
                step.name
            )));
        }
        let mut refs = Vec::new();
        if let Some(mapping) = &step.mapping {
            collect_response_refs(&Value::Object(mapping.payload.clone()), &mut refs);
        }
        let dest = serde_json::to_value(&step.destination)?;
        collect_response_refs(&dest, &mut refs);
        for r in refs {
            if !seen.contains(&r.as_str()) {
                return Err(ApiError::ValidationFailed(format!(
                    "step {:?} references response of step {:?}, which is not an earlier step",
                    step.name, r
                )));
            }
        }
        seen.push(step.name.as_str());
    }
    Ok(())
}

fn collect_response_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(step)) = map.get("$fromResponse") {
                out.push(step.clone());
            }
            for v in map.values() {
                collect_response_refs(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                collect_response_refs(v, out);
            }
        }
        _ => {}
    }
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub template_key: Option<String>,
    pub published: Option<bool>,
    pub limit: Option<i64>,
}

#[derive(Serialize)]
pub struct ListResponse {
    pub items: Vec<RuleTemplateRow>,
}

async fn list_templates(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<ListResponse>> {
    let limit = q.limit.unwrap_or(100).min(500);
    let rows: Vec<RuleTemplateRow> = if let Some(key) = q.template_key {
        sqlx::query_as(
            "SELECT id, org_id, template_key, version, name, schema_json, published, created_by, created_at
             FROM rule_templates
             WHERE org_id = $1 AND template_key = $2 AND ($3::bool IS NULL OR published = $3)
             ORDER BY version DESC LIMIT $4",
        )
        .bind(claims.org)
        .bind(key)
        .bind(q.published)
        .bind(limit)
        .fetch_all(&state.db)
        .await?
    } else {
        // One row per template_key: the latest version matching the optional
        // published filter. With published=true this returns the newest
        // *published* version even when a more recent draft exists, which is
        // what job creation needs.
        sqlx::query_as(
            "SELECT DISTINCT ON (template_key) id, org_id, template_key, version, name, schema_json, published, created_by, created_at
             FROM rule_templates
             WHERE org_id = $1 AND ($2::bool IS NULL OR published = $2)
             ORDER BY template_key, version DESC LIMIT $3",
        )
        .bind(claims.org)
        .bind(q.published)
        .bind(limit)
        .fetch_all(&state.db)
        .await?
    };
    Ok(Json(ListResponse { items: rows }))
}

#[derive(Deserialize)]
pub struct CreateRequest {
    pub template_key: Option<String>,
    pub name: String,
    pub schema_json: Value,
}

async fn create_template(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<CreateRequest>,
) -> ApiResult<Json<RuleTemplateRow>> {
    require_role(&claims, &["admin", "editor"])?;
    let _tpl = validate_template(&req.schema_json)?;
    let key = req
        .template_key
        .unwrap_or_else(|| format!("rt_{}", uuid::Uuid::new_v4().simple()));
    let created_by: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    let row: RuleTemplateRow = sqlx::query_as(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published, created_by)
         VALUES ($1, $2, 1, $3, $4, false, $5)
         RETURNING id, org_id, template_key, version, name, schema_json, published, created_by, created_at",
    )
    .bind(claims.org)
    .bind(&key)
    .bind(&req.name)
    .bind(&req.schema_json)
    .bind(created_by)
    .fetch_one(&state.db)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            ApiError::Conflict(format!("template_key {key} already exists"))
        }
        _ => ApiError::Database(e),
    })?;

    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "rule_template",
        Some(row.id.to_string()),
        "create",
        None,
        Some(&serde_json::to_value(&row)?),
    )
    .await?;
    Ok(Json(row))
}

async fn get_template(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<RuleTemplateRow>> {
    let row: Option<RuleTemplateRow> = sqlx::query_as(
        "SELECT id, org_id, template_key, version, name, schema_json, published, created_by, created_at
         FROM rule_templates WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?;
    row.map(Json).ok_or(ApiError::NotFound)
}

async fn list_versions(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<ListResponse>> {
    let key: Option<String> =
        sqlx::query_scalar("SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(claims.org)
            .fetch_optional(&state.db)
            .await?;
    let Some(key) = key else {
        return Err(ApiError::NotFound);
    };
    let rows: Vec<RuleTemplateRow> = sqlx::query_as(
        "SELECT id, org_id, template_key, version, name, schema_json, published, created_by, created_at
         FROM rule_templates WHERE org_id = $1 AND template_key = $2 ORDER BY version DESC",
    )
    .bind(claims.org)
    .bind(key)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(ListResponse { items: rows }))
}

async fn create_version(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<CreateRequest>,
) -> ApiResult<Json<RuleTemplateRow>> {
    require_role(&claims, &["admin", "editor"])?;
    let _tpl = validate_template(&req.schema_json)?;
    let key: Option<String> =
        sqlx::query_scalar("SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(claims.org)
            .fetch_optional(&state.db)
            .await?;
    let Some(key) = key else {
        return Err(ApiError::NotFound);
    };
    let created_by: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    let row: RuleTemplateRow = sqlx::query_as(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published, created_by)
         SELECT $1, $2, COALESCE(MAX(version),0)+1, $3, $4, false, $5 FROM rule_templates
         WHERE org_id = $1 AND template_key = $2
         RETURNING id, org_id, template_key, version, name, schema_json, published, created_by, created_at",
    )
    .bind(claims.org)
    .bind(&key)
    .bind(&req.name)
    .bind(&req.schema_json)
    .bind(created_by)
    .fetch_one(&state.db)
    .await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "rule_template",
        Some(row.id.to_string()),
        "create_version",
        None,
        Some(&serde_json::to_value(&row)?),
    )
    .await?;
    Ok(Json(row))
}

async fn publish_template(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<impl IntoResponse> {
    require_role(&claims, &["admin", "editor"])?;
    let row: Option<RuleTemplateRow> = sqlx::query_as(
        "UPDATE rule_templates SET published = true
         WHERE id = $1 AND org_id = $2
         RETURNING id, org_id, template_key, version, name, schema_json, published, created_by, created_at",
    )
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?;
    let row = row.ok_or(ApiError::NotFound)?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "rule_template",
        Some(row.id.to_string()),
        "publish",
        None,
        Some(&serde_json::to_value(&row)?),
    )
    .await?;
    Ok(Json(row))
}

async fn delete_template(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<impl IntoResponse> {
    require_role(&claims, &["admin"])?;
    let deleted = sqlx::query(
        "DELETE FROM rule_templates WHERE id = $1 AND org_id = $2 AND published = false",
    )
    .bind(id)
    .bind(claims.org)
    .execute(&state.db)
    .await?
    .rows_affected();
    if deleted == 0 {
        return Err(ApiError::Conflict(
            "template missing or already published; cannot delete".to_string(),
        ));
    }
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "rule_template",
        Some(id.to_string()),
        "delete",
        None,
        None,
    )
    .await?;
    Ok(Json(serde_json::json!({"deleted": true})))
}

#[cfg(test)]
mod tests {
    use super::validate_template;
    use serde_json::{json, Value};

    fn template(destination: Value) -> Value {
        json!({
            "id": "rt_delivery", "version": 1, "name": "delivery",
            "source": {"type": "csv", "schema": [{"name": "id", "type": "string"}]},
            "preprocess": [],
            "mapping": {"payload": {"id": {"$from": "id"}}},
            "destination": destination
        })
    }

    fn rejected(destination: Value, needle: &str) {
        let err =
            validate_template(&template(destination)).expect_err("template should be rejected");
        assert!(
            err.to_string().contains(needle),
            "{err} does not mention {needle:?}"
        );
    }

    #[test]
    fn accepts_complete_delivery_policies() {
        for destination in [
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "idempotencyHeader": "Idempotency-Key",
                   "delivery": {"mode": "idempotent", "idempotencyRetentionHours": 48}}),
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "delivery": {"mode": "lookup", "lookup": {
                       "url": "https://x/c", "queryParams": {"id": {"$from": "id"}},
                       "foundPath": "$.items[0].id"}}}),
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "auth": {"type": "api_key", "secretRef": "crm.key", "headerName": "X-Key"},
                   "delivery": {"mode": "manual"}}),
        ] {
            let tpl = validate_template(&template(destination.clone()))
                .unwrap_or_else(|e| panic!("{destination} rejected: {e}"));
            let back = serde_json::to_value(tpl.destination.unwrap()).unwrap();
            assert_eq!(back, destination, "destination must round-trip unchanged");
        }
    }

    #[test]
    fn rejects_incomplete_delivery_policies() {
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c", "delivery": {"mode": "idempotent"}}),
            "requires idempotencyHeader",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c", "delivery": {"mode": "lookup"}}),
            "requires delivery.lookup",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c", "delivery": {"mode": "manual",
                   "lookup": {"url": "https://x/c", "foundPath": "$.id"}}}),
            "only used with mode lookup",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c", "delivery": {"mode": "maybe"}}),
            "delivery",
        );
    }

    #[test]
    fn rejects_auth_the_runtime_cannot_resolve() {
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c", "auth": {"type": "bearer"}}),
            "requires secretRef",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "auth": {"type": "oauth2_client", "secretRef": "x"}}),
            "requires an absolute http(s) tokenUrl",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "auth": {"type": "oauth2_client", "secretRef": "x", "tokenUrl": "https://id/token"}}),
            "requires clientId",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "auth": {"type": "bearer", "secretRef": "t", "clientId": "c"}}),
            "only used with oauth2_client",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "auth": {"type": "bearer", "secretRef": "t", "token": "inline"}}),
            "auth",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "auth": {"type": "bearer", "secretRef": "../etc"}}),
            "secretRef",
        );
    }

    #[test]
    fn accepts_oauth2_client_credentials() {
        let destination = json!({"type": "http", "method": "POST", "url": "https://x/c",
            "auth": {"type": "oauth2_client", "tokenUrl": "https://login.x/oauth2/token",
                     "clientId": "migration", "secretRef": "crm_client_secret",
                     "scope": "contacts.write", "audience": "https://x"}});
        let tpl = validate_template(&template(destination.clone())).expect("oauth2 is valid");
        let back = serde_json::to_value(tpl.destination.unwrap()).unwrap();
        assert_eq!(back, destination, "auth must round-trip unchanged");
    }

    fn with_payload(payload: Value) -> Value {
        let mut tpl = template(json!({"type": "http", "method": "POST", "url": "https://x/c"}));
        tpl["mapping"]["payload"] = payload;
        tpl
    }

    #[test]
    fn accepts_field_pipelines() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../packages/rule-schema/fixtures/golden_field_steps.json"
        ))
        .unwrap();
        validate_template(&golden).expect("golden field-steps fixture is valid");
        validate_template(&with_payload(json!({
            "name": {"$from": "id", "$steps": [{"fn": "builtin.trim"}, {"fn": "python", "code": "result = value.title()"}]},
            "nested": {"both": {"$from": ["id", "id"], "$steps": [{"fn": "builtin.join", "args": {"separator": " "}}]}},
            "lib": {"$steps": [{"lib": {"module": "helpers", "version": "2", "function": "f"}, "args": {"k": 1}}]},
            "data": {"$literal": {"$steps": "not a pipeline"}}
        })))
        .expect("pipelines are valid");
    }

    #[test]
    fn rejects_malformed_field_pipelines() {
        for node in [
            json!({"$from": "id", "$steps": [{"fn": "builtin.trim", "lib": {"module": "m", "version": "1", "function": "f"}}]}),
            json!({"$from": "id", "$steps": [{}]}),
            json!({"$from": "id", "$steps": [{"fn": "python"}]}),
            json!({"$from": "id", "$steps": [{"fn": "builtin.trim", "code": "x"}]}),
            json!({"$from": "id", "$steps": [{"fn": "os.system"}]}),
            json!({"$from": "id", "$steps": [{"lib": {"module": "m", "version": "latest", "function": "f"}}]}),
            json!({"$from": "id", "$steps": [{"lib": {"module": "m", "version": "1", "function": "f; import os"}}]}),
            json!({"$from": "id", "$steps": [], "extra": true}),
            json!({"$from": [], "$steps": []}),
            json!({"$from": "id", "$fromResponse": "main", "path": "$.id", "$steps": []}),
            json!({"$fromResponse": "main", "$steps": []}),
        ] {
            let err = validate_template(&with_payload(json!({"x": {"deep": [node.clone()]}})))
                .expect_err(&format!("{node} should be rejected"));
            assert!(err.to_string().contains("payload"), "{err}");
        }
    }

    fn with_reconciliation(reconciliation: Value) -> Value {
        let mut tpl = template(json!({"type": "http", "method": "POST", "url": "https://x/c"}));
        tpl["reconciliation"] = reconciliation;
        tpl
    }

    #[test]
    fn accepts_read_only_verification() {
        let rec = json!({
            "idPath": "$.id",
            "verify": {
                "url": "https://x/c/{id}",
                "pathParams": {"id": {"$fromResponse": "main", "path": "$.id"}},
                "foundPath": "$.id",
                "compare": [{"path": "$.email", "expect": {"$from": "id"}}],
                "ratePerSecond": 1.5
            }
        });
        let tpl = validate_template(&with_reconciliation(rec.clone())).expect("valid");
        assert_eq!(serde_json::to_value(tpl.reconciliation).unwrap(), rec);
        validate_template(&with_reconciliation(json!({
            "verify": {"method": "HEAD", "url": "https://x/c", "queryParams": {"key": {"$from": "id"}}}
        })))
        .expect("HEAD without body checks is valid");
    }

    #[test]
    fn rejects_verification_that_could_write_or_cannot_resolve() {
        let reject = |rec: Value, needle: &str| {
            let err = validate_template(&with_reconciliation(rec)).expect_err("rejected");
            assert!(err.to_string().contains(needle), "{err} vs {needle:?}");
        };
        reject(
            json!({"verify": {"method": "POST", "url": "https://x"}}),
            "verify",
        );
        reject(
            json!({"verify": {"method": "DELETE", "url": "https://x"}}),
            "verify",
        );
        reject(json!({"step": "nope"}), "not a step");
        reject(
            json!({"verify": {"url": "https://x/{id}",
                   "pathParams": {"id": {"$fromResponse": "other", "path": "$.id"}}}}),
            "not a step",
        );
        reject(
            json!({"verify": {"method": "HEAD", "url": "https://x",
                   "compare": [{"path": "$.a", "expect": "x"}]}}),
            "needs a response body",
        );
        reject(
            json!({"verify": {"url": "https://x", "ratePerSecond": 0}}),
            "ratePerSecond",
        );
        reject(json!({"verify": {"url": "https://x", "body": {}}}), "body");
        reject(json!({"idPath": "id"}), "idPath");
    }
}
