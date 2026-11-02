//! Readable difference between two rule-template definitions (DEF-015,
//! DEF-016): mappings added, removed or changed (including each field's
//! transformation steps), destination method/URL/auth type (never secret
//! values), calls added or removed, and execution speed.
//!
//! Field transformation steps are read generically: a mapping value's
//! `$steps` array (each step named by `fn`, `name`, `op`, `type` or `id`,
//! with its settings from `args` or its other keys) and the template's
//! `preprocess` steps per source field.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::{show, truncate, Change};

/// One HTTP call of a template: its mapping leaves and destination.
struct Call<'a> {
    name: String,
    mapping: BTreeMap<String, &'a Value>,
    destination: Option<&'a Value>,
}

fn calls(tpl: &Value) -> Vec<Call<'_>> {
    let steps = tpl.get("steps").and_then(Value::as_array);
    match steps {
        Some(steps) if !steps.is_empty() => steps
            .iter()
            .enumerate()
            .map(|(i, s)| Call {
                name: s
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("step {}", i + 1)),
                mapping: leaves(s.pointer("/mapping/payload")),
                destination: s.get("destination"),
            })
            .collect(),
        _ => {
            if tpl.get("mapping").is_none() && tpl.get("destination").is_none() {
                return Vec::new();
            }
            vec![Call {
                name: "main".into(),
                mapping: leaves(tpl.pointer("/mapping/payload")),
                destination: tpl.get("destination"),
            }]
        }
    }
}

/// Flattens a payload into `target.path → expression`. An object with a
/// `$`-key is an expression; any other object is nested output.
fn leaves(payload: Option<&Value>) -> BTreeMap<String, &Value> {
    fn walk<'a>(prefix: &str, v: &'a Value, out: &mut BTreeMap<String, &'a Value>) {
        match v {
            Value::Object(m) if !m.is_empty() && !is_expression(m) => {
                for (k, child) in m {
                    let path = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&path, child, out);
                }
            }
            other => {
                out.insert(prefix.to_string(), other);
            }
        }
    }
    let mut out = BTreeMap::new();
    if let Some(p) = payload {
        walk("", p, &mut out);
    }
    out.remove("");
    out
}

fn is_expression(m: &Map<String, Value>) -> bool {
    m.keys().any(|k| k.starts_with('$'))
}

/// Where a mapped value comes from.
fn source_of(expr: &Value) -> String {
    let Value::Object(m) = expr else {
        return format!("constant {}", show(expr).unwrap_or_else(|| "null".into()));
    };
    if let Some(f) = m.get("$from").and_then(Value::as_str) {
        return f.to_string();
    }
    if let Some(step) = m.get("$fromResponse").and_then(Value::as_str) {
        let path = m.get("path").and_then(Value::as_str).unwrap_or("");
        return format!("response of {step} {path}").trim().to_string();
    }
    if let Some(body) = m.get("$lookup") {
        let entity = body
            .get("entity")
            .and_then(Value::as_str)
            .unwrap_or("record");
        return format!("migrated {entity} (business key)");
    }
    if let Some(v) = m.get("$literal").or_else(|| m.get("$const")) {
        return format!("constant {}", show(v).unwrap_or_else(|| "null".into()));
    }
    if m.contains_key("$py") {
        return "Python expression".into();
    }
    "expression".into()
}

/// Names for built-in steps people recognise.
fn step_label(name: &str) -> String {
    let base = name
        .trim_start_matches("builtin.")
        .trim_start_matches("builtin:");
    match base {
        "upper" | "uppercase" | "upper_case" => "Upper case".into(),
        "lower" | "lowercase" | "lower_case" => "Lower case".into(),
        "trim" | "strip" => "Trim spaces".into(),
        "to_number" | "number" | "to_int" | "to_integer" | "to_float" => "Convert to number".into(),
        "to_string" | "string" => "Convert to text".into(),
        "to_bool" | "to_boolean" => "Convert to yes/no".into(),
        other => other.to_string(),
    }
}

const STEP_NAME_KEYS: &[&str] = &["fn", "name", "op", "type", "function"];
const STEP_META_KEYS: &[&str] = &[
    "fn", "name", "op", "type", "function", "id", "field", "code",
];

/// "normalize_phone (Hotel data helpers v1.2), default_country = \"PT\"".
fn describe_step(step: &Value) -> String {
    let Value::Object(m) = step else {
        return show(step).unwrap_or_default();
    };
    let name = STEP_NAME_KEYS
        .iter()
        .find_map(|k| m.get(*k).and_then(Value::as_str))
        .or_else(|| m.get("id").and_then(Value::as_str))
        .unwrap_or("step");
    let mut text = step_label(name);
    if let Some(lib) = m.get("library").and_then(Value::as_str) {
        let v = m
            .get("libraryVersion")
            .or_else(|| m.get("version"))
            .and_then(show)
            .map(|v| format!(" v{v}"))
            .unwrap_or_default();
        text.push_str(&format!(" ({lib}{v})"));
    }
    let mut settings: Vec<String> = Vec::new();
    match m.get("args") {
        Some(Value::Object(args)) => {
            for (k, v) in args {
                settings.push(format!("{k} = {v}"));
            }
        }
        Some(Value::Null) | None => {}
        Some(other) => settings.push(other.to_string()),
    }
    for (k, v) in m {
        if STEP_META_KEYS.contains(&k.as_str())
            || matches!(
                k.as_str(),
                "args" | "library" | "libraryVersion" | "version"
            )
        {
            continue;
        }
        settings.push(format!("{k} = {v}"));
    }
    if !settings.is_empty() {
        text.push_str(", ");
        text.push_str(&settings.join(", "));
    }
    truncate(&text, 200)
}

fn describe_steps(steps: &[Value]) -> Option<String> {
    if steps.is_empty() {
        return None;
    }
    Some(
        steps
            .iter()
            .map(describe_step)
            .collect::<Vec<_>>()
            .join(" → "),
    )
}

/// The transformation steps of a mapped value, if any.
fn transformations(expr: &Value) -> Option<String> {
    let Value::Object(m) = expr else { return None };
    let mut parts = Vec::new();
    for key in ["$steps", "$transforms", "transforms", "steps"] {
        if let Some(Value::Array(steps)) = m.get(key) {
            parts.extend(describe_steps(steps));
        }
    }
    if let Some(code) = m.get("$py").and_then(Value::as_str) {
        parts.push(format!("Python: {}", truncate(code, 80)));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" → "))
    }
}

fn treatment(expr: &Value) -> String {
    transformations(expr).unwrap_or_else(|| "no transformation".into())
}

/// Everything about an expression except its transformations, for
/// detecting other changes (path, default, literal value).
fn expression_core(expr: &Value) -> Value {
    match expr {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| {
                    !matches!(
                        k.as_str(),
                        "$steps" | "$transforms" | "transforms" | "steps" | "$py"
                    )
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn prefix(multi: bool, call: &str) -> String {
    if multi {
        format!("{call} · ")
    } else {
        String::new()
    }
}

fn mapping_changes(before: &[Call<'_>], after: &[Call<'_>], multi: bool, out: &mut Vec<Change>) {
    for call in after {
        let prev = before.iter().find(|c| c.name == call.name);
        let empty = BTreeMap::new();
        let prev_map = prev.map(|c| &c.mapping).unwrap_or(&empty);
        let p = prefix(multi, &call.name);
        for (target, expr) in &call.mapping {
            let what = format!("{p}{} → {target}", source_of(expr));
            match prev_map.get(target) {
                None => out.push(Change::new(
                    what,
                    Some("not mapped".into()),
                    Some(transformations(expr).unwrap_or_else(|| "mapped".into())),
                )),
                Some(old) if old != expr => {
                    if source_of(old) != source_of(expr) {
                        out.push(Change::new(
                            format!("{p}{target}"),
                            Some(format!("from {}; {}", source_of(old), treatment(old))),
                            Some(format!("from {}; {}", source_of(expr), treatment(expr))),
                        ));
                    } else if transformations(old) != transformations(expr) {
                        out.push(Change::new(
                            what,
                            Some(treatment(old)),
                            Some(treatment(expr)),
                        ));
                    } else {
                        out.push(Change::new(
                            what,
                            show(&expression_core(old)),
                            show(&expression_core(expr)),
                        ));
                    }
                }
                Some(_) => {}
            }
        }
        for (target, expr) in prev_map {
            if !call.mapping.contains_key(target) {
                out.push(Change::new(
                    format!("{p}{} → {target}", source_of(expr)),
                    Some(transformations(expr).unwrap_or_else(|| "mapped".into())),
                    Some("not mapped".into()),
                ));
            }
        }
    }
}

fn method_url(d: Option<&Value>) -> Option<String> {
    let d = d?;
    let method = d.get("method").and_then(Value::as_str).unwrap_or("POST");
    let url = d.get("url").and_then(Value::as_str)?;
    Some(format!("{method} {url}"))
}

fn auth_type(d: Option<&Value>) -> String {
    match d
        .and_then(|d| d.pointer("/auth/type"))
        .and_then(Value::as_str)
    {
        Some("bearer") => "Bearer token".into(),
        Some("basic") => "Basic (user and password)".into(),
        Some("api_key") => "API key".into(),
        Some("oauth2_client") => "OAuth2 client credentials".into(),
        Some(other) => other.into(),
        None => "none".into(),
    }
}

fn delivery(d: Option<&Value>) -> Option<String> {
    d.and_then(|d| d.pointer("/delivery/mode"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn rate_limit(d: Option<&Value>) -> Option<String> {
    let rps = d.and_then(|d| d.pointer("/quota/requestsPerSecond"))?;
    Some(format!("{} requests/s", show(rps)?))
}

fn destination_changes(
    before: &[Call<'_>],
    after: &[Call<'_>],
    multi: bool,
    out: &mut Vec<Change>,
) {
    for call in after {
        let p = prefix(multi, &call.name);
        let Some(prev) = before.iter().find(|c| c.name == call.name) else {
            if !before.is_empty() || multi {
                let fields = call.mapping.len();
                out.push(Change::new(
                    format!("Call · {}", call.name),
                    None,
                    Some(format!(
                        "{}, {fields} field{}",
                        method_url(call.destination).unwrap_or_else(|| "added".into()),
                        if fields == 1 { "" } else { "s" }
                    )),
                ));
            } else if let Some(mu) = method_url(call.destination) {
                out.push(Change::new("Destination", None, Some(mu)));
            }
            continue;
        };
        let (b, a) = (prev.destination, call.destination);
        if method_url(b) != method_url(a) {
            out.push(Change::new(
                format!("{p}Destination"),
                method_url(b),
                method_url(a),
            ));
        }
        if auth_type(b) != auth_type(a) {
            out.push(Change::new(
                format!("{p}Destination sign-in"),
                Some(auth_type(b)),
                Some(auth_type(a)),
            ));
        }
        if delivery(b) != delivery(a) {
            out.push(Change::new(
                format!("{p}Delivery"),
                delivery(b),
                delivery(a),
            ));
        }
        if rate_limit(b) != rate_limit(a) {
            out.push(Change::new(
                format!("{p}Destination limit"),
                rate_limit(b),
                rate_limit(a),
            ));
        }
    }
    for call in before {
        if !after.iter().any(|c| c.name == call.name) {
            out.push(Change::new(
                format!("Call · {}", call.name),
                method_url(call.destination),
                Some("removed".into()),
            ));
        }
    }
}

/// "16 records in parallel" or "one record at a time".
fn speed(tpl: &Value) -> Option<String> {
    let exec = tpl.get("execution")?;
    let rows = exec.get("rows").and_then(Value::as_str).unwrap_or("");
    let n = exec
        .get("maxParallelRows")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    Some(if rows == "independent" && n > 1 {
        format!("{n} records in parallel")
    } else {
        "one record at a time".into()
    })
}

fn retries(tpl: &Value) -> Option<String> {
    let r = tpl.get("retry")?;
    let n = r
        .get("maxAttempts")
        .and_then(show)
        .unwrap_or_else(|| "?".into());
    let backoff = r
        .get("backoff")
        .and_then(Value::as_str)
        .map(|b| format!(", {b} backoff"))
        .unwrap_or_default();
    Some(format!("{n} attempts{backoff}"))
}

/// `preprocess` steps grouped by source field.
fn preprocess_by_field(tpl: &Value) -> BTreeMap<String, Vec<Value>> {
    let mut out: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for step in tpl
        .get("preprocess")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let field = step
            .get("field")
            .and_then(Value::as_str)
            .unwrap_or("row")
            .to_string();
        out.entry(field).or_default().push(step.clone());
    }
    out
}

fn source_columns(tpl: &Value) -> Vec<String> {
    tpl.pointer("/source/schema")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
        .collect()
}

const COVERED: &[&str] = &[
    "id",
    "version",
    "name",
    "source",
    "preprocess",
    "mapping",
    "destination",
    "steps",
    "retry",
    "execution",
];

/// Changes from `before` (None for a first version) to `after`.
pub fn diff_templates(before: Option<&Value>, after: &Value) -> Vec<Change> {
    let empty = Value::Object(Map::new());
    let b = before.unwrap_or(&empty);
    let mut out = Vec::new();

    if before.is_some() {
        let (bn, an) = (
            b.get("name").and_then(show),
            after.get("name").and_then(show),
        );
        if bn != an {
            out.push(Change::new("Name", bn, an));
        }
    }

    let (bc, ac) = (source_columns(b), source_columns(after));
    let added: Vec<&String> = ac.iter().filter(|c| !bc.contains(c)).collect();
    let removed: Vec<&String> = bc.iter().filter(|c| !ac.contains(c)).collect();
    if before.is_some() && (!added.is_empty() || !removed.is_empty()) {
        let list = |v: &[&String]| {
            (!v.is_empty()).then(|| v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))
        };
        out.push(Change::new("Source columns", list(&removed), list(&added)));
    }

    let (pb, pa) = (preprocess_by_field(b), preprocess_by_field(after));
    let mut fields: Vec<&String> = pb.keys().chain(pa.keys()).collect();
    fields.sort();
    fields.dedup();
    for field in fields {
        let (sb, sa) = (pb.get(field), pa.get(field));
        let strip = |v: Option<&Vec<Value>>| -> Vec<Value> {
            v.cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|mut s| {
                    if let Some(o) = s.as_object_mut() {
                        o.remove("id");
                    }
                    s
                })
                .collect()
        };
        if strip(sb) != strip(sa) {
            out.push(Change::new(
                format!("{field} (before mapping)"),
                Some(
                    sb.and_then(|s| describe_steps(s))
                        .unwrap_or_else(|| "no transformation".into()),
                ),
                Some(
                    sa.and_then(|s| describe_steps(s))
                        .unwrap_or_else(|| "no transformation".into()),
                ),
            ));
        }
    }

    let (cb, ca) = (calls(b), calls(after));
    let multi = cb.len() > 1 || ca.len() > 1;
    mapping_changes(&cb, &ca, multi, &mut out);
    destination_changes(&cb, &ca, multi, &mut out);

    if speed(b) != speed(after) {
        out.push(Change::new("Speed", speed(b), speed(after)));
    }
    let (bcon, acon) = (
        b.get("concurrency").and_then(show),
        after.get("concurrency").and_then(show),
    );
    if bcon != acon {
        out.push(Change::new("Concurrency", bcon, acon));
    }
    if retries(b) != retries(after) {
        out.push(Change::new("Retries", retries(b), retries(after)));
    }

    if let (Value::Object(bm), Value::Object(am)) = (b, after) {
        let mut keys: Vec<&String> = bm.keys().chain(am.keys()).collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            if COVERED.contains(&k.as_str()) || bm.get(k) == am.get(k) {
                continue;
            }
            let label = match k.as_str() {
                "reconciliation" => "Reconciliation".to_string(),
                "export" => "Results export".to_string(),
                other => other.to_string(),
            };
            let state = |v: Option<&Value>| v.map(|_| "set".to_string());
            let (sb, sa) = (state(bm.get(k)), state(am.get(k)));
            if sb.is_some() && sa.is_some() {
                out.push(Change::new(
                    label,
                    Some("previous settings".into()),
                    Some("changed".into()),
                ));
            } else {
                out.push(Change::new(label, sb, sa));
            }
        }
    }
    out
}

/// One line for a version: "First version: 7 fields, 1 call" or
/// "3 mapping changes, destination changed, speed changed".
pub fn summarize(before: Option<&Value>, after: &Value, changes: &[Change]) -> String {
    if before.is_none() {
        let calls = calls(after);
        let fields: usize = calls.iter().map(|c| c.mapping.len()).sum();
        let mut s = format!(
            "First version: {fields} field{}",
            if fields == 1 { "" } else { "s" }
        );
        if calls.len() > 1 {
            s.push_str(&format!(", {} calls", calls.len()));
        }
        return s;
    }
    if changes.is_empty() {
        return "No changes to the definition".into();
    }
    let mapping = changes
        .iter()
        .filter(|c| c.what.contains(" → ") || c.what.ends_with("(before mapping)"))
        .count();
    let mut parts = Vec::new();
    if mapping > 0 {
        parts.push(format!(
            "{mapping} mapping change{}",
            if mapping == 1 { "" } else { "s" }
        ));
    }
    let mut seen = Vec::new();
    for c in changes {
        let tag = if c.what.contains("Destination")
            || c.what.starts_with("Call · ")
            || c.what.ends_with("Delivery")
        {
            "destination changed"
        } else if c.what == "Speed" || c.what == "Concurrency" {
            "speed changed"
        } else if c.what == "Name" {
            "renamed"
        } else if c.what.contains(" → ") || c.what.ends_with("(before mapping)") {
            continue;
        } else {
            "settings changed"
        };
        if !seen.contains(&tag) {
            seen.push(tag);
        }
    }
    parts.extend(seen.into_iter().map(str::to_string));
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v1() -> Value {
        json!({
            "id": "rt_guest", "version": 1, "name": "CRS Guest Migration",
            "source": {"type": "csv", "schema": [{"name": "last_name", "type": "string"}, {"name": "phone", "type": "string"}]},
            "preprocess": [],
            "mapping": {"payload": {
                "profile": {"lastName": {"$from": "last_name"}},
                "contact": {"phone": {"$from": "phone"}}
            }},
            "destination": {"type": "http", "method": "POST", "url": "https://crs/v1/guests",
                            "auth": {"type": "bearer", "secretRef": "crs_token"}},
            "execution": {"rows": "sequential"}
        })
    }

    #[test]
    fn a_changed_pipeline_reads_as_before_and_after() {
        let mut v2 = v1();
        v2["mapping"]["payload"]["profile"]["lastName"] =
            json!({"$from": "last_name", "$steps": [{"fn": "builtin.upper"}]});
        v2["mapping"]["payload"]["contact"]["phone"] = json!({"$from": "phone", "$steps": [
            {"fn": "normalize_phone", "library": "Hotel data helpers", "libraryVersion": "1.2",
             "args": {"default_country": "PT"}}
        ]});
        v2["execution"] = json!({"rows": "independent", "maxParallelRows": 16});
        let changes = diff_templates(Some(&v1()), &v2);
        assert_eq!(
            changes,
            vec![
                Change::new(
                    "phone → contact.phone",
                    Some("no transformation".into()),
                    Some(
                        "normalize_phone (Hotel data helpers v1.2), default_country = \"PT\""
                            .into()
                    )
                ),
                Change::new(
                    "last_name → profile.lastName",
                    Some("no transformation".into()),
                    Some("Upper case".into())
                ),
                Change::new(
                    "Speed",
                    Some("one record at a time".into()),
                    Some("16 records in parallel".into())
                ),
            ]
        );
        assert_eq!(
            summarize(Some(&v1()), &v2, &changes),
            "2 mapping changes, speed changed"
        );
    }

    #[test]
    fn added_removed_mappings_and_destination_auth_type_only() {
        let mut v2 = v1();
        v2["mapping"]["payload"]["loyalty"] =
            json!({"points": {"$from": "loyalty_points", "$steps": [{"fn": "to_number"}]}});
        v2["mapping"]["payload"]
            .as_object_mut()
            .unwrap()
            .remove("contact");
        v2["destination"]["url"] = json!("https://crs/v2/guests");
        v2["destination"]["auth"] =
            json!({"type": "api_key", "secretRef": "crs_key", "headerName": "X-Key"});
        let changes = diff_templates(Some(&v1()), &v2);
        assert!(changes.contains(&Change::new(
            "loyalty_points → loyalty.points",
            Some("not mapped".into()),
            Some("Convert to number".into())
        )));
        assert!(changes.contains(&Change::new(
            "phone → contact.phone",
            Some("mapped".into()),
            Some("not mapped".into())
        )));
        assert!(changes.contains(&Change::new(
            "Destination",
            Some("POST https://crs/v1/guests".into()),
            Some("POST https://crs/v2/guests".into())
        )));
        assert!(changes.contains(&Change::new(
            "Destination sign-in",
            Some("Bearer token".into()),
            Some("API key".into())
        )));
        let text = serde_json::to_string(&changes).unwrap();
        assert!(
            !text.contains("crs_key") && !text.contains("crs_token"),
            "no secret names or values: {text}"
        );
    }

    #[test]
    fn calls_added_in_a_multi_step_template() {
        let mut v2 = v1();
        let main = json!({"name": "createGuest", "mapping": v1()["mapping"].clone(), "destination": v1()["destination"].clone()});
        let mut before = v1();
        before["steps"] = json!([main.clone()]);
        v2["steps"] = json!([main, {
            "name": "createReservation",
            "mapping": {"payload": {"guestId": {"$fromResponse": "createGuest", "path": "$.id"}}},
            "destination": {"type": "http", "method": "POST", "url": "https://crs/v1/reservations"}
        }]);
        let changes = diff_templates(Some(&before), &v2);
        assert!(
            changes.contains(&Change::new(
                "Call · createReservation",
                None,
                Some("POST https://crs/v1/reservations, 1 field".into())
            )),
            "{changes:?}"
        );
        assert!(
            changes.contains(&Change::new(
                "createReservation · response of createGuest $.id → guestId",
                Some("not mapped".into()),
                Some("mapped".into())
            )),
            "{changes:?}"
        );
    }

    #[test]
    fn first_version_lists_its_contents() {
        let changes = diff_templates(None, &v1());
        assert_eq!(changes.len(), 4, "{changes:?}");
        assert_eq!(summarize(None, &v1(), &changes), "First version: 2 fields");
        assert_eq!(
            summarize(Some(&v1()), &v1(), &diff_templates(Some(&v1()), &v1())),
            "No changes to the definition"
        );
    }

    #[test]
    fn preprocess_steps_are_per_field() {
        let mut v2 = v1();
        v2["preprocess"] = json!([{"id": "p1", "field": "last_name", "fn": "builtin.trim"}]);
        let changes = diff_templates(Some(&v1()), &v2);
        assert_eq!(
            changes,
            vec![Change::new(
                "last_name (before mapping)",
                Some("no transformation".into()),
                Some("Trim spaces".into())
            )]
        );
    }
}
