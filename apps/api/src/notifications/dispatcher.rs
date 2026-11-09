//! Fan-out and delivery.
//!
//! `fanout` turns new events into one delivery per subscribed channel.
//! `deliver_due` claims due deliveries (SKIP LOCKED, so several API replicas
//! can run it), sends them, records the attempt and either completes the
//! delivery, schedules a retry with backoff, or marks it failed. A claim
//! carries a lease; a replica that dies mid-send releases the delivery when
//! the lease expires and the retry keeps the same event identity.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::message::{render, EventView};
use super::transport::{send_email, send_slack, send_webhook, SendError};
use super::NotifyConfig;
use crate::security::MasterKey;

/// Events fanned out per pass.
const FANOUT_BATCH: i64 = 200;
/// Deliveries claimed per pass.
const DELIVERY_BATCH: i64 = 20;
/// Stored error text is capped.
const MAX_ERROR: usize = 500;

pub struct Dispatcher {
    pub db: PgPool,
    pub master_key: MasterKey,
    pub cfg: NotifyConfig,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FanoutStats {
    pub events: usize,
    pub deliveries: u64,
}

/// What a delivery pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeliveryStats {
    pub delivered: usize,
    pub retrying: usize,
    pub failed: usize,
}

#[derive(sqlx::FromRow)]
struct Claimed {
    id: i64,
    attempts: i32,
    event_id: Uuid,
    event_type: String,
    subject_kind: String,
    subject_id: i64,
    org_id: i64,
    occurred_at: DateTime<Utc>,
    facts: Value,
    channel_kind: String,
    channel_enabled: bool,
    config_json: Value,
    secret_id: Option<i64>,
}

/// Result of one send, as recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptResult {
    pub outcome: &'static str,
    pub http_status: Option<i32>,
    pub error: Option<String>,
}

fn clip_error(s: &str) -> String {
    s.chars().take(MAX_ERROR).collect()
}

impl Dispatcher {
    pub fn new(db: PgPool, master_key: MasterKey, cfg: NotifyConfig) -> Self {
        Self {
            db,
            master_key,
            cfg,
        }
    }

    /// Route new events to subscribed, enabled channels.
    pub async fn fanout(&self) -> sqlx::Result<FanoutStats> {
        let mut tx = self.db.begin().await?;
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM notification_events WHERE fanned_out_at IS NULL
             ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(FANOUT_BATCH)
        .fetch_all(&mut *tx)
        .await?;
        if ids.is_empty() {
            tx.rollback().await?;
            return Ok(FanoutStats::default());
        }
        let inserted = sqlx::query(
            "INSERT INTO notification_deliveries (event_id, channel_id, org_id)
             SELECT e.id, c.id, c.org_id
             FROM notification_events e
             JOIN notification_subscriptions s ON s.org_id = e.org_id AND s.event_type = e.event_type
             JOIN notification_channels c ON c.id = s.channel_id AND c.org_id = e.org_id
             WHERE e.id = ANY($1) AND c.enabled
             ON CONFLICT (event_id, channel_id) DO NOTHING",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        sqlx::query("UPDATE notification_events SET fanned_out_at = now() WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(FanoutStats {
            events: ids.len(),
            deliveries: inserted,
        })
    }

    /// Claim and send due deliveries. `only` restricts the pass to one
    /// delivery (test sends).
    pub async fn deliver_due(&self, only: Option<i64>) -> sqlx::Result<DeliveryStats> {
        let claimed: Vec<Claimed> = sqlx::query_as(
            "WITH due AS (
                 SELECT id FROM notification_deliveries
                 WHERE (($1::bigint IS NULL AND (
                           (status = 'pending' AND next_attempt_at <= now())
                        OR (status = 'sending' AND lease_until < now())))
                     OR ($1::bigint IS NOT NULL AND id = $1 AND status IN ('pending', 'sending')))
                 ORDER BY next_attempt_at
                 LIMIT $2
                 FOR UPDATE SKIP LOCKED
             ), claimed AS (
                 UPDATE notification_deliveries d
                 SET status = 'sending', attempts = d.attempts + 1,
                     lease_until = now() + make_interval(secs => $3), updated_at = now()
                 FROM due WHERE d.id = due.id
                 RETURNING d.id, d.attempts, d.event_id, d.channel_id
             )
             SELECT cl.id, cl.attempts, e.event_id, e.event_type, e.subject_kind, e.subject_id,
                    e.org_id, e.occurred_at, e.facts,
                    c.kind AS channel_kind, c.enabled AS channel_enabled, c.config_json, c.secret_id
             FROM claimed cl
             JOIN notification_events e ON e.id = cl.event_id
             JOIN notification_channels c ON c.id = cl.channel_id",
        )
        .bind(only)
        .bind(DELIVERY_BATCH)
        .bind(self.cfg.lease_secs as f64)
        .fetch_all(&self.db)
        .await?;

        let results = futures::future::join_all(claimed.into_iter().map(|c| async move {
            let started = Utc::now();
            let result = self.send_one(&c).await;
            (c, started, result)
        }))
        .await;

        let mut stats = DeliveryStats::default();
        for (c, started, result) in results {
            let recorded = self.record(&c, started, &result).await?;
            match recorded {
                "delivered" => stats.delivered += 1,
                "retry" => stats.retrying += 1,
                _ => stats.failed += 1,
            }
            metrics::counter!(
                "migration_notification_deliveries_total",
                "kind" => c.channel_kind.clone(),
                "outcome" => recorded,
            )
            .increment(1);
        }
        Ok(stats)
    }

    async fn secret(
        &self,
        org_id: i64,
        secret_id: Option<i64>,
    ) -> Result<Option<Vec<u8>>, SendError> {
        let Some(id) = secret_id else { return Ok(None) };
        let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT ciphertext, nonce FROM secrets
             WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(|e| SendError::Retryable {
            status: None,
            message: format!("load channel secret: {e}"),
        })?;
        let Some((ct, nonce)) = row else {
            return Err(SendError::Permanent {
                status: None,
                message: "the channel's secret is missing or revoked".into(),
            });
        };
        self.master_key
            .decrypt(&ct, &nonce)
            .map(Some)
            .map_err(|_| SendError::Permanent {
                status: None,
                message: "the channel's secret cannot be decrypted".into(),
            })
    }

    async fn send_one(&self, c: &Claimed) -> Result<u16, SendError> {
        if !c.channel_enabled {
            return Err(SendError::Permanent {
                status: None,
                message: "the channel was disabled before delivery".into(),
            });
        }
        let ev = EventView {
            event_id: c.event_id,
            event_type: c.event_type.clone(),
            subject_kind: c.subject_kind.clone(),
            subject_id: c.subject_id,
            org_id: c.org_id,
            occurred_at: c.occurred_at,
            facts: c.facts.clone(),
        };
        let msg = render(&ev, &self.cfg.app_base_url);
        let event_id = c.event_id.to_string();
        let timeout = self.cfg.send_timeout;
        match c.channel_kind.as_str() {
            "webhook" => {
                let url = c
                    .config_json
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let secret = self.secret(c.org_id, c.secret_id).await?;
                send_webhook(
                    url,
                    secret.as_deref(),
                    &msg,
                    &event_id,
                    &c.event_type,
                    c.attempts,
                    timeout,
                    self.cfg.allow_private,
                )
                .await
            }
            "slack" => {
                let secret = self.secret(c.org_id, c.secret_id).await?.ok_or_else(|| {
                    SendError::Permanent {
                        status: None,
                        message: "the Slack webhook URL is not set".into(),
                    }
                })?;
                let url = String::from_utf8(secret).map_err(|_| SendError::Permanent {
                    status: None,
                    message: "the Slack webhook URL is not valid text".into(),
                })?;
                send_slack(url.trim(), &msg, timeout, self.cfg.allow_private).await
            }
            "email" => {
                let Some(smtp) = &self.cfg.smtp else {
                    return Err(SendError::Permanent {
                        status: None,
                        message:
                            "email is not configured on this installation (SMTP_HOST/SMTP_FROM)"
                                .into(),
                    });
                };
                let recipients: Vec<String> = c
                    .config_json
                    .get("recipients")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                send_email(smtp, &recipients, &msg, &event_id, timeout).await
            }
            other => Err(SendError::Permanent {
                status: None,
                message: format!("unknown channel kind {other}"),
            }),
        }
    }

    /// Record the attempt and move the delivery on. Fenced by the attempt
    /// number so a send that outlived its lease cannot overwrite a newer
    /// attempt's result. Returns the recorded outcome.
    async fn record(
        &self,
        c: &Claimed,
        started: DateTime<Utc>,
        result: &Result<u16, SendError>,
    ) -> sqlx::Result<&'static str> {
        let (outcome, http_status, error) = match result {
            Ok(status) => ("delivered", Some(*status as i32), None),
            Err(SendError::Retryable { .. }) if c.attempts < self.cfg.max_attempts => (
                "retry",
                result
                    .as_ref()
                    .err()
                    .and_then(SendError::status)
                    .map(i32::from),
                result.as_ref().err().map(|e| clip_error(e.message())),
            ),
            Err(e) => {
                let mut msg = clip_error(e.message());
                if matches!(e, SendError::Retryable { .. }) {
                    msg = format!("{msg} (gave up after {} attempts)", c.attempts);
                }
                ("failed", e.status().map(i32::from), Some(msg))
            }
        };
        let retry_at = Utc::now()
            + chrono::Duration::from_std(self.cfg.backoff(c.attempts))
                .unwrap_or_else(|_| chrono::Duration::seconds(60));
        let mut tx = self.db.begin().await?;
        sqlx::query(
            "INSERT INTO notification_delivery_attempts
                 (delivery_id, attempt_no, started_at, finished_at, outcome, http_status, error)
             VALUES ($1, $2, $3, now(), $4, $5, $6)
             ON CONFLICT (delivery_id, attempt_no) DO NOTHING",
        )
        .bind(c.id)
        .bind(c.attempts)
        .bind(started)
        .bind(outcome)
        .bind(http_status)
        .bind(&error)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE notification_deliveries SET
                 status = CASE $3 WHEN 'delivered' THEN 'delivered' WHEN 'retry' THEN 'pending' ELSE 'failed' END,
                 next_attempt_at = CASE WHEN $3 = 'retry' THEN $4 ELSE next_attempt_at END,
                 delivered_at = CASE WHEN $3 = 'delivered' THEN now() ELSE delivered_at END,
                 lease_until = NULL,
                 last_error = $5,
                 last_http_status = $6,
                 updated_at = now()
             WHERE id = $1 AND attempts = $2 AND status = 'sending'",
        )
        .bind(c.id)
        .bind(c.attempts)
        .bind(outcome)
        .bind(retry_at)
        .bind(&error)
        .bind(http_status)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if outcome != "delivered" {
            tracing::warn!(
                delivery = c.id,
                event = %c.event_id,
                event_type = %c.event_type,
                channel_kind = %c.channel_kind,
                attempt = c.attempts,
                outcome,
                error = error.as_deref().unwrap_or(""),
                "notification delivery did not succeed"
            );
        }
        Ok(outcome)
    }
}
