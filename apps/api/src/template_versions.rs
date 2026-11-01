//! Template versions and the active version (DEF-016).
//!
//! Every saved version is an immutable `rule_templates` row. The *active*
//! version of a template (`template_active_versions`, per organization and
//! `template_key`) is what new uploads, schedules and plan steps use when
//! they do not pin a version. Running jobs keep the version they started
//! with. Publishing a version newer than the active one makes it active
//! (migration 0030); [`activate`] makes any published version active, with a
//! reason, recorded in Activity.
//!
//! Other code resolves "the version to use now" with [`active_for_key`] or
//! [`active_for_template`].

use serde::Serialize;
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::activity::template_diff::{diff_templates, summarize};
use crate::activity::Change;
use crate::admission::TemplateBinding;
use crate::db::RuleTemplateRow;
use crate::error::{ApiError, ApiResult};
use crate::security::audit::{record, AuditEntry};

/// The active version of `template_key` in `org`: the explicitly activated
/// version, else (defensively, for keys published before an active row
/// existed) the latest published version. `None` when nothing is published.
pub async fn active_for_key(
    db: &PgPool,
    org: i64,
    template_key: &str,
) -> ApiResult<Option<TemplateBinding>> {
    let row: Option<(i64, i32)> = sqlx::query_as(
        "SELECT t.id, t.version
           FROM rule_templates t
           LEFT JOIN template_active_versions a
             ON a.org_id = t.org_id AND a.template_key = t.template_key
          WHERE t.org_id = $1 AND t.template_key = $2 AND t.published
          ORDER BY (a.rule_template_id = t.id) DESC NULLS LAST, t.version DESC
          LIMIT 1",
    )
    .bind(org)
    .bind(template_key)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(id, version)| TemplateBinding { id, version }))
}

/// The active version of the template that `template_id` is a version of.
pub async fn active_for_template(
    db: &PgPool,
    org: i64,
    template_id: i64,
) -> ApiResult<Option<TemplateBinding>> {
    let key: Option<String> =
        sqlx::query_scalar("SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2")
            .bind(template_id)
            .bind(org)
            .fetch_optional(db)
            .await?;
    match key {
        Some(key) => active_for_key(db, org, &key).await,
        None => Ok(None),
    }
}

const ROW_COLS: &str =
    "id, org_id, template_key, version, name, schema_json, published, created_by, created_at";

async fn load(db: &PgPool, org: i64, id: i64) -> ApiResult<RuleTemplateRow> {
    sqlx::query_as(&format!(
        "SELECT {ROW_COLS} FROM rule_templates WHERE id = $1 AND org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(db)
    .await?
    .ok_or(ApiError::NotFound)
}

/// The version saved before `row` (highest lower version number), if any.
async fn previous(db: &PgPool, row: &RuleTemplateRow) -> ApiResult<Option<RuleTemplateRow>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {ROW_COLS} FROM rule_templates
          WHERE org_id = $1 AND template_key = $2 AND version < $3
          ORDER BY version DESC LIMIT 1"
    ))
    .bind(row.org_id)
    .bind(&row.template_key)
    .bind(row.version)
    .fetch_optional(db)
    .await?)
}

/// Readable changes of `row` against the version before it.
pub fn version_changes(
    prev: Option<&RuleTemplateRow>,
    row: &RuleTemplateRow,
) -> (String, Vec<Change>) {
    let before = prev.map(|p| &p.schema_json);
    let mut changes = diff_templates(before, &row.schema_json);
    if let Some(p) = prev {
        if p.name != row.name && !changes.iter().any(|c| c.what == "Name") {
            changes.insert(
                0,
                Change::new("Name", Some(p.name.clone()), Some(row.name.clone())),
            );
        }
    }
    let summary = summarize(before, &row.schema_json, &changes);
    (summary, changes)
}

/// Records a template version event (`create`, `create_version`, `publish`)
/// with the readable diff against the previous version.
pub async fn audit_version_event(
    db: &PgPool,
    org: i64,
    actor: &str,
    row: &RuleTemplateRow,
    action: &str,
) -> ApiResult<()> {
    let prev = previous(db, row).await?;
    let (diff, changes) = version_changes(prev.as_ref(), row);
    let mut summary = match action {
        "create" => format!("Created template {} v{}", row.name, row.version),
        "publish" => format!("Published {} v{}", row.name, row.version),
        _ => format!("Saved {} v{} (draft)", row.name, row.version),
    };
    let since = prev
        .as_ref()
        .map(|p| format!(" since v{}", p.version))
        .unwrap_or_default();
    summary.push_str(&format!(" — {diff}{since}"));
    if action == "publish" {
        if let Some(active) = active_for_key(db, org, &row.template_key).await? {
            if active.id == row.id {
                summary.push_str("; now the active version");
            }
        }
    }
    let after = serde_json::to_value(row)?;
    let before = prev
        .as_ref()
        .map(|p| json!({"id": p.id, "version": p.version, "name": p.name}));
    record(
        db,
        AuditEntry {
            org_id: org,
            actor,
            entity: "rule_template",
            entity_id: Some(row.id.to_string()),
            action,
            before: before.as_ref(),
            after: Some(&after),
            summary: Some(summary),
            changes: Some(changes),
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// The active-version row of a template, for display.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ActiveVersion {
    pub rule_template_id: i64,
    pub version: i32,
    pub activated_at: chrono::DateTime<chrono::Utc>,
    pub activated_by: Option<i64>,
    pub activated_by_name: Option<String>,
    pub reason: Option<String>,
}

pub async fn active_row(db: &PgPool, org: i64, key: &str) -> ApiResult<Option<ActiveVersion>> {
    Ok(sqlx::query_as(
        "SELECT a.rule_template_id, t.version, a.activated_at, a.activated_by,
                u.email::text AS activated_by_name, a.reason
           FROM template_active_versions a
           JOIN rule_templates t ON t.id = a.rule_template_id
           LEFT JOIN users u ON u.id = a.activated_by
          WHERE a.org_id = $1 AND a.template_key = $2",
    )
    .bind(org)
    .bind(key)
    .fetch_optional(db)
    .await?)
}

/// Makes published version `template_id` the active version of its
/// template, recording `reason` in Activity. Returns the new active row.
pub async fn activate(
    db: &PgPool,
    org: i64,
    actor: &str,
    template_id: i64,
    reason: &str,
) -> ApiResult<ActiveVersion> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(ApiError::BadRequest(
            "give a reason; it is shown in Activity".into(),
        ));
    }
    let row = load(db, org, template_id).await?;
    if !row.published {
        return Err(ApiError::Conflict(format!(
            "v{} is a draft; publish it before making it active",
            row.version
        )));
    }
    let actor_id: Option<i64> = actor.parse().ok();
    let mut tx = db.begin().await?;
    // Lock the template's active row so concurrent activations serialize.
    let current: Option<(i64, i32)> = sqlx::query_as(
        "SELECT a.rule_template_id, t.version
           FROM template_active_versions a JOIN rule_templates t ON t.id = a.rule_template_id
          WHERE a.org_id = $1 AND a.template_key = $2
          FOR UPDATE OF a",
    )
    .bind(org)
    .bind(&row.template_key)
    .fetch_optional(&mut *tx)
    .await?;
    if current.map(|c| c.0) == Some(row.id) {
        return Err(ApiError::Conflict(format!(
            "v{} is already the active version",
            row.version
        )));
    }
    sqlx::query(
        "INSERT INTO template_active_versions (org_id, template_key, rule_template_id, activated_by, activated_at, reason)
         VALUES ($1, $2, $3, $4, now(), $5)
         ON CONFLICT (org_id, template_key) DO UPDATE
            SET rule_template_id = EXCLUDED.rule_template_id, activated_by = EXCLUDED.activated_by,
                activated_at = now(), reason = EXCLUDED.reason",
    )
    .bind(org)
    .bind(&row.template_key)
    .bind(row.id)
    .bind(actor_id)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    let was = current.map(|c| format!("v{}", c.1));
    let summary = match &was {
        Some(w) => format!(
            "Made {} v{} the active version (was {w})",
            row.name, row.version
        ),
        None => format!("Made {} v{} the active version", row.name, row.version),
    };
    let before = current.map(|(id, v)| json!({"active_id": id, "active_version": v}));
    let after = json!({
        "active_id": row.id,
        "active_version": row.version,
        "template_key": row.template_key,
        "reason": reason,
    });
    record(
        &mut *tx,
        AuditEntry {
            org_id: org,
            actor,
            entity: "rule_template",
            entity_id: Some(row.id.to_string()),
            action: "activate",
            before: before.as_ref(),
            after: Some(&after),
            summary: Some(summary),
            changes: Some(vec![
                Change::new("Active version", was, Some(format!("v{}", row.version))),
                Change::new("Reason given", None, Some(reason.to_string())),
            ]),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    active_row(db, org, &row.template_key)
        .await?
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("active version vanished")))
}

/// Sets the active version without an Activity entry of its own; for
/// callers whose own entry already records the change (release activation).
pub async fn set_active_with<'e, E>(
    executor: E,
    org: i64,
    template_key: &str,
    template_id: i64,
    actor_id: Option<i64>,
    reason: &str,
) -> ApiResult<()>
where
    E: sqlx::PgExecutor<'e>,
{
    sqlx::query(
        "INSERT INTO template_active_versions (org_id, template_key, rule_template_id, activated_by, activated_at, reason)
         VALUES ($1, $2, $3, $4, now(), $5)
         ON CONFLICT (org_id, template_key) DO UPDATE
            SET rule_template_id = EXCLUDED.rule_template_id, activated_by = EXCLUDED.activated_by,
                activated_at = now(), reason = EXCLUDED.reason
          WHERE template_active_versions.rule_template_id <> EXCLUDED.rule_template_id",
    )
    .bind(org)
    .bind(template_key)
    .bind(template_id)
    .bind(actor_id)
    .bind(reason)
    .execute(executor)
    .await?;
    Ok(())
}

/// One version in the Versions list.
#[derive(Debug, Clone, Serialize)]
pub struct VersionItem {
    pub id: i64,
    pub org_id: i64,
    pub template_key: String,
    pub version: i32,
    pub name: String,
    pub published: bool,
    pub active: bool,
    /// Display name of the author at the time of reading (email when the
    /// account still exists).
    pub created_by: Option<String>,
    pub created_by_id: Option<i64>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub published_at: Option<chrono::DateTime<chrono::Utc>>,
    pub summary: String,
    pub changes: Vec<Change>,
    pub jobs_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionList {
    pub template_key: String,
    pub name: String,
    pub active: Option<ActiveVersion>,
    pub items: Vec<VersionItem>,
}

#[derive(sqlx::FromRow)]
struct VersionRow {
    #[sqlx(flatten)]
    row: RuleTemplateRow,
    published_at: Option<chrono::DateTime<chrono::Utc>>,
    author: Option<String>,
    jobs_count: i64,
}

/// Every version of the template `template_id` belongs to, newest first,
/// each with its changes from the version before it.
pub async fn list(db: &PgPool, org: i64, template_id: i64) -> ApiResult<VersionList> {
    let key: String =
        sqlx::query_scalar("SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2")
            .bind(template_id)
            .bind(org)
            .fetch_optional(db)
            .await?
            .ok_or(ApiError::NotFound)?;
    let rows: Vec<VersionRow> = sqlx::query_as(
        "SELECT t.id, t.org_id, t.template_key, t.version, t.name, t.schema_json, t.published,
                t.created_by, t.created_at, t.published_at, u.email::text AS author,
                (SELECT count(*) FROM jobs j WHERE j.rule_template_id = t.id) AS jobs_count
           FROM rule_templates t
           LEFT JOIN users u ON u.id = t.created_by
          WHERE t.org_id = $1 AND t.template_key = $2
          ORDER BY t.version ASC",
    )
    .bind(org)
    .bind(&key)
    .fetch_all(db)
    .await?;
    let active = active_row(db, org, &key).await?;
    let active_id = active.as_ref().map(|a| a.rule_template_id);
    let mut items = Vec::with_capacity(rows.len());
    let mut prev: Option<&RuleTemplateRow> = None;
    for r in &rows {
        let (summary, changes) = version_changes(prev, &r.row);
        items.push(VersionItem {
            id: r.row.id,
            org_id: r.row.org_id,
            template_key: r.row.template_key.clone(),
            version: r.row.version,
            name: r.row.name.clone(),
            published: r.row.published,
            active: Some(r.row.id) == active_id,
            created_by: r.author.clone(),
            created_by_id: r.row.created_by,
            created_at: r.row.created_at,
            published_at: r.published_at,
            summary,
            changes,
            jobs_count: r.jobs_count,
        });
        prev = Some(&r.row);
    }
    items.reverse();
    let name = items.first().map(|i| i.name.clone()).unwrap_or_default();
    Ok(VersionList {
        template_key: key,
        name,
        active,
        items,
    })
}

/// A job that ran a version, with the file it read.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct VersionJob {
    pub id: i64,
    pub rule_template_id: i64,
    pub rule_template_version: i32,
    pub status: String,
    pub execution_mode: String,
    pub source_ref: Value,
    pub filename: Option<String>,
    pub records: Option<i64>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
    pub campaign_id: i64,
}

/// Jobs of one version (`all_versions = false`) or of every version of the
/// template, newest first, paged.
pub async fn jobs(
    db: &PgPool,
    org: i64,
    template_id: i64,
    all_versions: bool,
    page: i64,
    page_size: i64,
) -> ApiResult<(Vec<VersionJob>, i64)> {
    let key: String =
        sqlx::query_scalar("SELECT template_key FROM rule_templates WHERE id = $1 AND org_id = $2")
            .bind(template_id)
            .bind(org)
            .fetch_optional(db)
            .await?
            .ok_or(ApiError::NotFound)?;
    let filter = "j.org_id = $1 AND ((NOT $3 AND j.rule_template_id = $2)
                  OR ($3 AND j.rule_template_id IN
                      (SELECT id FROM rule_templates WHERE org_id = $1 AND template_key = $4)))";
    let total: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM jobs j WHERE {filter}"))
        .bind(org)
        .bind(template_id)
        .bind(all_versions)
        .bind(&key)
        .fetch_one(db)
        .await?;
    let items: Vec<VersionJob> = sqlx::query_as(&format!(
        "SELECT j.id, j.rule_template_id, j.rule_template_version, j.status::text AS status,
                j.execution_mode, j.source_ref,
                COALESCE(j.source_ref->>'filename', regexp_replace(j.source_ref->>'key', '^.*/', '')) AS filename,
                COALESCE((j.totals_json->>'total')::bigint, j.expected_rows) AS records,
                j.created_at, j.finished_at, j.campaign_id
           FROM jobs j WHERE {filter}
          ORDER BY j.id DESC LIMIT $5 OFFSET $6"
    ))
    .bind(org)
    .bind(template_id)
    .bind(all_versions)
    .bind(&key)
    .bind(page_size)
    .bind((page - 1) * page_size)
    .fetch_all(db)
    .await?;
    Ok((items, total))
}
