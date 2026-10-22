//! Product notifications (BL-006 / R14).
//!
//! Events are captured by database triggers into `notification_events` in
//! the same transaction as the job/batch/plan-run state change (a
//! transactional outbox), plus `job.stalled` and `job.sla_at_risk` events
//! recorded by the monitor in this process. The dispatcher fans each event
//! out to the organization's subscribed channels (one delivery per event and
//! channel) and delivers with bounded exponential backoff, recording every
//! attempt. Delivery problems never touch migration state.
//!
//! Messages carry identifiers, counts and a link to the app. They never
//! carry row payloads, destination responses, error text or credentials.

pub mod dispatcher;
pub mod message;
pub mod monitor;
pub mod transport;
pub mod worker;

use std::time::Duration;

/// Event types an organization can subscribe to.
pub const EVENT_TYPES: &[(&str, &str)] = &[
    ("job.failed", "A job failed"),
    (
        "job.unresolved",
        "A job finished with rows whose destination effect is unknown",
    ),
    (
        "job.stalled",
        "A running job made no progress for the stall threshold",
    ),
    (
        "job.sla_at_risk",
        "A job is at risk of missing, or has missed, its template SLA",
    ),
    (
        "batch.failed",
        "An archive package failed, partially failed or was quarantined",
    ),
    ("plan_run.failed", "A plan run failed"),
    (
        "plan_run.blocked",
        "A plan run is blocked by a failed prerequisite",
    ),
];

pub fn is_event_type(s: &str) -> bool {
    EVENT_TYPES.iter().any(|(t, _)| *t == s)
}

/// SMTP settings for email channels. Email is available only when
/// `SMTP_HOST` and `SMTP_FROM` are set on the API.
#[derive(Clone, Debug)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from: String,
    /// `starttls` (default), `tls` (implicit TLS) or `none` (local relays
    /// and tests only).
    pub security: String,
}

#[derive(Clone, Debug)]
pub struct NotifyConfig {
    /// Run the worker (sampler, monitor, dispatcher) in this process.
    pub worker_enabled: bool,
    /// Seconds between dispatcher passes.
    pub tick_secs: u64,
    /// Seconds between progress samples.
    pub sample_secs: u64,
    /// Base URL of the web app, used for links in messages.
    pub app_base_url: String,
    /// Attempts per delivery before it is marked failed.
    pub max_attempts: i32,
    /// First retry delay; doubles per attempt, capped at one hour.
    pub backoff_base_secs: u64,
    /// Lease on a claimed delivery; a worker that dies mid-send releases it
    /// after this long.
    pub lease_secs: u64,
    /// Per-request timeout for webhook/Slack/SMTP sends.
    pub send_timeout: Duration,
    /// Allow webhook targets on private/loopback networks (same switch as
    /// destination calls: `ALLOW_PRIVATE_DESTINATIONS`).
    pub allow_private: bool,
    pub smtp: Option<SmtpConfig>,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            worker_enabled: true,
            tick_secs: 5,
            sample_secs: 15,
            app_base_url: "http://localhost:3000".into(),
            max_attempts: 8,
            backoff_base_secs: 30,
            lease_secs: 60,
            send_timeout: Duration::from_secs(10),
            allow_private: false,
            smtp: None,
        }
    }
}

fn env_parse<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok().and_then(|v| v.trim().parse().ok())
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

impl NotifyConfig {
    pub fn from_env() -> Self {
        let d = Self::default();
        let smtp = match (env_nonempty("SMTP_HOST"), env_nonempty("SMTP_FROM")) {
            (Some(host), Some(from)) => Some(SmtpConfig {
                host,
                port: env_parse("SMTP_PORT").unwrap_or(587),
                username: env_nonempty("SMTP_USERNAME"),
                password: env_nonempty("SMTP_PASSWORD"),
                from,
                security: env_nonempty("SMTP_SECURITY").unwrap_or_else(|| "starttls".into()),
            }),
            _ => None,
        };
        Self {
            worker_enabled: env_nonempty("NOTIFY_WORKER_ENABLED").as_deref() != Some("false"),
            tick_secs: env_parse("NOTIFY_TICK_SECS").unwrap_or(d.tick_secs).max(1),
            sample_secs: env_parse("PROGRESS_SAMPLE_SECS")
                .unwrap_or(d.sample_secs)
                .max(1),
            app_base_url: env_nonempty("APP_BASE_URL")
                .unwrap_or(d.app_base_url)
                .trim_end_matches('/')
                .to_string(),
            max_attempts: env_parse("NOTIFY_MAX_ATTEMPTS")
                .unwrap_or(d.max_attempts)
                .clamp(1, 20),
            backoff_base_secs: env_parse("NOTIFY_BACKOFF_BASE_SECS")
                .unwrap_or(d.backoff_base_secs)
                .max(1),
            lease_secs: d.lease_secs,
            send_timeout: d.send_timeout,
            allow_private: env_nonempty("ALLOW_PRIVATE_DESTINATIONS").as_deref() == Some("true"),
            smtp,
        }
    }

    /// Delay before retry number `attempts` (1-based count of attempts made).
    pub fn backoff(&self, attempts: i32) -> Duration {
        let exp = (attempts.max(1) - 1).min(16) as u32;
        let secs = self.backoff_base_secs.saturating_mul(1u64 << exp).min(3600);
        Duration::from_secs(secs)
    }
}

/// Process-wide configuration read once from the environment.
pub fn config() -> &'static NotifyConfig {
    static CFG: std::sync::OnceLock<NotifyConfig> = std::sync::OnceLock::new();
    CFG.get_or_init(NotifyConfig::from_env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let c = NotifyConfig::default();
        assert_eq!(c.backoff(1), Duration::from_secs(30));
        assert_eq!(c.backoff(2), Duration::from_secs(60));
        assert_eq!(c.backoff(4), Duration::from_secs(240));
        assert_eq!(c.backoff(12), Duration::from_secs(3600));
    }

    #[test]
    fn event_types_match_the_schema() {
        let sql = include_str!("../../migrations/0017_notifications_throughput.sql");
        for (t, _) in EVENT_TYPES {
            assert!(sql.contains(&format!("'{t}'")), "{t} missing from 0017");
        }
        assert!(is_event_type("job.failed"));
        assert!(!is_event_type("test"));
    }
}
