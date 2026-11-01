//! User management from the `migration-admin` CLI, audited (DEF-015).
//!
//! The CLI has no signed-in user: entries name the CLI and the operating
//! system account that ran it (`$USER`). The password is never recorded,
//! only that it was set.

use serde_json::json;
use sqlx::PgPool;

use crate::error::ApiResult;
use crate::security::audit::{record, AuditEntry};

/// Outcome of [`upsert_user`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertedUser {
    pub id: i64,
    pub created: bool,
}

/// Who ran the CLI, for the audit entry.
pub fn cli_operator() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into())
}

/// Creates the user, or updates the role and password of the account with
/// that email, and records `user create` / `user update` in the same
/// transaction.
pub async fn upsert_user(
    db: &PgPool,
    org: i64,
    email: &str,
    role: &str,
    password_hash: &str,
    operator: &str,
) -> ApiResult<UpsertedUser> {
    let mut tx = db.begin().await?;
    let before: Option<(i64, i64, String)> =
        sqlx::query_as("SELECT id, org_id, role::text FROM users WHERE email = $1 FOR UPDATE")
            .bind(email)
            .fetch_optional(&mut *tx)
            .await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (org_id, email, role, password_hash) VALUES ($1, $2, $3::user_role, $4)
         ON CONFLICT (email) DO UPDATE SET role = EXCLUDED.role, password_hash = EXCLUDED.password_hash,
                                           updated_at = now()
         RETURNING id",
    )
    .bind(org)
    .bind(email)
    .bind(role)
    .bind(password_hash)
    .fetch_one(&mut *tx)
    .await?;
    let (user_org, action, before_json) = match &before {
        Some((_, user_org, old_role)) => (
            *user_org,
            "update",
            Some(json!({"email": email, "role": old_role, "org_id": user_org})),
        ),
        None => (org, "create", None),
    };
    let after = json!({
        "email": email,
        "role": role,
        "org_id": user_org,
        "password_changed": true,
        "via": "migration-admin",
    });
    record(
        &mut *tx,
        AuditEntry {
            org_id: user_org,
            actor: "cli",
            entity: "user",
            entity_id: Some(id.to_string()),
            action,
            before: before_json.as_ref(),
            after: Some(&after),
            actor_name: Some(format!("migration-admin ({operator})")),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(UpsertedUser {
        id,
        created: before.is_none(),
    })
}
