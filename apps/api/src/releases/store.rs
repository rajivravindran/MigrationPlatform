//! Installation side of release promotion: export from published
//! definitions, idempotent import with provenance, server-enforced approval
//! and activation. Shared by the HTTP routes and the admin CLI.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};

use super::bundle::{
    self, build_bundle_with_modules, contains_secret_value, resolve_definition, sha256_tag,
    steps_from_bundle, verify_bundle, ExportBindings, FixtureInput, ImportBindings, PlanSource,
    ProvenanceInput, PythonModuleSource, TemplateSource, VerifyReport,
};
use crate::config::Config;
use crate::error::{ApiError, ApiResult};
use crate::installation::{self as install, Environment};
use crate::routes::plans::{write_steps, StepInput, STEP_COLS};
use crate::routes::templates::validate_template;
use crate::security::audit::record_audit;
use crate::security::MasterKey;

/// Who is acting: a user id (for foreign keys) and a display identity.
#[derive(Debug, Clone)]
pub struct Actor {
    pub id: i64,
    pub email: Option<String>,
}

impl Actor {
    pub async fn load(db: &PgPool, org: i64, id: i64) -> ApiResult<Self> {
        let email: Option<Option<String>> =
            sqlx::query_scalar("SELECT email::text FROM users WHERE id = $1 AND org_id = $2")
                .bind(id)
                .bind(org)
                .fetch_optional(db)
                .await?;
        match email {
            Some(email) => Ok(Self { id, email }),
            None => Err(ApiError::Unauthorized),
        }
    }

    fn label(&self) -> String {
        self.email.clone().unwrap_or_else(|| self.id.to_string())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Installation {
    pub environment: Environment,
    pub installation_id: String,
    pub approval_required: bool,
    pub format_version: u64,
    pub api_version: &'static str,
    pub transform_runtime: &'static str,
    pub rule_schema_sha256: String,
    pub capabilities: &'static [&'static str],
}

pub async fn installation(db: &PgPool, cfg: &Config) -> ApiResult<Installation> {
    let environment = install::current(db).await?;
    Ok(Installation {
        environment,
        installation_id: cfg.installation_id.clone(),
        approval_required: environment.requires_approval(),
        format_version: bundle::FORMAT_VERSION,
        api_version: bundle::API_VERSION,
        transform_runtime: bundle::TRANSFORM_RUNTIME,
        rule_schema_sha256: bundle::rule_schema_sha256(),
        capabilities: bundle::SUPPORTED_CAPABILITIES,
    })
}

/* ------------------------------------------------------------ bindings */

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct BindingRow {
    pub id: i64,
    pub kind: String,
    pub logical_name: String,
    pub local_value: String,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_bindings(db: &PgPool, org: i64) -> ApiResult<Vec<BindingRow>> {
    Ok(sqlx::query_as(
        "SELECT id, kind, logical_name, local_value, updated_at FROM release_bindings
         WHERE org_id = $1 ORDER BY kind, logical_name",
    )
    .bind(org)
    .fetch_all(db)
    .await?)
}

fn valid_logical_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

pub async fn put_binding(
    db: &PgPool,
    org: i64,
    actor: &Actor,
    kind: &str,
    logical_name: &str,
    local_value: &str,
) -> ApiResult<BindingRow> {
    if !matches!(kind, "destination" | "secret" | "connector") {
        return Err(ApiError::BadRequest(
            "binding kind must be destination, secret or connector".into(),
        ));
    }
    if !valid_logical_name(logical_name) {
        return Err(ApiError::BadRequest(
            "logical name: letters, digits, '.', '_' or '-', starting with a letter or digit"
                .into(),
        ));
    }
    let value = local_value.trim();
    let value = if kind == "destination" {
        let parsed = url::Url::parse(value).map_err(|_| {
            ApiError::BadRequest(
                "a destination binding is a base URL like https://api.example.com".into(),
            )
        })?;
        if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
            return Err(ApiError::BadRequest(
                "a destination binding must be an http(s) URL with a host".into(),
            ));
        }
        value.trim_end_matches('/').to_string()
    } else {
        if !valid_logical_name(value) {
            return Err(ApiError::BadRequest(format!(
                "{kind} binding must name a local {kind}"
            )));
        }
        value.to_string()
    };
    let row: BindingRow = sqlx::query_as(
        "INSERT INTO release_bindings (org_id, kind, logical_name, local_value, created_by)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (org_id, kind, logical_name)
           DO UPDATE SET local_value = EXCLUDED.local_value, updated_at = now()
         RETURNING id, kind, logical_name, local_value, updated_at",
    )
    .bind(org)
    .bind(kind)
    .bind(logical_name)
    .bind(&value)
    .bind(actor.id)
    .fetch_one(db)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            ApiError::Conflict(format!("{value:?} already has another {kind} binding name"))
        }
        _ => ApiError::Database(e),
    })?;
    record_audit(
        db,
        org,
        &actor.id.to_string(),
        "release_binding",
        Some(row.id.to_string()),
        "put",
        None,
        Some(&json!({"kind": kind, "logical_name": logical_name, "local_value": value})),
    )
    .await?;
    Ok(row)
}

pub async fn delete_binding(
    db: &PgPool,
    org: i64,
    actor: &Actor,
    kind: &str,
    logical_name: &str,
) -> ApiResult<()> {
    let n = sqlx::query(
        "DELETE FROM release_bindings WHERE org_id = $1 AND kind = $2 AND logical_name = $3",
    )
    .bind(org)
    .bind(kind)
    .bind(logical_name)
    .execute(db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    record_audit(
        db,
        org,
        &actor.id.to_string(),
        "release_binding",
        None,
        "delete",
        Some(&json!({"kind": kind, "logical_name": logical_name})),
        None,
    )
    .await
}

async fn export_bindings(db: &PgPool, org: i64) -> ApiResult<ExportBindings> {
    let mut out = ExportBindings::default();
    for b in list_bindings(db, org).await? {
        match b.kind.as_str() {
            "destination" => out.destinations.push((b.logical_name, b.local_value)),
            "secret" => {
                out.secrets.insert(b.local_value, b.logical_name);
            }
            _ => {
                out.connectors.insert(b.local_value, b.logical_name);
            }
        }
    }
    Ok(out)
}

/// Resolves a bundle's logical references against this installation:
/// binding rows first, then same-named secrets/connectors. Returns the
/// bindings and every reference that cannot be satisfied.
async fn import_bindings(
    db: &PgPool,
    org: i64,
    content: &Value,
) -> ApiResult<(ImportBindings, Vec<String>)> {
    let rows = list_bindings(db, org).await?;
    let local = |kind: &str, logical: &str| {
        rows.iter()
            .find(|b| b.kind == kind && b.logical_name == logical)
            .map(|b| b.local_value.clone())
    };
    let names = |k: &str| -> Vec<String> {
        content["bindings"][k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    let mut out = ImportBindings::default();
    let mut missing = Vec::new();
    for name in names("destinations") {
        match local("destination", &name) {
            Some(base) => {
                out.destinations.insert(name, base);
            }
            None => missing.push(format!(
                "destination binding {name:?} (add its base URL under Releases → Bindings)"
            )),
        }
    }
    for name in names("secrets") {
        let target = local("secret", &name).unwrap_or_else(|| name.clone());
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM secrets WHERE org_id = $1 AND name = $2 AND kind = 'destination' AND revoked_at IS NULL",
        )
        .bind(org)
        .bind(&target)
        .fetch_optional(db)
        .await?;
        if exists.is_some() {
            out.secrets.insert(name, target);
        } else {
            missing.push(format!(
                "secret {name:?} (no active destination secret named {target:?} in this installation)"
            ));
        }
    }
    for name in names("connectors") {
        let target = local("connector", &name).unwrap_or_else(|| name.clone());
        let id: Option<i64> =
            sqlx::query_scalar("SELECT id FROM connectors WHERE org_id = $1 AND name = $2")
                .bind(org)
                .bind(&target)
                .fetch_optional(db)
                .await?;
        match id {
            Some(id) => {
                out.connectors.insert(name, id);
            }
            None => missing.push(format!(
                "connector {name:?} (no connector named {target:?} in this installation)"
            )),
        }
    }
    Ok((out, missing))
}

/// Every template in the bundle resolved for this installation and checked
/// against the local schema and runtime rules.
fn resolve_templates(
    bundle: &Value,
    bindings: &ImportBindings,
) -> Result<BTreeMap<String, (String, Value)>, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut problems = Vec::new();
    for (key, item) in bundle::template_items(bundle) {
        let connector = item["bindings"]["connector"].as_str();
        match resolve_definition(&item["definition"], connector, bindings) {
            Ok(def) => match validate_template(&def) {
                Ok(_) => {
                    let name = item["name"].as_str().unwrap_or(&key).to_string();
                    out.insert(key, (name, def));
                }
                Err(e) => problems.push(format!("template {key:?}: {e}")),
            },
            Err(missing) => {
                problems.push(format!("template {key:?}: missing {}", missing.join(", ")))
            }
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

/* -------------------------------------------------------------- export */

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExportRequest {
    /// Template keys; the latest published version of each is exported.
    #[serde(default)]
    pub templates: Vec<String>,
    /// Plan keys; the latest published version of each, plus the templates
    /// its steps use.
    #[serde(default)]
    pub plans: Vec<String>,
    /// Every template and plan with a published version.
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub fixtures: Vec<FixtureInput>,
    pub label: Option<String>,
    pub commit: Option<String>,
}

async fn decrypted_secret_values(
    db: &PgPool,
    master_key: &MasterKey,
    org: i64,
) -> ApiResult<Vec<String>> {
    let rows: Vec<(Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT ciphertext, nonce FROM secrets WHERE org_id = $1")
            .bind(org)
            .fetch_all(db)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(ct, nonce)| master_key.decrypt(&ct, &nonce).ok())
        .filter_map(|plain| String::from_utf8(plain).ok())
        .collect())
}

pub async fn export_bundle(
    db: &PgPool,
    master_key: &MasterKey,
    cfg: &Config,
    org: i64,
    actor: &Actor,
    req: &ExportRequest,
) -> ApiResult<Value> {
    let mut plan_keys: Vec<String> = req.plans.clone();
    if req.all {
        plan_keys.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT DISTINCT plan_key FROM plans WHERE org_id = $1 AND status = 'published'",
            )
            .bind(org)
            .fetch_all(db)
            .await?,
        );
    }
    plan_keys.sort();
    plan_keys.dedup();
    let mut plans = Vec::new();
    let mut template_keys: Vec<String> = req.templates.clone();
    for key in &plan_keys {
        let row: Option<(i64, i32, String, Option<String>, String)> = sqlx::query_as(
            "SELECT id, version, name, description, completion_policy FROM plans
             WHERE org_id = $1 AND plan_key = $2 AND status = 'published'
             ORDER BY version DESC LIMIT 1",
        )
        .bind(org)
        .bind(key)
        .fetch_optional(db)
        .await?;
        let Some((id, version, name, description, completion_policy)) = row else {
            return Err(ApiError::BadRequest(format!(
                "plan {key:?} has no published version"
            )));
        };
        let steps: Vec<StepInput> = sqlx::query_as(&format!(
            "SELECT {STEP_COLS} FROM plan_steps WHERE plan_id = $1 ORDER BY ordinal, id"
        ))
        .bind(id)
        .fetch_all(db)
        .await?;
        template_keys.extend(steps.iter().filter_map(|s| s.default_template_key.clone()));
        plans.push(PlanSource {
            key: key.clone(),
            version,
            name,
            description,
            steps,
            completion_policy,
        });
    }
    if req.all {
        template_keys.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT DISTINCT template_key FROM rule_templates WHERE org_id = $1 AND published",
            )
            .bind(org)
            .fetch_all(db)
            .await?,
        );
    }
    template_keys.retain(|k| !k.is_empty());
    template_keys.sort();
    template_keys.dedup();
    let mut templates = Vec::new();
    for key in &template_keys {
        // The active version (DEF-016), else the latest published one.
        let row: Option<(i32, String, Value)> = sqlx::query_as(
            "SELECT t.version, t.name, t.schema_json FROM rule_templates t
             LEFT JOIN template_active_versions a ON a.org_id = t.org_id AND a.template_key = t.template_key
             WHERE t.org_id = $1 AND t.template_key = $2 AND t.published
             ORDER BY (a.rule_template_id = t.id) DESC NULLS LAST, t.version DESC LIMIT 1",
        )
        .bind(org)
        .bind(key)
        .fetch_optional(db)
        .await?;
        let Some((version, name, definition)) = row else {
            return Err(ApiError::BadRequest(format!(
                "template {key:?} has no published version"
            )));
        };
        let connector_name = match definition
            .pointer("/source/connectorId")
            .and_then(Value::as_i64)
        {
            Some(id) => Some(
                sqlx::query_scalar::<_, String>(
                    "SELECT name FROM connectors WHERE id = $1 AND org_id = $2",
                )
                .bind(id)
                .bind(org)
                .fetch_optional(db)
                .await?
                .ok_or_else(|| {
                    ApiError::BadRequest(format!(
                        "template {key:?} names connector {id}, which does not exist"
                    ))
                })?,
            ),
            None => None,
        };
        templates.push(TemplateSource {
            key: key.clone(),
            name,
            version,
            definition,
            connector_name,
        });
    }

    let bindings = export_bindings(db, org).await?;
    let environment = install::current(db).await?;
    let provenance = ProvenanceInput {
        label: req.label.clone().filter(|l| !l.trim().is_empty()),
        author: actor.email.clone(),
        commit: req.commit.clone().filter(|c| !c.trim().is_empty()),
        source_environment: Some(environment.as_str().to_string()),
        source_installation: Some(cfg.installation_id.clone()),
    };
    let modules = export_python_modules(db, org, &templates).await?;
    let bundle = build_bundle_with_modules(
        &templates,
        &plans,
        &req.fixtures,
        &modules,
        &bindings,
        &provenance,
    )
    .map_err(|p| ApiError::ValidationFailed(p.join("; ")))?;
    // Defence in depth: no stored credential of this organization may appear
    // anywhere in the bundle, however it got into a definition.
    let secrets = decrypted_secret_values(db, master_key, org).await?;
    if contains_secret_value(&bundle.to_string(), &secrets) {
        return Err(ApiError::ValidationFailed(
            "the bundle would contain a stored secret value; remove literal credentials from the selected templates and use auth.secretRef".into(),
        ));
    }
    let digest = bundle["digest"].as_str().unwrap_or_default().to_string();
    let summary = json!({
        "templates": template_keys,
        "plans": plan_keys,
        "fixtures": req.fixtures.len(),
        "templateVersions": bundle["provenance"]["templateVersions"],
        "planVersions": bundle["provenance"]["planVersions"],
    });
    sqlx::query(
        "INSERT INTO release_exports (org_id, digest, label, author, commit_sha, summary, exported_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(org)
    .bind(&digest)
    .bind(&provenance.label)
    .bind(&provenance.author)
    .bind(&provenance.commit)
    .bind(&summary)
    .bind(actor.id)
    .execute(db)
    .await?;
    record_audit(
        db,
        org,
        &actor.id.to_string(),
        "release",
        Some(digest),
        "export",
        None,
        Some(&summary),
    )
    .await?;
    Ok(bundle)
}

#[derive(Debug, Serialize, FromRow)]
pub struct ExportRow {
    pub id: i64,
    pub digest: String,
    pub label: Option<String>,
    pub author: Option<String>,
    pub commit_sha: Option<String>,
    pub summary: Value,
    pub created_at: DateTime<Utc>,
}

pub async fn list_exports(db: &PgPool, org: i64) -> ApiResult<Vec<ExportRow>> {
    Ok(sqlx::query_as(
        "SELECT id, digest, label, author, commit_sha, summary, created_at FROM release_exports
         WHERE org_id = $1 ORDER BY created_at DESC, id DESC LIMIT 200",
    )
    .bind(org)
    .fetch_all(db)
    .await?)
}

/* -------------------------------------------------------------- import */

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ReleaseRow {
    pub id: i64,
    pub digest: String,
    pub format_version: i32,
    pub label: Option<String>,
    pub author: Option<String>,
    pub commit_sha: Option<String>,
    pub source_environment: Option<String>,
    pub source_installation: Option<String>,
    pub environment: String,
    pub approval_required: bool,
    pub status: String,
    pub import_result: Value,
    pub imported_by: Option<i64>,
    pub imported_by_email: Option<String>,
    pub imported_at: DateTime<Utc>,
    pub last_activated_at: Option<DateTime<Utc>>,
}

const RELEASE_SELECT: &str =
    "SELECT r.id, r.digest, r.format_version, r.label, r.author, r.commit_sha,
       r.source_environment, r.source_installation, r.environment, r.approval_required, r.status,
       r.import_result, r.imported_by, u.email::text AS imported_by_email, r.imported_at,
       r.last_activated_at
FROM releases r LEFT JOIN users u ON u.id = r.imported_by";

pub async fn load_release(db: &PgPool, org: i64, id: i64) -> ApiResult<ReleaseRow> {
    sqlx::query_as(&format!(
        "{RELEASE_SELECT} WHERE r.id = $1 AND r.org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(db)
    .await?
    .ok_or(ApiError::NotFound)
}

pub async fn list_releases(db: &PgPool, org: i64) -> ApiResult<Vec<ReleaseRow>> {
    Ok(sqlx::query_as(&format!(
        "{RELEASE_SELECT} WHERE r.org_id = $1 ORDER BY r.imported_at DESC, r.id DESC LIMIT 200"
    ))
    .bind(org)
    .fetch_all(db)
    .await?)
}

/// The Python library module versions the selected templates use.
async fn export_python_modules(
    db: &PgPool,
    org: i64,
    templates: &[TemplateSource],
) -> ApiResult<Vec<PythonModuleSource>> {
    let mut wanted = std::collections::BTreeSet::new();
    for t in templates {
        for u in crate::python_library::library_uses(&t.definition) {
            wanted.insert((u.module, u.version));
        }
    }
    let mut out = Vec::new();
    for (name, version) in wanted {
        let source: Option<String> = sqlx::query_scalar(
            "SELECT v.source FROM python_module_versions v JOIN python_modules m ON m.id = v.module_id
             WHERE m.org_id = $1 AND m.name = $2 AND v.version = $3",
        )
        .bind(org)
        .bind(&name)
        .bind(&version)
        .fetch_optional(db)
        .await?;
        if let Some(source) = source {
            out.push(PythonModuleSource {
                name,
                version,
                source,
            });
        }
    }
    Ok(out)
}

/// Module versions in the bundle that already exist here with different
/// code. Versions are immutable, so such a release cannot be imported.
async fn python_module_conflicts(db: &PgPool, org: i64, content: &Value) -> ApiResult<Vec<String>> {
    let mut problems = Vec::new();
    for m in content["pythonModules"].as_array().into_iter().flatten() {
        let (name, version) = (
            m["name"].as_str().unwrap_or_default(),
            m["version"].as_str().unwrap_or_default(),
        );
        let local: Option<String> = sqlx::query_scalar(
            "SELECT v.sha256 FROM python_module_versions v JOIN python_modules m ON m.id = v.module_id
             WHERE m.org_id = $1 AND m.name = $2 AND v.version = $3",
        )
        .bind(org)
        .bind(name)
        .bind(version)
        .fetch_optional(db)
        .await?;
        if let Some(local) = local {
            if Some(format!("sha256:{local}").as_str()) != m["sha256"].as_str() {
                problems.push(format!(
                    "Python library module {name}@{version} already exists here with different code; \
                     versions are immutable, so publish the change as a new version and export again"
                ));
            }
        }
    }
    Ok(problems)
}

/// Creates the bundle's Python library module versions that do not exist
/// here yet (same name, version and code). Returns what was restored.
async fn restore_python_modules(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: i64,
    actor: &Actor,
    release_id: i64,
    content: &Value,
) -> ApiResult<Vec<Value>> {
    use sha2::Digest;
    let mut items = Vec::new();
    for m in content["pythonModules"].as_array().into_iter().flatten() {
        let name = m["name"].as_str().unwrap_or_default();
        let version = m["version"].as_str().unwrap_or_default();
        let source = m["source"].as_str().unwrap_or_default();
        let sha = hex::encode(sha2::Sha256::digest(source.as_bytes()));
        if m["sha256"].as_str() != Some(sha256_tag(source.as_bytes()).as_str()) {
            return Err(ApiError::ValidationFailed(format!(
                "Python library module {name}@{version}: checksum does not match its source"
            )));
        }
        let module_id: i64 = sqlx::query_scalar(
            "INSERT INTO python_modules (org_id, name, created_by) VALUES ($1, $2, $3)
             ON CONFLICT (org_id, name) DO UPDATE SET updated_at = python_modules.updated_at
             RETURNING id",
        )
        .bind(org)
        .bind(name)
        .bind(actor.id)
        .fetch_one(&mut **tx)
        .await?;
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT sha256 FROM python_module_versions WHERE module_id = $1 AND version = $2",
        )
        .bind(module_id)
        .bind(version)
        .fetch_optional(&mut **tx)
        .await?;
        let created = match existing {
            Some(local) if local == sha => false,
            Some(_) => {
                return Err(ApiError::Conflict(format!(
                    "Python library module {name}@{version} already exists here with different code"
                )))
            }
            None => {
                let inspection = crate::python_library::inspect(source);
                sqlx::query(
                    "INSERT INTO python_module_versions
                       (module_id, version, source, sha256, functions, imports, created_by, release_id)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                )
                .bind(module_id)
                .bind(version)
                .bind(source)
                .bind(&sha)
                .bind(serde_json::to_value(&inspection.functions)?)
                .bind(serde_json::to_value(&inspection.imports)?)
                .bind(actor.id)
                .bind(release_id)
                .execute(&mut **tx)
                .await?;
                true
            }
        };
        items.push(json!({"name": name, "version": version, "created": created}));
    }
    Ok(items)
}

/// What an import would do here, without storing anything.
#[derive(Debug, Serialize)]
pub struct Preview {
    pub verification: VerifyReport,
    pub missing_bindings: Vec<String>,
    pub problems: Vec<String>,
    pub already_imported: Option<i64>,
    pub ok: bool,
}

pub async fn preview(db: &PgPool, org: i64, bundle: &Value) -> ApiResult<Preview> {
    let verification = verify_bundle(bundle);
    let mut missing = Vec::new();
    let mut problems = Vec::new();
    let mut already = None;
    if verification.ok {
        let (bindings, m) = import_bindings(db, org, &bundle["content"]).await?;
        missing = m;
        if missing.is_empty() {
            if let Err(p) = resolve_templates(bundle, &bindings) {
                problems = p;
            }
        }
        problems.extend(python_module_conflicts(db, org, &bundle["content"]).await?);
        already = sqlx::query_scalar("SELECT id FROM releases WHERE org_id = $1 AND digest = $2")
            .bind(org)
            .bind(bundle["digest"].as_str())
            .fetch_optional(db)
            .await?;
    }
    Ok(Preview {
        ok: verification.ok && missing.is_empty() && problems.is_empty(),
        verification,
        missing_bindings: missing,
        problems,
        already_imported: already,
    })
}

#[derive(Debug, Serialize)]
pub struct ImportOutcome {
    pub release: ReleaseRow,
    pub already_imported: bool,
}

async fn reject_import(
    db: &PgPool,
    org: i64,
    actor: &Actor,
    bundle: &Value,
    reason: &str,
    details: &[String],
) -> ApiResult<ApiError> {
    record_audit(
        db,
        org,
        &actor.id.to_string(),
        "release",
        bundle["digest"].as_str().map(str::to_string),
        "import_rejected",
        None,
        Some(&json!({"reason": reason, "details": details})),
    )
    .await?;
    Ok(ApiError::ValidationFailed(format!(
        "{reason}: {}",
        details.join("; ")
    )))
}

/// Imports a bundle. Verifies it completely before anything is stored;
/// re-importing a digest this installation already has is a no-op that
/// returns the existing release. Nothing becomes usable until activation.
pub async fn import_bundle(
    db: &PgPool,
    cfg: &Config,
    org: i64,
    actor: &Actor,
    bundle: &Value,
    commit: Option<&str>,
) -> ApiResult<ImportOutcome> {
    let report = verify_bundle(bundle);
    if !report.ok {
        return Err(
            reject_import(db, org, actor, bundle, "bundle rejected", &report.problems).await?,
        );
    }
    let digest = report.computed_digest.clone().unwrap_or_default();
    if let Some(id) =
        sqlx::query_scalar::<_, i64>("SELECT id FROM releases WHERE org_id = $1 AND digest = $2")
            .bind(org)
            .bind(&digest)
            .fetch_optional(db)
            .await?
    {
        return Ok(ImportOutcome {
            release: load_release(db, org, id).await?,
            already_imported: true,
        });
    }
    let (bindings, missing) = import_bindings(db, org, &bundle["content"]).await?;
    if !missing.is_empty() {
        return Err(
            reject_import(db, org, actor, bundle, "missing local bindings", &missing).await?,
        );
    }
    let mut problems = match resolve_templates(bundle, &bindings) {
        Ok(_) => Vec::new(),
        Err(p) => p,
    };
    problems.extend(python_module_conflicts(db, org, &bundle["content"]).await?);
    if !problems.is_empty() {
        return Err(reject_import(
            db,
            org,
            actor,
            bundle,
            "incompatible with this installation",
            &problems,
        )
        .await?);
    }

    let env = install::current(db).await?;
    let prov = &bundle["provenance"];
    let commit = commit
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .or_else(|| prov["commit"].as_str().map(str::to_string));
    let import_result = json!({
        "verification": report,
        "bindings": {
            "destinations": bindings.destinations.keys().collect::<std::collections::BTreeSet<_>>(),
            "secrets": bindings.secrets,
            "connectors": bindings.connectors,
        },
        "importedInto": {"environment": env.as_str(), "installation": cfg.installation_id},
    });
    let status = if env.requires_approval() {
        "pending_approval"
    } else {
        "ready"
    };
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO releases (org_id, digest, format_version, label, bundle_json, author, commit_sha,
            source_environment, source_installation, environment, approval_required, status,
            import_result, imported_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
         ON CONFLICT (org_id, digest) DO NOTHING
         RETURNING id",
    )
    .bind(org)
    .bind(&digest)
    .bind(bundle::FORMAT_VERSION as i32)
    .bind(prov["label"].as_str())
    .bind(bundle)
    .bind(prov["author"].as_str())
    .bind(&commit)
    .bind(prov["sourceEnvironment"].as_str())
    .bind(prov["sourceInstallation"].as_str())
    .bind(env.as_str())
    .bind(env.requires_approval())
    .bind(status)
    .bind(&import_result)
    .bind(actor.id)
    .fetch_optional(db)
    .await?;
    let Some(id) = inserted else {
        // A concurrent import of the same digest won the race.
        let id: i64 =
            sqlx::query_scalar("SELECT id FROM releases WHERE org_id = $1 AND digest = $2")
                .bind(org)
                .bind(&digest)
                .fetch_one(db)
                .await?;
        return Ok(ImportOutcome {
            release: load_release(db, org, id).await?,
            already_imported: true,
        });
    };
    record_audit(
        db,
        org,
        &actor.id.to_string(),
        "release",
        Some(id.to_string()),
        "import",
        None,
        Some(&json!({
            "digest": digest, "commit": commit, "author": prov["author"],
            "source_environment": prov["sourceEnvironment"], "status": status,
        })),
    )
    .await?;
    Ok(ImportOutcome {
        release: load_release(db, org, id).await?,
        already_imported: false,
    })
}

pub async fn load_bundle(db: &PgPool, org: i64, id: i64) -> ApiResult<Value> {
    sqlx::query_scalar("SELECT bundle_json FROM releases WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org)
        .fetch_optional(db)
        .await?
        .ok_or(ApiError::NotFound)
}

/* ----------------------------------------------------------- approvals */

#[derive(Debug, Serialize, FromRow)]
pub struct ApprovalRow {
    pub id: i64,
    pub decision: String,
    pub environment: String,
    pub approver: Option<i64>,
    pub approver_email: Option<String>,
    pub note: Option<String>,
    pub evidence: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub async fn list_approvals(db: &PgPool, release_id: i64) -> ApiResult<Vec<ApprovalRow>> {
    Ok(sqlx::query_as(
        "SELECT id, decision, environment, approver, approver_email, note, evidence, created_at
         FROM release_approvals WHERE release_id = $1 ORDER BY created_at, id",
    )
    .bind(release_id)
    .fetch_all(db)
    .await?)
}

/// Records an approval or rejection. Approval is an admin decision (the
/// route enforces the role); in Production the approver must not be the
/// person who imported the release, and must cite the UAT evidence.
#[allow(clippy::too_many_arguments)]
pub async fn decide(
    db: &PgPool,
    org: i64,
    actor: &Actor,
    release_id: i64,
    approve: bool,
    note: Option<&str>,
    evidence: Option<&str>,
) -> ApiResult<ReleaseRow> {
    let note = note.map(str::trim).filter(|s| !s.is_empty());
    let evidence = evidence.map(str::trim).filter(|s| !s.is_empty());
    let env = install::current(db).await?;
    let mut tx = db.begin().await?;
    let row: Option<(String, String, Option<i64>)> = sqlx::query_as(
        "SELECT status, digest, imported_by FROM releases WHERE id = $1 AND org_id = $2 FOR UPDATE",
    )
    .bind(release_id)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    let (status, digest, imported_by) = row.ok_or(ApiError::NotFound)?;
    let next = if approve {
        if !matches!(status.as_str(), "pending_approval" | "ready") {
            return Err(ApiError::Conflict(format!(
                "release is {status}; only a release awaiting approval can be approved"
            )));
        }
        if env == Environment::Production {
            if imported_by == Some(actor.id) {
                return Err(ApiError::Conflict(
                    "in production the approver must be a different admin from the one who imported the release".into(),
                ));
            }
            if evidence.is_none() {
                return Err(ApiError::BadRequest(
                    "production approval must reference the UAT evidence for this digest".into(),
                ));
            }
        }
        "approved"
    } else {
        if status == "rejected" {
            return Err(ApiError::Conflict("release is already rejected".into()));
        }
        if note.is_none() {
            return Err(ApiError::BadRequest(
                "say why the release is rejected".into(),
            ));
        }
        "rejected"
    };
    sqlx::query(
        "INSERT INTO release_approvals (release_id, digest, environment, decision, approver, approver_email, note, evidence)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(release_id)
    .bind(&digest)
    .bind(env.as_str())
    .bind(next)
    .bind(actor.id)
    .bind(&actor.email)
    .bind(note)
    .bind(evidence)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE releases SET status = $2 WHERE id = $1")
        .bind(release_id)
        .bind(next)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    record_audit(
        db,
        org,
        &actor.id.to_string(),
        "release",
        Some(release_id.to_string()),
        if approve { "approve" } else { "reject" },
        Some(&json!({"status": status})),
        Some(&json!({"status": next, "digest": digest, "note": note, "evidence": evidence, "approver": actor.label()})),
    )
    .await?;
    load_release(db, org, release_id).await
}

/* ---------------------------------------------------------- activation */

#[derive(Debug, Serialize, FromRow)]
pub struct ActivationRow {
    pub id: i64,
    pub activated_by: Option<i64>,
    pub activated_by_email: Option<String>,
    pub items: Value,
    pub created_at: DateTime<Utc>,
}

pub async fn list_activations(db: &PgPool, release_id: i64) -> ApiResult<Vec<ActivationRow>> {
    Ok(sqlx::query_as(
        "SELECT a.id, a.activated_by, u.email::text AS activated_by_email, a.items, a.created_at
         FROM release_activations a LEFT JOIN users u ON u.id = a.activated_by
         WHERE a.release_id = $1 ORDER BY a.created_at DESC, a.id DESC",
    )
    .bind(release_id)
    .fetch_all(db)
    .await?)
}

/// Plan steps in bundle form, so equal plans compare equal.
fn step_json(steps: &[StepInput]) -> Value {
    Value::Array(steps.iter().map(bundle::step_to_bundle).collect())
}

/// Selects a release for future executions: each template and plan becomes
/// the latest published version of its key, reusing the current version
/// when it is already identical. Existing executions keep the versions they
/// pinned. Activating an earlier release again is how a definition is
/// reverted; it never touches data already written to destinations.
pub async fn activate(db: &PgPool, org: i64, actor: &Actor, release_id: i64) -> ApiResult<Value> {
    let environment = install::current(db).await?;
    let mut tx = db.begin().await?;
    let row: Option<(String, bool, Value)> = sqlx::query_as(
        "SELECT status, approval_required, bundle_json FROM releases
         WHERE id = $1 AND org_id = $2 FOR UPDATE",
    )
    .bind(release_id)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    let (status, approval_required, bundle) = row.ok_or(ApiError::NotFound)?;
    // The approval requirement is the installation's, not whatever was
    // recorded at import, so a UAT/Prod install never activates unapproved.
    let needs_approval = approval_required || environment.requires_approval();
    match status.as_str() {
        "approved" => {}
        "ready" if !needs_approval => {}
        "rejected" => {
            return Err(ApiError::Conflict(
                "a rejected release cannot be activated".into(),
            ))
        }
        _ => {
            return Err(ApiError::Conflict(format!(
                "release must be approved by an admin before it is activated in {}",
                environment.as_str()
            )))
        }
    }
    if needs_approval {
        let approved: Option<String> = sqlx::query_scalar(
            "SELECT decision FROM release_approvals WHERE release_id = $1 ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(release_id)
        .fetch_optional(&mut *tx)
        .await?;
        if approved.as_deref() != Some("approved") {
            return Err(ApiError::Conflict(
                "no approval is recorded for this release".into(),
            ));
        }
    }
    // Re-check the bundle and bindings: both may have changed since import
    // (a binding deleted, a secret revoked).
    let report = verify_bundle(&bundle);
    if !report.ok {
        return Err(ApiError::ValidationFailed(report.problems.join("; ")));
    }
    let (bindings, missing) = import_bindings(db, org, &bundle["content"]).await?;
    if !missing.is_empty() {
        return Err(ApiError::ValidationFailed(format!(
            "missing local bindings: {}",
            missing.join("; ")
        )));
    }
    let templates = resolve_templates(&bundle, &bindings)
        .map_err(|p| ApiError::ValidationFailed(p.join("; ")))?;
    // Library modules first: the templates activated below pin them.
    let items_modules =
        restore_python_modules(&mut tx, org, actor, release_id, &bundle["content"]).await?;

    let mut items_templates = Vec::new();
    for (key, (name, def)) in &templates {
        let current: Option<(i64, i32, String, Value)> = sqlx::query_as(
            "SELECT id, version, name, schema_json FROM rule_templates
             WHERE org_id = $1 AND template_key = $2 AND published ORDER BY version DESC LIMIT 1",
        )
        .bind(org)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;
        let (id, version, created) = match current {
            Some((id, version, cur_name, cur_def)) if &cur_name == name && &cur_def == def => {
                (id, version, false)
            }
            _ => {
                let (id, version): (i64, i32) = sqlx::query_as(
                    "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published, created_by, release_id)
                     SELECT $1, $2, COALESCE(MAX(version), 0) + 1, $3, $4, true, $5, $6
                     FROM rule_templates WHERE org_id = $1 AND template_key = $2
                     RETURNING id, version",
                )
                .bind(org)
                .bind(key)
                .bind(name)
                .bind(def)
                .bind(actor.id)
                .bind(release_id)
                .fetch_one(&mut *tx)
                .await?;
                (id, version, true)
            }
        };
        // The release's version becomes the active version (DEF-016), also
        // when it reuses an identical one that is not active after a rollback.
        crate::template_versions::set_active_with(
            &mut *tx,
            org,
            key,
            id,
            Some(actor.id),
            &format!("release {release_id} activated"),
        )
        .await?;
        items_templates.push(json!({"key": key, "id": id, "version": version, "created": created}));
    }

    let mut items_plans = Vec::new();
    for plan in bundle["content"]["plans"].as_array().into_iter().flatten() {
        let key = plan["key"].as_str().unwrap_or_default();
        let name = plan["name"].as_str().unwrap_or(key);
        let description = plan["description"].as_str();
        let policy = match plan["completionPolicy"].as_str() {
            Some("reconciled") => "reconciled",
            _ => "execution",
        };
        let steps = steps_from_bundle(plan);
        let current: Option<(i64, i32, String, Option<String>, String)> = sqlx::query_as(
            "SELECT id, version, name, description, completion_policy FROM plans
             WHERE org_id = $1 AND plan_key = $2 AND status = 'published' ORDER BY version DESC LIMIT 1",
        )
        .bind(org)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;
        let same = match &current {
            Some((id, _, cur_name, cur_desc, cur_policy))
                if cur_name == name
                    && cur_desc.as_deref() == description
                    && cur_policy == policy =>
            {
                let cur_steps: Vec<StepInput> = sqlx::query_as(&format!(
                    "SELECT {STEP_COLS} FROM plan_steps WHERE plan_id = $1 ORDER BY ordinal, id"
                ))
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
                step_json(&cur_steps) == step_json(&steps)
            }
            _ => false,
        };
        let (id, version, created) = match current {
            Some((id, version, _, _, _)) if same => (id, version, false),
            _ => {
                // Written as a draft and then published: a published plan's
                // graph is frozen (migration 0031).
                let (id, version): (i64, i32) = sqlx::query_as(
                    "INSERT INTO plans (org_id, plan_key, version, name, description, status, created_by, release_id, completion_policy)
                     SELECT $1, $2, COALESCE(MAX(version), 0) + 1, $3, $4, 'draft', $5, $6, $7
                     FROM plans WHERE org_id = $1 AND plan_key = $2
                     RETURNING id, version",
                )
                .bind(org)
                .bind(key)
                .bind(name)
                .bind(description)
                .bind(actor.id)
                .bind(release_id)
                .bind(policy)
                .fetch_one(&mut *tx)
                .await?;
                write_steps(&mut tx, id, &steps).await?;
                sqlx::query(
                    "UPDATE plans SET status = 'published', published_at = now() WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                (id, version, true)
            }
        };
        items_plans.push(json!({"key": key, "id": id, "version": version, "created": created}));
    }

    let mut items = json!({"templates": items_templates, "plans": items_plans});
    if !items_modules.is_empty() {
        items["python_modules"] = json!(items_modules);
    }
    sqlx::query(
        "INSERT INTO release_activations (release_id, activated_by, items) VALUES ($1, $2, $3)",
    )
    .bind(release_id)
    .bind(actor.id)
    .bind(&items)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE releases SET last_activated_at = now() WHERE id = $1")
        .bind(release_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    record_audit(
        db,
        org,
        &actor.id.to_string(),
        "release",
        Some(release_id.to_string()),
        "activate",
        None,
        Some(&items),
    )
    .await?;
    Ok(items)
}

/// A release with its approvals, activations and a summary of its contents.
pub async fn release_detail(db: &PgPool, org: i64, id: i64) -> ApiResult<Value> {
    let release = load_release(db, org, id).await?;
    let approvals = list_approvals(db, id).await?;
    let activations = list_activations(db, id).await?;
    let bundle = load_bundle(db, org, id).await?;
    let content = &bundle["content"];
    let mut templates = HashMap::new();
    for t in content["templates"].as_array().into_iter().flatten() {
        templates.insert(
            t["key"].as_str().unwrap_or_default().to_string(),
            json!({"name": t["name"], "sha256": t["sha256"], "connector": t["bindings"]["connector"]}),
        );
    }
    Ok(json!({
        "release": release,
        "approvals": approvals,
        "activations": activations,
        "contents": {
            "templates": templates,
            "plans": content["plans"].as_array().into_iter().flatten()
                .map(|p| json!({"key": p["key"], "name": p["name"], "steps": p["steps"].as_array().map(Vec::len), "sha256": p["sha256"]}))
                .collect::<Vec<_>>(),
            "fixtures": content["fixtures"].as_array().into_iter().flatten()
                .map(|f| json!({"template": f["template"], "name": f["name"], "rows": f["rows"].as_array().map(Vec::len)}))
                .collect::<Vec<_>>(),
            "transforms": content["transforms"],
            "python_modules": content["pythonModules"].as_array().into_iter().flatten()
                .map(|m| json!({"name": m["name"], "version": m["version"], "sha256": m["sha256"]}))
                .collect::<Vec<_>>(),
            "dependencies": content["dependencies"],
            "bindings": content["bindings"],
            "capabilities": content["capabilities"],
            "runtime": content["runtime"],
        },
        "provenance": bundle["provenance"],
    }))
}
