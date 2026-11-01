//! Audit trail writes (DEF-015).
//!
//! Every mutating handler records an entry: who (actor id, plus the name,
//! email and role at the time, filled by the database from `users` when the
//! actor is a user id), what (entity, id, action), the raw before/after
//! JSON, a readable `summary` and `changes` ([`crate::activity::describe`]),
//! and the client IP when the request carried one.
//!
//! `audit_log` is append-only and hash-chained per organization (migration
//! 0029): the database seals each insert into the chain and rejects UPDATE,
//! DELETE and TRUNCATE. [`verify_chain`] re-checks the chain, and
//! [`prune`] is the only way old entries leave the table (an explicit,
//! audited retention job, `migration-admin audit-prune`).

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Request};
use axum::middleware::Next;
use axum::response::Response;
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::activity::{describe, Change};
use crate::error::ApiResult;

/// Hash that precedes the first entry of a chain.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Default retention when `AUDIT_RETENTION_DAYS` is not set: seven years.
pub const DEFAULT_RETENTION_DAYS: i64 = 2555;

/// Retention in days, from `AUDIT_RETENTION_DAYS` (default seven years).
/// Entries are never removed automatically; `migration-admin audit-prune`
/// removes entries older than this, and records that it did.
pub fn retention_days() -> i64 {
    std::env::var("AUDIT_RETENTION_DAYS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|d| *d > 0)
        .unwrap_or(DEFAULT_RETENTION_DAYS)
}

tokio::task_local! {
    /// The client address of the request being handled, set by
    /// [`capture_client_ip`] so every audit write in that request records it.
    static CLIENT_IP: Option<String>;
}

/// Middleware: remember the client IP (first `X-Forwarded-For` hop, else
/// `X-Real-IP`, else the socket peer) for audit entries written while
/// handling this request.
pub async fn capture_client_ip(req: Request, next: Next) -> Response {
    let ip = client_ip(&req);
    CLIENT_IP.scope(ip, next.run(req)).await
}

fn client_ip(req: &Request) -> Option<String> {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(',').next().unwrap_or("").trim().to_string())
            .filter(|v| !v.is_empty() && v.len() <= 64)
    };
    header("x-forwarded-for")
        .or_else(|| header("x-real-ip"))
        .or_else(|| {
            req.extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(addr)| addr.ip().to_string())
        })
}

/// The IP of the request being handled, if any.
pub fn current_ip() -> Option<String> {
    CLIENT_IP.try_with(Clone::clone).ok().flatten()
}

/// One audit entry. `summary`/`changes` default to
/// [`crate::activity::describe`] of the entry; the actor's name, email and
/// role default to the user named by `actor` (the database fills them).
#[derive(Debug, Default)]
pub struct AuditEntry<'a> {
    pub org_id: i64,
    pub actor: &'a str,
    pub entity: &'a str,
    pub entity_id: Option<String>,
    pub action: &'a str,
    pub before: Option<&'a Value>,
    pub after: Option<&'a Value>,
    pub summary: Option<String>,
    pub changes: Option<Vec<Change>>,
    pub actor_name: Option<String>,
    pub actor_email: Option<String>,
    pub actor_role: Option<String>,
    /// Overrides the request's IP (e.g. a CLI that has none).
    pub ip: Option<String>,
}

/// Writes `entry` on any executor, so an action and its entry can commit in
/// one transaction. Returns the entry id.
pub async fn record<'e, E>(executor: E, entry: AuditEntry<'_>) -> ApiResult<i64>
where
    E: sqlx::PgExecutor<'e>,
{
    let (summary, changes) = match (entry.summary, entry.changes) {
        (Some(s), Some(c)) => (s, c),
        (s, c) => {
            let d = describe(
                entry.entity,
                entry.action,
                entry.entity_id.as_deref(),
                entry.before,
                entry.after,
            );
            (s.unwrap_or(d.summary), c.unwrap_or(d.changes))
        }
    };
    let changes = serde_json::to_value(&changes)?;
    let ip = entry.ip.or_else(current_ip);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO audit_log (org_id, actor, entity, entity_id, action, before_json, after_json,
                                summary, changes, actor_name, actor_email, actor_role, ip)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         RETURNING id",
    )
    .bind(entry.org_id)
    .bind(entry.actor)
    .bind(entry.entity)
    .bind(entry.entity_id)
    .bind(entry.action)
    .bind(entry.before)
    .bind(entry.after)
    .bind(summary)
    .bind(changes)
    .bind(entry.actor_name)
    .bind(entry.actor_email)
    .bind(entry.actor_role)
    .bind(ip)
    .fetch_one(executor)
    .await?;
    Ok(id)
}

/// Record an audit log entry. Should be called from every mutating handler,
/// inside the same transaction when possible. Callers never block UI on audit
/// write failures - errors are logged and propagated so ops can investigate.
#[allow(clippy::too_many_arguments)]
pub async fn record_audit(
    db: &PgPool,
    org_id: i64,
    actor: &str,
    entity: &str,
    entity_id: Option<String>,
    action: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> ApiResult<()> {
    record_audit_with(db, org_id, actor, entity, entity_id, action, before, after).await
}

/// [`record_audit`] on any executor, so an action and its audit entry can
/// commit in one transaction.
#[allow(clippy::too_many_arguments)]
pub async fn record_audit_with<'e, E>(
    executor: E,
    org_id: i64,
    actor: &str,
    entity: &str,
    entity_id: Option<String>,
    action: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> ApiResult<()>
where
    E: sqlx::PgExecutor<'e>,
{
    record(
        executor,
        AuditEntry {
            org_id,
            actor,
            entity,
            entity_id,
            action,
            before,
            after,
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// Result of [`verify_chain`].
#[derive(Debug, Clone, Serialize)]
pub struct ChainReport {
    pub ok: bool,
    /// Entries checked.
    pub checked: i64,
    /// First and last sequence numbers present.
    pub first_seq: Option<i64>,
    pub last_seq: Option<i64>,
    /// The chain head as recorded in `audit_chain_heads`; publish or store it
    /// elsewhere to detect a rewrite of the whole chain.
    pub head_hash: Option<String>,
    pub problems: Vec<String>,
}

/// Re-checks one organization's chain: every entry's hash matches its
/// canonical content, links to its predecessor, sequence numbers have no
/// gaps, and the recorded head is the last entry. A chain whose oldest
/// entries were pruned must start at the anchor a prune entry recorded.
pub async fn verify_chain(db: &PgPool, org_id: i64) -> ApiResult<ChainReport> {
    let rows: Vec<(i64, i64, String, String, String)> = sqlx::query_as(
        "SELECT a.id, a.seq, a.prev_hash, a.hash, audit_log_row_hash(a)
           FROM audit_log a WHERE a.org_id = $1 ORDER BY a.seq",
    )
    .bind(org_id)
    .fetch_all(db)
    .await?;
    let head: Option<(i64, String)> =
        sqlx::query_as("SELECT last_seq, last_hash FROM audit_chain_heads WHERE org_id = $1")
            .bind(org_id)
            .fetch_optional(db)
            .await?;
    let anchors: Vec<(Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT (after_json->>'through_seq')::bigint, after_json->>'anchor_hash'
           FROM audit_log WHERE org_id = $1 AND entity = 'audit_log' AND action = 'prune'",
    )
    .bind(org_id)
    .fetch_all(db)
    .await?;

    let mut problems = Vec::new();
    let mut prev: Option<(i64, String)> = None;
    for (id, seq, prev_hash, hash, expected) in &rows {
        if hash != expected {
            problems.push(format!(
                "entry #{id} (seq {seq}) does not match its hash: its content was changed"
            ));
        }
        match &prev {
            None => {
                let anchored = *seq == 1 && prev_hash == GENESIS_HASH
                    || anchors.iter().any(|(through, anchor)| {
                        *through == Some(seq - 1) && anchor.as_deref() == Some(prev_hash.as_str())
                    });
                if !anchored {
                    problems.push(format!(
                        "the chain starts at seq {seq} without a recorded retention prune: earlier entries are missing"
                    ));
                }
            }
            Some((pseq, phash)) => {
                if *seq != pseq + 1 {
                    problems.push(format!(
                        "entries {}..{} are missing (between seq {pseq} and {seq})",
                        pseq + 1,
                        seq - 1
                    ));
                }
                if prev_hash != phash {
                    problems.push(format!(
                        "entry #{id} (seq {seq}) does not link to the entry before it"
                    ));
                }
            }
        }
        prev = Some((*seq, hash.clone()));
    }
    match (&head, &prev) {
        (Some((hseq, hhash)), Some((lseq, lhash))) if hseq != lseq || hhash != lhash => {
            problems.push(format!(
                "the chain head is seq {hseq} but the last entry is seq {lseq}: newer entries are missing or were replaced"
            ));
        }
        (Some((hseq, _)), None) if *hseq > 0 => {
            problems.push(format!(
                "the chain head is seq {hseq} but no entries are present"
            ));
        }
        _ => {}
    }
    Ok(ChainReport {
        ok: problems.is_empty(),
        checked: rows.len() as i64,
        first_seq: rows.first().map(|r| r.1),
        last_seq: rows.last().map(|r| r.1),
        head_hash: head.map(|h| h.1),
        problems,
    })
}

/// Result of [`prune`].
#[derive(Debug, Clone, Serialize)]
pub struct PruneReport {
    pub deleted: i64,
    pub through_seq: Option<i64>,
    pub anchor_hash: Option<String>,
    pub cutoff: chrono::DateTime<chrono::Utc>,
}

/// The retention job: removes one organization's entries older than
/// `retention_days`, as a prefix of its chain, and records an
/// `audit_log prune` entry naming who ran it and the hash the remaining
/// chain is anchored to. Runs in one transaction.
pub async fn prune(
    db: &PgPool,
    org_id: i64,
    retention_days: i64,
    operator: &str,
) -> ApiResult<PruneReport> {
    let cutoff = chrono::Utc::now() - chrono::Duration::days(retention_days.max(1));
    let mut tx = db.begin().await?;
    // Serialize with writers so the prefix is stable.
    sqlx::query("SELECT 1 FROM audit_chain_heads WHERE org_id = $1 FOR UPDATE")
        .bind(org_id)
        .execute(&mut *tx)
        .await?;
    let through: Option<(i64, String)> = sqlx::query_as(
        "SELECT seq, hash FROM audit_log
          WHERE org_id = $1
            AND seq <= (SELECT max(seq) FROM audit_log WHERE org_id = $1 AND ts < $2)
          ORDER BY seq DESC LIMIT 1",
    )
    .bind(org_id)
    .bind(cutoff)
    .fetch_optional(&mut *tx)
    .await?;
    let mut deleted = 0;
    if let Some((through_seq, _)) = &through {
        sqlx::query("SELECT set_config('migration.audit_retention', 'on', true)")
            .execute(&mut *tx)
            .await?;
        deleted = sqlx::query("DELETE FROM audit_log WHERE org_id = $1 AND seq <= $2")
            .bind(org_id)
            .bind(through_seq)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i64;
        sqlx::query("SELECT set_config('migration.audit_retention', 'off', true)")
            .execute(&mut *tx)
            .await?;
    }
    let report = PruneReport {
        deleted,
        through_seq: through.as_ref().map(|t| t.0),
        anchor_hash: through.map(|t| t.1),
        cutoff,
    };
    let after = json!({
        "deleted": report.deleted,
        "through_seq": report.through_seq,
        "anchor_hash": report.anchor_hash,
        "cutoff": report.cutoff,
        "retention_days": retention_days,
    });
    record(
        &mut *tx,
        AuditEntry {
            org_id,
            actor: "cli",
            entity: "audit_log",
            entity_id: None,
            action: "prune",
            after: Some(&after),
            actor_name: Some(format!("migration-admin ({operator})")),
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(report)
}
