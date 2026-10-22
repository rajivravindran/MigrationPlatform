//! Rendering an event into a message. Pure: only the event's recorded facts
//! (identifiers, counts, names) and a link to the app are used, so a message
//! can never contain a row payload, a destination response, error text or a
//! credential.

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct EventView {
    pub event_id: Uuid,
    pub event_type: String,
    pub subject_kind: String,
    pub subject_id: i64,
    pub org_id: i64,
    pub occurred_at: DateTime<Utc>,
    pub facts: Value,
}

#[derive(Clone, Debug)]
pub struct Message {
    /// One line: email subject, Slack headline.
    pub title: String,
    /// Plain-text body ending with the link.
    pub text: String,
    pub link: String,
    /// Signed JSON body for generic webhooks.
    pub webhook_body: Value,
}

/// Fact keys copied to webhook bodies. Anything else recorded on the event is
/// dropped, so a future fact cannot leak by accident.
const FACT_KEYS: &[&str] = &[
    "status",
    "processed",
    "failed",
    "unresolved",
    "total",
    "execution_error",
    "template",
    "template_key",
    "template_version",
    "source_filename",
    "batch_id",
    "batch_key",
    "schedule_id",
    "stages",
    "stages_succeeded",
    "stages_failed",
    "plan",
    "plan_key",
    "plan_id",
    "step_key",
    "job_id",
    "stalled_minutes",
    "last_progress_at",
    "sla_state",
    "sla_reason",
    "sla_target_seconds",
    "sla_deadline",
];

const MAX_TEXT: usize = 200;

fn clip(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect();
    s.trim().to_string()
}

fn safe_facts(facts: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(obj) = facts.as_object() {
        for key in FACT_KEYS {
            match obj.get(*key) {
                Some(Value::String(s)) => {
                    out.insert((*key).to_string(), Value::String(clip(s)));
                }
                Some(v @ (Value::Number(_) | Value::Bool(_))) => {
                    out.insert((*key).to_string(), v.clone());
                }
                _ => {}
            }
        }
    }
    out
}

fn s<'a>(f: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    f.get(k).and_then(Value::as_str).filter(|v| !v.is_empty())
}

fn n(f: &Map<String, Value>, k: &str) -> i64 {
    f.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn plural(count: i64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

pub fn subject_path(ev: &EventView, facts: &Map<String, Value>) -> String {
    match ev.subject_kind.as_str() {
        "job" => format!("/jobs/{}", ev.subject_id),
        "batch" => format!("/batches/{}", ev.subject_id),
        "plan_run" => match facts.get("plan_id").and_then(Value::as_i64) {
            Some(plan) => format!("/plans/{plan}"),
            None => "/plans".to_string(),
        },
        _ => "/settings/notifications".to_string(),
    }
}

fn job_label(ev: &EventView, f: &Map<String, Value>) -> String {
    let mut label = format!("Job {}", ev.subject_id);
    if let Some(t) = s(f, "template") {
        label.push_str(&format!(" ({t}"));
        if let Some(v) = f.get("template_version").and_then(Value::as_i64) {
            label.push_str(&format!(" v{v}"));
        }
        label.push(')');
    }
    label
}

fn source_line(f: &Map<String, Value>) -> Option<String> {
    s(f, "source_filename").map(|name| format!("Source file: {name}"))
}

pub fn render(ev: &EventView, app_base_url: &str) -> Message {
    let f = safe_facts(&ev.facts);
    let link = format!(
        "{}{}",
        app_base_url.trim_end_matches('/'),
        subject_path(ev, &f)
    );
    let mut lines: Vec<String> = Vec::new();
    let title = match ev.event_type.as_str() {
        "job.failed" => {
            if f.get("execution_error").and_then(Value::as_bool) == Some(true) {
                lines.push(
                    "Execution stopped before every source row was read. The reason is on the job page."
                        .into(),
                );
            } else {
                lines.push(format!(
                    "{} of {} failed, {} unresolved.",
                    n(&f, "failed"),
                    plural(n(&f, "total"), "row", "rows"),
                    n(&f, "unresolved")
                ));
            }
            format!("{} failed", job_label(ev, &f))
        }
        "job.unresolved" => {
            lines.push(
                "The destination effect of these rows is unknown. Check the destination before retrying them."
                    .into(),
            );
            format!(
                "{} finished with {}",
                job_label(ev, &f),
                plural(n(&f, "unresolved"), "unresolved row", "unresolved rows")
            )
        }
        "job.stalled" => {
            lines.push(format!(
                "{} succeeded, {} failed so far.",
                n(&f, "processed"),
                n(&f, "failed")
            ));
            format!(
                "{} has made no progress for {}",
                job_label(ev, &f),
                plural(n(&f, "stalled_minutes"), "minute", "minutes")
            )
        }
        "job.sla_at_risk" => {
            if let Some(reason) = s(&f, "sla_reason") {
                lines.push(format!("{reason}."));
            }
            let state = match s(&f, "sla_state") {
                Some("breached") => "has missed its SLA",
                _ => "is at risk of missing its SLA",
            };
            format!("{} {state}", job_label(ev, &f))
        }
        "batch.failed" => {
            let name = s(&f, "batch_key")
                .or_else(|| s(&f, "source_filename"))
                .map(str::to_string)
                .unwrap_or_else(|| format!("#{}", ev.subject_id));
            if f.contains_key("stages") {
                lines.push(format!(
                    "{} of {} did not succeed.",
                    n(&f, "stages_failed"),
                    plural(n(&f, "stages"), "stage", "stages")
                ));
            }
            let status = s(&f, "status").unwrap_or("failed");
            let verb = match status {
                "partial" => "partially failed",
                "quarantined" => "was quarantined",
                _ => "failed",
            };
            format!("Package {name} {verb}")
        }
        "plan_run.failed" | "plan_run.blocked" => {
            let plan = s(&f, "plan").unwrap_or("plan");
            let step = s(&f, "step_key").unwrap_or("unmatched file");
            if ev.event_type == "plan_run.blocked" {
                lines.push(
                    "A prerequisite step has a failed run and no completed one. The run starts automatically once the prerequisite completes."
                        .into(),
                );
                format!(
                    "Plan {plan}: run {} of step {step} is blocked",
                    ev.subject_id
                )
            } else {
                format!("Plan {plan}: run {} of step {step} failed", ev.subject_id)
            }
        }
        "test" => {
            lines.push("This is a test notification. No migration is affected.".into());
            "Test notification from Migration Platform".to_string()
        }
        other => format!("Migration Platform event {other}"),
    };
    if let Some(src) = source_line(&f) {
        lines.push(src);
    }
    lines.push(format!("Open in the app: {link}"));
    let text = format!("{title}\n\n{}", lines.join("\n"));

    let webhook_body = json!({
        "event_id": ev.event_id,
        "event_type": ev.event_type,
        "occurred_at": ev.occurred_at,
        "organization_id": ev.org_id,
        "subject": {
            "kind": ev.subject_kind,
            "id": ev.subject_id,
            "url": link,
        },
        "title": title,
        "facts": Value::Object(f),
        "test": ev.event_type == "test",
    });
    Message {
        title,
        text,
        link,
        webhook_body,
    }
}

/// Slack-compatible incoming-webhook body.
pub fn slack_body(m: &Message) -> Value {
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let body: Vec<String> = m
        .text
        .lines()
        .skip(2)
        .filter(|l| !l.starts_with("Open in the app:"))
        .map(escape)
        .collect();
    json!({
        "text": format!("*{}*\n{}\n<{}|Open in Migration Platform>", escape(&m.title), body.join("\n"), m.link),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(event_type: &str, kind: &str, facts: Value) -> EventView {
        EventView {
            event_id: Uuid::nil(),
            event_type: event_type.into(),
            subject_kind: kind.into(),
            subject_id: 42,
            org_id: 7,
            occurred_at: Utc::now(),
            facts,
        }
    }

    #[test]
    fn job_failure_message_links_to_the_job_and_carries_counts_only() {
        let e = ev(
            "job.failed",
            "job",
            json!({"status": "failed", "failed": 3, "total": 100, "unresolved": 1,
                   "template": "Customers", "template_version": 2,
                   "source_filename": "customers.csv",
                   "payload": {"email": "secret@example.test"},
                   "last_error": "Authorization: Bearer abc"}),
        );
        let m = render(&e, "https://mp.example.test/");
        assert_eq!(m.title, "Job 42 (Customers v2) failed");
        assert_eq!(m.link, "https://mp.example.test/jobs/42");
        assert!(m.text.contains("3 of 100 rows failed, 1 unresolved."));
        let body = m.webhook_body.to_string();
        assert!(!body.contains("secret@example.test"));
        assert!(!body.contains("Bearer"));
        assert!(!m.text.contains("Bearer"));
        assert_eq!(m.webhook_body["facts"]["failed"], 3);
        assert_eq!(
            m.webhook_body["subject"]["url"],
            "https://mp.example.test/jobs/42"
        );
    }

    #[test]
    fn execution_errors_are_not_quoted() {
        let e = ev(
            "job.failed",
            "job",
            json!({"status": "failed", "execution_error": true}),
        );
        let m = render(&e, "http://app");
        assert!(m.text.contains("reason is on the job page"));
    }

    #[test]
    fn batch_and_plan_links() {
        let b = render(
            &ev(
                "batch.failed",
                "batch",
                json!({"status": "partial", "batch_key": "wave-1", "stages": 3, "stages_failed": 1}),
            ),
            "http://app",
        );
        assert_eq!(b.title, "Package wave-1 partially failed");
        assert_eq!(b.link, "http://app/batches/42");
        let p = render(
            &ev(
                "plan_run.blocked",
                "plan_run",
                json!({"plan": "Billing", "plan_id": 5, "step_key": "invoices"}),
            ),
            "http://app",
        );
        assert_eq!(p.link, "http://app/plans/5");
        assert!(p.title.contains("blocked"));
    }

    #[test]
    fn long_names_are_clipped_and_control_chars_dropped() {
        let long = "x".repeat(500) + "\n\u{7}";
        let m = render(
            &ev("job.failed", "job", json!({"template": long})),
            "http://app",
        );
        let t = m.webhook_body["facts"]["template"].as_str().unwrap();
        assert_eq!(t.len(), MAX_TEXT);
    }

    #[test]
    fn slack_body_escapes_and_links() {
        let m = render(
            &ev(
                "job.unresolved",
                "job",
                json!({"unresolved": 2, "template": "<A&B>"}),
            ),
            "http://app",
        );
        let body = slack_body(&m);
        let text = body["text"].as_str().unwrap();
        assert!(text.contains("&lt;A&amp;B&gt;"));
        assert!(text.ends_with("<http://app/jobs/42|Open in Migration Platform>"));
    }
}
