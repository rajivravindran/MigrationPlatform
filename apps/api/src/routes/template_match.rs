//! "Upload a file" template matching (WS2, DEF-001).
//!
//! `POST /templates/match` reads the start of an uploaded file (or every
//! file of a `.tar.gz` / `.zip` package) and ranks the organization's
//! templates by how well their declared source fits: CSV header names, JSON
//! keys, or the XML record tag and its fields. The dialog preselects the
//! best match and lets the operator change it.

use std::collections::{HashMap, HashSet};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::archive::{self, ArchiveKind};
use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::sampling;
use crate::sources::{self, RegisteredSource};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/templates/match", post(match_templates))
}

/// Bytes of a single file read to recognise its shape.
const SHAPE_BYTES: usize = 1 << 20;
/// Candidates returned per file.
const MAX_CANDIDATES: usize = 12;
/// Records per second of a template that runs one row at a time (DEF-009).
const SEQUENTIAL_RPS: f64 = 5.0;

/// A template version the dialog may offer.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CandidateTemplate {
    pub id: i64,
    pub template_key: String,
    pub version: i32,
    pub name: String,
    pub schema_json: Value,
}

/// The version of each template that a new job from the dialog would run:
/// the template's *active* version (DEF-016), else its latest published
/// version. It must agree with `GET /rule-templates?published=true`, which
/// fills the dialog's template choices: after "Make v1 active" the match
/// used to preselect the newer v2 and start the job on it (DEF-020).
pub(crate) async fn candidate_templates(
    db: &sqlx::PgPool,
    org: i64,
) -> sqlx::Result<Vec<CandidateTemplate>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (t.template_key) t.id, t.template_key, t.version, t.name, t.schema_json
         FROM rule_templates t
         LEFT JOIN template_active_versions a ON a.org_id = t.org_id AND a.template_key = t.template_key
         WHERE t.org_id = $1 AND t.published
         ORDER BY t.template_key,
                  CASE WHEN a.rule_template_id = t.id THEN 0 ELSE 1 END,
                  t.version DESC",
    )
    .bind(org)
    .fetch_all(db)
    .await
}

/// Reads an object, or its first `max` bytes. Returns the bytes and whether
/// they are only the start of a larger object.
pub(crate) async fn read_object(
    state: &AppState,
    bucket: &str,
    key: &str,
    max: Option<usize>,
) -> ApiResult<(Vec<u8>, bool)> {
    let mut req = state.s3.get_object().bucket(bucket).key(key);
    if let Some(max) = max {
        req = req.range(format!("bytes=0-{}", max.saturating_sub(1)));
    }
    let out = req
        .send()
        .await
        .map_err(|e| ApiError::External(format!("s3 get: {e}")))?;
    let total = out
        .content_range()
        .and_then(|r| r.rsplit('/').next().and_then(|n| n.parse::<i64>().ok()));
    let bytes = out
        .body
        .collect()
        .await
        .map_err(|e| ApiError::External(format!("s3 read: {e}")))?
        .into_bytes()
        .to_vec();
    let truncated = match (max, total) {
        (Some(_), Some(t)) => (bytes.len() as i64) < t,
        (Some(m), None) => bytes.len() >= m,
        (None, _) => false,
    };
    Ok((bytes, truncated))
}

/// Stores bytes the API derived from an upload (a rewritten package, the
/// first records of a file) as a new registered source, content-addressed
/// like `POST /files`.
pub(crate) async fn store_derived(
    state: &AppState,
    org: i64,
    created_by: Option<i64>,
    filename: &str,
    bytes: Vec<u8>,
) -> ApiResult<RegisteredSource> {
    let sha = hex::encode(Sha256::digest(&bytes));
    let key = format!("uploads/{org}/{}/{sha}", &sha[..2]);
    let size = bytes.len() as i64;
    let put = state
        .s3
        .put_object()
        .bucket(&state.cfg.minio_bucket)
        .key(&key)
        .body(bytes.into())
        .content_type("application/octet-stream")
        .metadata("original-filename", filename)
        .send()
        .await
        .map_err(|e| ApiError::External(format!("s3 put: {e}")))?;
    sources::register_upload(
        &state.db,
        sources::NewUpload {
            org,
            created_by,
            bucket: &state.cfg.minio_bucket,
            key: &key,
            sha256: &sha,
            etag: put.e_tag().map(|e| e.trim_matches('"')),
            size,
            filename,
        },
    )
    .await
}

// ---------------------------------------------------------------------------
// File shapes
// ---------------------------------------------------------------------------

/// What a file offers a template: its format and field names.
#[derive(Debug, Clone, Serialize)]
pub struct FileShape {
    pub format: &'static str,
    pub fields: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// csv | json | xml, or None for a file a job cannot read.
pub fn data_format(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".csv") || lower.ends_with(".tsv") || lower.ends_with(".txt") {
        Some("csv")
    } else if lower.ends_with(".json") || lower.ends_with(".ndjson") || lower.ends_with(".jsonl") {
        Some("json")
    } else if lower.ends_with(".xml") {
        Some("xml")
    } else {
        None
    }
}

/// The element that repeats under the document root: the likely record tag.
pub fn detect_record_tag(bytes: &[u8]) -> Option<String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut bump = |name: &[u8]| {
        let name = String::from_utf8_lossy(name).into_owned();
        match counts.iter_mut().find(|(n, _)| *n == name) {
            Some((_, c)) => *c += 1,
            None => counts.push((name, 1)),
        }
    };
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                depth += 1;
                if depth == 2 {
                    bump(e.name().as_ref());
                }
            }
            Ok(Event::Empty(e)) if depth == 1 => bump(e.name().as_ref()),
            Ok(Event::End(_)) => depth = depth.saturating_sub(1),
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    counts.into_iter().max_by_key(|(_, c)| *c).map(|(n, _)| n)
}

fn shape_with_tag(bytes: &[u8], truncated: bool, tag: &str) -> FileShape {
    match sampling::xml::sample(bytes, 50, tag, truncated) {
        Ok(s) => FileShape {
            format: "xml",
            fields: s.columns.into_iter().map(|c| c.name).collect(),
            record_tag: Some(tag.to_string()),
            error: None,
        },
        Err(e) => FileShape {
            format: "xml",
            fields: Vec::new(),
            record_tag: Some(tag.to_string()),
            error: Some(e.to_string()),
        },
    }
}

/// The shape of a file from its first bytes.
pub fn file_shape(format: &'static str, bytes: &[u8], truncated: bool) -> FileShape {
    let sampled = match format {
        "csv" => sampling::csv::sample(bytes, 50, truncated),
        "json" => sampling::json::sample(bytes, 50, truncated),
        _ => {
            let tag = detect_record_tag(bytes).unwrap_or_else(|| "record".into());
            return shape_with_tag(bytes, truncated, &tag);
        }
    };
    match sampled {
        Ok(s) => FileShape {
            format,
            fields: s.columns.into_iter().map(|c| c.name).collect(),
            record_tag: None,
            error: None,
        },
        Err(e) => FileShape {
            format,
            fields: Vec::new(),
            record_tag: None,
            error: Some(e.to_string()),
        },
    }
}

// ---------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub template_id: i64,
    pub template_key: String,
    pub name: String,
    pub version: i32,
    /// Template fields found in the file.
    pub matched: usize,
    /// Fields the template declares.
    pub total: usize,
    /// False when a job would refuse this file (another format, or no
    /// records under the template's XML record tag).
    pub compatible: bool,
    pub score: f64,
    pub reason: String,
    pub missing: Vec<String>,
    pub unused: Vec<String>,
    /// Expected records per second for the time estimate, and its basis:
    /// `history` (recent jobs of this template) or `settings` (row mode and
    /// destination limit).
    pub rows_per_sec: f64,
    pub rate_basis: &'static str,
}

fn norm(s: &str) -> String {
    s.trim().trim_start_matches('@').to_ascii_lowercase()
}

fn collect_from_refs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            if let Some(Value::String(f)) = m.get("$from") {
                out.push(f.split('.').next().unwrap_or(f).to_string());
            }
            for x in m.values() {
                collect_from_refs(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_from_refs(x, out)),
        _ => {}
    }
}

/// Source fields a template reads: its declared schema, else the fields its
/// mapping and preprocessing name.
pub fn template_fields(schema: &Value) -> Vec<String> {
    let declared: Vec<String> = schema
        .pointer("/source/schema")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| f.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !declared.is_empty() {
        return declared;
    }
    let mut refs = Vec::new();
    for key in ["mapping", "steps"] {
        if let Some(v) = schema.get(key) {
            collect_from_refs(v, &mut refs);
        }
    }
    if let Some(pre) = schema.get("preprocess").and_then(Value::as_array) {
        refs.extend(
            pre.iter()
                .filter_map(|p| p.get("field").and_then(Value::as_str))
                .map(str::to_string),
        );
    }
    let mut seen = HashSet::new();
    refs.retain(|r| !r.is_empty() && seen.insert(norm(r)));
    refs
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn list_some(names: &[String]) -> String {
    let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    let more = names.len().saturating_sub(3);
    if more > 0 {
        format!("{} and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// How well one template fits a file. `xml_shapes` holds the file's shape
/// under each record tag a template declares.
pub fn score_template(
    tpl: &CandidateTemplate,
    file: &FileShape,
    xml_shapes: &HashMap<String, FileShape>,
    rate: (f64, &'static str),
) -> Candidate {
    let tpl_type = tpl
        .schema_json
        .pointer("/source/type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let fields = template_fields(&tpl.schema_json);
    let total = fields.len();
    let mut shape = file;
    let mut tag_note = String::new();
    let mut compatible = tpl_type.is_empty() || tpl_type == file.format;
    if compatible && file.format == "xml" {
        let tag = tpl
            .schema_json
            .pointer("/source/options/recordTag")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .unwrap_or("record");
        if let Some(s) = xml_shapes.get(tag) {
            shape = s;
        }
        if shape.fields.is_empty() {
            compatible = false;
            tag_note = format!("no <{tag}> records in this file");
        } else {
            tag_note = format!("record tag <{tag}>");
        }
    }
    let have: HashMap<String, &String> = shape.fields.iter().map(|f| (norm(f), f)).collect();
    let want: HashSet<String> = fields.iter().map(|f| norm(f)).collect();
    let matched = fields
        .iter()
        .filter(|f| have.contains_key(&norm(f)))
        .count();
    let missing: Vec<String> = fields
        .iter()
        .filter(|f| !have.contains_key(&norm(f)))
        .cloned()
        .collect();
    let unused: Vec<String> = shape
        .fields
        .iter()
        .filter(|f| !want.contains(&norm(f)))
        .cloned()
        .collect();
    let unit = if file.format == "csv" {
        ("column", "columns")
    } else {
        ("field", "fields")
    };
    let reason = if !(tpl_type.is_empty() || tpl_type == file.format) {
        format!(
            "reads {} files; this file is {}",
            tpl_type.to_uppercase(),
            file.format.to_uppercase()
        )
    } else if !tag_note.is_empty() && !compatible {
        tag_note
    } else {
        let mut r = if total == 0 {
            "the template declares no source fields".to_string()
        } else {
            format!("{matched} of {} match", plural(total, unit.0, unit.1))
        };
        if !tag_note.is_empty() {
            r = format!("{tag_note} and {r}");
        }
        if total > 0 && !unused.is_empty() && matched > 0 {
            r.push_str(&format!(
                "; {} not used by the template ({})",
                plural(unused.len(), unit.0, unit.1),
                list_some(&unused)
            ));
        }
        r
    };
    // Coverage of the template's fields weighs most; coverage of the
    // file's fields breaks ties between templates that read a subset.
    let score = if !compatible || total == 0 {
        0.0
    } else {
        let tpl_cov = matched as f64 / total as f64;
        let file_cov = if shape.fields.is_empty() {
            0.0
        } else {
            matched as f64 / shape.fields.len() as f64
        };
        ((tpl_cov * 0.7 + file_cov * 0.3) * 1000.0).round() / 1000.0
    };
    Candidate {
        template_id: tpl.id,
        template_key: tpl.template_key.clone(),
        name: tpl.name.clone(),
        version: tpl.version,
        matched,
        total,
        compatible,
        score,
        reason,
        missing,
        unused,
        rows_per_sec: rate.0,
        rate_basis: rate.1,
    }
}

/// Default destination limit (requests per second), as the orchestrator's
/// `DESTINATION_QUOTA_DEFAULT_RPS`.
pub(crate) fn default_quota_rps() -> f64 {
    ["DESTINATION_QUOTA_DEFAULT_RPS", "DESTINATION_RPS"]
        .iter()
        .find_map(|k| std::env::var(k).ok()?.trim().parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(50.0)
}

/// Records per second a template is expected to reach from its settings:
/// one row at a time, or up to its parallel rows, never above the lowest
/// destination limit divided by the calls per record.
pub(crate) fn settings_rate(schema: &Value) -> f64 {
    let rows = schema
        .pointer("/execution/rows")
        .and_then(Value::as_str)
        .unwrap_or("sequential");
    let parallel = if rows == "independent" {
        schema
            .pointer("/execution/maxParallelRows")
            .and_then(Value::as_u64)
            .unwrap_or(4)
            .clamp(1, 64) as f64
    } else {
        1.0
    };
    let dests = crate::routes::jobs_live::destinations(schema, default_quota_rps());
    let limit = dests
        .iter()
        .map(|d| d.limit_rps / d.calls_per_record.max(1) as f64)
        .fold(f64::INFINITY, f64::min);
    let limit = if limit.is_finite() {
        limit
    } else {
        default_quota_rps()
    };
    (SEQUENTIAL_RPS * parallel).min(limit)
}

/// Recent observed throughput per template key (records reaching an
/// outcome per second, over its last five finished jobs of 50+ records).
async fn history_rates(db: &sqlx::PgPool, org: i64) -> sqlx::Result<HashMap<String, f64>> {
    let rows: Vec<(String, f64)> = sqlx::query_as(
        "SELECT template_key, avg(rate)::float8 FROM (
           SELECT t.template_key,
                  COALESCE((j.totals_json->>'total')::float8, 0)
                    / extract(epoch FROM j.finished_at - j.started_at)::float8 AS rate,
                  row_number() OVER (PARTITION BY t.template_key ORDER BY j.id DESC) AS rn
           FROM jobs j JOIN rule_templates t ON t.id = j.rule_template_id
           WHERE j.org_id = $1 AND j.status IN ('succeeded', 'failed')
             AND j.started_at IS NOT NULL AND j.finished_at > j.started_at + interval '5 seconds'
             AND jsonb_typeof(j.totals_json->'total') = 'number'
             AND (j.totals_json->>'total')::float8 >= 50
         ) x WHERE rn <= 5 GROUP BY template_key",
    )
    .bind(org)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().filter(|(_, r)| *r > 0.0).collect())
}

fn rank(
    templates: &[CandidateTemplate],
    file: &FileShape,
    bytes: &[u8],
    truncated: bool,
    rates: &HashMap<String, f64>,
) -> Vec<Candidate> {
    let mut xml_shapes: HashMap<String, FileShape> = HashMap::new();
    if file.format == "xml" {
        if let Some(tag) = &file.record_tag {
            xml_shapes.insert(tag.clone(), file.clone());
        }
        for t in templates {
            let tag = t
                .schema_json
                .pointer("/source/options/recordTag")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .unwrap_or("record")
                .to_string();
            if let std::collections::hash_map::Entry::Vacant(slot) = xml_shapes.entry(tag) {
                let s = shape_with_tag(bytes, truncated, slot.key());
                slot.insert(s);
            }
        }
    }
    let mut out: Vec<Candidate> = templates
        .iter()
        .map(|t| {
            let rate = match rates.get(&t.template_key) {
                Some(r) => ((r * 10.0).round() / 10.0, "history"),
                None => (settings_rate(&t.schema_json), "settings"),
            };
            score_template(t, file, &xml_shapes, rate)
        })
        .collect();
    out.sort_by(|a, b| {
        b.compatible
            .cmp(&a.compatible)
            .then(b.score.total_cmp(&a.score))
            .then(b.matched.cmp(&a.matched))
            .then(a.name.cmp(&b.name))
    });
    out.truncate(MAX_CANDIDATES);
    out
}

fn best(c: &[Candidate]) -> Option<i64> {
    c.first()
        .filter(|c| c.compatible && c.matched > 0)
        .map(|c| c.template_id)
}

// ---------------------------------------------------------------------------
// Handler
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct MatchRequest {
    pub source_ref: Value,
}

async fn match_templates(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<MatchRequest>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor", "operator", "viewer"])?;
    let source_req = sources::parse_source_request(&req.source_ref)?;
    let source = sources::resolve_object(&state.db, claims.org, &source_req).await?;
    let name = source
        .filename
        .clone()
        .unwrap_or_else(|| source.object_key.clone());
    let templates = candidate_templates(&state.db, claims.org).await?;
    let rates = history_rates(&state.db, claims.org).await?;

    if let Some(kind) = archive::archive_kind(&name) {
        let (bytes, _) = read_object(&state, &source.bucket, &source.object_key, None).await?;
        let package =
            match_package(kind, &bytes, &templates, &rates).map_err(ApiError::ValidationFailed)?;
        return Ok(Json(json!({
            "kind": "package",
            "file": {"name": name, "size": source.size_bytes, "format": "archive"},
            "candidates": [],
            "best_template_id": null,
            "package": package,
        })));
    }

    let format = data_format(&name).unwrap_or("csv");
    let (bytes, truncated) = read_object(
        &state,
        &source.bucket,
        &source.object_key,
        Some(SHAPE_BYTES),
    )
    .await?;
    let shape = file_shape(format, &bytes, truncated);
    let candidates = rank(&templates, &shape, &bytes, truncated, &rates);
    Ok(Json(json!({
        "kind": "file",
        "file": {
            "name": name, "size": source.size_bytes, "format": shape.format,
            "fields": shape.fields, "record_tag": shape.record_tag, "error": shape.error,
        },
        "best_template_id": best(&candidates),
        "candidates": candidates,
    })))
}

/// Each data file of a package with its suggested template.
pub fn match_package(
    kind: ArchiveKind,
    bytes: &[u8],
    templates: &[CandidateTemplate],
    rates: &HashMap<String, f64>,
) -> Result<Value, String> {
    let entries = archive::read_archive(kind, bytes, Some(SHAPE_BYTES))?;
    let manifest_entry = entries.iter().find(|e| e.path == "manifest.json");
    let (manifest, manifest_error) = match manifest_entry {
        Some(e) if e.complete() => match archive::parse_manifest(&e.data) {
            Ok(m) => (Some(m), None),
            Err(err) => (None, Some(err)),
        },
        Some(_) => (None, Some("manifest.json is too large".to_string())),
        None => (None, None),
    };
    let by_path: HashMap<&str, &archive::Entry> =
        entries.iter().map(|e| (e.path.as_str(), e)).collect();
    let id_of_key: HashMap<&str, &CandidateTemplate> = templates
        .iter()
        .map(|t| (t.template_key.as_str(), t))
        .collect();

    // Manifest files first, in manifest order; then data files it does not
    // name.
    let mut order: Vec<(String, Option<&archive::ManifestFile>)> = Vec::new();
    let mut listed = HashSet::new();
    if let Some(m) = &manifest {
        for f in &m.files {
            listed.insert(f.path.clone());
            order.push((f.path.clone(), Some(f)));
        }
    }
    let mut extra: Vec<&archive::Entry> = entries
        .iter()
        .filter(|e| e.path != "manifest.json" && !listed.contains(&e.path))
        .filter(|e| data_format(&e.path).is_some())
        .collect();
    extra.sort_by(|a, b| a.path.cmp(&b.path));
    order.extend(extra.into_iter().map(|e| (e.path.clone(), None)));

    let ignored: Vec<&str> = entries
        .iter()
        .filter(|e| e.path != "manifest.json" && data_format(&e.path).is_none())
        .map(|e| e.path.as_str())
        .collect();

    let mut files = Vec::new();
    for (path, mf) in order {
        let entry = by_path.get(path.as_str());
        let format = data_format(&path).unwrap_or("csv");
        let (shape, candidates) = match entry {
            Some(e) => {
                let shape = file_shape(format, &e.data, !e.complete());
                let c = rank(templates, &shape, &e.data, !e.complete(), rates);
                (Some(shape), c)
            }
            None => (None, Vec::new()),
        };
        let manifest_key = mf.and_then(|f| f.template_key.clone());
        let manifest_tpl = manifest_key.as_deref().and_then(|k| id_of_key.get(k));
        let suggested = manifest_tpl.map(|t| t.id).or_else(|| best(&candidates));
        files.push(json!({
            "path": path,
            "size": entry.map(|e| e.size),
            "missing": entry.is_none(),
            "format": format,
            "fields": shape.as_ref().map(|s| &s.fields),
            "record_tag": shape.as_ref().and_then(|s| s.record_tag.clone()),
            "error": shape.as_ref().and_then(|s| s.error.clone()),
            "in_manifest": mf.is_some(),
            "stage_id": mf.map(|f| f.id.clone()),
            "depends_on": mf.map(|f| f.depends_on.clone()).unwrap_or_default(),
            "manifest_template_key": manifest_key,
            "manifest_template_id": manifest_tpl.map(|t| t.id),
            "suggested_template_id": suggested,
            "candidates": candidates,
        }));
    }
    Ok(json!({
        "manifest": manifest.is_some(),
        "manifest_version": manifest.as_ref().map(|m| m.version),
        "manifest_error": manifest_error,
        "package_key": manifest.as_ref().and_then(|m| m.package_key.clone()),
        "on_stage_failure": manifest.as_ref().map(|m| m.on_stage_failure.clone()).unwrap_or_else(|| "stop".into()),
        "files": files,
        "ignored": ignored,
    }))
}

// ---------------------------------------------------------------------------
// Package rewrite (POST /batches with `stages`)
// ---------------------------------------------------------------------------

/// The operator's template for one file of a package.
#[derive(Debug, Clone, Deserialize)]
pub struct StageChoice {
    pub path: String,
    pub template_id: i64,
}

/// The operator chose exactly a v2 manifest's files, each with a version
/// of the template the manifest names (the manifest pins which version
/// runs). Order does not matter: v2 stages run by their dependency graph.
pub(crate) fn v2_choices_match(m: &archive::Manifest, plan: &[archive::StagePlan]) -> bool {
    m.files.len() == plan.len()
        && m.files.iter().all(|f| {
            plan.iter().any(|p| {
                p.path == f.path && f.template_key.as_deref() == Some(p.template_key.as_str())
            })
        })
}

/// A package that runs exactly `choices`, in that order: the original
/// archive when its v1 manifest already says so, otherwise a `.zip` with a
/// rewritten v1 manifest (keeping manifest stage ids, dependencies between
/// kept stages and failure policies) and only the chosen files.
pub(crate) async fn repack_package(
    state: &AppState,
    org: i64,
    created_by: Option<i64>,
    source: &RegisteredSource,
    choices: &[StageChoice],
) -> ApiResult<RegisteredSource> {
    if choices.is_empty() {
        return Err(ApiError::BadRequest(
            "choose a template for at least one file of the package".into(),
        ));
    }
    let name = source
        .filename
        .clone()
        .unwrap_or_else(|| source.object_key.clone());
    let kind = archive::archive_kind(&name).ok_or_else(|| {
        ApiError::BadRequest("batch source must be .tar.gz, .tgz, or .zip".into())
    })?;
    let mut keys: HashMap<i64, String> = HashMap::new();
    for c in choices {
        let key: Option<String> = sqlx::query_scalar(
            "SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2 AND published",
        )
        .bind(c.template_id)
        .bind(org)
        .fetch_optional(&state.db)
        .await?;
        let key = key.ok_or_else(|| {
            ApiError::BadRequest(format!(
                "template {} is not a published template of this organization",
                c.template_id
            ))
        })?;
        keys.insert(c.template_id, key);
    }

    let (bytes, _) = read_object(state, &source.bucket, &source.object_key, None).await?;
    let entries = archive::read_archive(kind, &bytes, None).map_err(ApiError::ValidationFailed)?;
    let manifest = entries
        .iter()
        .find(|e| e.path == "manifest.json")
        .and_then(|e| archive::parse_manifest(&e.data).ok());

    let mut taken: HashSet<String> = HashSet::new();
    let mut plan: Vec<archive::StagePlan> = Vec::new();
    let mut seen_paths = HashSet::new();
    for c in choices {
        let path = c.path.trim_start_matches("./").to_string();
        if !seen_paths.insert(path.clone()) {
            return Err(ApiError::BadRequest(format!("{path} is listed twice")));
        }
        if !entries.iter().any(|e| e.path == path) {
            return Err(ApiError::BadRequest(format!(
                "{path} is not a file of this package"
            )));
        }
        let declared = manifest
            .as_ref()
            .and_then(|m| m.files.iter().find(|f| f.path == path));
        let id = match declared {
            Some(f) if taken.insert(f.id.clone()) => f.id.clone(),
            _ => archive::stage_id_for(&path, &mut taken),
        };
        plan.push(archive::StagePlan {
            id,
            path,
            template_key: keys[&c.template_id].clone(),
            depends_on: declared.map(|f| f.depends_on.clone()).unwrap_or_default(),
            on_failure: declared.and_then(|f| f.on_failure.clone()),
        });
    }
    // A version 2 manifest pins template versions, file checksums and
    // cross-package prerequisites (requires/provides, P4). A v1 rewrite
    // would silently drop all of them (DEF-024), so a v2 package runs as
    // packaged when the choices are its own files and templates, and is
    // refused otherwise.
    if let Some(m) = manifest.as_ref().filter(|m| m.version >= 2) {
        if v2_choices_match(m, &plan) {
            return Ok(source.clone());
        }
        return Err(ApiError::BadRequest(
            "this package has a version 2 manifest, which pins each file's template version, checksum and \
             prerequisites; run it with the files and templates its manifest names, or change manifest.json"
                .into(),
        ));
    }

    let kept: HashSet<String> = plan.iter().map(|s| s.id.clone()).collect();
    for s in &mut plan {
        s.depends_on.retain(|d| kept.contains(d));
    }

    // Unchanged v1 package: submit the original archive.
    if let Some(m) = manifest.as_ref().filter(|m| m.version == 1) {
        let same = m.files.len() == plan.len()
            && m.files.iter().zip(&plan).all(|(f, p)| {
                f.path == p.path
                    && f.template_key.as_deref() == Some(p.template_key.as_str())
                    && f.depends_on == p.depends_on
            });
        if same {
            return Ok(source.clone());
        }
    }

    let manifest_json = archive::manifest_v1(
        manifest.as_ref().and_then(|m| m.package_key.as_deref()),
        manifest
            .as_ref()
            .map(|m| m.on_stage_failure.as_str())
            .unwrap_or("stop"),
        &plan,
    );
    let mut files: Vec<(String, Vec<u8>)> = vec![(
        "manifest.json".into(),
        serde_json::to_vec_pretty(&manifest_json)?,
    )];
    let mut entries = entries;
    for s in &plan {
        if let Some(i) = entries.iter().position(|e| e.path == s.path) {
            let e = entries.swap_remove(i);
            files.push((e.path, e.data));
        }
    }
    let zipped = archive::write_zip(&files).map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;
    let stem = name
        .trim_end_matches(".tar.gz")
        .trim_end_matches(".tgz")
        .trim_end_matches(".zip")
        .rsplit('/')
        .next()
        .unwrap_or("package")
        .to_string();
    store_derived(state, org, created_by, &format!("{stem}.zip"), zipped).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tpl(id: i64, name: &str, schema: Value) -> CandidateTemplate {
        CandidateTemplate {
            id,
            template_key: format!("rt_{id}"),
            version: 1,
            name: name.into(),
            schema_json: schema,
        }
    }

    fn csv_tpl(id: i64, name: &str, cols: &[&str]) -> CandidateTemplate {
        tpl(
            id,
            name,
            json!({"source": {"type": "csv", "schema": cols.iter().map(|c| json!({"name": c, "type": "string"})).collect::<Vec<_>>()}}),
        )
    }

    #[test]
    fn csv_columns_rank_templates() {
        let t = vec![
            csv_tpl(1, "Loyalty", &["email", "points", "tier", "card"]),
            csv_tpl(2, "Guests", &["email", "first_name", "last_name"]),
            tpl(3, "Rates", json!({"source": {"type": "xml"}})),
        ];
        let bytes = b"Email,first_name,last_name,phone\na@x,A,B,1\n";
        let shape = file_shape("csv", bytes, false);
        let c = rank(&t, &shape, bytes, false, &HashMap::new());
        assert_eq!(c[0].template_id, 2);
        assert_eq!((c[0].matched, c[0].total), (3, 3));
        assert!(
            c[0].reason.starts_with("3 of 3 columns match"),
            "{}",
            c[0].reason
        );
        assert!(c[0].reason.contains("phone"));
        assert_eq!(c[1].template_id, 1);
        assert_eq!(c[1].matched, 1);
        assert!(!c[2].compatible);
        assert!(c[2].reason.contains("reads XML"));
        assert_eq!(best(&c), Some(2));
    }

    #[test]
    fn json_keys_and_mapping_refs() {
        let t = vec![tpl(
            7,
            "Bookings",
            json!({"source": {"type": "json"}, "mapping": {"payload": {"id": {"$from": "booking_id"}, "guest": {"$from": "guest.email"}}}}),
        )];
        let bytes = br#"[{"booking_id": 1, "guest": {"email": "a"}, "promo_code": "X"}]"#;
        let shape = file_shape("json", bytes, false);
        let c = rank(&t, &shape, bytes, false, &HashMap::new());
        assert_eq!((c[0].matched, c[0].total), (2, 2));
        assert!(c[0].reason.contains("promo_code"));
    }

    #[test]
    fn xml_record_tag_is_detected_and_matched() {
        let bytes = b"<rates><rate code=\"A\"><amount>1</amount></rate><rate code=\"B\"><amount>2</amount></rate></rates>";
        assert_eq!(detect_record_tag(bytes).as_deref(), Some("rate"));
        let t = vec![
            tpl(
                1,
                "Rate plans",
                json!({"source": {"type": "xml", "options": {"recordTag": "rate"}, "schema": [{"name": "@code", "type": "string"}, {"name": "amount", "type": "number"}]}}),
            ),
            tpl(
                2,
                "Other xml",
                json!({"source": {"type": "xml", "schema": [{"name": "amount", "type": "number"}]}}),
            ),
        ];
        let shape = file_shape("xml", bytes, false);
        let c = rank(&t, &shape, bytes, false, &HashMap::new());
        assert_eq!(c[0].template_id, 1);
        assert!(
            c[0].reason
                .starts_with("record tag <rate> and 2 of 2 fields match"),
            "{}",
            c[0].reason
        );
        assert!(!c[1].compatible, "{:?}", c[1]);
        assert!(c[1].reason.contains("no <record> records"));
    }

    #[test]
    fn settings_rate_follows_mode_and_quota() {
        assert_eq!(settings_rate(&json!({})), 5.0);
        let par = json!({"execution": {"rows": "independent", "maxParallelRows": 16},
            "destination": {"url": "https://crs.test/v1", "quota": {"requestsPerSecond": 50}}});
        assert_eq!(settings_rate(&par), 50.0);
        let two_steps = json!({"execution": {"rows": "independent", "maxParallelRows": 64},
            "steps": [{"destination": {"url": "https://crs.test/a"}}, {"destination": {"url": "https://crs.test/b"}}]});
        assert_eq!(settings_rate(&two_steps), 25.0);
    }
}
