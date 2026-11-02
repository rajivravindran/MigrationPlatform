//! Master-key rotation: re-wraps every value stored under the platform
//! master key with the current key (`migration-admin rotate-secrets`).
//!
//! Wrapped material lives in three places:
//! - `secrets.ciphertext/nonce`: destination credentials, connector
//!   credentials, the LLM API key, notification webhook URLs and anything
//!   set with `migration-admin upsert-secret`. A revoked destination
//!   credential has its value wiped (empty ciphertext and nonce) and is
//!   counted as `cleared`;
//! - `crypto_key_versions.ciphertext/nonce`: the data keys (DEKs) of `$crypto`
//!   steps (migration 0033);
//! - `crypto_keys.lookup_ciphertext/lookup_nonce`: the token-vault lookup
//!   (HMAC) keys.
//!
//! `crypto_tokens.ciphertext` is encrypted with a DEK, not the master key,
//! and is not touched.
//!
//! The pass walks each table in primary-key order, `batch_size` rows at a
//! time. Each batch is one transaction: it locks its rows
//! (`FOR NO KEY UPDATE`, so concurrent token inserts that reference a key
//! version are not blocked), re-encrypts the rows that only open with the
//! previous key, and records one `master_key rewrap` activity entry per
//! organization it changed. A row that already opens with the current key is
//! skipped, so the pass is idempotent and an interrupted run is resumed by
//! running it again. A dry run reads without locking and changes nothing.

use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;

use crate::error::ApiResult;
use crate::security::audit::{record, AuditEntry};
use crate::security::secrets::{KeyUsed, MasterKey};

/// Default rows per batch.
pub const DEFAULT_BATCH_SIZE: i64 = 200;

#[derive(Debug, Clone)]
pub struct RotationOptions {
    pub dry_run: bool,
    pub batch_size: i64,
    /// Who ran it (recorded in the activity entry).
    pub operator: String,
}

/// One kind of wrapped material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Material {
    Secrets,
    DataKeys,
    LookupKeys,
}

impl Material {
    pub const ALL: [Material; 3] = [Material::Secrets, Material::DataKeys, Material::LookupKeys];

    pub fn name(self) -> &'static str {
        match self {
            Material::Secrets => "secrets",
            Material::DataKeys => "data_keys",
            Material::LookupKeys => "lookup_keys",
        }
    }

    /// The next batch after `(k1, k2)` in key order, as
    /// `(k1, k2, org, ciphertext, nonce)`; locked unless `lock` is false.
    async fn next_batch(
        self,
        conn: &mut sqlx::PgConnection,
        after: (i64, i32),
        limit: i64,
        lock: bool,
    ) -> sqlx::Result<Vec<WrappedRow>> {
        let lock = if lock { " FOR NO KEY UPDATE" } else { "" };
        let sql = match self {
            Material::Secrets => format!(
                "SELECT id, 0::int4, org_id, ciphertext, nonce FROM secrets
                  WHERE id > $1 ORDER BY id LIMIT $2{lock}"
            ),
            Material::LookupKeys => format!(
                "SELECT id, 0::int4, org_id, lookup_ciphertext, lookup_nonce FROM crypto_keys
                  WHERE id > $1 ORDER BY id LIMIT $2{lock}"
            ),
            Material::DataKeys => format!(
                "SELECT v.key_id, v.version, k.org_id, v.ciphertext, v.nonce
                   FROM crypto_key_versions v JOIN crypto_keys k ON k.id = v.key_id
                  WHERE (v.key_id, v.version) > ($1, $3)
                  ORDER BY v.key_id, v.version LIMIT $2{}",
                if lock.is_empty() {
                    ""
                } else {
                    " FOR NO KEY UPDATE OF v"
                }
            ),
        };
        let q = sqlx::query_as(&sql).bind(after.0).bind(limit);
        let q = match self {
            Material::DataKeys => q.bind(after.1),
            _ => q,
        };
        q.fetch_all(conn).await
    }

    /// Stores a re-wrapped value for the row `(k1, k2)`.
    async fn store(
        self,
        conn: &mut sqlx::PgConnection,
        (k1, k2): (i64, i32),
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> sqlx::Result<()> {
        let q = match self {
            Material::Secrets => {
                sqlx::query("UPDATE secrets SET ciphertext = $2, nonce = $3 WHERE id = $1")
            }
            Material::LookupKeys => sqlx::query(
                "UPDATE crypto_keys SET lookup_ciphertext = $2, lookup_nonce = $3 WHERE id = $1",
            ),
            Material::DataKeys => sqlx::query(
                "UPDATE crypto_key_versions SET ciphertext = $2, nonce = $3
                  WHERE key_id = $1 AND version = $4",
            ),
        };
        let q = q.bind(k1).bind(ciphertext).bind(nonce);
        let q = match self {
            Material::DataKeys => q.bind(k2),
            _ => q,
        };
        q.execute(conn).await.map(|_| ())
    }

    fn row_label(self, k1: i64, k2: i32) -> String {
        match self {
            Material::Secrets => format!("secret {k1}"),
            Material::LookupKeys => format!("data key {k1} (lookup key)"),
            Material::DataKeys => format!("data key {k1} version {k2}"),
        }
    }
}

/// Counts for one kind of material.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct MaterialReport {
    /// Rows looked at.
    pub scanned: u64,
    /// Rows already under the current key (left alone).
    pub current: u64,
    /// Rows under the previous key: re-wrapped, or (dry run) to re-wrap.
    pub rewrapped: u64,
    /// Rows whose value was wiped (revoked credentials): nothing to re-wrap.
    pub cleared: u64,
    /// Rows that open with neither key, by label. They are left alone.
    pub unreadable: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RotationReport {
    pub dry_run: bool,
    /// False: only `MASTER_KEY` was given, so the pass only checks that
    /// everything opens with it.
    pub previous_key_configured: bool,
    pub secrets: MaterialReport,
    pub data_keys: MaterialReport,
    pub lookup_keys: MaterialReport,
    /// Activity entries written (one per organization and batch changed).
    pub activity_entries: u64,
}

impl RotationReport {
    fn part(&mut self, m: Material) -> &mut MaterialReport {
        match m {
            Material::Secrets => &mut self.secrets,
            Material::DataKeys => &mut self.data_keys,
            Material::LookupKeys => &mut self.lookup_keys,
        }
    }

    fn parts(&self) -> [&MaterialReport; 3] {
        [&self.secrets, &self.data_keys, &self.lookup_keys]
    }

    /// Rows that open with neither key.
    pub fn unreadable(&self) -> u64 {
        self.parts().iter().map(|p| p.unreadable.len() as u64).sum()
    }

    /// Rows re-wrapped (or, in a dry run, still under the previous key).
    pub fn rewrapped(&self) -> u64 {
        self.parts().iter().map(|p| p.rewrapped).sum()
    }

    /// True when every stored value now opens with the current key alone,
    /// so `MASTER_KEY_PREV` can be removed.
    pub fn complete(&self) -> bool {
        self.unreadable() == 0 && (!self.dry_run || self.rewrapped() == 0)
    }
}

type WrappedRow = (i64, i32, i64, Vec<u8>, Vec<u8>);

/// Re-wraps (or, with `dry_run`, counts) every value under the previous
/// master key so it opens with the current one. See the module docs.
pub async fn rewrap_all(
    db: &PgPool,
    key: &MasterKey,
    opts: &RotationOptions,
) -> ApiResult<RotationReport> {
    let batch_size = opts.batch_size.clamp(1, 10_000);
    let run = uuid::Uuid::new_v4().to_string();
    let mut report = RotationReport {
        dry_run: opts.dry_run,
        previous_key_configured: key.has_previous(),
        secrets: MaterialReport::default(),
        data_keys: MaterialReport::default(),
        lookup_keys: MaterialReport::default(),
        activity_entries: 0,
    };
    for material in Material::ALL {
        let mut after: (i64, i32) = (0, 0);
        loop {
            let mut tx = db.begin().await?;
            let rows = material
                .next_batch(&mut tx, after, batch_size, !opts.dry_run)
                .await?;
            let Some(last) = rows.last() else {
                tx.rollback().await?;
                break;
            };
            after = (last.0, last.1);
            let fetched = rows.len() as i64;
            // Organization -> rows re-wrapped in this batch.
            let mut changed: std::collections::BTreeMap<i64, u64> = Default::default();
            for (k1, k2, org, ct, nonce) in rows {
                let part = report.part(material);
                part.scanned += 1;
                if ct.is_empty() && nonce.is_empty() {
                    part.cleared += 1;
                    continue;
                }
                match key.open(&ct, &nonce) {
                    Ok((_, KeyUsed::Current)) => part.current += 1,
                    Ok((plain, KeyUsed::Previous)) => {
                        part.rewrapped += 1;
                        if opts.dry_run {
                            continue;
                        }
                        let (new_ct, new_nonce) = key.encrypt(&plain)?;
                        material
                            .store(&mut tx, (k1, k2), &new_ct, &new_nonce)
                            .await?;
                        *changed.entry(org).or_default() += 1;
                    }
                    Err(_) => part.unreadable.push(material.row_label(k1, k2)),
                }
            }
            for (org, n) in &changed {
                let after_json = json!({
                    "material": material.name(),
                    "rewrapped": n,
                    "run": run,
                });
                record(
                    &mut *tx,
                    AuditEntry {
                        org_id: *org,
                        actor: "cli",
                        entity: "master_key",
                        entity_id: None,
                        action: "rewrap",
                        after: Some(&after_json),
                        actor_name: Some(format!("migration-admin ({})", opts.operator)),
                        ..Default::default()
                    },
                )
                .await?;
                report.activity_entries += 1;
            }
            tx.commit().await?;
            if fetched < batch_size {
                break;
            }
        }
    }
    Ok(report)
}
