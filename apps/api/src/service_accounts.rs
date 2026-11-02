//! Service accounts and their API keys (BL-009), shared by the admin routes
//! and the `migration-admin` CLI. Every change is recorded in Activity in
//! the same transaction; the clear key is never recorded.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};

use crate::error::{ApiError, ApiResult};
use crate::security::api_keys::{self, normalize_scopes};
use crate::security::audit::{record, AuditEntry};

/// Who is making the change, for the audit entry.
#[derive(Debug, Clone)]
pub enum Actor {
    /// A signed-in administrator (user id).
    User(i64),
    /// The CLI, run by this operating-system account.
    Cli(String),
}

impl Actor {
    fn audit_actor(&self) -> String {
        match self {
            Actor::User(id) => id.to_string(),
            Actor::Cli(_) => "cli".to_string(),
        }
    }
    fn audit_name(&self) -> Option<String> {
        match self {
            Actor::User(_) => None,
            Actor::Cli(op) => Some(format!("migration-admin ({op})")),
        }
    }
    fn user_id(&self) -> Option<i64> {
        match self {
            Actor::User(id) => Some(*id),
            Actor::Cli(_) => None,
        }
    }
}

pub const ROLES: [&str; 4] = ["admin", "editor", "operator", "viewer"];
pub const MAX_NAME: usize = 64;
/// Longest key lifetime that can be requested (ten years).
pub const MAX_EXPIRES_DAYS: i64 = 3650;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ServiceAccount {
    pub id: i64,
    pub org_id: i64,
    pub user_id: i64,
    pub name: String,
    pub description: Option<String>,
    pub role: String,
    pub disabled: bool,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub key_count: i64,
    pub active_key_count: i64,
    pub last_used_at: Option<DateTime<Utc>>,
}

/// An API key as listed: the prefix and metadata, never the hash or the key.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ApiKey {
    pub id: i64,
    pub service_account_id: i64,
    pub name: String,
    pub key_prefix: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_by: Option<i64>,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
}

impl ApiKey {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none() && !self.expires_at.is_some_and(|e| e <= Utc::now())
    }
}

/// A key just created: the metadata plus the clear key, returned once.
#[derive(Debug, Clone, Serialize)]
pub struct IssuedKey {
    #[serde(flatten)]
    pub meta: ApiKey,
    /// The full key. Shown once; only its hash is stored.
    pub key: String,
}

pub const ACCOUNT_COLS: &str = "sa.id, sa.org_id, sa.user_id, sa.name, sa.description, u.role::text AS role,
        sa.disabled, sa.created_by, sa.created_at, sa.updated_at,
        (SELECT count(*) FROM api_keys k WHERE k.service_account_id = sa.id) AS key_count,
        (SELECT count(*) FROM api_keys k WHERE k.service_account_id = sa.id AND k.revoked_at IS NULL
            AND (k.expires_at IS NULL OR k.expires_at > now())) AS active_key_count,
        (SELECT max(k.last_used_at) FROM api_keys k WHERE k.service_account_id = sa.id) AS last_used_at";

pub const KEY_COLS: &str =
    "id, service_account_id, name, key_prefix, scopes, expires_at, last_used_at,
        revoked_at, revoked_by, created_by, created_at";

pub fn validate_name(name: &str) -> ApiResult<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > MAX_NAME {
        return Err(ApiError::BadRequest(format!(
            "name must be 1 to {MAX_NAME} characters"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
    {
        return Err(ApiError::BadRequest(
            "name may use letters, digits, spaces, '-', '_' and '.'".into(),
        ));
    }
    Ok(name.to_string())
}

pub fn validate_role(role: &str) -> ApiResult<&'static str> {
    let role = role.trim();
    if let Some(r) = ROLES.iter().find(|r| **r == role) {
        Ok(r)
    } else {
        Err(ApiError::BadRequest(format!(
            "role must be one of {}",
            ROLES.join(", ")
        )))
    }
}

async fn load_account(
    tx: &mut Transaction<'_, Postgres>,
    org: i64,
    id: i64,
) -> ApiResult<ServiceAccount> {
    sqlx::query_as(&format!(
        "SELECT {ACCOUNT_COLS} FROM service_accounts sa JOIN users u ON u.id = sa.user_id
          WHERE sa.id = $1 AND sa.org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ApiError::NotFound)
}

/// One organization's service accounts, newest first.
pub async fn list_accounts(
    db: &PgPool,
    org: i64,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> ApiResult<(Vec<ServiceAccount>, i64)> {
    let pattern = q
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::routes::jobs::like_pattern);
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM service_accounts sa
          WHERE sa.org_id = $1 AND ($2::text IS NULL OR sa.name ILIKE $2 OR sa.description ILIKE $2)",
    )
    .bind(org)
    .bind(&pattern)
    .fetch_one(db)
    .await?;
    let items: Vec<ServiceAccount> = sqlx::query_as(&format!(
        "SELECT {ACCOUNT_COLS} FROM service_accounts sa JOIN users u ON u.id = sa.user_id
          WHERE sa.org_id = $1 AND ($2::text IS NULL OR sa.name ILIKE $2 OR sa.description ILIKE $2)
          ORDER BY sa.disabled, sa.name
          LIMIT $3 OFFSET $4"
    ))
    .bind(org)
    .bind(&pattern)
    .bind(limit)
    .bind(offset)
    .fetch_all(db)
    .await?;
    Ok((items, total))
}

pub async fn get_account(db: &PgPool, org: i64, id: i64) -> ApiResult<ServiceAccount> {
    sqlx::query_as(&format!(
        "SELECT {ACCOUNT_COLS} FROM service_accounts sa JOIN users u ON u.id = sa.user_id
          WHERE sa.id = $1 AND sa.org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(db)
    .await?
    .ok_or(ApiError::NotFound)
}

/// Creates a service account with a backing `users` row that cannot log in
/// with a password. Recorded as `service_account create`.
pub async fn create_account(
    db: &PgPool,
    org: i64,
    name: &str,
    role: &str,
    description: Option<&str>,
    actor: &Actor,
) -> ApiResult<ServiceAccount> {
    let name = validate_name(name)?;
    let role = validate_role(role)?;
    let description = description.map(str::trim).filter(|d| !d.is_empty());
    let mut tx = db.begin().await?;
    // The password hash is a value Argon2 can never produce, so the row can
    // never sign in with a password.
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (org_id, email, role, password_hash, account_kind)
         VALUES ($1, NULL, $2::user_role, '!service-account', 'service') RETURNING id",
    )
    .bind(org)
    .bind(role)
    .fetch_one(&mut *tx)
    .await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO service_accounts (org_id, user_id, name, description, created_by)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(org)
    .bind(user_id)
    .bind(&name)
    .bind(description)
    .bind(actor.user_id())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            ApiError::Conflict(format!("a service account named {name:?} already exists"))
        }
        _ => ApiError::Database(e),
    })?;
    let account = load_account(&mut tx, org, id).await?;
    let after = json!({"name": name, "role": role, "description": description});
    record(
        &mut *tx,
        AuditEntry {
            org_id: org,
            actor: &actor.audit_actor(),
            entity: "service_account",
            entity_id: Some(id.to_string()),
            action: "create",
            after: Some(&after),
            summary: Some(format!("Created service account {name} ({role})")),
            actor_name: actor.audit_name(),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(account)
}

/// Fields of a service account that can change.
#[derive(Debug, Default, Clone)]
pub struct AccountUpdate {
    pub description: Option<Option<String>>,
    pub role: Option<String>,
    pub disabled: Option<bool>,
}

/// Changes the description, role or disabled state. Disabling stops every
/// key of the account at once (and `disabled` is checked on every request,
/// so it takes effect immediately). Recorded as `service_account update`,
/// `disable` or `enable`.
pub async fn update_account(
    db: &PgPool,
    org: i64,
    id: i64,
    update: AccountUpdate,
    actor: &Actor,
) -> ApiResult<ServiceAccount> {
    let mut tx = db.begin().await?;
    let before = load_account(&mut tx, org, id).await?;
    let role = match &update.role {
        Some(r) => Some(validate_role(r)?.to_string()),
        None => None,
    };
    let description = update.description.as_ref().map(|d| {
        d.as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string)
    });
    sqlx::query(
        "UPDATE service_accounts SET
            description = CASE WHEN $3 THEN $4 ELSE description END,
            disabled = COALESCE($5, disabled),
            updated_at = now()
          WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org)
    .bind(description.is_some())
    .bind(description.clone().flatten())
    .bind(update.disabled)
    .execute(&mut *tx)
    .await?;
    if let Some(role) = &role {
        sqlx::query("UPDATE users SET role = $2::user_role, updated_at = now() WHERE id = $1")
            .bind(before.user_id)
            .bind(role)
            .execute(&mut *tx)
            .await?;
    }
    let after = load_account(&mut tx, org, id).await?;
    let action = match update.disabled {
        Some(true) if !before.disabled => "disable",
        Some(false) if before.disabled => "enable",
        _ => "update",
    };
    let snapshot = |a: &ServiceAccount| json!({"name": a.name, "role": a.role, "description": a.description, "disabled": a.disabled});
    let (b, a) = (snapshot(&before), snapshot(&after));
    let summary = match action {
        "disable" => format!("Disabled service account {}", after.name),
        "enable" => format!("Enabled service account {}", after.name),
        _ => format!("Updated service account {}", after.name),
    };
    record(
        &mut *tx,
        AuditEntry {
            org_id: org,
            actor: &actor.audit_actor(),
            entity: "service_account",
            entity_id: Some(id.to_string()),
            action,
            before: Some(&b),
            after: Some(&a),
            summary: Some(summary),
            actor_name: actor.audit_name(),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(after)
}

/// The keys of one account, newest first.
pub async fn list_keys(db: &PgPool, org: i64, account_id: i64) -> ApiResult<Vec<ApiKey>> {
    get_account(db, org, account_id).await?;
    Ok(sqlx::query_as(&format!(
        "SELECT {KEY_COLS} FROM api_keys WHERE service_account_id = $1 AND org_id = $2
          ORDER BY (revoked_at IS NOT NULL), created_at DESC"
    ))
    .bind(account_id)
    .bind(org)
    .fetch_all(db)
    .await?)
}

/// Issues a key for an account. Returns the clear key once. Recorded as
/// `api_key create` with the prefix and scopes (never the key).
pub async fn issue_key(
    db: &PgPool,
    org: i64,
    account_id: i64,
    name: &str,
    scopes: &[String],
    expires_in_days: Option<i64>,
    actor: &Actor,
) -> ApiResult<IssuedKey> {
    let name = validate_name(name)?;
    let scopes = normalize_scopes(scopes)?;
    let expires_at = match expires_in_days {
        None => None,
        Some(d) if (1..=MAX_EXPIRES_DAYS).contains(&d) => Some(Utc::now() + Duration::days(d)),
        Some(_) => {
            return Err(ApiError::BadRequest(format!(
                "expires_in_days must be between 1 and {MAX_EXPIRES_DAYS}"
            )))
        }
    };
    let mut tx = db.begin().await?;
    let account = load_account(&mut tx, org, account_id).await?;
    if account.disabled {
        return Err(ApiError::Conflict(
            "the service account is disabled; enable it before issuing a key".into(),
        ));
    }
    let generated = api_keys::generate();
    let key: ApiKey = sqlx::query_as(&format!(
        "INSERT INTO api_keys (org_id, service_account_id, name, key_prefix, key_hash, scopes, expires_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         RETURNING {KEY_COLS}"
    ))
    .bind(org)
    .bind(account_id)
    .bind(&name)
    .bind(&generated.prefix)
    .bind(&generated.hash)
    .bind(&scopes)
    .bind(expires_at)
    .bind(actor.user_id())
    .fetch_one(&mut *tx)
    .await?;
    let after = json!({
        "service_account": account.name,
        "service_account_id": account_id,
        "name": name,
        "key_prefix": key.key_prefix,
        "scopes": scopes,
        "expires_at": expires_at,
    });
    record(
        &mut *tx,
        AuditEntry {
            org_id: org,
            actor: &actor.audit_actor(),
            entity: "api_key",
            entity_id: Some(key.id.to_string()),
            action: "create",
            after: Some(&after),
            summary: Some(format!(
                "Created API key {} ({}) for service account {}",
                name, key.key_prefix, account.name
            )),
            actor_name: actor.audit_name(),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(IssuedKey {
        meta: key,
        key: generated.clear,
    })
}

/// Revokes a key; a revoked key fails on its next request. Revoking twice
/// is a no-op that returns the key. Recorded as `api_key revoke`.
pub async fn revoke_key(
    db: &PgPool,
    org: i64,
    account_id: i64,
    key_id: i64,
    actor: &Actor,
) -> ApiResult<ApiKey> {
    let mut tx = db.begin().await?;
    let account = load_account(&mut tx, org, account_id).await?;
    let existing: Option<ApiKey> = sqlx::query_as(&format!(
        "SELECT {KEY_COLS} FROM api_keys WHERE id = $1 AND service_account_id = $2 AND org_id = $3 FOR UPDATE"
    ))
    .bind(key_id)
    .bind(account_id)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    let existing = existing.ok_or(ApiError::NotFound)?;
    if existing.revoked_at.is_some() {
        return Ok(existing);
    }
    let key: ApiKey = sqlx::query_as(&format!(
        "UPDATE api_keys SET revoked_at = now(), revoked_by = $2 WHERE id = $1 RETURNING {KEY_COLS}"
    ))
    .bind(key_id)
    .bind(actor.user_id())
    .fetch_one(&mut *tx)
    .await?;
    let after = json!({
        "service_account": account.name,
        "service_account_id": account_id,
        "name": key.name,
        "key_prefix": key.key_prefix,
        "revoked_at": key.revoked_at,
    });
    record(
        &mut *tx,
        AuditEntry {
            org_id: org,
            actor: &actor.audit_actor(),
            entity: "api_key",
            entity_id: Some(key.id.to_string()),
            action: "revoke",
            after: Some(&after),
            summary: Some(format!(
                "Revoked API key {} ({}) of service account {}",
                key.name, key.key_prefix, account.name
            )),
            actor_name: actor.audit_name(),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(key)
}

/// True when a person (not a service account) approved this template
/// version for use: they published it or made it the active version
/// (`rule_template publish` / `activate` in Activity), or activated a
/// release that carried it (`release_activations`).
pub async fn human_approved(db: &PgPool, org: i64, template_id: i64) -> ApiResult<bool> {
    let approved: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM audit_log a
              JOIN users u ON u.id = CASE WHEN a.actor ~ '^[0-9]{1,18}$' THEN a.actor::bigint END
             WHERE a.org_id = $1 AND a.entity = 'rule_template' AND a.entity_id = $2::text
               AND a.action IN ('publish', 'activate') AND u.account_kind = 'person'
         ) OR EXISTS (
            SELECT 1 FROM release_activations ra
              JOIN releases r ON r.id = ra.release_id
              JOIN users u ON u.id = ra.activated_by
             WHERE r.org_id = $1 AND u.account_kind = 'person'
               AND ra.items->'templates' @> jsonb_build_array(jsonb_build_object('id', $2))
         )",
    )
    .bind(org)
    .bind(template_id)
    .fetch_one(db)
    .await?;
    Ok(approved)
}

/// The agent rule (BL-009, docs/agents.md): a request authenticated by an
/// API key may start a live (`standard`) execution only on a template
/// version a person approved. Test executions are always allowed. People
/// are not affected.
pub async fn require_human_approval_for_live(
    db: &PgPool,
    claims: &crate::security::Claims,
    template_id: i64,
    execution_mode: &str,
) -> ApiResult<()> {
    if claims.is_person() || execution_mode != crate::row_corrections::EXECUTION_STANDARD {
        return Ok(());
    }
    if human_approved(db, claims.org, template_id).await? {
        return Ok(());
    }
    Err(ApiError::ForbiddenBecause(format!(
        "an API key may start a live (standard) job only on a template version a person \
         published or activated; template {template_id} was not. Run it with \
         execution_mode \"test\", or ask a person to publish it"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_roles_are_checked() {
        assert_eq!(validate_name("  ci-agent ").unwrap(), "ci-agent");
        assert!(validate_name("").is_err());
        assert!(validate_name("bad/name").is_err());
        assert!(validate_name(&"x".repeat(65)).is_err());
        assert_eq!(validate_role("editor").unwrap(), "editor");
        assert!(validate_role("root").is_err());
    }
}
