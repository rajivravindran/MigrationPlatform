//! Release bundle format v1: build, canonical digest, verification and the
//! logical-reference translation that makes a bundle portable between
//! installations. Everything here is pure (no database) so the offline
//! `migration-admin release-verify` used by CI runs exactly the same checks
//! as the API's import path. Format reference: docs/promotion.md.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::LazyLock;

use jsonschema::JSONSchema;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::routes::plans::{validate_steps, StepInput};

pub const FORMAT: &str = "migration-platform/release-bundle";
pub const FORMAT_VERSION: u64 = 1;
/// Identity of the isolated Python transformation runtime (`$py` and
/// preprocess `code`). Bump when the sandbox contract changes incompatibly.
pub const TRANSFORM_RUNTIME: &str = "python-restricted/1";
/// Prefix that replaces an installation-local destination base URL.
pub const BINDING_SCHEME: &str = "binding://";
pub const API_VERSION: &str = env!("CARGO_PKG_VERSION");

const RULE_SCHEMA: &str =
    include_str!("../../../../packages/rule-schema/schema/rule-template.schema.json");
const BUNDLE_SCHEMA: &str =
    include_str!("../../../../packages/rule-schema/schema/release-bundle.schema.json");

const MAX_FIXTURE_BYTES: usize = 1024 * 1024;

/// Capabilities this build can execute. A bundle that needs anything else is
/// rejected as incompatible rather than imported and failing at run time.
pub const SUPPORTED_CAPABILITIES: &[&str] = &[
    "auth:api_key",
    "auth:basic",
    "auth:bearer",
    "auth:oauth2_client",
    "delivery:idempotent",
    "delivery:lookup",
    "delivery:manual",
    "export:columns",
    "plans",
    "source:csv",
    "source:json",
    "source:salesforce",
    "source:watched_prefix",
    "source:xml",
    "steps:multi",
    "transform:python",
    "transform:python_library",
];

static COMPILED_BUNDLE_SCHEMA: LazyLock<JSONSchema> = LazyLock::new(|| {
    let schema: Value = serde_json::from_str(BUNDLE_SCHEMA).expect("bundle schema parse");
    JSONSchema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .compile(&schema)
        .expect("bundle schema compile")
});

/* ------------------------------------------------------------ canonical */

/// Canonical JSON: object keys sorted bytewise at every level, no
/// whitespace, serde_json's number and string encoding. Independent of map
/// ordering features, so the same content always hashes the same.
pub fn canonical_json(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                write_canonical(&map[*k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

pub fn sha256_tag(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// The release identity: SHA-256 of the canonical JSON of `content`.
pub fn content_digest(content: &Value) -> String {
    sha256_tag(canonical_json(content).as_bytes())
}

/// Checksum of one bundle item: the item without its own `sha256` field.
fn item_checksum(item: &Value) -> String {
    let mut copy = item.clone();
    if let Some(obj) = copy.as_object_mut() {
        obj.remove("sha256");
    }
    content_digest(&copy)
}

pub fn rule_schema_sha256() -> String {
    // Hash the parsed schema canonically so whitespace edits do not count as
    // a schema change.
    let v: Value = serde_json::from_str(RULE_SCHEMA).expect("rule schema parse");
    content_digest(&v)
}

/* ------------------------------------------------------- export inputs */

/// A published template version selected for export.
#[derive(Debug, Clone)]
pub struct TemplateSource {
    pub key: String,
    pub name: String,
    pub version: i32,
    pub definition: Value,
    /// Local name of the connector `source.connectorId` points at.
    pub connector_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlanSource {
    pub key: String,
    pub version: i32,
    pub name: String,
    pub description: Option<String>,
    pub steps: Vec<StepInput>,
    /// `execution` (default, omitted from the bundle) or `reconciled` (P4).
    pub completion_policy: String,
}

/// Synthetic rows a designer ships with the release so CI and the target
/// installation can exercise the mapping without customer data.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FixtureInput {
    pub template: String,
    pub name: String,
    pub rows: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ProvenanceInput {
    pub label: Option<String>,
    pub author: Option<String>,
    pub commit: Option<String>,
    pub source_environment: Option<String>,
    pub source_installation: Option<String>,
}

/// A Python library module version a selected template uses (DEF-006).
#[derive(Debug, Clone)]
pub struct PythonModuleSource {
    pub name: String,
    pub version: String,
    pub source: String,
}

/// Local → logical names on the exporting installation.
#[derive(Debug, Clone, Default)]
pub struct ExportBindings {
    /// (logical name, local base URL); the longest matching base URL wins.
    pub destinations: Vec<(String, String)>,
    /// local secret name → logical name (missing = same name).
    pub secrets: HashMap<String, String>,
    /// local connector name → logical name (missing = same name).
    pub connectors: HashMap<String, String>,
}

/// Logical → local values on the importing installation.
#[derive(Debug, Clone, Default)]
pub struct ImportBindings {
    pub destinations: HashMap<String, String>,
    /// logical secret name → local secret name that exists and is active.
    pub secrets: HashMap<String, String>,
    /// logical connector name → local connector id.
    pub connectors: HashMap<String, i64>,
}

/* ------------------------------------------------------ logicalization */

/// JSON pointers of every destination object (single-destination shape and
/// each chain step).
fn destination_pointers(def: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if def.get("destination").is_some_and(Value::is_object) {
        out.push("/destination".to_string());
    }
    if let Some(steps) = def.get("steps").and_then(Value::as_array) {
        for (i, s) in steps.iter().enumerate() {
            if s.get("destination").is_some_and(Value::is_object) {
                out.push(format!("/steps/{i}/destination"));
            }
        }
    }
    out
}

/// Pointers of every URL that addresses a destination host.
fn url_pointers(def: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for d in destination_pointers(def) {
        out.push(format!("{d}/url"));
        if def
            .pointer(&format!("{d}/delivery/lookup/url"))
            .is_some_and(Value::is_string)
        {
            out.push(format!("{d}/delivery/lookup/url"));
        }
    }
    out
}

fn normalize_base(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

/// Replaces local identifiers in a template definition with logical
/// references: destination base URLs become `binding://<name>`, secret
/// references are renamed through the binding table, and `source.connectorId`
/// is removed (the connector travels as `bindings.connector`).
pub fn logicalize_definition(
    def: &Value,
    template_key: &str,
    bindings: &ExportBindings,
) -> Result<Value, Vec<String>> {
    let mut out = def.clone();
    let mut problems = Vec::new();
    if let Some(src) = out.get_mut("source").and_then(Value::as_object_mut) {
        src.remove("connectorId");
    }
    let mut dests: Vec<(String, String)> = bindings
        .destinations
        .iter()
        .map(|(n, b)| (n.clone(), normalize_base(b)))
        .collect();
    // Longest base first so https://a/v2 wins over https://a.
    dests.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    for ptr in url_pointers(&out) {
        let Some(url) = out
            .pointer(&ptr)
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        if url.starts_with(BINDING_SCHEME) {
            continue;
        }
        let hit = dests.iter().find(|(_, base)| {
            !base.is_empty()
                && url.starts_with(base.as_str())
                && matches!(
                    url[base.len()..].chars().next(),
                    None | Some('/') | Some('?')
                )
        });
        match hit {
            Some((name, base)) => {
                let rest = &url[base.len()..];
                *out.pointer_mut(&ptr).expect("pointer exists") =
                    Value::String(format!("{BINDING_SCHEME}{name}{rest}"));
            }
            None => problems.push(format!(
                "template {template_key:?}: destination URL {url:?} matches no destination binding; \
                 add a binding for its base URL (Releases → Bindings) so the target installation can supply its own"
            )),
        }
    }
    for d in destination_pointers(&out) {
        let ptr = format!("{d}/auth/secretRef");
        if let Some(Value::String(local)) = out.pointer_mut(&ptr) {
            if let Some(logical) = bindings.secrets.get(local.as_str()) {
                *local = logical.clone();
            }
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

/// Logical references used by a (logical) definition.
fn definition_bindings(def: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut secrets = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    for d in destination_pointers(def) {
        if let Some(s) = def
            .pointer(&format!("{d}/auth/secretRef"))
            .and_then(Value::as_str)
        {
            secrets.insert(s.to_string());
        }
    }
    for ptr in url_pointers(def) {
        if let Some(name) = def
            .pointer(&ptr)
            .and_then(Value::as_str)
            .and_then(binding_name)
        {
            destinations.insert(name.to_string());
        }
    }
    (secrets, destinations)
}

fn binding_name(url: &str) -> Option<&str> {
    let rest = url.strip_prefix(BINDING_SCHEME)?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Turns a logical definition back into one this installation can run.
/// Returns the missing bindings instead when any reference is unresolved.
pub fn resolve_definition(
    def: &Value,
    connector: Option<&str>,
    bindings: &ImportBindings,
) -> Result<Value, Vec<String>> {
    let mut out = def.clone();
    let mut missing = Vec::new();
    for ptr in url_pointers(&out) {
        let Some(url) = out
            .pointer(&ptr)
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let Some(name) = binding_name(&url) else {
            continue;
        };
        match bindings.destinations.get(name) {
            Some(base) => {
                let rest = &url[BINDING_SCHEME.len() + name.len()..];
                *out.pointer_mut(&ptr).expect("pointer exists") =
                    Value::String(format!("{}{rest}", normalize_base(base)));
            }
            None => missing.push(format!("destination binding {name:?}")),
        }
    }
    for d in destination_pointers(&out) {
        let ptr = format!("{d}/auth/secretRef");
        if let Some(Value::String(logical)) = out.pointer_mut(&ptr) {
            match bindings.secrets.get(logical.as_str()) {
                Some(local) => *logical = local.clone(),
                None => missing.push(format!("secret {logical:?}")),
            }
        }
    }
    if let Some(name) = connector {
        match bindings.connectors.get(name) {
            Some(id) => {
                if let Some(src) = out.get_mut("source").and_then(Value::as_object_mut) {
                    src.insert("connectorId".into(), json!(id));
                }
            }
            None => missing.push(format!("connector {name:?}")),
        }
    }
    missing.sort();
    missing.dedup();
    if missing.is_empty() {
        Ok(out)
    } else {
        Err(missing)
    }
}

/// Resolver used offline (CI): every declared binding resolves to a
/// placeholder so the definitions can be schema-validated.
fn placeholder_bindings(content: &Value) -> ImportBindings {
    let names = |k: &str| -> Vec<String> {
        content
            .pointer(&format!("/bindings/{k}"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    ImportBindings {
        destinations: names("destinations")
            .into_iter()
            .map(|n| (n, "https://binding.invalid".to_string()))
            .collect(),
        secrets: names("secrets")
            .into_iter()
            .map(|n| (n.clone(), n))
            .collect(),
        connectors: names("connectors").into_iter().map(|n| (n, 0)).collect(),
    }
}

/* ------------------------------------------------- derived properties */

fn escape_pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Python code embedded in a definition: `$py` expressions anywhere and
/// preprocess `code`, as (pointer, code).
fn python_transforms(def: &Value) -> Vec<(String, String)> {
    fn walk(v: &Value, ptr: &str, out: &mut Vec<(String, String)>) {
        match v {
            Value::Object(map) => {
                // Inline Python steps of a field pipeline.
                if map.get("fn").and_then(Value::as_str) == Some("python") {
                    if let Some(code) = map.get("code").and_then(Value::as_str) {
                        out.push((format!("{ptr}/code"), code.to_string()));
                    }
                }
                for (k, child) in map {
                    let p = format!("{ptr}/{}", escape_pointer(k));
                    if k == "$py" {
                        if let Some(code) = child.as_str() {
                            out.push((p.clone(), code.to_string()));
                        }
                    }
                    walk(child, &p, out);
                }
            }
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    walk(child, &format!("{ptr}/{i}"), out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(def, "", &mut out);
    if let Some(pre) = def.get("preprocess").and_then(Value::as_array) {
        for (i, p) in pre.iter().enumerate() {
            if let Some(code) = p.get("code").and_then(Value::as_str) {
                out.push((format!("/preprocess/{i}/code"), code.to_string()));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn template_capabilities(def: &Value, out: &mut BTreeSet<String>) {
    if let Some(t) = def.pointer("/source/type").and_then(Value::as_str) {
        out.insert(format!("source:{t}"));
    }
    for d in destination_pointers(def) {
        if let Some(t) = def
            .pointer(&format!("{d}/auth/type"))
            .and_then(Value::as_str)
        {
            out.insert(format!("auth:{t}"));
        }
        if let Some(m) = def
            .pointer(&format!("{d}/delivery/mode"))
            .and_then(Value::as_str)
        {
            out.insert(format!("delivery:{m}"));
        }
    }
    if def
        .get("steps")
        .and_then(Value::as_array)
        .is_some_and(|s| s.len() > 1)
    {
        out.insert("steps:multi".into());
    }
    if !python_transforms(def).is_empty() {
        out.insert("transform:python".into());
    }
    if !crate::python_library::library_uses(def).is_empty() {
        out.insert("transform:python_library".into());
    }
    if def.pointer("/export/columns").is_some() {
        out.insert("export:columns".into());
    }
}

/* -------------------------------------------------------- secret scans */

static SENSITIVE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(password|passwd|secret|token|api[-_]?key|private[-_]?key|credential|client[-_]?secret|session)").unwrap()
});
static SENSITIVE_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(authorization|proxy-authorization|cookie|x-api-key|api-key|apikey|x-auth-token|x-access-token)$|secret|password|token").unwrap()
});
static CREDENTIAL_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----|\bAKIA[0-9A-Z]{16}\b|\bxox[abprs]-[0-9A-Za-z-]{10,}|\bgh[pousr]_[0-9A-Za-z]{30,}").unwrap()
});

fn literal_value(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Object(o) => o.get("$literal").and_then(Value::as_str),
        _ => None,
    }
}

/// Heuristic credential checks on a (logical) definition: literal
/// credential headers and secret-looking keys in `source.options`. Secrets
/// belong in the installation's secret store, referenced by `secretRef`.
fn scan_definition(key: &str, def: &Value, problems: &mut Vec<String>) {
    for d in destination_pointers(def) {
        for hdr_ptr in [
            format!("{d}/headers"),
            format!("{d}/delivery/lookup/headers"),
        ] {
            if let Some(headers) = def.pointer(&hdr_ptr).and_then(Value::as_object) {
                for (name, value) in headers {
                    if name.eq_ignore_ascii_case("idempotency-key") {
                        continue;
                    }
                    if SENSITIVE_HEADER.is_match(name)
                        && literal_value(value).is_some_and(|s| !s.trim().is_empty())
                    {
                        problems.push(format!(
                            "template {key:?}: header {name:?} carries a literal credential; use auth.secretRef instead"
                        ));
                    }
                }
            }
        }
    }
    if let Some(opts) = def.pointer("/source/options").and_then(Value::as_object) {
        for (name, value) in opts {
            if SENSITIVE_KEY.is_match(name) && value.as_str().is_some_and(|s| !s.is_empty()) {
                problems.push(format!(
                    "template {key:?}: source.options.{name} looks like a credential; credentials stay in the installation"
                ));
            }
        }
    }
}

fn scan_strings(v: &Value, problems: &mut Vec<String>) {
    match v {
        Value::String(s) if CREDENTIAL_PATTERN.is_match(s) => {
            problems.push(
                "bundle contains a string that looks like a private key or access token".into(),
            );
        }
        Value::Object(map) => map.values().for_each(|c| scan_strings(c, problems)),
        Value::Array(items) => items.iter().for_each(|c| scan_strings(c, problems)),
        _ => {}
    }
}

/// True when any of `values` (decrypted installation secrets) appears in
/// the serialized bundle, raw or JSON-escaped. Short values are skipped:
/// they would match ordinary text and are not meaningful evidence.
pub fn contains_secret_value(serialized: &str, values: &[String]) -> bool {
    values.iter().filter(|v| v.len() >= 6).any(|v| {
        let escaped = Value::String(v.clone()).to_string();
        let escaped = &escaped[1..escaped.len() - 1];
        serialized.contains(v.as_str()) || serialized.contains(escaped)
    })
}

/* ------------------------------------------------------------ fixtures */

fn from_refs(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(map) => {
            match map.get("$from") {
                Some(Value::String(f)) => {
                    out.insert(f.to_string());
                }
                // A field pipeline reading several fields.
                Some(Value::Array(fields)) => {
                    out.extend(fields.iter().filter_map(Value::as_str).map(str::to_string));
                }
                _ => {}
            }
            map.values().for_each(|c| from_refs(c, out));
        }
        Value::Array(items) => items.iter().for_each(|c| from_refs(c, out)),
        _ => {}
    }
}

fn uses_runtime_values(v: &Value) -> bool {
    match v {
        Value::Object(map) => {
            map.contains_key("$py")
                || map.contains_key("$steps")
                || map.contains_key("$fromResponse")
                || map.contains_key("$lookup")
                || map.values().any(uses_runtime_values)
        }
        Value::Array(items) => items.iter().any(uses_runtime_values),
        _ => false,
    }
}

/// Fixture tests: every row supplies each source field the mapping reads,
/// uses only declared source fields, and (when `expected` is given) renders
/// to the expected first-step payload for keys computed without Python or
/// prior responses.
fn check_fixture(fixture: &Value, def: &Value, problems: &mut Vec<String>) {
    let name = fixture.get("name").and_then(Value::as_str).unwrap_or("?");
    let tpl = fixture
        .get("template")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let label = format!("fixture {name:?} ({tpl})");
    let rows = fixture
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let steps = extract_steps(def);
    let mut needed = BTreeSet::new();
    for (_, mapping) in &steps {
        from_refs(&Value::Object(mapping.clone()), &mut needed);
    }
    for d in destination_pointers(def) {
        if let Some(dest) = def.pointer(&d) {
            from_refs(dest, &mut needed);
        }
    }
    let declared: Option<BTreeSet<String>> = def
        .pointer("/source/schema")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        });
    for (i, row) in rows.iter().enumerate() {
        let Some(obj) = row.as_object() else {
            problems.push(format!("{label}: row {i} is not an object"));
            continue;
        };
        for f in &needed {
            if !obj.contains_key(f) {
                problems.push(format!(
                    "{label}: row {i} lacks field {f:?} that the mapping reads"
                ));
            }
        }
        if let Some(declared) = &declared {
            for k in obj.keys() {
                if !declared.contains(k) {
                    problems.push(format!(
                        "{label}: row {i} has field {k:?} that the template's source schema does not declare"
                    ));
                }
            }
        }
    }
    if let Some(expected) = fixture.get("expected").and_then(Value::as_array) {
        if expected.len() != rows.len() {
            problems.push(format!(
                "{label}: {} expected payloads for {} rows",
                expected.len(),
                rows.len()
            ));
            return;
        }
        let Some((_, mapping)) = steps.first() else {
            return;
        };
        for (i, (row, want)) in rows.iter().zip(expected).enumerate() {
            let got = render(mapping, row);
            for (k, expr) in mapping {
                if uses_runtime_values(expr) {
                    continue;
                }
                let (g, w) = (got.get(k), want.get(k));
                if w.is_some() && g != w {
                    problems.push(format!(
                        "{label}: row {i} field {k:?} renders {} but {} was expected",
                        g.cloned().unwrap_or(Value::Null),
                        w.cloned().unwrap_or(Value::Null)
                    ));
                }
            }
        }
    }
}

/* --------------------------------------------------------------- build */

/// One plan step in bundle form (sorted dependencies, empty strings as null).
pub fn step_to_bundle(s: &StepInput) -> Value {
    let mut deps = s.depends_on.clone();
    deps.sort();
    let max_failed_pct = if s.completion_rule == "max_failed_pct" {
        s.max_failed_pct
    } else {
        None
    };
    let mut item = json!({
        "key": s.step_key,
        "label": s.label,
        "dependsOn": deps,
        "template": s.default_template_key.as_deref().filter(|k| !k.is_empty()),
        "filePattern": s.file_pattern.as_deref().map(str::trim).filter(|p| !p.is_empty()),
        "completionRule": s.completion_rule,
        "maxFailedPct": max_failed_pct,
        "position": s.position,
        "dependencyVersion": s.dependency_version.as_deref().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("1"),
    });
    // External prerequisites (P4) only when present, so bundles of plans
    // without them keep the digests they had before.
    if !s.requires.is_empty() {
        let mut reqs = s.requires.clone();
        reqs.sort();
        item["requires"] = json!(reqs);
    }
    item
}

/// Plan steps from a bundle plan item.
pub fn steps_from_bundle(plan: &Value) -> Vec<StepInput> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    plan.get("steps")
        .and_then(Value::as_array)
        .map(|steps| {
            steps
                .iter()
                .map(|v| StepInput {
                    step_key: s(v, "key").unwrap_or_default(),
                    label: s(v, "label"),
                    depends_on: v
                        .get("dependsOn")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|d| d.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                    default_template_key: s(v, "template"),
                    file_pattern: s(v, "filePattern"),
                    completion_rule: s(v, "completionRule").unwrap_or_else(|| "strict".into()),
                    max_failed_pct: v.get("maxFailedPct").and_then(Value::as_f64),
                    position: v.get("position").cloned().filter(|p| !p.is_null()),
                    dependency_version: s(v, "dependencyVersion"),
                    requires: v
                        .get("requires")
                        .cloned()
                        .and_then(|r| serde_json::from_value(r).ok())
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Builds a bundle. Deterministic: items are sorted and the digest covers
/// only `content`, so the same definitions, fixtures and bindings always
/// produce the same digest regardless of who exports them or when.
pub fn build_bundle(
    templates: &[TemplateSource],
    plans: &[PlanSource],
    fixtures: &[FixtureInput],
    bindings: &ExportBindings,
    provenance: &ProvenanceInput,
) -> Result<Value, Vec<String>> {
    build_bundle_with_modules(templates, plans, fixtures, &[], bindings, provenance)
}

/// One `content.pythonModules` item.
fn module_item(m: &PythonModuleSource) -> Value {
    json!({
        "name": m.name, "version": m.version, "source": m.source,
        "sha256": sha256_tag(m.source.as_bytes()),
    })
}

/// [`build_bundle`] for templates whose field pipelines use Python library
/// modules: every module version a selected template uses must be in
/// `modules` and travels in `content.pythonModules`.
pub fn build_bundle_with_modules(
    templates: &[TemplateSource],
    plans: &[PlanSource],
    fixtures: &[FixtureInput],
    modules: &[PythonModuleSource],
    bindings: &ExportBindings,
    provenance: &ProvenanceInput,
) -> Result<Value, Vec<String>> {
    let mut problems = Vec::new();
    let mut module_items: BTreeMap<(String, String), Value> = BTreeMap::new();
    for t in templates {
        for u in crate::python_library::library_uses(&t.definition) {
            let key = (u.module.clone(), u.version.clone());
            if module_items.contains_key(&key) {
                continue;
            }
            match modules
                .iter()
                .find(|m| m.name == u.module && m.version == u.version)
            {
                Some(m) => {
                    module_items.insert(key, module_item(m));
                }
                None => problems.push(format!(
                    "template {:?} uses Python library module {}@{}, which does not exist here",
                    t.key, u.module, u.version
                )),
            }
        }
    }
    if templates.is_empty() && plans.is_empty() {
        problems.push("select at least one published template or plan".to_string());
    }
    let mut tpl_items: BTreeMap<String, Value> = BTreeMap::new();
    let mut transforms = Vec::new();
    let mut capabilities = BTreeSet::new();
    let mut secrets = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    let mut connectors = BTreeSet::new();
    let mut template_versions = BTreeMap::new();
    for t in templates {
        if tpl_items.contains_key(&t.key) {
            problems.push(format!("template {:?} selected twice", t.key));
            continue;
        }
        let def = match logicalize_definition(&t.definition, &t.key, bindings) {
            Ok(d) => d,
            Err(mut p) => {
                problems.append(&mut p);
                continue;
            }
        };
        scan_definition(&t.key, &def, &mut problems);
        let connector = t.connector_name.as_ref().map(|local| {
            bindings
                .connectors
                .get(local)
                .cloned()
                .unwrap_or_else(|| local.clone())
        });
        let (s, d) = definition_bindings(&def);
        secrets.extend(s);
        destinations.extend(d);
        connectors.extend(connector.clone());
        template_capabilities(&def, &mut capabilities);
        for (pointer, code) in python_transforms(&def) {
            transforms.push(json!({
                "template": t.key, "pointer": pointer, "language": "python",
                "sha256": sha256_tag(code.as_bytes()),
            }));
        }
        let mut item = json!({
            "key": t.key, "name": t.name, "definition": def,
            "bindings": {"connector": connector},
        });
        item["sha256"] = Value::String(item_checksum(&item));
        template_versions.insert(t.key.clone(), t.version);
        tpl_items.insert(t.key.clone(), item);
    }

    let mut plan_items: BTreeMap<String, Value> = BTreeMap::new();
    let mut dependencies = Vec::new();
    let mut plan_versions = BTreeMap::new();
    for p in plans {
        if let Err(e) = validate_steps(&p.steps) {
            problems.push(format!("plan {:?}: {e}", p.key));
            continue;
        }
        capabilities.insert("plans".to_string());
        for s in &p.steps {
            let Some(tk) = s.default_template_key.as_deref().filter(|k| !k.is_empty()) else {
                continue;
            };
            match tpl_items.get(tk) {
                Some(t) => dependencies.push(json!({
                    "plan": p.key, "step": s.step_key, "template": tk,
                    "templateSha256": t["sha256"],
                })),
                None => problems.push(format!(
                    "plan {:?} step {:?} uses template {tk:?}, which is not in the release",
                    p.key, s.step_key
                )),
            }
        }
        let mut item = json!({
            "key": p.key, "name": p.name, "description": p.description,
            "steps": p.steps.iter().map(step_to_bundle).collect::<Vec<_>>(),
        });
        if p.completion_policy != "execution" {
            item["completionPolicy"] = json!(p.completion_policy);
        }
        item["sha256"] = Value::String(item_checksum(&item));
        plan_versions.insert(p.key.clone(), p.version);
        plan_items.insert(p.key.clone(), item);
    }

    let mut fixture_items: BTreeMap<(String, String), Value> = BTreeMap::new();
    let mut fixture_bytes = 0;
    for f in fixtures {
        let mut item = json!({
            "template": f.template, "name": f.name, "synthetic": true, "rows": f.rows,
        });
        if let Some(expected) = &f.expected {
            item["expected"] = json!(expected);
        }
        item["sha256"] = Value::String(item_checksum(&item));
        fixture_bytes += canonical_json(&item).len();
        if fixture_items
            .insert((f.template.clone(), f.name.clone()), item)
            .is_some()
        {
            problems.push(format!(
                "two fixtures for {:?} are called {:?}",
                f.template, f.name
            ));
        }
    }
    if fixture_bytes > MAX_FIXTURE_BYTES {
        problems.push(format!(
            "fixtures total {fixture_bytes} bytes; keep synthetic fixtures under {MAX_FIXTURE_BYTES} bytes"
        ));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    transforms.sort_by_key(|t| (t["template"].to_string(), t["pointer"].to_string()));
    dependencies.sort_by_key(|d| (d["plan"].to_string(), d["step"].to_string()));
    let mut content = json!({
        "runtime": {"api": API_VERSION, "transformRuntime": TRANSFORM_RUNTIME},
        "schemas": [{"name": "rule-template", "sha256": rule_schema_sha256()}],
        "templates": tpl_items.into_values().collect::<Vec<_>>(),
        "plans": plan_items.into_values().collect::<Vec<_>>(),
        "transforms": transforms,
        "fixtures": fixture_items.into_values().collect::<Vec<_>>(),
        "dependencies": dependencies,
        "bindings": {"secrets": secrets, "connectors": connectors, "destinations": destinations},
        "capabilities": capabilities,
    });
    // Only present when used, so bundles without library steps keep the
    // same content (and digest) as before the Python library existed.
    if !module_items.is_empty() {
        content["pythonModules"] = Value::Array(module_items.into_values().collect());
    }
    let bundle = json!({
        "format": FORMAT,
        "formatVersion": FORMAT_VERSION,
        "digest": content_digest(&content),
        "content": content,
        "provenance": {
            "label": provenance.label,
            "author": provenance.author,
            "commit": provenance.commit,
            "sourceEnvironment": provenance.source_environment,
            "sourceInstallation": provenance.source_installation,
            "templateVersions": template_versions,
            "planVersions": plan_versions,
        },
    });
    // A bundle we would refuse to import is not exported either.
    let report = verify_bundle(&bundle);
    if report.ok {
        Ok(bundle)
    } else {
        Err(report.problems)
    }
}

/* -------------------------------------------------------------- verify */

#[derive(Debug, Clone, Default, Serialize)]
pub struct BundleSummary {
    pub templates: Vec<String>,
    pub plans: Vec<String>,
    pub fixtures: usize,
    pub transforms: usize,
    /// `name@version` of each Python library module the release carries.
    pub python_modules: Vec<String>,
    pub capabilities: Vec<String>,
    pub bindings: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct VerifyReport {
    pub ok: bool,
    /// Digest the bundle declares.
    pub digest: Option<String>,
    /// Digest recomputed from `content`.
    pub computed_digest: Option<String>,
    pub format_version: Option<u64>,
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
    pub summary: BundleSummary,
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_semver(v: &str) -> Option<(u64, u64)> {
    let mut parts = v.split(['.', '-', '+']);
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Same major version, and for 0.x the same minor (pre-1.0 minors break).
pub fn api_compatible(bundle_api: &str) -> bool {
    match (parse_semver(bundle_api), parse_semver(API_VERSION)) {
        (Some((bm, bn)), Some((lm, ln))) => bm == lm && (lm > 0 || bn == ln),
        _ => false,
    }
}

/// Verifies a bundle without any installation state: format and version,
/// JSON Schema, per-item checksums, transform checksums, the content
/// digest, derived bindings and capabilities, template and plan validity,
/// fixture tests, credential heuristics, and compatibility with this build.
/// Tampering with any part of `content` fails the digest check.
pub fn verify_bundle(bundle: &Value) -> VerifyReport {
    let mut r = VerifyReport {
        digest: bundle
            .get("digest")
            .and_then(Value::as_str)
            .map(str::to_string),
        format_version: bundle.get("formatVersion").and_then(Value::as_u64),
        ..Default::default()
    };
    if bundle.get("format").and_then(Value::as_str) != Some(FORMAT) {
        r.problems
            .push(format!("not a release bundle (format must be {FORMAT:?})"));
        return r;
    }
    match r.format_version {
        Some(FORMAT_VERSION) => {}
        Some(v) => {
            r.problems.push(format!(
                "incompatible bundle format version {v}; this installation reads version {FORMAT_VERSION}"
            ));
            return r;
        }
        None => {
            r.problems.push("formatVersion is missing".into());
            return r;
        }
    }
    if let Err(errors) = COMPILED_BUNDLE_SCHEMA.validate(bundle) {
        r.problems.extend(
            errors
                .take(20)
                .map(|e| format!("schema: {}: {e}", e.instance_path)),
        );
        return r;
    }
    let content = &bundle["content"];
    let computed = content_digest(content);
    r.computed_digest = Some(computed.clone());
    if r.digest.as_deref() != Some(computed.as_str()) {
        r.problems.push(format!(
            "digest mismatch: bundle declares {} but its content hashes to {computed}; the bundle was modified after export",
            r.digest.as_deref().unwrap_or("nothing")
        ));
    }

    let mut capabilities = BTreeSet::new();
    let mut secrets = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    let mut connectors = BTreeSet::new();
    let mut templates: BTreeMap<String, &Value> = BTreeMap::new();
    let mut expected_transforms = BTreeSet::new();
    let placeholders = placeholder_bindings(content);
    for t in content["templates"].as_array().into_iter().flatten() {
        let key = t["key"].as_str().unwrap_or_default().to_string();
        if t["sha256"].as_str() != Some(item_checksum(t).as_str()) {
            r.problems.push(format!(
                "template {key:?}: checksum does not match its content"
            ));
        }
        if templates.insert(key.clone(), t).is_some() {
            r.problems.push(format!("template {key:?} appears twice"));
        }
        let def = &t["definition"];
        if def.pointer("/source/connectorId").is_some() {
            r.problems.push(format!(
                "template {key:?}: source.connectorId is an installation-local id; use bindings.connector"
            ));
        }
        for ptr in url_pointers(def) {
            if let Some(url) = def.pointer(&ptr).and_then(Value::as_str) {
                if !url.starts_with(BINDING_SCHEME) {
                    r.problems.push(format!(
                        "template {key:?}: destination URL {url:?} is not a logical binding reference"
                    ));
                }
            }
        }
        scan_definition(&key, def, &mut r.problems);
        let (s, d) = definition_bindings(def);
        secrets.extend(s);
        destinations.extend(d);
        let connector = t["bindings"]["connector"].as_str();
        connectors.extend(connector.map(str::to_string));
        template_capabilities(def, &mut capabilities);
        for (pointer, code) in python_transforms(def) {
            expected_transforms.insert((key.clone(), pointer, sha256_tag(code.as_bytes())));
        }
        match resolve_definition(def, connector, &placeholders) {
            Ok(resolved) => {
                if let Err(e) = crate::routes::templates::validate_template(&resolved) {
                    r.problems.push(format!("template {key:?}: {e}"));
                }
            }
            Err(missing) => r.problems.push(format!(
                "template {key:?} uses undeclared bindings: {}",
                missing.join(", ")
            )),
        }
    }
    let declared_transforms: BTreeSet<(String, String, String)> = content["transforms"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            (
                t["template"].as_str().unwrap_or_default().to_string(),
                t["pointer"].as_str().unwrap_or_default().to_string(),
                t["sha256"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    if declared_transforms != expected_transforms {
        r.problems.push(
            "transforms do not match the Python code in the template definitions".to_string(),
        );
    }

    // Python library modules: exactly the versions the templates use, each
    // with a source matching its checksum.
    let mut used_modules: BTreeSet<(String, String)> = BTreeSet::new();
    for t in templates.values() {
        for u in crate::python_library::library_uses(&t["definition"]) {
            used_modules.insert((u.module, u.version));
        }
    }
    let mut carried_modules: BTreeSet<(String, String)> = BTreeSet::new();
    for m in content["pythonModules"].as_array().into_iter().flatten() {
        let key = (
            m["name"].as_str().unwrap_or_default().to_string(),
            m["version"].as_str().unwrap_or_default().to_string(),
        );
        let label = format!("Python library module {}@{}", key.0, key.1);
        let source = m["source"].as_str().unwrap_or_default();
        if m["sha256"].as_str() != Some(sha256_tag(source.as_bytes()).as_str()) {
            r.problems
                .push(format!("{label}: checksum does not match its source"));
        }
        let inspection = crate::python_library::inspect(source);
        if !inspection.ok {
            r.problems.push(format!(
                "{label} cannot be used: {}",
                inspection.errors.join("; ")
            ));
        }
        if !carried_modules.insert(key.clone()) {
            r.problems.push(format!("{label} appears twice"));
        }
        if !used_modules.contains(&key) {
            r.problems.push(format!(
                "{label} is not used by any template in the release"
            ));
        }
    }
    for (name, version) in used_modules.difference(&carried_modules) {
        r.problems.push(format!(
            "a template uses Python library module {name}@{version}, which the release does not carry"
        ));
    }

    let mut plan_keys = Vec::new();
    for p in content["plans"].as_array().into_iter().flatten() {
        let key = p["key"].as_str().unwrap_or_default().to_string();
        if p["sha256"].as_str() != Some(item_checksum(p).as_str()) {
            r.problems
                .push(format!("plan {key:?}: checksum does not match its content"));
        }
        capabilities.insert("plans".to_string());
        let steps = steps_from_bundle(p);
        if let Err(e) = validate_steps(&steps) {
            r.problems.push(format!("plan {key:?}: {e}"));
        }
        for s in &steps {
            if let Some(tk) = s.default_template_key.as_deref() {
                if !templates.contains_key(tk) {
                    r.problems.push(format!(
                        "plan {key:?} step {:?} depends on template {tk:?}, which is not in the release",
                        s.step_key
                    ));
                }
            }
        }
        plan_keys.push(key);
    }
    for d in content["dependencies"].as_array().into_iter().flatten() {
        let tk = d["template"].as_str().unwrap_or_default();
        let want = templates.get(tk).map(|t| &t["sha256"]);
        if want != Some(&d["templateSha256"]) {
            r.problems.push(format!(
                "dependency on template {tk:?} does not match the template in the release"
            ));
        }
    }

    let mut fixture_count = 0;
    for f in content["fixtures"].as_array().into_iter().flatten() {
        fixture_count += 1;
        let tk = f["template"].as_str().unwrap_or_default();
        if f["sha256"].as_str() != Some(item_checksum(f).as_str()) {
            r.problems.push(format!(
                "fixture {:?}: checksum does not match its content",
                f["name"].as_str().unwrap_or("?")
            ));
        }
        match templates.get(tk) {
            Some(t) => check_fixture(f, &t["definition"], &mut r.problems),
            None => r.problems.push(format!(
                "fixture {:?} targets template {tk:?}, which is not in the release",
                f["name"].as_str().unwrap_or("?")
            )),
        }
    }

    let declared_caps: BTreeSet<String> =
        str_list(content.get("capabilities")).into_iter().collect();
    if declared_caps != capabilities {
        r.problems.push(format!(
            "declared capabilities {declared_caps:?} differ from what the content requires {capabilities:?}"
        ));
    }
    let set = |k: &str| -> BTreeSet<String> {
        str_list(content.pointer(&format!("/bindings/{k}")))
            .into_iter()
            .collect()
    };
    for (k, derived) in [
        ("secrets", &secrets),
        ("destinations", &destinations),
        ("connectors", &connectors),
    ] {
        if &set(k) != derived {
            r.problems.push(format!(
                "bindings.{k} does not match the references in the templates"
            ));
        }
    }
    scan_strings(content, &mut r.problems);

    // Compatibility with this build.
    let api = content["runtime"]["api"].as_str().unwrap_or_default();
    if !api_compatible(api) {
        r.problems.push(format!(
            "incompatible platform version: bundle built by API {api}, this installation runs {API_VERSION}"
        ));
    }
    let runtime = content["runtime"]["transformRuntime"]
        .as_str()
        .unwrap_or_default();
    if runtime != TRANSFORM_RUNTIME {
        r.problems.push(format!(
            "incompatible transform runtime {runtime:?}; this installation provides {TRANSFORM_RUNTIME:?}"
        ));
    }
    for cap in &capabilities {
        if !SUPPORTED_CAPABILITIES.contains(&cap.as_str()) {
            r.problems.push(format!(
                "requires capability {cap:?}, which this installation does not support"
            ));
        }
    }
    let local_schema = rule_schema_sha256();
    for s in content["schemas"].as_array().into_iter().flatten() {
        if s["name"] == "rule-template" && s["sha256"].as_str() != Some(local_schema.as_str()) {
            r.warnings.push(
                "rule-template schema differs from this installation's; definitions were re-validated against the local schema".into(),
            );
        }
    }

    r.problems.dedup();
    r.summary = BundleSummary {
        templates: templates.keys().cloned().collect(),
        plans: plan_keys,
        fixtures: fixture_count,
        transforms: expected_transforms.len(),
        python_modules: carried_modules
            .iter()
            .map(|(n, v)| format!("{n}@{v}"))
            .collect(),
        capabilities: capabilities.into_iter().collect(),
        bindings: BTreeMap::from([
            ("secrets".to_string(), secrets.into_iter().collect()),
            (
                "destinations".to_string(),
                destinations.into_iter().collect(),
            ),
            ("connectors".to_string(), connectors.into_iter().collect()),
        ]),
    };
    r.ok = r.problems.is_empty();
    r
}

/// Object form of a bundle's `content.templates` keyed by template key.
pub fn template_items(bundle: &Value) -> Map<String, Value> {
    bundle["content"]["templates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some((t["key"].as_str()?.to_string(), t.clone())))
        .collect()
}

/* ------------------------------------------- static fixture rendering */

// CI fixture checks render payloads statically: $from and $literal resolve,
// while $py, $fromResponse and $lookup become labelled placeholders. Real previews
// (Python evaluated, response fixtures) are routes::dry_run::run_preview.
/// Normalize either template shape into (stepName, payloadMapping) pairs.
fn extract_steps(template: &Value) -> Vec<(String, serde_json::Map<String, Value>)> {
    if let Some(steps) = template.get("steps").and_then(|s| s.as_array()) {
        return steps
            .iter()
            .map(|s| {
                let name = s
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("step")
                    .to_string();
                let mapping = s
                    .get("mapping")
                    .and_then(|m| m.get("payload"))
                    .and_then(|p| p.as_object())
                    .cloned()
                    .unwrap_or_default();
                (name, mapping)
            })
            .collect();
    }
    let mapping = template
        .get("mapping")
        .and_then(|m| m.get("payload"))
        .and_then(|p| p.as_object())
        .cloned()
        .unwrap_or_default();
    vec![("main".to_string(), mapping)]
}

fn render(mapping: &serde_json::Map<String, Value>, row: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for (k, v) in mapping {
        out.insert(k.clone(), resolve(v, row));
    }
    Value::Object(out)
}

fn resolve(template: &Value, row: &Value) -> Value {
    if let Some(obj) = template.as_object() {
        if let Some(field) = obj.get("$from").and_then(|v| v.as_str()) {
            return row.get(field).cloned().unwrap_or(Value::Null);
        }
        if let Some(expr) = obj.get("$py").and_then(|v| v.as_str()) {
            return Value::String(format!("<py: {expr}>"));
        }
        if let Some(step) = obj.get("$fromResponse").and_then(|v| v.as_str()) {
            let path = obj.get("path").and_then(|v| v.as_str()).unwrap_or("$");
            return Value::String(format!("<response of {step}: {path}>"));
        }
        if let Some(body) = obj.get("$lookup") {
            let entity = body.get("entity").and_then(|v| v.as_str()).unwrap_or("");
            return Value::String(format!("<parent {entity}: resolved at dispatch>"));
        }
        if let Some(lit) = obj.get("$literal") {
            return lit.clone();
        }
        let mut out = serde_json::Map::new();
        for (k, v) in obj {
            out.insert(k.clone(), resolve(v, row));
        }
        return Value::Object(out);
    }
    if let Some(arr) = template.as_array() {
        return Value::Array(arr.iter().map(|v| resolve(v, row)).collect());
    }
    template.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(url: &str, secret: Option<&str>) -> Value {
        let mut dest = json!({"type": "http", "method": "POST", "url": url,
            "headers": {"Content-Type": "application/json"}});
        if let Some(s) = secret {
            dest["auth"] = json!({"type": "bearer", "secretRef": s});
        }
        json!({
            "id": "rt_customers", "version": 1, "name": "Customers",
            "source": {"type": "csv", "schema": [
                {"name": "email", "type": "string"}, {"name": "name", "type": "string"}]},
            "preprocess": [{"id": "p1", "field": "name", "fn": "python", "code": "value.strip()"}],
            "mapping": {"payload": {
                "email": {"$from": "email"},
                "name": {"$from": "name"},
                "upper": {"$py": "row['name'].upper()"}
            }},
            "destination": dest
        })
    }

    fn bindings() -> ExportBindings {
        ExportBindings {
            destinations: vec![("crm".into(), "https://crm.dev.example.test/".into())],
            secrets: HashMap::from([("crm.key.dev".into(), "crm.key".into())]),
            connectors: HashMap::new(),
        }
    }

    fn sources() -> (Vec<TemplateSource>, Vec<PlanSource>) {
        let t = TemplateSource {
            key: "rt_customers".into(),
            name: "Customers".into(),
            version: 3,
            definition: template(
                "https://crm.dev.example.test/v1/contacts",
                Some("crm.key.dev"),
            ),
            connector_name: None,
        };
        let p = PlanSource {
            key: "plan_wave1".into(),
            version: 2,
            name: "Wave 1".into(),
            description: None,
            steps: vec![StepInput {
                step_key: "customers".into(),
                label: None,
                depends_on: vec![],
                default_template_key: Some("rt_customers".into()),
                file_pattern: Some("customers_*.csv".into()),
                completion_rule: "strict".into(),
                max_failed_pct: None,
                position: Some(json!({"x": 10, "y": 20})),
                dependency_version: Some("2".into()),
                requires: vec![],
            }],
            completion_policy: "execution".into(),
        };
        (vec![t], vec![p])
    }

    fn fixture() -> FixtureInput {
        FixtureInput {
            template: "rt_customers".into(),
            name: "two customers".into(),
            rows: vec![
                json!({"email": "a@example.test", "name": "Ada"}),
                json!({"email": "b@example.test", "name": "Bo"}),
            ],
            expected: Some(vec![
                json!({"email": "a@example.test", "name": "Ada"}),
                json!({"email": "b@example.test", "name": "Bo"}),
            ]),
        }
    }

    fn build() -> Value {
        let (t, p) = sources();
        build_bundle(
            &t,
            &p,
            &[fixture()],
            &bindings(),
            &ProvenanceInput::default(),
        )
        .expect("bundle builds")
    }

    #[test]
    fn canonical_json_sorts_keys_and_is_stable() {
        let a = json!({"b": 1, "a": {"y": [2, {"d": 1, "c": 2}], "x": "é\n"}});
        let b: Value =
            serde_json::from_str(r#"{"a":{"x":"é\n","y":[2,{"c":2,"d":1}]},"b":1}"#).unwrap();
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(
            canonical_json(&a),
            r#"{"a":{"x":"é\n","y":[2,{"c":2,"d":1}]},"b":1}"#
        );
    }

    #[test]
    fn export_is_deterministic_and_verifies() {
        let a = build();
        let (mut t, mut p) = sources();
        t.reverse();
        p.reverse();
        let b = build_bundle(
            &t,
            &p,
            &[fixture()],
            &bindings(),
            &ProvenanceInput {
                author: Some("someone-else@example.test".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            a["digest"], b["digest"],
            "provenance must not change identity"
        );
        let report = verify_bundle(&a);
        assert!(report.ok, "{:?}", report.problems);
        assert_eq!(report.digest, report.computed_digest);
        assert_eq!(report.summary.templates, vec!["rt_customers"]);
        assert!(report
            .summary
            .capabilities
            .contains(&"transform:python".to_string()));
    }

    #[test]
    fn local_identifiers_become_logical_references() {
        let b = build();
        let def = &b["content"]["templates"][0]["definition"];
        assert_eq!(def["destination"]["url"], "binding://crm/v1/contacts");
        assert_eq!(def["destination"]["auth"]["secretRef"], "crm.key");
        assert_eq!(b["content"]["bindings"]["destinations"], json!(["crm"]));
        assert_eq!(b["content"]["bindings"]["secrets"], json!(["crm.key"]));
        let text = b.to_string();
        assert!(!text.contains("crm.dev.example.test"));
        assert!(!text.contains("crm.key.dev"));
        assert_eq!(b["content"]["transforms"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn resolve_round_trips_and_reports_missing_bindings() {
        let b = build();
        let def = &b["content"]["templates"][0]["definition"];
        let local = ImportBindings {
            destinations: HashMap::from([("crm".into(), "https://crm.uat.example.test".into())]),
            secrets: HashMap::from([("crm.key".into(), "crm.key.uat".into())]),
            connectors: HashMap::new(),
        };
        let resolved = resolve_definition(def, None, &local).unwrap();
        assert_eq!(
            resolved["destination"]["url"],
            "https://crm.uat.example.test/v1/contacts"
        );
        assert_eq!(resolved["destination"]["auth"]["secretRef"], "crm.key.uat");
        crate::routes::templates::validate_template(&resolved).unwrap();

        let missing = resolve_definition(def, Some("sf"), &ImportBindings::default()).unwrap_err();
        assert_eq!(
            missing,
            vec![
                "connector \"sf\"".to_string(),
                "destination binding \"crm\"".to_string(),
                "secret \"crm.key\"".to_string()
            ]
        );
    }

    #[test]
    fn unbound_destination_is_refused_at_export() {
        let (t, _) = sources();
        let err = build_bundle(
            &t,
            &[],
            &[],
            &ExportBindings::default(),
            &ProvenanceInput::default(),
        )
        .unwrap_err();
        assert!(err[0].contains("matches no destination binding"), "{err:?}");
    }

    #[test]
    fn tampering_is_detected() {
        let good = build();
        let mut b = good.clone();
        b["content"]["templates"][0]["definition"]["destination"]["url"] =
            json!("binding://crm/v1/other");
        let r = verify_bundle(&b);
        assert!(!r.ok);
        assert!(
            r.problems.iter().any(|p| p.contains("digest mismatch")),
            "{:?}",
            r.problems
        );
        assert!(
            r.problems.iter().any(|p| p.contains("checksum")),
            "{:?}",
            r.problems
        );

        // Recomputing the item checksum is not enough: the digest still differs.
        let mut b = good.clone();
        b["content"]["fixtures"][0]["rows"][0]["name"] = json!("Mallory");
        let item = b["content"]["fixtures"][0].clone();
        b["content"]["fixtures"][0]["sha256"] = json!(item_checksum(&item));
        let r = verify_bundle(&b);
        assert!(r.problems.iter().any(|p| p.contains("digest mismatch")));

        // Changing the declared digest to match does not hide changed code
        // from the transform checksums.
        let mut b = good.clone();
        b["content"]["templates"][0]["definition"]["mapping"]["payload"]["upper"] =
            json!({"$py": "__import__('os')"});
        let t = b["content"]["templates"][0].clone();
        b["content"]["templates"][0]["sha256"] = json!(item_checksum(&t));
        b["digest"] = json!(content_digest(&b["content"]));
        let r = verify_bundle(&b);
        assert!(
            r.problems
                .iter()
                .any(|p| p.contains("transforms do not match")),
            "{:?}",
            r.problems
        );

        // Provenance is not part of the identity.
        let mut b = good;
        b["provenance"]["author"] = json!("other@example.test");
        assert!(verify_bundle(&b).ok);
    }

    #[test]
    fn incompatible_versions_and_capabilities_are_rejected() {
        let mut b = build();
        b["formatVersion"] = json!(2);
        let r = verify_bundle(&b);
        assert!(r.problems[0].contains("incompatible bundle format version 2"));

        let mut b = build();
        b["content"]["runtime"]["api"] = json!("9.0.0");
        b["digest"] = json!(content_digest(&b["content"]));
        assert!(verify_bundle(&b)
            .problems
            .iter()
            .any(|p| p.contains("incompatible platform version")));

        let mut b = build();
        b["content"]["capabilities"] = json!([
            "auth:bearer",
            "plans",
            "quantum:teleport",
            "source:csv",
            "transform:python"
        ]);
        b["digest"] = json!(content_digest(&b["content"]));
        let r = verify_bundle(&b);
        assert!(
            r.problems
                .iter()
                .any(|p| p.contains("declared capabilities")),
            "{:?}",
            r.problems
        );
        assert!(api_compatible(API_VERSION));
    }

    #[test]
    fn credentials_are_refused() {
        let (mut t, _) = sources();
        t[0].definition["destination"]["headers"]["Authorization"] = json!("Bearer abc123def");
        t[0].definition["source"]["options"] = json!({"password": "hunter22"});
        let err = build_bundle(&t, &[], &[], &bindings(), &ProvenanceInput::default()).unwrap_err();
        assert!(
            err.iter().any(|e| e.contains("\"Authorization\"")),
            "{err:?}"
        );
        assert!(
            err.iter().any(|e| e.contains("source.options.password")),
            "{err:?}"
        );

        let (mut t, _) = sources();
        t[0].definition["destination"]["headers"]["X-Note"] =
            json!("-----BEGIN RSA PRIVATE KEY-----");
        let err = build_bundle(&t, &[], &[], &bindings(), &ProvenanceInput::default()).unwrap_err();
        assert!(err.iter().any(|e| e.contains("private key")), "{err:?}");

        assert!(contains_secret_value(
            "{\"a\":\"x-s3cr3t-value\"}",
            &["s3cr3t-value".into()]
        ));
        assert!(contains_secret_value(
            r#"{"a":"q\"uote-secret"}"#,
            &["q\"uote-secret".into()]
        ));
        assert!(!contains_secret_value("{\"a\":\"abc\"}", &["abc".into()]));
    }

    #[test]
    fn fixtures_are_tested_against_the_mapping() {
        let (t, _) = sources();
        let mut bad = fixture();
        bad.rows[1] = json!({"email": "b@example.test"});
        bad.expected.as_mut().unwrap()[0] = json!({"email": "wrong@example.test"});
        let err =
            build_bundle(&t, &[], &[bad], &bindings(), &ProvenanceInput::default()).unwrap_err();
        assert!(
            err.iter().any(|e| e.contains("lacks field \"name\"")),
            "{err:?}"
        );
        assert!(
            err.iter().any(|e| e.contains("field \"email\" renders")),
            "{err:?}"
        );

        let mut extra = fixture();
        extra.rows[0]["ssn"] = json!("000-00-0000");
        extra.expected = None;
        let err =
            build_bundle(&t, &[], &[extra], &bindings(), &ProvenanceInput::default()).unwrap_err();
        assert!(
            err.iter().any(|e| e.contains("does not declare")),
            "{err:?}"
        );
    }

    #[test]
    fn plans_must_carry_their_templates() {
        let (_, p) = sources();
        let err = build_bundle(&[], &p, &[], &bindings(), &ProvenanceInput::default()).unwrap_err();
        assert!(err[0].contains("not in the release"), "{err:?}");
        let b = build();
        assert_eq!(b["content"]["dependencies"][0]["template"], "rt_customers");
        assert_eq!(
            b["content"]["dependencies"][0]["templateSha256"],
            b["content"]["templates"][0]["sha256"]
        );
        let steps = steps_from_bundle(&b["content"]["plans"][0]);
        assert_eq!(
            steps[0].default_template_key.as_deref(),
            Some("rt_customers")
        );
        assert_eq!(steps[0].position, Some(json!({"x": 10, "y": 20})));
        // The dependency version a step provides travels with the plan, so a
        // promoted plan gates on the same versions it did where it was built.
        assert_eq!(steps[0].dependency_version.as_deref(), Some("2"));
    }

    #[test]
    fn connector_ids_travel_as_names() {
        let (mut t, _) = sources();
        t[0].definition["source"]["connectorId"] = json!(42);
        t[0].connector_name = Some("sf-dev".into());
        let mut bind = bindings();
        bind.connectors.insert("sf-dev".into(), "salesforce".into());
        let b = build_bundle(&t, &[], &[], &bind, &ProvenanceInput::default()).unwrap();
        let item = &b["content"]["templates"][0];
        assert!(item["definition"]["source"].get("connectorId").is_none());
        assert_eq!(item["bindings"]["connector"], "salesforce");
        assert_eq!(
            b["content"]["bindings"]["connectors"],
            json!(["salesforce"])
        );
        let local = ImportBindings {
            destinations: HashMap::from([("crm".into(), "https://x.test".into())]),
            secrets: HashMap::from([("crm.key".into(), "k".into())]),
            connectors: HashMap::from([("salesforce".into(), 7)]),
        };
        let resolved = resolve_definition(&item["definition"], Some("salesforce"), &local).unwrap();
        assert_eq!(resolved["source"]["connectorId"], 7);
    }

    const PHONE_MODULE: &str =
        "import re\n\ndef normalize_phone(value, row, default_country='PT'):\n    return re.sub(r'[^0-9+]', '', value or '')\n";

    fn with_library_step(mut t: Vec<TemplateSource>) -> Vec<TemplateSource> {
        t[0].definition["mapping"]["payload"]["phone"] = json!({"$from": "name", "$steps": [
            {"fn": "builtin.trim"},
            {"lib": {"module": "hotel_helpers", "version": "1.2.0", "function": "normalize_phone"}}
        ]});
        t
    }

    fn phone_module() -> PythonModuleSource {
        PythonModuleSource {
            name: "hotel_helpers".into(),
            version: "1.2.0".into(),
            source: PHONE_MODULE.into(),
        }
    }

    #[test]
    fn library_modules_travel_with_the_templates_that_use_them() {
        let (t, _) = sources();
        // Without library steps the content has no pythonModules key at all,
        // so earlier bundles keep their digest.
        let plain = build_bundle(&t, &[], &[], &bindings(), &ProvenanceInput::default()).unwrap();
        assert!(plain["content"].get("pythonModules").is_none());

        let t = with_library_step(t);
        let err = build_bundle(&t, &[], &[], &bindings(), &ProvenanceInput::default()).unwrap_err();
        assert!(
            err.iter().any(|p| p.contains("hotel_helpers@1.2.0")),
            "{err:?}"
        );

        let unused = PythonModuleSource {
            version: "9".into(),
            ..phone_module()
        };
        let b = build_bundle_with_modules(
            &t,
            &[],
            &[],
            &[phone_module(), unused],
            &bindings(),
            &ProvenanceInput::default(),
        )
        .expect("bundle builds");
        let modules = b["content"]["pythonModules"].as_array().unwrap();
        assert_eq!(modules.len(), 1, "only the used version travels");
        assert_eq!(modules[0]["source"], PHONE_MODULE);
        let report = verify_bundle(&b);
        assert!(report.ok, "{:?}", report.problems);
        assert_eq!(report.summary.python_modules, vec!["hotel_helpers@1.2.0"]);
        assert!(report
            .summary
            .capabilities
            .contains(&"transform:python_library".to_string()));
    }

    #[test]
    fn tampered_or_missing_library_modules_are_rejected() {
        let (t, _) = sources();
        let t = with_library_step(t);
        let b = build_bundle_with_modules(
            &t,
            &[],
            &[],
            &[phone_module()],
            &bindings(),
            &ProvenanceInput::default(),
        )
        .unwrap();
        let reseal = |mut b: Value| {
            b["digest"] = Value::String(content_digest(&b["content"]));
            b
        };

        let mut changed = b.clone();
        changed["content"]["pythonModules"][0]["source"] =
            json!(format!("{PHONE_MODULE}\nX = 1\n"));
        let r = verify_bundle(&reseal(changed));
        assert!(r
            .problems
            .iter()
            .any(|p| p.contains("checksum does not match its source")));

        let mut dropped = b.clone();
        dropped["content"]["pythonModules"] = json!([]);
        let r = verify_bundle(&reseal(dropped));
        assert!(
            r.problems.iter().any(|p| p.contains("does not carry")),
            "{:?}",
            r.problems
        );

        let mut unsafe_code = b.clone();
        let evil = "import os\ndef normalize_phone(value, row):\n    return os.getcwd()\n";
        unsafe_code["content"]["pythonModules"][0]["source"] = json!(evil);
        unsafe_code["content"]["pythonModules"][0]["sha256"] = json!(sha256_tag(evil.as_bytes()));
        let r = verify_bundle(&reseal(unsafe_code));
        assert!(
            r.problems.iter().any(|p| p.contains("import of 'os'")),
            "{:?}",
            r.problems
        );
    }
}
