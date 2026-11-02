//! Service-account API keys (BL-009).
//!
//! A key is `mpk_<10 chars>_<40 chars>`. The first part (`mpk_` plus ten
//! characters) is the *prefix*: stored in clear, unique, shown in the UI and
//! used to look the key up. The whole key is hashed with SHA-256 at rest;
//! the clear key is returned once, when it is created, and never again.
//!
//! A key authenticates as the service account's backing user with the
//! account's current role, so every existing role check applies. On top of
//! the role, a key carries *scopes*: the areas of the API it may touch.
//! [`required_scope`] maps a request to the scope it needs; a key whose
//! scopes do not cover it is refused with 403 before the handler runs.

use chrono::{DateTime, Utc};
use rand::distributions::{Alphanumeric, DistString};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::error::{ApiError, ApiResult};
use crate::security::Claims;

/// Clear-key prefix: every key starts with this.
pub const KEY_MARKER: &str = "mpk_";
const PREFIX_LEN: usize = 10;
const SECRET_LEN: usize = 40;

/// Issuer recorded in the claims of a request authenticated by an API key,
/// so handlers can tell a machine session from a signed-in person.
pub const API_KEY_ISSUER: &str = "api-key";

/// Scope the key may name, with what it allows (for the UI and the docs).
pub const SCOPES: &[(&str, &str)] = &[
    ("*", "Every scope, now and in the future"),
    (
        "templates:read",
        "List and read templates, versions, fixtures and template matching",
    ),
    (
        "templates:write",
        "Create, version, publish and activate templates; manage fixtures",
    ),
    ("python:read", "List and read Python library modules"),
    ("python:write", "Upload Python library modules"),
    (
        "dry_run",
        "Preview a template on sample rows (never calls a destination)",
    ),
    ("files:write", "Upload files and sample them"),
    ("preflight:read", "Read preflight runs"),
    ("preflight:write", "Start preflight runs"),
    (
        "jobs:read",
        "List jobs, rows, progress, results, reconciliations, the live view and business-key relationships",
    ),
    (
        "jobs:write",
        "Start, pause, resume, cancel, retry and re-run jobs",
    ),
    ("exceptions:read", "List exceptions and exception groups"),
    ("exceptions:write", "Assign, resolve and reopen exceptions"),
    (
        "batches:read",
        "List packages (batches), plans and the cross-package dependency graph",
    ),
    ("batches:write", "Create packages and plans"),
    ("schedules:read", "List schedules and their runs"),
    ("schedules:trigger", "Trigger, pause and resume schedules"),
    ("schedules:write", "Create, change and delete schedules"),
    (
        "mapping_suggestions",
        "Ask the configured LLM for a mapping draft",
    ),
    (
        "reports:read",
        "Executive report, activity, notifications and campaigns (read)",
    ),
];

/// True when `scope` is one of [`SCOPES`].
pub fn is_known_scope(scope: &str) -> bool {
    SCOPES.iter().any(|(s, _)| *s == scope)
}

/// Validates a requested scope list: known, non-empty, de-duplicated.
pub fn normalize_scopes(requested: &[String]) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for s in requested {
        let s = s.trim();
        if !is_known_scope(s) {
            return Err(ApiError::BadRequest(format!(
                "unknown scope {s:?}; known scopes: {}",
                SCOPES
                    .iter()
                    .map(|(s, _)| *s)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    }
    if out.is_empty() {
        return Err(ApiError::BadRequest(
            "an API key needs at least one scope (use \"*\" for every scope)".into(),
        ));
    }
    Ok(out)
}

/// A freshly generated key: the clear key (show once) and what is stored.
#[derive(Debug, Clone)]
pub struct GeneratedKey {
    pub clear: String,
    pub prefix: String,
    pub hash: String,
}

/// Generates a key with a random prefix and secret.
pub fn generate() -> GeneratedKey {
    let mut rng = rand::thread_rng();
    let prefix = format!(
        "{KEY_MARKER}{}",
        Alphanumeric.sample_string(&mut rng, PREFIX_LEN)
    );
    let secret = Alphanumeric.sample_string(&mut rng, SECRET_LEN);
    let clear = format!("{prefix}_{secret}");
    GeneratedKey {
        hash: hash_key(&clear),
        prefix,
        clear,
    }
}

/// Hex SHA-256 of a clear key.
pub fn hash_key(clear: &str) -> String {
    hex::encode(Sha256::digest(clear.as_bytes()))
}

/// True when a bearer credential looks like an API key rather than a JWT.
pub fn looks_like_key(bearer: &str) -> bool {
    bearer.starts_with(KEY_MARKER)
}

/// The prefix (`mpk_` + 10 chars) of a well-formed clear key.
pub fn prefix_of(clear: &str) -> Option<&str> {
    let rest = clear.strip_prefix(KEY_MARKER)?;
    let (prefix, secret) = rest.split_once('_')?;
    if prefix.len() != PREFIX_LEN
        || secret.len() != SECRET_LEN
        || !prefix.chars().all(|c| c.is_ascii_alphanumeric())
        || !secret.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(&clear[..KEY_MARKER.len() + PREFIX_LEN])
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Routes an API key may never call, whatever its role and scopes (`403`
/// before the handler runs; the handlers check again):
/// - key and credential management: data keys (`/crypto-keys`, BL-005) and
///   destination credentials (`/secrets`), reads included. Service accounts
///   and API keys are refused by their handlers (`require_person`);
/// - the dependency actions that record a person's judgement (P4): reopening
///   a completion and acknowledging an affected claim.
pub fn person_only(method: &str, path: &str) -> bool {
    let read = method == "GET" || method == "HEAD";
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    match seg.first().copied().unwrap_or("") {
        "crypto-keys" | "secrets" => true,
        "dependencies" => !read,
        _ => false,
    }
}

/// The scope a request needs, from its method and path. `None` means the
/// route is open to any key (health, the caller's own identity, the spec).
/// Routes not listed need the `*` scope: a key gets nothing it was not
/// explicitly given. [`person_only`] routes are refused before this applies.
pub fn required_scope(method: &str, path: &str) -> Option<&'static str> {
    let read = method == "GET" || method == "HEAD";
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    let first = seg.first().copied().unwrap_or("");
    let rw = |r: &'static str, w: &'static str| Some(if read { r } else { w });
    match first {
        "healthz" | "readyz" | "openapi.json" | "docs" | "metrics" => None,
        "auth" if seg.get(1) == Some(&"me") && read => None,
        "rule-templates" | "templates" | "fixtures" => rw("templates:read", "templates:write"),
        "python-modules" => rw("python:read", "python:write"),
        "dry-run" => Some("dry_run"),
        "files" => Some("files:write"),
        "preflight" => rw("preflight:read", "preflight:write"),
        "jobs" | "destinations" if first == "jobs" || seg.get(1) == Some(&"capacity") => {
            rw("jobs:read", "jobs:write")
        }
        "exceptions" => rw("exceptions:read", "exceptions:write"),
        "batches" | "plans" | "plan-runs" => rw("batches:read", "batches:write"),
        // The campaign dependency graph and a node's history (P4).
        "dependencies" if read => Some("batches:read"),
        // Business-key relationships recorded by jobs (R10).
        "business-keys" if read => Some("jobs:read"),
        "schedules" => match seg.get(2).copied() {
            Some("trigger" | "pause" | "resume") if !read => Some("schedules:trigger"),
            _ => rw("schedules:read", "schedules:write"),
        },
        "mapping-suggestions" => Some("mapping_suggestions"),
        "reports"
        | "activity"
        | "notifications"
        | "notification-events"
        | "notification-deliveries"
        | "campaigns"
            if read =>
        {
            Some("reports:read")
        }
        _ => Some("*"),
    }
}

/// True when `granted` covers `needed`. `*` covers everything and an
/// `area:write` scope covers `area:read`.
pub fn scope_allows(granted: &[String], needed: &str) -> bool {
    if granted.iter().any(|g| g == "*" || g == needed) {
        return true;
    }
    match needed.strip_suffix(":read") {
        Some(area) => granted.iter().any(|g| {
            g == &format!("{area}:write") || (area == "schedules" && g == "schedules:trigger")
        }),
        None => false,
    }
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: i64,
    org_id: i64,
    key_hash: String,
    scopes: Vec<String>,
    expires_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    account_disabled: bool,
    user_id: i64,
    user_disabled: bool,
    role: String,
}

/// Authenticates a bearer API key for a request: the key must exist, match
/// its hash, not be revoked or expired, belong to an enabled account, and
/// cover the scope the request needs. Returns the claims the request runs
/// with. Failures are 401 (bad key) or 403 (scope).
pub async fn authenticate(db: &PgPool, clear: &str, method: &str, path: &str) -> ApiResult<Claims> {
    let prefix = prefix_of(clear).ok_or(ApiError::Unauthorized)?;
    let row: Option<KeyRow> = sqlx::query_as(
        "SELECT k.id, k.org_id, k.key_hash, k.scopes, k.expires_at, k.revoked_at,
                sa.disabled AS account_disabled, u.id AS user_id, u.disabled AS user_disabled,
                u.role::text AS role
           FROM api_keys k
           JOIN service_accounts sa ON sa.id = k.service_account_id
           JOIN users u ON u.id = sa.user_id
          WHERE k.key_prefix = $1",
    )
    .bind(prefix)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return Err(ApiError::Unauthorized);
    };
    if !constant_time_eq(&row.key_hash, &hash_key(clear)) {
        return Err(ApiError::Unauthorized);
    }
    let now = Utc::now();
    if row.revoked_at.is_some()
        || row.expires_at.is_some_and(|e| e <= now)
        || row.account_disabled
        || row.user_disabled
    {
        return Err(ApiError::Unauthorized);
    }
    if person_only(method, path) {
        return Err(ApiError::ForbiddenBecause(
            "this action needs a signed-in person, not an API key".into(),
        ));
    }
    if let Some(needed) = required_scope(method, path) {
        if !scope_allows(&row.scopes, needed) {
            return Err(ApiError::ForbiddenBecause(format!(
                "this API key lacks the {needed} scope"
            )));
        }
    }
    touch_last_used(db.clone(), row.id);
    Ok(Claims {
        sub: row.user_id.to_string(),
        org: row.org_id,
        role: row.role,
        iss: API_KEY_ISSUER.to_string(),
        aud: String::new(),
        iat: now.timestamp(),
        exp: row
            .expires_at
            .map(|e| e.timestamp())
            .unwrap_or(i64::MAX / 2),
        api_key_id: Some(row.id),
    })
}

/// Records that the key was used, at most once a minute, off the request path.
fn touch_last_used(db: PgPool, id: i64) {
    tokio::spawn(async move {
        let r = sqlx::query(
            "UPDATE api_keys SET last_used_at = now()
              WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '60 seconds')",
        )
        .bind(id)
        .execute(&db)
        .await;
        if let Err(e) = r {
            tracing::warn!(error = %e, key = id, "could not record API key use");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keys_are_well_formed_and_hash_matches() {
        let k = generate();
        assert!(k.clear.starts_with("mpk_"));
        assert_eq!(prefix_of(&k.clear), Some(k.prefix.as_str()));
        assert_eq!(k.prefix.len(), 4 + PREFIX_LEN);
        assert_eq!(k.clear.len(), 4 + PREFIX_LEN + 1 + SECRET_LEN);
        assert_eq!(hash_key(&k.clear), k.hash);
        assert_ne!(generate().clear, k.clear);
    }

    #[test]
    fn malformed_keys_have_no_prefix() {
        assert_eq!(prefix_of("mpk_short"), None);
        assert_eq!(prefix_of("eyJhbGciOi.jwt.token"), None);
        assert_eq!(
            prefix_of(&format!("mpk_{}_{}", "a".repeat(10), "b".repeat(39))),
            None
        );
        assert_eq!(
            prefix_of(&format!("mpk_{}_{}", "a".repeat(10), "b!".repeat(20))),
            None
        );
        assert!(looks_like_key("mpk_x"));
        assert!(!looks_like_key("eyJ"));
    }

    #[test]
    fn scopes_follow_the_route() {
        assert_eq!(
            required_scope("GET", "/rule-templates"),
            Some("templates:read")
        );
        assert_eq!(
            required_scope("POST", "/rule-templates/4/publish"),
            Some("templates:write")
        );
        assert_eq!(required_scope("POST", "/dry-run"), Some("dry_run"));
        assert_eq!(required_scope("POST", "/files"), Some("files:write"));
        assert_eq!(required_scope("GET", "/jobs/7/progress"), Some("jobs:read"));
        assert_eq!(required_scope("POST", "/jobs/7/pause"), Some("jobs:write"));
        assert_eq!(
            required_scope("GET", "/destinations/capacity"),
            Some("jobs:read")
        );
        assert_eq!(
            required_scope("POST", "/schedules/3/trigger"),
            Some("schedules:trigger")
        );
        assert_eq!(
            required_scope("DELETE", "/schedules/3"),
            Some("schedules:write")
        );
        assert_eq!(
            required_scope("GET", "/exceptions"),
            Some("exceptions:read")
        );
        assert_eq!(required_scope("GET", "/batches"), Some("batches:read"));
        assert_eq!(
            required_scope("POST", "/plan-runs/4/cancel"),
            Some("batches:write")
        );
        assert_eq!(
            required_scope("GET", "/jobs/4/reconciliation"),
            Some("jobs:read")
        );
        assert_eq!(
            required_scope("GET", "/notification-events"),
            Some("reports:read")
        );
        assert_eq!(required_scope("POST", "/notifications/x"), Some("*"));
        assert_eq!(
            required_scope("POST", "/mapping-suggestions"),
            Some("mapping_suggestions")
        );
        assert_eq!(required_scope("GET", "/auth/me"), None);
        assert_eq!(required_scope("GET", "/healthz"), None);
        assert_eq!(required_scope("POST", "/service-accounts"), Some("*"));
        assert_eq!(required_scope("PUT", "/secrets/x"), Some("*"));
        // Merged after BL-009: read views get a read scope.
        assert_eq!(required_scope("GET", "/dependencies"), Some("batches:read"));
        assert_eq!(
            required_scope("GET", "/dependencies/node"),
            Some("batches:read")
        );
        assert_eq!(required_scope("GET", "/business-keys"), Some("jobs:read"));
        assert_eq!(
            required_scope("GET", "/business-keys/entities"),
            Some("jobs:read")
        );
        // BL-007 priority fields ride on the routes that carry them.
        assert_eq!(required_scope("POST", "/jobs"), Some("jobs:write"));
        assert_eq!(required_scope("POST", "/jobs/3/rerun"), Some("jobs:write"));
        assert_eq!(
            required_scope("PUT", "/schedules/3"),
            Some("schedules:write")
        );
    }

    #[test]
    fn key_and_credential_management_is_person_only() {
        for (m, p) in [
            ("GET", "/crypto-keys"),
            ("POST", "/crypto-keys"),
            ("GET", "/crypto-keys/pii"),
            ("POST", "/crypto-keys/pii/rotate"),
            ("DELETE", "/crypto-keys/pii"),
            ("GET", "/secrets"),
            ("PUT", "/secrets/crm.key"),
            ("DELETE", "/secrets/crm.key/"),
            ("POST", "/dependencies/completions/4/reopen"),
            ("POST", "/dependencies/claims/4/acknowledge"),
        ] {
            assert!(person_only(m, p), "{m} {p}");
        }
        for (m, p) in [
            ("GET", "/dependencies"),
            ("GET", "/dependencies/node"),
            ("GET", "/business-keys"),
            ("POST", "/jobs"),
            ("GET", "/service-accounts/scopes"),
        ] {
            assert!(!person_only(m, p), "{m} {p}");
        }
    }

    #[test]
    fn scope_matching() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(scope_allows(&s(&["*"]), "jobs:write"));
        assert!(scope_allows(&s(&["jobs:write"]), "jobs:read"));
        assert!(!scope_allows(&s(&["jobs:read"]), "jobs:write"));
        assert!(scope_allows(&s(&["schedules:trigger"]), "schedules:read"));
        assert!(!scope_allows(&s(&["schedules:trigger"]), "schedules:write"));
        assert!(!scope_allows(&s(&["templates:read"]), "*"));
        assert!(!scope_allows(&s(&["templates:read"]), "dry_run"));
    }

    #[test]
    fn normalize_rejects_unknown_and_empty() {
        assert!(normalize_scopes(&[]).is_err());
        assert!(normalize_scopes(&["nope".into()]).is_err());
        let v = normalize_scopes(&["jobs:read".into(), " jobs:read ".into(), "*".into()]).unwrap();
        assert_eq!(v, vec!["jobs:read", "*"]);
    }
}
