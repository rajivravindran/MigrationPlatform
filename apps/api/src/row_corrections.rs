//! Source corrections for failed rows of test executions (UX-04 / BL-004).
//!
//! Pure rules, kept apart from the HTTP layer so they are unit-tested:
//!
//! - [`apply_edits`] validates edited values against the record being
//!   corrected and the template's declared source schema.
//! - [`plan_retry`] decides which steps a retry runs, which earlier results it
//!   may reuse, and renders the payload each step will send, mirroring the
//!   orchestrator's renderer (`internal/template/destination.go`).
//!
//! Retry policy. `resume` (the default) keeps the result of an earlier
//! succeeded step only when the correction cannot have changed what that
//! step sent: none of the source fields it reads changed since the input
//! revision it ran with, it evaluates no Python (`$py` may read any field),
//! and every response it reads comes from another reused step. When any
//! succeeded step is affected, `resume` is refused and the caller must choose
//! `restart`, which re-sends every step from the first one with the edited
//! input (an explicit decision to apply those earlier effects again).

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::error::{ApiError, ApiResult};

pub const EXECUTION_STANDARD: &str = "standard";
pub const EXECUTION_TEST: &str = "test";

/// Longest accepted string value in a correction.
pub const MAX_STRING_LEN: usize = 32 * 1024;
/// Largest accepted corrected record, serialized.
pub const MAX_ROW_BYTES: usize = 256 * 1024;
/// The error for a correction that changes nothing.
pub const NO_CHANGE: &str = "no values were changed";

pub fn parse_execution_mode(requested: Option<&str>) -> ApiResult<&'static str> {
    match requested {
        None | Some(EXECUTION_STANDARD) => Ok(EXECUTION_STANDARD),
        Some(EXECUTION_TEST) => Ok(EXECUTION_TEST),
        Some(other) => Err(ApiError::BadRequest(format!(
            "execution_mode must be \"standard\" or \"test\", not {other:?}"
        ))),
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FieldError {
    /// The column the error is about; empty for the record as a whole.
    pub field: String,
    pub message: String,
}

impl FieldError {
    fn new(field: &str, message: impl Into<String>) -> Self {
        FieldError {
            field: field.to_string(),
            message: message.into(),
        }
    }
}

/// The template's declared source fields (`source.schema`), name → type.
pub fn declared_fields(template: &Value) -> BTreeMap<String, String> {
    template
        .pointer("/source/schema")
        .and_then(Value::as_array)
        .map(|fields| {
            fields
                .iter()
                .filter_map(|f| {
                    Some((
                        f.get("name")?.as_str()?.to_string(),
                        f.get("type")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the template preprocesses rows: the stored record (and so the
/// values a correction edits) is then the preprocessed one, and a retry does
/// not preprocess again.
pub fn has_preprocess(template: &Value) -> bool {
    template
        .get("preprocess")
        .and_then(Value::as_array)
        .is_some_and(|p| !p.is_empty())
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "empty",
        Value::Bool(_) => "true/false",
        Value::Number(_) => "number",
        Value::String(_) => "text",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

fn check_declared_type(declared: &str, v: &Value) -> Option<String> {
    let ok = match declared {
        "string" => v.is_string(),
        "integer" => match v {
            Value::Number(n) => n.is_i64() || n.is_u64(),
            Value::String(s) => {
                let s = s.trim();
                !s.is_empty()
                    && s.trim_start_matches('-')
                        .chars()
                        .all(|c| c.is_ascii_digit())
            }
            _ => false,
        },
        "number" => match v {
            Value::Number(_) => true,
            Value::String(s) => s.trim().parse::<f64>().is_ok_and(f64::is_finite),
            _ => false,
        },
        "boolean" => match v {
            Value::Bool(_) => true,
            Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "false"),
            _ => false,
        },
        "datetime" => v.as_str().is_some_and(|s| {
            let s = s.trim();
            chrono::DateTime::parse_from_rfc3339(s).is_ok()
                || chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        }),
        "object" => v.is_object(),
        _ => true,
    };
    (!ok).then(|| match declared {
        "datetime" => "must be a date (YYYY-MM-DD) or an RFC 3339 timestamp".to_string(),
        "integer" => "must be a whole number".to_string(),
        "boolean" => "must be true or false".to_string(),
        other => format!("must be a {other} value"),
    })
}

/// A corrected record and the columns that changed.
pub type Corrected = (Map<String, Value>, Vec<String>);

/// Apply `values` to `base`, the input revision being corrected. Only
/// existing columns may be edited, a non-empty value keeps its JSON kind
/// (text stays text), declared source types are enforced, and at least one
/// value must change. Returns the corrected record and the changed columns.
pub fn apply_edits(
    base: &Map<String, Value>,
    values: &Map<String, Value>,
    declared: &BTreeMap<String, String>,
) -> Result<Corrected, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut next = base.clone();
    let mut changed = Vec::new();
    for (field, value) in values {
        let Some(original) = base.get(field) else {
            errors.push(FieldError::new(field, "is not a column of this record"));
            continue;
        };
        if value == original {
            continue;
        }
        if !value.is_null() && !original.is_null() && kind(value) != kind(original) {
            errors.push(FieldError::new(
                field,
                format!(
                    "must be {} like the original value, not {}",
                    kind(original),
                    kind(value)
                ),
            ));
            continue;
        }
        if let Some(s) = value.as_str() {
            if s.len() > MAX_STRING_LEN {
                errors.push(FieldError::new(
                    field,
                    format!("is longer than {MAX_STRING_LEN} bytes"),
                ));
                continue;
            }
        }
        if !value.is_null() {
            if let Some(msg) = declared
                .get(field)
                .and_then(|t| check_declared_type(t, value))
            {
                errors.push(FieldError::new(field, msg));
                continue;
            }
        }
        next.insert(field.clone(), value.clone());
        changed.push(field.clone());
    }
    if errors.is_empty() && changed.is_empty() {
        errors.push(FieldError::new("", NO_CHANGE));
    }
    if errors.is_empty() {
        let size = serde_json::to_vec(&next).map(|b| b.len()).unwrap_or(0);
        if size > MAX_ROW_BYTES {
            errors.push(FieldError::new(
                "",
                format!("the corrected record is larger than {MAX_ROW_BYTES} bytes"),
            ));
        }
    }
    if errors.is_empty() {
        Ok((next, changed))
    } else {
        Err(errors)
    }
}

/// Columns whose values differ between two records (either side missing
/// counts as a difference).
pub fn changed_fields(a: &Map<String, Value>, b: &Map<String, Value>) -> BTreeSet<String> {
    a.keys()
        .chain(b.keys())
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect()
}

/// One step of the template, normalized like `RuleTemplate::execution_steps`.
#[derive(Debug, Clone)]
pub struct TemplateStep {
    pub name: String,
    pub raw: Value,
}

pub fn template_steps(template: &Value) -> Vec<TemplateStep> {
    if let Some(steps) = template.get("steps").and_then(Value::as_array) {
        if !steps.is_empty() {
            return steps
                .iter()
                .map(|s| TemplateStep {
                    name: s
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("step")
                        .to_string(),
                    raw: s.clone(),
                })
                .collect();
        }
    }
    vec![TemplateStep {
        name: "main".to_string(),
        raw: json!({
            "name": "main",
            "mapping": template.get("mapping").cloned().unwrap_or(Value::Null),
            "destination": template.get("destination").cloned().unwrap_or(Value::Null),
        }),
    }]
}

/// What a step reads: source fields, all fields (Python), earlier responses.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StepDeps {
    pub fields: BTreeSet<String>,
    pub all_fields: bool,
    pub responses: BTreeSet<String>,
}

fn collect_deps(v: &Value, deps: &mut StepDeps) {
    match v {
        Value::Object(o) => {
            if let Some(f) = o.get("$from").and_then(Value::as_str) {
                deps.fields.insert(f.to_string());
            } else if let Some(step) = o.get("$fromResponse").and_then(Value::as_str) {
                deps.responses.insert(step.to_string());
            } else if o.contains_key("$literal") {
            } else if o.get("$py").is_some_and(Value::is_string) {
                deps.all_fields = true;
            } else {
                o.values().for_each(|x| collect_deps(x, deps));
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_deps(x, deps)),
        _ => {}
    }
}

pub fn step_deps(step: &Value) -> StepDeps {
    let mut deps = StepDeps::default();
    let d = step.get("destination").unwrap_or(&Value::Null);
    for v in [
        step.pointer("/mapping/payload"),
        d.get("pathParams"),
        d.get("queryParams"),
        d.get("headers"),
        d.get("idempotencyKey"),
        d.pointer("/delivery/lookup/pathParams"),
        d.pointer("/delivery/lookup/queryParams"),
        d.pointer("/delivery/lookup/headers"),
    ]
    .into_iter()
    .flatten()
    {
        collect_deps(v, &mut deps);
    }
    deps
}

/// A step outcome persisted for the row (`job_row_steps`).
#[derive(Debug, Clone, Default)]
pub struct PersistedStep {
    pub step_name: String,
    pub status: String,
    pub request_url: Option<String>,
    pub request_json: Option<Value>,
    pub response_json: Option<Value>,
    pub input_revision: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RetryMode {
    Resume,
    Restart,
}

impl RetryMode {
    pub fn parse(s: Option<&str>) -> ApiResult<Self> {
        match s {
            None | Some("resume") => Ok(RetryMode::Resume),
            Some("restart") => Ok(RetryMode::Restart),
            Some(other) => Err(ApiError::BadRequest(format!(
                "mode must be \"resume\" or \"restart\", not {other:?}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RetryMode::Resume => "resume",
            RetryMode::Restart => "restart",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepAction {
    /// Earlier result kept; nothing is sent.
    Reuse,
    /// Rendered from the edited input and sent.
    Send,
    /// Succeeded before and is sent again (restart).
    Resend,
    /// Succeeded before, but the correction changed what it would send; a
    /// resume cannot keep it and must not silently resend it.
    Blocked,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepPlan {
    pub step_index: usize,
    pub step_name: String,
    pub method: Option<String>,
    pub action: StepAction,
    pub previous_status: Option<String>,
    /// Edited columns (or earlier re-run steps) that change this step.
    pub affected_by: Vec<String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub payload: Value,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RetryPlan {
    pub mode: RetryMode,
    pub steps: Vec<StepPlan>,
    /// Steps whose earlier results this retry keeps (sent to the workflow).
    pub reuse_steps: Vec<String>,
    /// Whether a resume is possible for this input at all.
    pub resume_allowed: bool,
    pub resume_blocked_reason: Option<String>,
    /// Render errors in steps that would be sent. A plan with errors cannot
    /// be dispatched.
    pub errors: Vec<String>,
}

impl RetryPlan {
    pub fn dispatchable(&self) -> bool {
        self.errors.is_empty() && (self.mode == RetryMode::Restart || self.resume_allowed)
    }
}

/// Plan a retry of `row` (the input revision to dispatch). `revisions` maps
/// stored input revisions to their records (0 is the record as read); a
/// succeeded step is compared with the revision it ran with, and when that
/// revision is unknown every field counts as changed.
pub fn plan_retry(
    template: &Value,
    row: &Map<String, Value>,
    persisted: &[PersistedStep],
    revisions: &BTreeMap<i32, Map<String, Value>>,
    mode: RetryMode,
) -> RetryPlan {
    let steps = template_steps(template);
    let succeeded: BTreeMap<&str, &PersistedStep> = persisted
        .iter()
        .filter(|s| s.status == "succeeded")
        .map(|s| (s.step_name.as_str(), s))
        .collect();

    // Decide reuse first (an affected step makes every later reader of its
    // response affected too), then render with the reused responses.
    let mut reused: BTreeSet<String> = BTreeSet::new();
    let mut runs: BTreeSet<String> = BTreeSet::new();
    let mut decisions: Vec<(StepAction, Vec<String>)> = Vec::with_capacity(steps.len());
    for step in &steps {
        let previous = succeeded.get(step.name.as_str());
        let decision = match (mode, previous) {
            (RetryMode::Restart, Some(_)) => (StepAction::Resend, Vec::new()),
            (_, None) => (StepAction::Send, Vec::new()),
            (RetryMode::Resume, Some(prev)) => {
                let deps = step_deps(&step.raw);
                let ran_with = revisions.get(&prev.input_revision.unwrap_or(0));
                let changed = match ran_with {
                    Some(base) => changed_fields(row, base),
                    None => row.keys().cloned().collect(),
                };
                let mut affected: Vec<String> = if deps.all_fields {
                    changed.iter().cloned().collect()
                } else {
                    deps.fields.intersection(&changed).cloned().collect()
                };
                if ran_with.is_none() && !affected.is_empty() {
                    affected = vec!["(input this step ran with is not recorded)".to_string()];
                }
                for r in &deps.responses {
                    if runs.contains(r) {
                        affected.push(format!("response of {r}"));
                    }
                }
                if affected.is_empty() {
                    (StepAction::Reuse, affected)
                } else {
                    (StepAction::Blocked, affected)
                }
            }
        };
        match decision.0 {
            StepAction::Reuse => {
                reused.insert(step.name.clone());
            }
            _ => {
                runs.insert(step.name.clone());
            }
        }
        decisions.push(decision);
    }

    let blocked: Vec<String> = steps
        .iter()
        .zip(&decisions)
        .filter(|(_, (a, _))| *a == StepAction::Blocked)
        .map(|(s, (_, why))| format!("{} ({})", s.name, why.join(", ")))
        .collect();
    let resume_blocked_reason = (!blocked.is_empty()).then(|| {
        format!(
            "the correction changes what earlier succeeded step(s) sent: {}. Their results cannot be reused; retry with mode \"restart\" to send every step again with the corrected values",
            blocked.join("; ")
        )
    });

    let mut ctx = RenderCtx {
        row,
        responses: BTreeMap::new(),
        pending: BTreeSet::new(),
    };
    for s in &steps {
        if reused.contains(&s.name) {
            let resp = succeeded
                .get(s.name.as_str())
                .and_then(|p| p.response_json.clone());
            ctx.responses.insert(s.name.clone(), resp);
        } else {
            ctx.pending.insert(s.name.clone());
        }
    }

    let mut plans = Vec::with_capacity(steps.len());
    let mut errors = Vec::new();
    let mut executed: BTreeSet<String> = BTreeSet::new();
    for (i, (step, (action, affected_by))) in steps.iter().zip(decisions).enumerate() {
        let previous = succeeded.get(step.name.as_str());
        let method = step
            .raw
            .pointer("/destination/method")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut plan = StepPlan {
            step_index: i,
            step_name: step.name.clone(),
            method,
            action,
            previous_status: persisted
                .iter()
                .find(|p| p.step_name == step.name)
                .map(|p| p.status.clone()),
            affected_by,
            url: None,
            headers: BTreeMap::new(),
            payload: Value::Null,
            errors: Vec::new(),
            notes: Vec::new(),
        };
        if action == StepAction::Reuse {
            let prev = previous.expect("reused steps succeeded before");
            plan.url = prev.request_url.clone();
            plan.payload = prev.request_json.clone().unwrap_or(Value::Null);
            plan.notes
                .push("kept from the earlier attempt; not sent again".to_string());
            plans.push(plan);
            continue;
        }
        let rendered = render_step(&step.raw, &ctx, &executed);
        executed.insert(step.name.clone());
        plan.payload = rendered.payload;
        plan.url = rendered.url;
        plan.headers = rendered.headers;
        plan.notes = rendered.notes;
        plan.errors = rendered.errors;
        if action != StepAction::Blocked {
            errors.extend(
                plan.errors
                    .iter()
                    .map(|e| format!("step {}: {e}", step.name)),
            );
        }
        plans.push(plan);
    }

    RetryPlan {
        mode,
        reuse_steps: reused.into_iter().collect(),
        resume_allowed: blocked.is_empty(),
        resume_blocked_reason,
        errors,
        steps: plans,
    }
}

struct RenderCtx<'a> {
    row: &'a Map<String, Value>,
    /// Responses of reused steps (None: an empty or unparsable body).
    responses: BTreeMap<String, Option<Value>>,
    /// Steps sent by this retry: their responses exist only at dispatch.
    pending: BTreeSet<String>,
}

#[derive(Default)]
struct Rendered {
    url: Option<String>,
    headers: BTreeMap<String, String>,
    payload: Value,
    errors: Vec<String>,
    notes: Vec<String>,
}

enum Resolved {
    Value(Value),
    /// Known only at dispatch (a response of a step this retry sends, or a
    /// JSONPath this preview does not evaluate).
    AtDispatch(String),
}

fn render_step(step: &Value, ctx: &RenderCtx, executed: &BTreeSet<String>) -> Rendered {
    let mut out = Rendered::default();
    let mut notes = BTreeSet::new();
    match step.pointer("/mapping/payload") {
        Some(Value::Object(tpl)) => {
            let mut payload = Map::new();
            for (k, v) in tpl {
                match render_value(v, ctx, executed, &mut notes) {
                    Ok(x) => {
                        payload.insert(k.clone(), x);
                    }
                    Err(e) => out.errors.push(format!("payload key {k:?}: {e}")),
                }
            }
            out.payload = Value::Object(payload);
        }
        _ => out.payload = json!({}),
    }
    if let Some(d) = step.get("destination") {
        match render_url(d, ctx, executed, &mut notes) {
            Ok(url) => out.url = Some(url),
            Err(e) => out.errors.push(e),
        }
        if let Some(Value::Object(headers)) = d.get("headers") {
            for (k, expr) in headers {
                match resolve_value_expr(expr, ctx, executed, &mut notes) {
                    Ok(Some(v)) => {
                        out.headers.insert(k.clone(), v);
                    }
                    Ok(None) => {}
                    Err(e) => out.errors.push(format!("header {k:?}: {e}")),
                }
            }
        }
    }
    out.notes = notes.into_iter().collect();
    out
}

fn response_ref(
    step: &str,
    path: &str,
    ctx: &RenderCtx,
    executed: &BTreeSet<String>,
    notes: &mut BTreeSet<String>,
) -> Result<Resolved, String> {
    if ctx.pending.contains(step) && executed.contains(step) {
        notes.insert(format!(
            "values from the response of {step} are known only once it is sent"
        ));
        return Ok(Resolved::AtDispatch(format!(
            "<response of {step}: {path}>"
        )));
    }
    let Some(doc) = ctx.responses.get(step) else {
        return Err(format!(
            "$fromResponse references step {step:?} which has not executed"
        ));
    };
    let Some(doc) = doc else {
        return Err(format!(
            "JSONPath {path:?} matched nothing in response of step {step:?}"
        ));
    };
    match json_path(doc, path) {
        Some(Some(v)) => Ok(Resolved::Value(v.clone())),
        Some(None) => Err(format!(
            "JSONPath {path:?} matched nothing in response of step {step:?}"
        )),
        None => {
            notes.insert(format!(
                "JSONPath {path} is evaluated at dispatch, not in this preview"
            ));
            Ok(Resolved::AtDispatch(format!(
                "<response of {step}: {path}>"
            )))
        }
    }
}

fn render_value(
    tpl: &Value,
    ctx: &RenderCtx,
    executed: &BTreeSet<String>,
    notes: &mut BTreeSet<String>,
) -> Result<Value, String> {
    match tpl {
        Value::Object(o) => {
            if let Some(f) = o.get("$from").and_then(Value::as_str) {
                return Ok(ctx.row.get(f).cloned().unwrap_or(Value::Null));
            }
            if let Some(step) = o.get("$fromResponse").and_then(Value::as_str) {
                let path = o.get("path").and_then(Value::as_str).unwrap_or("");
                return Ok(match response_ref(step, path, ctx, executed, notes)? {
                    Resolved::Value(v) => v,
                    Resolved::AtDispatch(marker) => Value::String(marker),
                });
            }
            if let Some(lit) = o.get("$literal") {
                return Ok(lit.clone());
            }
            if let Some(body) = o.get("$lookup") {
                notes.insert(
                    "$lookup parent records are read from the business-key map at dispatch"
                        .to_string(),
                );
                return Ok(Value::String(lookup_marker(body)));
            }
            if o.get("$py").is_some_and(Value::is_string) {
                notes.insert(
                    "$py expressions are evaluated by the transform worker at dispatch".to_string(),
                );
                return Ok(tpl.clone());
            }
            let mut out = Map::new();
            for (k, v) in o {
                out.insert(k.clone(), render_value(v, ctx, executed, notes)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(a) => a
            .iter()
            .map(|v| render_value(v, ctx, executed, notes))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        other => Ok(other.clone()),
    }
}

/// The visible marker of a `{"$lookup"}` value in a correction preview.
fn lookup_marker(body: &Value) -> String {
    let entity = body.get("entity").and_then(Value::as_str).unwrap_or("");
    format!("<parent {entity}: resolved at dispatch>")
}

fn coerce_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `string | {$from} | {$literal} | {$fromResponse,path}` to a string, like
/// the orchestrator's `resolveValueExpr`: `Ok(None)` for a missing or empty
/// `$from` value.
fn resolve_value_expr(
    expr: &Value,
    ctx: &RenderCtx,
    executed: &BTreeSet<String>,
    notes: &mut BTreeSet<String>,
) -> Result<Option<String>, String> {
    match expr {
        Value::String(s) => Ok(Some(s.clone())),
        Value::Object(o) => {
            if let Some(f) = o.get("$from").and_then(Value::as_str) {
                return Ok(match ctx.row.get(f) {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(coerce_to_string(v)),
                });
            }
            if let Some(lit) = o.get("$literal").and_then(Value::as_str) {
                return Ok(Some(lit.to_string()));
            }
            if let Some(body) = o.get("$lookup") {
                notes.insert(
                    "$lookup parent records are read from the business-key map at dispatch"
                        .to_string(),
                );
                return Ok(Some(lookup_marker(body)));
            }
            if let Some(step) = o.get("$fromResponse").and_then(Value::as_str) {
                let path = o.get("path").and_then(Value::as_str).unwrap_or("");
                return match response_ref(step, path, ctx, executed, notes)? {
                    Resolved::Value(Value::Null) => Err(format!(
                        "JSONPath {path:?} resolved to null in response of step {step:?}"
                    )),
                    Resolved::Value(v) => Ok(Some(coerce_to_string(&v))),
                    Resolved::AtDispatch(marker) => Ok(Some(marker)),
                };
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Go's `url.PathEscape`.
fn path_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'~' | b'$' | b'&' | b'+' | b':' | b'=' | b'@'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn render_url(
    d: &Value,
    ctx: &RenderCtx,
    executed: &BTreeSet<String>,
    notes: &mut BTreeSet<String>,
) -> Result<String, String> {
    let mut url = d
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(Value::Object(params)) = d.get("pathParams") {
        let sorted: BTreeMap<&String, &Value> = params.iter().collect();
        for (k, expr) in sorted {
            let v = resolve_value_expr(expr, ctx, executed, notes)
                .map_err(|e| format!("pathParam {k:?}: {e}"))?
                .ok_or_else(|| format!("pathParam {k:?} has no value in row"))?;
            url = url.replace(&format!("{{{k}}}"), &path_escape(&v));
        }
    }
    let leftover: Vec<&str> = placeholder_re()
        .captures_iter(&url)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();
    if !leftover.is_empty() {
        return Err(format!(
            "unresolved url placeholder(s): {}",
            leftover.join(",")
        ));
    }
    if let Some(Value::Object(query)) = d.get("queryParams") {
        let mut parsed =
            url::Url::parse(&url).map_err(|e| format!("parse url for query append: {e}"))?;
        let sorted: BTreeMap<&String, &Value> = query.iter().collect();
        let mut pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
        for (k, expr) in sorted {
            let (items, replace): (Vec<&Value>, bool) = match expr {
                Value::Array(a) => (a.iter().collect(), false),
                other => (vec![other], true),
            };
            for item in items {
                if let Some(v) = resolve_value_expr(item, ctx, executed, notes)
                    .map_err(|e| format!("queryParam {k:?}: {e}"))?
                {
                    if replace {
                        pairs.retain(|(pk, _)| pk != k);
                    }
                    pairs.push((k.clone(), v));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        if pairs.is_empty() {
            parsed.set_query(None);
        } else {
            parsed.query_pairs_mut().clear().extend_pairs(pairs);
        }
        url = parsed.to_string();
    }
    Ok(url)
}

fn placeholder_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\{([A-Za-z_][A-Za-z0-9_]*)\}").expect("valid regex"))
}

/// Evaluate the JSONPath subset `$`, `.name`, `['name']`, `[n]`. `None`
/// means the path uses syntax outside that subset (the orchestrator
/// evaluates it at dispatch); `Some(None)` means no match.
pub fn json_path<'a>(doc: &'a Value, path: &str) -> Option<Option<&'a Value>> {
    let rest = path.trim().strip_prefix('$')?;
    let mut cur = Some(doc);
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                if bytes.get(i + 1) == Some(&b'.') {
                    return None;
                }
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end] != b'.' && bytes[end] != b'[' {
                    end += 1;
                }
                let key = &rest[start..end];
                if key.is_empty() || key == "*" {
                    return None;
                }
                cur = cur.and_then(|v| v.get(key));
                i = end;
            }
            b'[' => {
                let close = rest[i..].find(']')? + i;
                let inner = rest[i + 1..close].trim();
                if let Some(q) = inner
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
                    .or_else(|| inner.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
                {
                    cur = cur.and_then(|v| v.get(q));
                } else if let Ok(n) = inner.parse::<usize>() {
                    cur = cur.and_then(|v| v.get(n));
                } else {
                    return None;
                }
                i = close + 1;
            }
            _ => return None,
        }
    }
    Some(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn chain() -> Value {
        json!({
            "source": {"type": "csv", "schema": [
                {"name": "email", "type": "string"},
                {"name": "age", "type": "integer"},
                {"name": "joined", "type": "datetime"}
            ]},
            "preprocess": [],
            "steps": [
                {"name": "createContact",
                 "mapping": {"payload": {"email": {"$from": "email"}}},
                 "destination": {"type": "http", "method": "POST", "url": "http://api/contacts"}},
                {"name": "attachAddress",
                 "mapping": {"payload": {
                     "city": {"$from": "city"},
                     "contactRef": {"$fromResponse": "createContact", "path": "$.data.id"}}},
                 "destination": {"type": "http", "method": "POST",
                     "url": "http://api/contacts/{contactId}/addresses",
                     "pathParams": {"contactId": {"$fromResponse": "createContact", "path": "$.data.id"}}}}
            ]
        })
    }

    fn original() -> Map<String, Value> {
        obj(json!({"email": "a@b.test", "city": "", "age": "41", "joined": "2024-01-02"}))
    }

    fn persisted(first: &str, second: &str) -> Vec<PersistedStep> {
        vec![
            PersistedStep {
                step_name: "createContact".into(),
                status: first.into(),
                request_url: Some("http://api/contacts".into()),
                request_json: Some(json!({"email": "a@b.test"})),
                response_json: Some(json!({"data": {"id": "c-1"}})),
                input_revision: None,
            },
            PersistedStep {
                step_name: "attachAddress".into(),
                status: second.into(),
                ..Default::default()
            },
        ]
    }

    fn revisions() -> BTreeMap<i32, Map<String, Value>> {
        BTreeMap::from([(0, original())])
    }

    #[test]
    fn execution_mode_defaults_to_standard_and_rejects_unknown() {
        assert_eq!(parse_execution_mode(None).unwrap(), "standard");
        assert_eq!(parse_execution_mode(Some("test")).unwrap(), "test");
        assert!(parse_execution_mode(Some("production")).is_err());
    }

    #[test]
    fn edits_replace_existing_values_only() {
        let declared = declared_fields(&chain());
        let (next, changed) = apply_edits(
            &original(),
            &obj(json!({"city": "Oslo", "email": "a@b.test"})),
            &declared,
        )
        .unwrap();
        assert_eq!(changed, vec!["city"]);
        assert_eq!(next["city"], "Oslo");
        assert_eq!(next["email"], "a@b.test");
    }

    #[test]
    fn invalid_edits_report_every_field() {
        let declared = declared_fields(&chain());
        let errs = apply_edits(
            &original(),
            &obj(json!({
                "nope": "x",
                "age": "forty",
                "joined": "yesterday",
                "email": 5,
                "city": "x".repeat(MAX_STRING_LEN + 1)
            })),
            &declared,
        )
        .unwrap_err();
        let fields: BTreeSet<&str> = errs.iter().map(|e| e.field.as_str()).collect();
        assert_eq!(
            fields,
            BTreeSet::from(["nope", "age", "joined", "email", "city"])
        );
        assert!(errs.iter().any(|e| e.message.contains("not a column")));
        assert!(errs
            .iter()
            .any(|e| e.message.contains("text like the original")));
    }

    #[test]
    fn an_edit_must_change_something() {
        let errs = apply_edits(
            &original(),
            &obj(json!({"email": "a@b.test"})),
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert_eq!(errs[0].message, "no values were changed");
        assert!(apply_edits(&original(), &Map::new(), &BTreeMap::new()).is_err());
    }

    #[test]
    fn clearing_a_value_is_allowed_and_typed_strings_are_checked() {
        let declared = declared_fields(&chain());
        let (next, _) = apply_edits(
            &original(),
            &obj(json!({"age": "42", "joined": "2024-02-03T04:05:06Z", "city": null})),
            &declared,
        )
        .unwrap();
        assert_eq!(next["age"], "42");
        assert!(next["city"].is_null());
    }

    #[test]
    fn deps_cover_payload_url_query_headers_and_python() {
        let step = json!({
            "mapping": {"payload": {"a": {"$from": "a"}, "nested": [{"$from": "b"}], "lit": {"$literal": {"$from": "x"}}}},
            "destination": {
                "pathParams": {"id": {"$from": "id"}},
                "queryParams": {"q": [{"$from": "q"}]},
                "headers": {"X-Ref": {"$fromResponse": "first", "path": "$.id"}},
                "delivery": {"lookup": {"queryParams": {"email": {"$from": "email"}}}}
            }
        });
        let deps = step_deps(&step);
        assert_eq!(
            deps.fields,
            BTreeSet::from(["a", "b", "id", "q", "email"].map(String::from))
        );
        assert_eq!(deps.responses, BTreeSet::from(["first".to_string()]));
        assert!(!deps.all_fields);
        let py = step_deps(&json!({"mapping": {"payload": {"x": {"$py": "row['a']"}}}}));
        assert!(py.all_fields);
    }

    #[test]
    fn resume_reuses_unaffected_earlier_steps_and_renders_the_failed_one() {
        let mut row = original();
        row.insert("city".into(), json!("Oslo"));
        let plan = plan_retry(
            &chain(),
            &row,
            &persisted("succeeded", "failed"),
            &revisions(),
            RetryMode::Resume,
        );
        assert!(plan.dispatchable(), "{plan:?}");
        assert_eq!(plan.reuse_steps, vec!["createContact"]);
        assert_eq!(plan.steps[0].action, StepAction::Reuse);
        assert_eq!(plan.steps[0].payload, json!({"email": "a@b.test"}));
        assert_eq!(plan.steps[1].action, StepAction::Send);
        assert_eq!(
            plan.steps[1].payload,
            json!({"city": "Oslo", "contactRef": "c-1"})
        );
        assert_eq!(
            plan.steps[1].url.as_deref(),
            Some("http://api/contacts/c-1/addresses")
        );
    }

    #[test]
    fn resume_refuses_to_reuse_a_step_the_edit_changed() {
        let mut row = original();
        row.insert("email".into(), json!("fixed@b.test"));
        let plan = plan_retry(
            &chain(),
            &row,
            &persisted("succeeded", "failed"),
            &revisions(),
            RetryMode::Resume,
        );
        assert!(!plan.resume_allowed);
        assert!(!plan.dispatchable());
        assert_eq!(plan.steps[0].action, StepAction::Blocked);
        assert_eq!(plan.steps[0].affected_by, vec!["email"]);
        assert!(plan
            .resume_blocked_reason
            .as_deref()
            .unwrap()
            .contains("restart"));
        assert!(plan.reuse_steps.is_empty());

        let restart = plan_retry(
            &chain(),
            &row,
            &persisted("succeeded", "failed"),
            &revisions(),
            RetryMode::Restart,
        );
        assert!(restart.dispatchable(), "{restart:?}");
        assert_eq!(restart.steps[0].action, StepAction::Resend);
        assert_eq!(restart.steps[0].payload, json!({"email": "fixed@b.test"}));
        assert_eq!(
            restart.steps[1].payload["contactRef"],
            "<response of createContact: $.data.id>"
        );
        assert!(restart.reuse_steps.is_empty());
    }

    #[test]
    fn a_step_is_compared_with_the_revision_it_ran_with() {
        // createContact succeeded under revision 1 (email already fixed);
        // revision 2 changes only the city.
        let rev1 = {
            let mut r = original();
            r.insert("email".into(), json!("fixed@b.test"));
            r
        };
        let mut rev2 = rev1.clone();
        rev2.insert("city".into(), json!("Oslo"));
        let mut steps = persisted("succeeded", "failed");
        steps[0].input_revision = Some(1);
        let revs = BTreeMap::from([(0, original()), (1, rev1)]);
        let plan = plan_retry(&chain(), &rev2, &steps, &revs, RetryMode::Resume);
        assert!(plan.dispatchable(), "{plan:?}");
        assert_eq!(plan.reuse_steps, vec!["createContact"]);

        // Unknown revision: conservative.
        steps[0].input_revision = Some(7);
        let plan = plan_retry(&chain(), &rev2, &steps, &revs, RetryMode::Resume);
        assert!(!plan.resume_allowed);
    }

    #[test]
    fn python_steps_are_affected_by_any_change() {
        let mut tpl = chain();
        tpl["steps"][0]["mapping"]["payload"] = json!({"e": {"$py": "row['email']"}});
        let mut row = original();
        row.insert("city".into(), json!("Oslo"));
        let plan = plan_retry(
            &tpl,
            &row,
            &persisted("succeeded", "failed"),
            &revisions(),
            RetryMode::Resume,
        );
        assert!(!plan.resume_allowed);
    }

    #[test]
    fn render_errors_block_dispatch() {
        let tpl = json!({
            "mapping": {"payload": {"id": {"$from": "id"}}},
            "destination": {"type": "http", "method": "PUT", "url": "http://api/items/{id}",
                "pathParams": {"id": {"$from": "id"}},
                "queryParams": {"tag": {"$from": "tag"}, "z": "1"}}
        });
        let row = obj(json!({"id": null, "tag": "a b"}));
        let plan = plan_retry(&tpl, &row, &[], &BTreeMap::new(), RetryMode::Resume);
        assert!(!plan.dispatchable());
        assert!(plan.errors[0].contains("pathParam \"id\" has no value"));

        let row = obj(json!({"id": "x/1", "tag": "a b"}));
        let plan = plan_retry(&tpl, &row, &[], &BTreeMap::new(), RetryMode::Resume);
        assert!(plan.dispatchable(), "{plan:?}");
        assert_eq!(
            plan.steps[0].url.as_deref(),
            Some("http://api/items/x%2F1?tag=a+b&z=1")
        );
        assert_eq!(plan.steps[0].action, StepAction::Send);
    }

    #[test]
    fn json_path_subset() {
        let doc = json!({"data": {"items": [{"id": 7}], "a b": 1}});
        assert_eq!(json_path(&doc, "$.data.items[0].id"), Some(Some(&json!(7))));
        assert_eq!(json_path(&doc, "$['data']['a b']"), Some(Some(&json!(1))));
        assert_eq!(json_path(&doc, "$.data.missing"), Some(None));
        assert_eq!(json_path(&doc, "$..id"), None);
        assert_eq!(json_path(&doc, "$.data.items[*].id"), None);
        assert_eq!(json_path(&doc, "$"), Some(Some(&doc)));
    }
}
