//! Dry-run preview endpoint. Renders up to [`MAX_PREVIEW_ROWS`] sample rows
//! through the same path a job uses — preprocessing and `$py` expressions in
//! the isolated Python transform worker, `$from`/`$literal`/`$fromResponse`
//! in the orchestrator's renderer — by running `PreviewWorkflow` via the
//! bridge. Nothing is ever sent to a destination.
//!
//! `$fromResponse` reads from caller-supplied fixture responses (`responses`
//! for every row, `row_responses` per row, or a saved fixture). A reference
//! to a step without a fixture renders as a labelled placeholder listed in
//! the step's `placeholders`.
//!
//! Without a configured bridge (isolated development) the API falls back to
//! a local renderer that cannot run Python or read fixtures; the response
//! says so with `engine: "local-placeholder"` and every substituted value is
//! listed as a placeholder.

use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::routes::fixtures::{load_fixture, Fixture};
use crate::routes::templates::validate_template;
use crate::state::AppState;
use crate::temporal::WorkflowFailed;

/// Rows previewed per request; extra rows are ignored and flagged.
pub const MAX_PREVIEW_ROWS: usize = 20;
/// Upper bound on one preview's run time (sandbox calls included).
const PREVIEW_TIMEOUT_SECS: u64 = 90;
const MAX_MISMATCHES: usize = 20;

pub fn router() -> Router<AppState> {
    Router::new().route("/dry-run", post(dry_run))
}

#[derive(Deserialize, Default)]
pub struct DryRunRequest {
    pub template: Value,
    #[serde(default)]
    pub rows: Vec<Value>,
    /// `{stepName: response body}` standing in for each step's reply.
    #[serde(default)]
    pub responses: Map<String, Value>,
    /// Per-row overrides of `responses`, aligned with `rows`.
    #[serde(default)]
    pub row_responses: Vec<Value>,
    /// Expected payloads per row, `{stepName: payload}`, aligned with `rows`.
    #[serde(default)]
    pub expected: Vec<Value>,
    /// Saved fixture supplying rows/responses/expected (request fields that
    /// are non-empty take precedence).
    pub fixture_id: Option<i64>,
}

/// Everything a preview needs, after fixtures are applied.
#[derive(Debug, Clone, Default)]
pub struct PreviewSpec {
    pub template: Value,
    pub rows: Vec<Value>,
    pub responses: Map<String, Value>,
    pub row_responses: Vec<Value>,
    pub expected: Vec<Value>,
}

impl PreviewSpec {
    pub fn from_fixture(template: Value, f: &Fixture) -> Self {
        Self {
            template,
            rows: f.rows.as_array().cloned().unwrap_or_default(),
            responses: f.responses.as_object().cloned().unwrap_or_default(),
            row_responses: f.row_responses.as_array().cloned().unwrap_or_default(),
            expected: f.expected.as_array().cloned().unwrap_or_default(),
        }
    }
}

async fn dry_run(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<DryRunRequest>,
) -> ApiResult<impl IntoResponse> {
    // A preview executes the template's Python in the sandbox tier, so it is
    // limited to the roles that author templates.
    require_role(&claims, &["admin", "editor"])?;
    let mut spec = PreviewSpec {
        template: req.template,
        ..Default::default()
    };
    if let Some(id) = req.fixture_id {
        let f = load_fixture(&state.db, claims.org, id).await?;
        spec = PreviewSpec::from_fixture(spec.template, &f);
    }
    if !req.rows.is_empty() {
        spec.rows = req.rows;
    }
    if !req.responses.is_empty() {
        spec.responses = req.responses;
    }
    if !req.row_responses.is_empty() {
        spec.row_responses = req.row_responses;
    }
    if !req.expected.is_empty() {
        spec.expected = req.expected;
    }
    Ok(Json(run_preview(&state, claims.org, spec).await?))
}

/// Run a preview and shape the API response (see module docs).
pub async fn run_preview(state: &AppState, org: i64, spec: PreviewSpec) -> ApiResult<Value> {
    validate_template(&spec.template).map_err(|e| match e {
        ApiError::ValidationFailed(msg) => {
            ApiError::ValidationFailed(format!("template cannot be previewed yet: {msg}"))
        }
        other => other,
    })?;
    for (i, row) in spec.rows.iter().enumerate() {
        if !row.is_object() {
            return Err(ApiError::BadRequest(format!(
                "rows[{i}] must be a JSON object"
            )));
        }
    }
    let row_responses = normalize_row_responses(&spec.row_responses)?;
    let truncated = spec.rows.len() > MAX_PREVIEW_ROWS;
    let rows: Vec<Value> = spec.rows.into_iter().take(MAX_PREVIEW_ROWS).collect();
    let steps = step_names(&spec.template);

    let input = json!({
        // Scopes the Python library modules field pipelines use.
        "orgId": org,
        "template": spec.template,
        "rows": rows,
        "responses": spec.responses,
        "rowResponses": row_responses,
    });
    let workflow_id = format!("preview-{org}-{}", uuid::Uuid::new_v4());
    let result = state
        .temporal
        .execute_workflow(
            &workflow_id,
            "PreviewWorkflow",
            &input,
            PREVIEW_TIMEOUT_SECS,
        )
        .await
        .map_err(|e| match e.downcast_ref::<WorkflowFailed>() {
            Some(WorkflowFailed(msg)) => {
                ApiError::ValidationFailed(format!("preview failed: {msg}"))
            }
            None => ApiError::External(format!("preview: {e}")),
        })?;

    let mut warnings = Vec::new();
    let result = match result {
        Some(r) => r,
        None => {
            warnings.push(
                "The orchestrator bridge is not configured, so Python expressions and step \
                 responses were not evaluated; those values are placeholders."
                    .to_string(),
            );
            local_preview(&spec.template, &rows)
        }
    };
    if truncated {
        warnings.push(format!(
            "Only the first {MAX_PREVIEW_ROWS} rows were previewed."
        ));
    }

    let row_results = result
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut body = json!({
        "engine": result.get("engine").cloned().unwrap_or(json!("transform-worker")),
        "python_evaluated": result.get("python_evaluated").cloned().unwrap_or(json!(false)),
        "truncated": truncated,
        "rows": row_results,
        "previews": legacy_previews(&row_results, steps.len()),
        "warnings": warnings,
    });
    if !spec.expected.is_empty() {
        body["expectations"] = compare_expected(&row_results, &spec.expected);
    }
    Ok(body)
}

fn normalize_row_responses(items: &[Value]) -> ApiResult<Vec<Value>> {
    items
        .iter()
        .enumerate()
        .map(|(i, v)| match v {
            Value::Null => Ok(json!({})),
            Value::Object(_) => Ok(v.clone()),
            _ => Err(ApiError::BadRequest(format!(
                "row_responses[{i}] must be an object of step responses or null"
            ))),
        })
        .collect()
}

fn step_names(template: &Value) -> Vec<String> {
    match template.get("steps").and_then(Value::as_array) {
        Some(steps) => steps
            .iter()
            .map(|s| {
                s.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("step")
                    .to_string()
            })
            .collect(),
        None => vec!["main".to_string()],
    }
}

/// The pre-P2 response shape: the payload for single-step templates,
/// `{"steps": [{step, payload}]}` otherwise. Rows that failed preprocessing
/// show `{"error": ...}`.
fn legacy_previews(rows: &[Value], step_count: usize) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            if let Some(err) = row.get("error").and_then(Value::as_str) {
                return json!({"error": err});
            }
            let steps: Vec<Value> = row
                .get("steps")
                .and_then(Value::as_array)
                .map(|s| {
                    s.iter()
                        .map(|st| json!({"step": st["step"], "payload": st["payload"]}))
                        .collect()
                })
                .unwrap_or_default();
            if step_count == 1 && steps.len() == 1 {
                steps[0]["payload"].clone()
            } else {
                json!({"steps": steps})
            }
        })
        .collect()
}

/// Compare rendered payloads with expected ones. Rows/steps without an
/// expectation are not checked.
pub fn compare_expected(rows: &[Value], expected: &[Value]) -> Value {
    let mut checked = 0usize;
    let mut failures = Vec::new();
    for (i, exp) in expected.iter().enumerate() {
        let Some(exp) = exp.as_object() else { continue };
        let row = rows.get(i);
        for (step, want) in exp {
            checked += 1;
            let got = row
                .and_then(|r| r.get("steps"))
                .and_then(Value::as_array)
                .and_then(|s| s.iter().find(|st| st["step"] == json!(step)))
                .map(|st| st["payload"].clone());
            let Some(got) = got else {
                failures.push(json!({
                    "row": i, "step": step,
                    "mismatches": [{"path": "$", "expected": want, "actual": null,
                                    "note": "step was not rendered for this row"}],
                }));
                continue;
            };
            let mut mismatches = Vec::new();
            diff_values("$", want, &got, &mut mismatches);
            if !mismatches.is_empty() {
                failures.push(json!({"row": i, "step": step, "mismatches": mismatches}));
            }
        }
    }
    json!({
        "checked": checked,
        "passed": checked - failures.len(),
        "failed": failures,
    })
}

fn diff_values(path: &str, want: &Value, got: &Value, out: &mut Vec<Value>) {
    if out.len() >= MAX_MISMATCHES {
        return;
    }
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => {
            let mut keys: Vec<&String> = w.keys().chain(g.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let p = format!("{path}.{k}");
                match (w.get(k), g.get(k)) {
                    (Some(a), Some(b)) => diff_values(&p, a, b, out),
                    (a, b) => out.push(json!({"path": p, "expected": a, "actual": b})),
                }
            }
        }
        (Value::Array(w), Value::Array(g)) if w.len() == g.len() => {
            for (i, (a, b)) in w.iter().zip(g).enumerate() {
                diff_values(&format!("{path}[{i}]"), a, b, out);
            }
        }
        (a, b) if a == b => {}
        // 1 and 1.0 are the same JSON number for a destination.
        (Value::Number(a), Value::Number(b)) if a.as_f64() == b.as_f64() => {}
        (a, b) => out.push(json!({"path": path, "expected": a, "actual": b})),
    }
}

// ---------------------------------------------------------------------------
// Local fallback (no bridge): structurally the same response, but Python and
// response references are placeholders.

fn local_preview(template: &Value, rows: &[Value]) -> Value {
    let steps = extract_steps(template);
    let out: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let steps: Vec<Value> = steps
                .iter()
                .map(|(name, method, mapping)| {
                    let mut placeholders = Vec::new();
                    let payload = mapping.as_ref().map(|m| {
                        let mut out = Map::new();
                        for (k, v) in m {
                            out.insert(k.clone(), resolve(v, row, k, &mut placeholders));
                        }
                        Value::Object(out)
                    });
                    json!({
                        "step": name,
                        "method": method,
                        "payload": payload,
                        "placeholders": placeholders,
                        "response_source": "none",
                    })
                })
                .collect();
            json!({"index": i, "input": row, "steps": steps})
        })
        .collect();
    json!({"engine": "local-placeholder", "python_evaluated": false, "rows": out})
}

type StepParts = (String, Value, Option<Map<String, Value>>);

fn extract_steps(template: &Value) -> Vec<StepParts> {
    let parts = |s: &Value, default: &str| -> StepParts {
        let name = s
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string();
        let method = s
            .get("destination")
            .and_then(|d| d.get("method"))
            .cloned()
            .unwrap_or(Value::Null);
        let mapping = s
            .get("mapping")
            .and_then(|m| m.get("payload"))
            .and_then(Value::as_object)
            .cloned();
        (name, method, mapping)
    };
    match template.get("steps").and_then(Value::as_array) {
        Some(steps) => steps.iter().map(|s| parts(s, "step")).collect(),
        None => vec![parts(template, "main")],
    }
}

/// The same text the orchestrator's preview shows for a `$crypto` value.
pub(crate) fn crypto_placeholder(op: &str, key_ref: &str) -> String {
    let verb = match op {
        "encrypt" => "encrypted",
        "decrypt" => "decrypted",
        "tokenize" => "tokenized",
        "detokenize" => "detokenized",
        other => other,
    };
    format!("<{verb} with {key_ref}>")
}

fn resolve(template: &Value, row: &Value, location: &str, ph: &mut Vec<Value>) -> Value {
    if let Some(obj) = template.as_object() {
        if let Some(steps) = obj.get("$steps").and_then(Value::as_array) {
            let text = format!(
                "<placeholder: {} transformation step(s) not evaluated>",
                steps.len()
            );
            ph.push(json!({"location": location, "step": "", "path": "", "text": text}));
            return Value::String(text);
        }
        if let Some(spec) = obj.get("$crypto") {
            // Never run crypto in a preview: a labelled placeholder instead.
            let op = spec.get("op").and_then(Value::as_str).unwrap_or("crypto");
            let key = spec.get("keyRef").and_then(Value::as_str).unwrap_or("?");
            let text = crypto_placeholder(op, key);
            ph.push(json!({"location": location, "step": "", "path": "", "text": text}));
            return Value::String(text);
        }
        if let Some(field) = obj.get("$from").and_then(Value::as_str) {
            return row.get(field).cloned().unwrap_or(Value::Null);
        }
        if let Some(expr) = obj.get("$py").and_then(Value::as_str) {
            let text = format!("<placeholder: python not evaluated: {expr}>");
            ph.push(json!({"location": location, "step": "", "path": "", "text": text}));
            return Value::String(text);
        }
        if let Some(body) = obj.get("$lookup") {
            // A preview never reads the business-key map (ADR 0009).
            let entity = body.get("entity").and_then(Value::as_str).unwrap_or("");
            let text = format!("<placeholder: destination id of the migrated {entity} record>");
            ph.push(json!({"location": location, "step": "$lookup", "path": entity, "text": text}));
            return Value::String(text);
        }
        if let Some(step) = obj.get("$fromResponse").and_then(Value::as_str) {
            let path = obj.get("path").and_then(Value::as_str).unwrap_or("$");
            let text = format!("<placeholder: response of {step} at {path}>");
            ph.push(json!({"location": location, "step": step, "path": path, "text": text}));
            return Value::String(text);
        }
        if let Some(lit) = obj.get("$literal") {
            return lit.clone();
        }
        let mut out = Map::new();
        for (k, v) in obj {
            out.insert(k.clone(), resolve(v, row, &format!("{location}.{k}"), ph));
        }
        return Value::Object(out);
    }
    if let Some(arr) = template.as_array() {
        return Value::Array(
            arr.iter()
                .enumerate()
                .map(|(i, v)| resolve(v, row, &format!("{location}[{i}]"), ph))
                .collect(),
        );
    }
    template.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expectations_report_paths_that_differ() {
        let rows = vec![json!({"steps": [
            {"step": "a", "payload": {"x": 1, "y": {"z": "got"}, "n": 2.0}},
        ]})];
        let expected = vec![json!({"a": {"x": 1, "y": {"z": "want"}, "n": 2, "w": true}})];
        let out = compare_expected(&rows, &expected);
        assert_eq!(out["checked"], 1);
        assert_eq!(out["passed"], 0);
        let paths: Vec<&str> = out["failed"][0]["mismatches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["$.w", "$.y.z"]);
    }

    #[test]
    fn expectations_pass_and_flag_unrendered_steps() {
        let rows = vec![json!({"steps": [{"step": "a", "payload": {"x": [1, 2]}}]})];
        let ok = compare_expected(&rows, &[json!({"a": {"x": [1, 2]}})]);
        assert_eq!(ok["passed"], 1);
        let missing = compare_expected(&rows, &[json!({"b": {}})]);
        assert_eq!(missing["failed"][0]["step"], "b");
    }

    #[test]
    fn legacy_shape_is_flat_for_single_step() {
        let rows = vec![
            json!({"steps": [{"step": "main", "payload": {"a": 1}}]}),
            json!({"error": "preprocess failed", "steps": []}),
        ];
        assert_eq!(
            legacy_previews(&rows, 1),
            vec![json!({"a": 1}), json!({"error": "preprocess failed"})]
        );
    }

    #[test]
    fn local_fallback_labels_every_placeholder() {
        let tpl = json!({"steps": [
            {"name": "a", "destination": {"method": "POST"}, "mapping": {"payload": {
                "e": {"$from": "email"}, "p": {"$py": "row['x']"}, "lit": {"$literal": 3}}}},
            {"name": "b", "destination": {"method": "POST"}, "mapping": {"payload": {
                "id": {"$fromResponse": "a", "path": "$.id"}}}}
        ]});
        let out = local_preview(&tpl, &[json!({"email": "a@x"})]);
        assert_eq!(out["engine"], "local-placeholder");
        let steps = &out["rows"][0]["steps"];
        assert_eq!(steps[0]["payload"]["e"], "a@x");
        assert_eq!(steps[0]["payload"]["lit"], 3);
        assert_eq!(steps[0]["placeholders"][0]["location"], "p");
        assert_eq!(
            steps[1]["payload"]["id"],
            "<placeholder: response of a at $.id>"
        );
        assert_eq!(steps[1]["placeholders"][0]["step"], "a");
    }

    #[test]
    fn row_responses_must_be_objects() {
        assert!(normalize_row_responses(&[json!(null), json!({"a": {}})]).is_ok());
        assert!(normalize_row_responses(&[json!([1])]).is_err());
    }
}
