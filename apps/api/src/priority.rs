//! Intake priority bands (BL-007).
//!
//! A job or package carries a band, `P0` (starts first), `P1` (the default)
//! or `P2` (starts last), stored as 0, 1 or 2 with where it came from
//! (`priority_source`) and why (`priority_reason`). The band is decided once
//! at admission and a database trigger refuses any later change
//! (migration `0034_intake_priority`).
//!
//! Watched files get their band in the orchestrator (schedule setting,
//! connector setting, connector filename rules, object metadata or tags,
//! default; see `internal/priority`). The API decides the band of jobs it
//! starts itself: the request's `priority`, a re-run's own choice, or the
//! default.
//!
//! When the orchestrator caps running jobs (`ADMISSION_MAX_RUNNING`), jobs
//! that cannot start yet wait in the queue (`jobs.queue_state = 'queued'`),
//! highest band first and first come first served within a band, with a
//! fair-share exception so lower bands are never starved.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serializer};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::error::{ApiError, ApiResult};

/// The band of work nothing else decides.
pub const DEFAULT_BAND: i16 = 1;

pub const SOURCE_REQUEST: &str = "request";
pub const SOURCE_RERUN: &str = "rerun";
pub const SOURCE_DEFAULT: &str = "default";

/// `P0`, `P1` or `P2`.
pub fn label(band: i16) -> String {
    format!("P{band}")
}

/// Reads a band from `"P0"`/`"p1"`/`"2"` or a number 0–2.
pub fn parse_band(v: &Value) -> Result<i16, String> {
    let bad = || format!("priority {v} is not P0, P1 or P2");
    match v {
        Value::Number(n) => match n.as_i64() {
            Some(b @ 0..=2) => Ok(b as i16),
            _ => Err(bad()),
        },
        Value::String(s) => {
            let t = s.trim();
            let t = t
                .strip_prefix('P')
                .or_else(|| t.strip_prefix('p'))
                .unwrap_or(t);
            match t.parse::<i16>() {
                Ok(b @ 0..=2) => Ok(b),
                _ => Err(bad()),
            }
        }
        _ => Err(bad()),
    }
}

/// [`parse_band`] for a request field, as a `400` on a bad value.
pub fn parse_request_band(v: &Value, field: &str) -> ApiResult<i16> {
    parse_band(v).map_err(|e| ApiError::BadRequest(format!("{field}: {e}")))
}

/// Serializes a stored band as its label (`null` stays `null`).
pub fn ser_band<S: Serializer>(band: &i16, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&label(*band))
}

pub fn ser_opt_band<S: Serializer>(band: &Option<i16>, s: S) -> Result<S::Ok, S::Error> {
    match band {
        Some(b) => s.serialize_str(&label(*b)),
        None => s.serialize_none(),
    }
}

/// Deserializes a present field (even `null`) as `Some`, so a missing field
/// (`None`, via `#[serde(default)]`) can be told apart from an explicit
/// `null` that clears a setting.
pub fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// A band chosen for a job the API starts: the request's value, else the
/// fallback (a re-run's original band), else the default.
pub struct Decision {
    pub band: i16,
    pub source: &'static str,
    pub reason: String,
}

pub fn decide_for_request(
    requested: Option<&Value>,
    rerun_of: Option<(i64, i16)>,
) -> ApiResult<Decision> {
    if let Some(v) = requested.filter(|v| !v.is_null()) {
        let band = parse_request_band(v, "priority")?;
        return Ok(Decision {
            band,
            source: SOURCE_REQUEST,
            reason: format!("{} chosen when the job was submitted", label(band)),
        });
    }
    if let Some((job, band)) = rerun_of {
        return Ok(Decision {
            band,
            source: SOURCE_RERUN,
            reason: format!(
                "{} kept from job #{job}, which this run repeats",
                label(band)
            ),
        });
    }
    Ok(Decision {
        band: DEFAULT_BAND,
        source: SOURCE_DEFAULT,
        reason: "default band; no priority was given".into(),
    })
}

/// Checks a watched connector's priority settings: `priority` (a band for
/// everything it picks up) and `priority_rules`
/// (`[{"pattern": "*.vip.csv", "priority": "P0"}, …]`, first match wins,
/// matched against the file name and then the full key with Go
/// `path.Match` globs).
pub fn validate_connector_config(kind: &str, cfg: &Value) -> ApiResult<()> {
    let has = |k: &str| cfg.get(k).is_some_and(|v| !v.is_null());
    if !has("priority") && !has("priority_rules") {
        return Ok(());
    }
    if !matches!(kind, "watched_prefix" | "watched_sftp") {
        return Err(ApiError::BadRequest(format!(
            "priority and priority_rules apply to watched_prefix and watched_sftp connectors, not {kind}"
        )));
    }
    if let Some(v) = cfg.get("priority").filter(|v| !v.is_null()) {
        parse_request_band(v, "config_json.priority")?;
    }
    if let Some(rules) = cfg.get("priority_rules").filter(|v| !v.is_null()) {
        let list = rules.as_array().ok_or_else(|| {
            ApiError::BadRequest(
                "config_json.priority_rules must be a list of {pattern, priority}".into(),
            )
        })?;
        if list.len() > 100 {
            return Err(ApiError::BadRequest(
                "config_json.priority_rules: at most 100 rules".into(),
            ));
        }
        for (i, r) in list.iter().enumerate() {
            let field = format!("config_json.priority_rules[{i}]");
            let pattern = r
                .get("pattern")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if pattern.is_empty() || pattern.len() > 256 {
                return Err(ApiError::BadRequest(format!(
                    "{field}.pattern is required (at most 256 characters)"
                )));
            }
            if !glob_ok(pattern) {
                return Err(ApiError::BadRequest(format!(
                    "{field}.pattern {pattern:?} is not a valid glob (unclosed [ or trailing \\)"
                )));
            }
            let band = r.get("priority").unwrap_or(&Value::Null);
            parse_request_band(band, &format!("{field}.priority"))?;
        }
    }
    Ok(())
}

/// The syntax errors Go's `path.Match` reports: an unclosed character
/// class or a trailing escape.
fn glob_ok(p: &str) -> bool {
    let mut chars = p.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if chars.next().is_none() {
                    return false;
                }
            }
            '[' => {
                let mut closed = false;
                let mut first = true;
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            if chars.next().is_none() {
                                return false;
                            }
                        }
                        ']' if !first => {
                            closed = true;
                            break;
                        }
                        _ => {}
                    }
                    first = false;
                }
                if !closed {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// The deployment-wide queue: every job waiting for a slot, in queue order
/// (band, then arrival), with its 1-based position. Positions count every
/// organization's queued work, because the running-job cap is shared by
/// the installation; nothing else about other organizations' jobs is
/// exposed.
pub struct Queue {
    pub positions: HashMap<i64, i64>,
    pub total: i64,
    pub max_running: i32,
    pub fair_share_every: i32,
    pub settings_at: Option<DateTime<Utc>>,
}

pub async fn load_queue(db: &PgPool) -> sqlx::Result<Queue> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM jobs
          WHERE queue_state = 'queued'
            AND status NOT IN ('succeeded'::job_status, 'failed'::job_status, 'cancelled'::job_status)
          ORDER BY priority, queued_at, id",
    )
    .fetch_all(db)
    .await?;
    let settings: Option<(i32, i32, DateTime<Utc>)> = sqlx::query_as(
        "SELECT max_running, fair_share_every, updated_at FROM admission_state WHERE id = 1",
    )
    .fetch_optional(db)
    .await?;
    let (max_running, fair_share_every, settings_at) = match settings {
        Some((m, f, at)) => (m, f, Some(at)),
        None => (0, 0, None),
    };
    Ok(Queue {
        total: ids.len() as i64,
        positions: ids
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id, i as i64 + 1))
            .collect(),
        max_running,
        fair_share_every,
        settings_at,
    })
}

impl Queue {
    pub fn position(&self, job_id: i64) -> Option<i64> {
        self.positions.get(&job_id).copied()
    }

    /// The admission settings as the orchestrator last reported them.
    pub fn settings_json(&self) -> Value {
        json!({
            "max_running": self.max_running,
            "fair_share_every": self.fair_share_every,
            "capped": self.max_running > 0,
            "reported_at": self.settings_at,
            "total_queued": self.total,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bands() {
        for (v, want) in [
            (json!("P0"), 0),
            (json!("p2"), 2),
            (json!(" P1 "), 1),
            (json!("1"), 1),
            (json!(2), 2),
        ] {
            assert_eq!(parse_band(&v), Ok(want), "{v}");
        }
        for v in [
            json!("P3"),
            json!("high"),
            json!(-1),
            json!(1.5),
            json!(null),
            json!(true),
        ] {
            assert!(parse_band(&v).is_err(), "{v} accepted");
        }
    }

    #[test]
    fn decides_request_rerun_default() {
        let d = decide_for_request(Some(&json!("P0")), Some((4, 2))).unwrap();
        assert_eq!((d.band, d.source), (0, SOURCE_REQUEST));
        let d = decide_for_request(None, Some((4, 2))).unwrap();
        assert_eq!((d.band, d.source), (2, SOURCE_RERUN));
        assert!(d.reason.contains("#4"));
        let d = decide_for_request(Some(&Value::Null), None).unwrap();
        assert_eq!((d.band, d.source), (1, SOURCE_DEFAULT));
        assert!(decide_for_request(Some(&json!("P9")), None).is_err());
    }

    #[test]
    fn validates_connector_settings() {
        let ok = json!({"priority": "P2", "priority_rules": [{"pattern": "*.vip.csv", "priority": "P0"}, {"pattern": "orgs/1/bulk/[a-z]*", "priority": 2}]});
        assert!(validate_connector_config("watched_prefix", &ok).is_ok());
        assert!(validate_connector_config("watched_prefix", &json!({"bucket": "b"})).is_ok());
        assert!(validate_connector_config("salesforce", &json!({"priority": "P0"})).is_err());
        for bad in [
            json!({"priority": "urgent"}),
            json!({"priority_rules": "x"}),
            json!({"priority_rules": [{"priority": "P0"}]}),
            json!({"priority_rules": [{"pattern": "*", "priority": "P7"}]}),
            json!({"priority_rules": [{"pattern": "[abc", "priority": "P0"}]}),
            json!({"priority_rules": [{"pattern": "abc\\", "priority": "P0"}]}),
        ] {
            assert!(
                validate_connector_config("watched_sftp", &bad).is_err(),
                "{bad} accepted"
            );
        }
    }
}
