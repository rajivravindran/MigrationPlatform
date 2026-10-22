//! Background loop run by every API replica: progress sampling (one replica
//! at a time, by advisory lock), stall/SLA monitoring, fan-out and delivery
//! (SKIP LOCKED claims). Each step logs and continues on error so one failing
//! step cannot stop the others.

use std::time::{Duration, Instant};

use chrono::Utc;
use sqlx::PgPool;

use super::dispatcher::Dispatcher;
use super::{monitor, NotifyConfig};
use crate::progress;
use crate::security::MasterKey;

pub fn spawn(db: PgPool, master_key: MasterKey, cfg: NotifyConfig) {
    if !cfg.worker_enabled {
        tracing::info!("notification worker disabled (NOTIFY_WORKER_ENABLED=false)");
        return;
    }
    if cfg.smtp.is_none() {
        tracing::info!("SMTP_HOST/SMTP_FROM not set: email notification channels are unavailable");
    }
    tokio::spawn(async move { run(db, master_key, cfg).await });
}

async fn run(db: PgPool, master_key: MasterKey, cfg: NotifyConfig) {
    let sample_every = Duration::from_secs(cfg.sample_secs);
    let mut ticker = tokio::time::interval(Duration::from_secs(cfg.tick_secs));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let dispatcher = Dispatcher::new(db.clone(), master_key, cfg.clone());
    let mut last_sample: Option<Instant> = None;
    loop {
        ticker.tick().await;
        if last_sample.map_or(true, |t| t.elapsed() >= sample_every) {
            last_sample = Some(Instant::now());
            let now = Utc::now();
            if let Err(e) = progress::sample_tick(&db, now).await {
                tracing::warn!(error = %e, "progress sampling failed");
            }
            if let Err(e) = monitor::monitor_tick(&db, now, cfg.sample_secs).await {
                tracing::warn!(error = %e, "stall/SLA monitoring failed");
            }
        }
        if let Err(e) = dispatcher.fanout().await {
            tracing::warn!(error = %e, "notification fan-out failed");
        }
        match dispatcher.deliver_due(None).await {
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "notification delivery pass failed"),
        }
        if let Ok(backlog) = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM notification_deliveries WHERE status IN ('pending', 'sending')",
        )
        .fetch_one(&db)
        .await
        {
            metrics::gauge!("migration_notification_backlog").set(backlog as f64);
        }
    }
}
