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
use crate::notifications::transport::check_url_shape;
use crate::rule_template_types::{Auth, AuthType, DeliveryMode, RuleTemplate};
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
            get(super::template_versions::list_versions).post(create_version),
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
    if let Err(msg) = check_lookup_crypto_nesting(body, "template") {
        return Err(ApiError::ValidationFailed(msg));
    }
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
    validate_identity(&tpl)?;
    validate_crypto(&tpl)?;
    Ok(tpl)
}

/// How `$lookup` (R10) and `$crypto` (BL-005) combine. Supported: a field
/// pipeline whose input is a `$lookup` and whose last step is `$crypto`
/// (for example decrypting a ciphertext held in the parent's confirmed
/// receipt). Refused, with a message saying so, before the schema's
/// generic error: a standalone `$crypto` whose input is a `$lookup` (its
/// input is `$from` or `$fromResponse`), and a `$lookup` key built from
/// `$crypto` (a key is the parent's business key from the source row).
fn check_lookup_crypto_nesting(v: &Value, at: &str) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            if map.contains_key("$literal") {
                return Ok(());
            }
            if let Some(spec) = map.get("$crypto").and_then(Value::as_object) {
                if spec.contains_key("$lookup") {
                    return Err(format!(
                        "{at}: $crypto cannot read a $lookup directly; use a field pipeline whose input is the $lookup and whose last step is the $crypto step: {{\"$lookup\": {{...}}, \"$steps\": [{{\"$crypto\": {{...}}}}]}}"
                    ));
                }
            }
            if let Some(key) = map.get("$lookup").and_then(|l| l.get("key")) {
                if has_crypto(key) {
                    return Err(format!(
                        "{at}: a $lookup key is the parent's business key from the source row ($from or a literal); it cannot be a $crypto value"
                    ));
                }
            }
            for (k, vv) in map {
                check_lookup_crypto_nesting(vv, &format!("{at}.{k}"))?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                check_lookup_crypto_nesting(item, &format!("{at}[{i}]"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The identity names a real step and a destination id path (ADR 0009). The
/// JSON Schema already restricts entity names, key expressions (source
/// fields and literals only) and every `{"$lookup"}`.
fn validate_identity(tpl: &RuleTemplate) -> ApiResult<()> {
    let Some(id) = &tpl.identity else {
        return Ok(());
    };
    let fail = |msg: String| Err(ApiError::ValidationFailed(format!("identity: {msg}")));
    let steps: Vec<String> = tpl.execution_steps().into_iter().map(|s| s.name).collect();
    if let Some(step) = tpl.identity_step_name() {
        if !steps.contains(&step) {
            return fail(format!("step {step:?} is not a step of this template"));
        }
    }
    if tpl.identity_id_path().is_none() {
        return fail(
            "idPath (or reconciliation.idPath) is required: it reads the destination id from the confirmed receipt"
                .into(),
        );
    }
    if id.entity.trim().is_empty() {
        return fail("entity is required".into());
    }
    Ok(())
}

/// `$crypto` steps (BL-005) the runtime can execute: a supported `op`, a
/// `keyRef` shaped like a key name, only the documented `alg` / `format`,
/// exactly one input when standalone (none when it is a pipeline step, which
/// must be the pipeline's last step), and never inside a delivery lookup or
/// reconciliation verify request, which the orchestrator renders without
/// the crypto tier.
fn validate_crypto(tpl: &RuleTemplate) -> ApiResult<()> {
    for step in tpl.execution_steps() {
        let fail = |msg: String| {
            Err(ApiError::ValidationFailed(format!(
                "step {:?}: {msg}",
                step.name
            )))
        };
        if let Some(mapping) = &step.mapping {
            for (k, v) in &mapping.payload {
                if let Err(msg) = check_crypto_nodes(v, &format!("payload.{k}")) {
                    return fail(msg);
                }
            }
        }
        let d = &step.destination;
        for (what, params) in [
            ("pathParams", &d.path_params),
            ("queryParams", &d.query_params),
            ("headers", &d.headers),
        ] {
            if let Some(params) = params {
                for (k, v) in params {
                    if let Err(msg) = check_crypto_nodes(v, &format!("{what}.{k}")) {
                        return fail(msg);
                    }
                }
            }
        }
        if let Some(lookup) = d.delivery.as_ref().and_then(|dl| dl.lookup.as_ref()) {
            if has_crypto(&serde_json::to_value(lookup)?) {
                return fail("$crypto is not supported in delivery.lookup".into());
            }
        }
    }
    if let Some(verify) = tpl.reconciliation.as_ref().and_then(|r| r.verify.as_ref()) {
        if has_crypto(&serde_json::to_value(verify)?) {
            return Err(ApiError::ValidationFailed(
                "reconciliation: $crypto is not supported in verify".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) const CRYPTO_OPS: [&str; 4] = ["encrypt", "decrypt", "tokenize", "detokenize"];

/// One `$crypto` spec. `in_pipeline` says it is a `$steps` item (its input
/// is the pipeline value, so `$from` / `$fromResponse` are refused).
fn check_crypto_spec(spec: &Value, at: &str, in_pipeline: bool) -> Result<(), String> {
    let Some(spec) = spec.as_object() else {
        return Err(format!("{at}: $crypto must be an object"));
    };
    let op = spec.get("op").and_then(Value::as_str).unwrap_or("");
    if !CRYPTO_OPS.contains(&op) {
        return Err(format!(
            "{at}: $crypto op must be one of encrypt, decrypt, tokenize, detokenize"
        ));
    }
    let key_ref = spec.get("keyRef").and_then(Value::as_str).unwrap_or("");
    if super::crypto_keys::validate_name(key_ref).is_err() {
        return Err(format!("{at}: $crypto requires keyRef naming a data key"));
    }
    if let Some(alg) = spec.get("alg") {
        if alg.as_str() != Some("aes-gcm") {
            return Err(format!("{at}: $crypto alg must be aes-gcm"));
        }
    }
    if let Some(format) = spec.get("format") {
        if format.as_str() != Some("token") {
            return Err(format!("{at}: $crypto format must be token"));
        }
    }
    if let Some(p) = spec.get("persistDecrypted") {
        if !p.is_boolean() {
            return Err(format!(
                "{at}: $crypto persistDecrypted must be true or false"
            ));
        }
    }
    let has_from = spec.contains_key("$from");
    let has_resp = spec.contains_key("$fromResponse");
    if in_pipeline {
        if has_from || has_resp || spec.contains_key("path") {
            return Err(format!(
                "{at}: a $crypto pipeline step takes the pipeline value; drop $from / $fromResponse"
            ));
        }
        return Ok(());
    }
    match (has_from, has_resp) {
        (true, true) => Err(format!(
            "{at}: $crypto takes $from or $fromResponse, not both"
        )),
        (false, false) => Err(format!(
            "{at}: $crypto needs $from or $fromResponse as its input"
        )),
        (true, false) => {
            if spec
                .get("$from")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
            {
                return Err(format!("{at}: $crypto $from must name a field"));
            }
            Ok(())
        }
        (false, true) => {
            let path = spec.get("path").and_then(Value::as_str).unwrap_or("");
            if !path.starts_with('$') {
                return Err(format!(
                    "{at}: $crypto $fromResponse needs a JSONPath in path"
                ));
            }
            Ok(())
        }
    }
}

/// Walk a payload node or value expression; `$literal` values are data.
fn check_crypto_nodes(v: &Value, at: &str) -> Result<(), String> {
    let Some(obj) = v.as_object() else {
        if let Some(items) = v.as_array() {
            for (i, item) in items.iter().enumerate() {
                check_crypto_nodes(item, &format!("{at}[{i}]"))?;
            }
        }
        return Ok(());
    };
    if obj.contains_key("$literal") {
        return Ok(());
    }
    if let Some(spec) = obj.get("$crypto") {
        return check_crypto_spec(spec, at, false);
    }
    if let Some(steps) = obj.get("$steps").and_then(Value::as_array) {
        for (i, s) in steps.iter().enumerate() {
            if let Some(spec) = s.get("$crypto") {
                if i + 1 != steps.len() {
                    return Err(format!(
                        "{at}: a $crypto step must be the last step of the pipeline (step {} of {})",
                        i + 1,
                        steps.len()
                    ));
                }
                check_crypto_spec(spec, &format!("{at}.$steps[{i}]"), true)?;
            }
        }
        return Ok(());
    }
    for (k, vv) in obj {
        check_crypto_nodes(vv, &format!("{at}.{k}"))?;
    }
    Ok(())
}

fn has_crypto(v: &Value) -> bool {
    match v {
        Value::Object(map) => map.contains_key("$crypto") || map.values().any(has_crypto),
        Value::Array(items) => items.iter().any(has_crypto),
        _ => false,
    }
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
            if let Err(msg) = validate_auth(auth, crate::notifications::config().allow_private) {
                return fail(&msg);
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

/// Auth the runtime can resolve: every type names a destination secret;
/// `oauth2_client` also needs a client id and a token URL that follows the
/// egress rules (https; http only with `ALLOW_PRIVATE_DESTINATIONS`; no
/// embedded credentials). Shared with `POST /destinations/test`.
pub(crate) fn validate_auth(auth: &Auth, allow_private: bool) -> Result<(), String> {
    if auth.secret_ref.as_deref().unwrap_or("").is_empty() {
        return Err(match auth.auth_type {
            AuthType::Oauth2Client => {
                "auth type oauth2_client requires secretRef naming the client secret".into()
            }
            _ => "auth requires secretRef naming a destination secret".into(),
        });
    }
    if auth.auth_type != AuthType::Oauth2Client {
        return Ok(());
    }
    let token_url = auth.token_url.as_deref().map(str::trim).unwrap_or("");
    if token_url.is_empty() {
        return Err("auth type oauth2_client requires tokenUrl".into());
    }
    if auth
        .client_id
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return Err("auth type oauth2_client requires clientId".into());
    }
    if let Err(e) = check_url_shape(token_url, allow_private) {
        let hint = if e.contains("https") && !allow_private {
            " (http token URLs need ALLOW_PRIVATE_DESTINATIONS=true, development only)"
        } else {
            ""
        };
        return Err(format!("auth.tokenUrl: {e}{hint}"));
    }
    if let Some(mode) = auth.client_auth.as_deref() {
        if mode != "basic" && mode != "post" {
            return Err(format!(
                "auth.clientAuth {mode:?} is not supported; use basic or post"
            ));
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
        // published filter. With published=true this is the template's
        // *active* version (DEF-016) — what new uploads use — even when a
        // newer published version or a draft exists.
        sqlx::query_as(
            "SELECT DISTINCT ON (t.template_key) t.id, t.org_id, t.template_key, t.version, t.name, t.schema_json, t.published, t.created_by, t.created_at
             FROM rule_templates t
             LEFT JOIN template_active_versions a ON a.org_id = t.org_id AND a.template_key = t.template_key
             WHERE t.org_id = $1 AND ($2::bool IS NULL OR t.published = $2)
             ORDER BY t.template_key,
                      CASE WHEN $2 IS TRUE AND a.rule_template_id = t.id THEN 0 ELSE 1 END,
                      t.version DESC
             LIMIT $3",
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

    crate::template_versions::audit_version_event(
        &state.db,
        claims.org,
        &claims.sub,
        &row,
        "create",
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
    crate::template_versions::audit_version_event(
        &state.db,
        claims.org,
        &claims.sub,
        &row,
        "create_version",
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
    crate::template_versions::audit_version_event(
        &state.db,
        claims.org,
        &claims.sub,
        &row,
        "publish",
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
            "tokenUrl",
        );
        rejected(
            json!({"type": "http", "method": "POST", "url": "https://x/c",
                   "auth": {"type": "bearer", "secretRef": "../etc"}}),
            "secretRef",
        );
    }

    fn oauth2(auth: Value) -> Value {
        json!({"type": "http", "method": "POST", "url": "https://x/c", "auth": auth})
    }

    #[test]
    fn accepts_oauth2_client_credentials() {
        for auth in [
            json!({"type": "oauth2_client", "tokenUrl": "https://login.example.com/oauth/token",
                   "clientId": "svc", "secretRef": "crm_client_secret"}),
            json!({"type": "oauth2_client", "tokenUrl": "https://login.example.com/oauth/token",
                   "clientId": "svc", "secretRef": "crm_client_secret", "scope": "a b",
                   "audience": "https://api.example.com", "clientAuth": "post"}),
        ] {
            let tpl = validate_template(&template(oauth2(auth.clone()))).expect("valid");
            let back = serde_json::to_value(tpl.destination.unwrap().auth.unwrap()).unwrap();
            assert_eq!(back, auth, "auth round-trips without losing fields");
        }
    }

    #[test]
    fn rejects_incomplete_or_unsafe_oauth2() {
        let base = json!({"type": "oauth2_client", "tokenUrl": "https://login.example.com/t",
                          "clientId": "svc", "secretRef": "s"});
        for (field, needle) in [
            ("tokenUrl", "tokenUrl"),
            ("clientId", "clientId"),
            ("secretRef", "secretRef"),
        ] {
            let mut auth = base.clone();
            auth.as_object_mut().unwrap().remove(field);
            rejected(oauth2(auth), needle);
        }
        let with = |k: &str, v: Value| {
            let mut auth = base.clone();
            auth[k] = v;
            oauth2(auth)
        };
        rejected(
            with("tokenUrl", json!("http://login.example.com/t")),
            "https",
        );
        rejected(
            with("tokenUrl", json!("https://u:p@login.example.com/t")),
            "credentials",
        );
        rejected(with("tokenUrl", json!("not a url")), "tokenUrl");
        rejected(with("clientAuth", json!("jwt")), "clientAuth");
        rejected(with("clientId", json!("")), "clientId");
    }

    #[test]
    fn http_token_url_needs_private_destinations() {
        use crate::rule_template_types::Auth;
        let auth: Auth = serde_json::from_value(json!({"type": "oauth2_client",
            "tokenUrl": "http://destination-fixture:8099/oauth/token", "clientId": "svc", "secretRef": "s"}))
        .unwrap();
        assert!(super::validate_auth(&auth, false)
            .unwrap_err()
            .contains("ALLOW_PRIVATE_DESTINATIONS"));
        assert!(super::validate_auth(&auth, true).is_ok());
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

    #[test]
    fn accepts_identity_and_lookups() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../packages/rule-schema/fixtures/golden_relationships.json"
        ))
        .unwrap();
        let tpl = validate_template(&golden).expect("golden relationships template is valid");
        assert_eq!(tpl.identity.unwrap().entity, "subscription");

        // Lookups in path, query and header values, and in a pipeline input.
        let mut t = template(
            json!({"type": "http", "method": "POST", "url": "https://x/c/{p}",
            "pathParams": {"p": {"$lookup": {"entity": "customer", "key": {"$from": "id"}}}},
            "queryParams": {"q": {"$lookup": {"entity": "customer", "key": "fixed", "optional": true}}},
            "headers": {"X-Parent": {"$lookup": {"entity": "customer", "key": [{"$literal": "eu"}, {"$from": "id"}]}}}}),
        );
        t["mapping"]["payload"]["parent"] = json!({"$lookup": {"entity": "customer", "key": {"$from": "id"}}, "$steps": [{"fn": "builtin.trim"}]});
        t["identity"] = json!({"entity": "order", "key": {"$from": "id"}, "idPath": "$.id", "onDuplicate": "first_wins"});
        validate_template(&t).expect("valid");
    }

    #[test]
    fn rejects_unusable_identity_and_lookups() {
        let reject = |tpl: Value, needle: &str| {
            let err = validate_template(&tpl).expect_err("rejected");
            assert!(err.to_string().contains(needle), "{err} vs {needle:?}");
        };
        let with_identity = |id: Value| {
            let mut t = template(json!({"type": "http", "method": "POST", "url": "https://x/c"}));
            t["identity"] = id;
            t
        };
        reject(
            with_identity(json!({"entity": "customer", "key": {"$from": "id"}})),
            "idPath",
        );
        reject(
            with_identity(
                json!({"entity": "customer", "key": {"$from": "id"}, "idPath": "$.id", "step": "nope"}),
            ),
            "not a step",
        );
        reject(
            with_identity(
                json!({"entity": "customer", "key": {"$fromResponse": "main", "path": "$.id"}, "idPath": "$.id"}),
            ),
            "identity",
        );
        reject(
            with_identity(
                json!({"entity": "customer", "key": {"$from": "id"}, "idPath": "$.id", "onDuplicate": "random"}),
            ),
            "identity",
        );
        reject(
            with_identity(json!({"entity": "9bad", "key": "x", "idPath": "$.id"})),
            "identity",
        );
        // A business key comes from the source row only.
        reject(
            with_payload(
                json!({"p": {"$lookup": {"entity": "customer", "key": {"$py": "row['id']"}}}}),
            ),
            "payload",
        );
        reject(
            with_payload(
                json!({"p": {"$lookup": {"entity": "customer", "key": {"$from": "id"}, "field": "name"}}}),
            ),
            "payload",
        );
        reject(
            with_payload(
                json!({"p": {"$lookup": {"entity": "customer", "key": {"$from": "id"}, "path": "$.x"}}}),
            ),
            "payload",
        );
        reject(
            with_payload(json!({"p": {"$lookup": {"entity": "customer"}}})),
            "payload",
        );
        reject(
            with_payload(
                json!({"p": {"$from": "id", "$lookup": {"entity": "customer", "key": "k"}, "$steps": []}}),
            ),
            "payload",
        );
        reject(
            template(
                json!({"type": "http", "method": "POST", "url": "https://x/c",
                "headers": {"X": {"$lookup": {"entity": "customer", "key": {"$from": "id"}, "extra": 1}}}}),
            ),
            "headers",
        );
    }

    #[test]
    fn lookup_and_crypto_combine_only_as_a_pipeline() {
        // Supported: decrypt a ciphertext held in the parent's receipt.
        validate_template(&with_payload(json!({"country": {
            "$lookup": {"entity": "customer", "key": {"$from": "id"}, "field": "receipt", "path": "$.country"},
            "$steps": [{"$crypto": {"op": "decrypt", "keyRef": "pii"}}]
        }})))
        .expect("a $lookup pipeline ending in $crypto is valid");

        let err = validate_template(&with_payload(json!({"x": {
            "$crypto": {"op": "encrypt", "keyRef": "pii", "$lookup": {"entity": "customer", "key": {"$from": "id"}}}
        }})))
        .expect_err("standalone $crypto with $lookup input");
        assert!(
            err.to_string()
                .contains("$crypto cannot read a $lookup directly"),
            "{err}"
        );

        let err = validate_template(&template(
            json!({"type": "http", "method": "POST", "url": "https://x/c/{p}",
            "pathParams": {"p": {"$lookup": {"entity": "customer",
                "key": {"$crypto": {"op": "encrypt", "keyRef": "pii", "$from": "id"}}}}}}),
        ))
        .expect_err("a $lookup key cannot be $crypto");
        assert!(
            err.to_string().contains("cannot be a $crypto value"),
            "{err}"
        );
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

    #[test]
    fn accepts_crypto_steps() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../packages/rule-schema/fixtures/golden_crypto.json"
        ))
        .unwrap();
        let tpl = validate_template(&golden).expect("golden crypto fixture is valid");
        let back = serde_json::to_value(&tpl).unwrap();
        assert_eq!(back, golden, "crypto template must round-trip unchanged");
        validate_template(&with_payload(json!({
            "a": {"$crypto": {"op": "encrypt", "keyRef": "k", "$from": "id"}},
            "b": {"x": [{"$crypto": {"op": "tokenize", "keyRef": "k.v-1", "format": "token", "$from": "id"}}]},
            "c": {"$from": "id", "$steps": [{"fn": "builtin.trim"}, {"$crypto": {"op": "encrypt", "keyRef": "k"}}]},
            "d": {"$literal": {"$crypto": "data, not a step"}}
        })))
        .expect("crypto nodes are valid");
    }

    #[test]
    fn rejects_malformed_crypto_steps() {
        for (node, needle) in [
            (
                json!({"$crypto": {"op": "hash", "keyRef": "k", "$from": "id"}}),
                "payload",
            ),
            (
                json!({"$crypto": {"op": "encrypt", "keyRef": "k", "$from": "id", "extra": 1}}),
                "payload",
            ),
            (
                json!({"$crypto": {"op": "encrypt", "keyRef": "k", "$fromResponse": "main"}}),
                "payload",
            ),
            (
                json!({"$crypto": {"op": "encrypt", "keyRef": "k"}}),
                "payload",
            ),
            (
                json!({"$from": "id", "$steps": [{"$crypto": {"op": "encrypt", "keyRef": "k"}}, {"fn": "builtin.trim"}]}),
                "last step",
            ),
            (
                json!({"$from": "id", "$steps": [{"$crypto": {"op": "encrypt", "keyRef": "k", "$from": "id"}}]}),
                "payload",
            ),
        ] {
            let err = validate_template(&with_payload(json!({"x": node.clone()})))
                .expect_err(&format!("{node} should be rejected"));
            assert!(err.to_string().contains(needle), "{needle}: {err}");
        }
    }
}
