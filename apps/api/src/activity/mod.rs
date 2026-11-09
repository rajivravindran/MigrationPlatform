//! Readable Activity (DEF-015): turns an audit entry's raw before/after JSON
//! into a one-line summary and a list of `{what, before, after}` changes.
//!
//! The API computes these when it writes an entry (so they are covered by
//! the hash chain) and, for older entries or entries written by other
//! components, when it reads one. Template versions get a field-level diff
//! from [`template_diff`].

pub mod template_diff;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One readable change: what changed, from what, to what. `None` reads as
/// "—" (absent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub what: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Change {
    pub fn new(what: impl Into<String>, before: Option<String>, after: Option<String>) -> Self {
        Change {
            what: what.into(),
            before,
            after,
        }
    }
}

/// A summary line and its changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Description {
    pub summary: String,
    pub changes: Vec<Change>,
}

/// Short display form of a JSON value: strings as-is, `null` as absent,
/// objects and arrays as compact JSON cut to a readable length.
pub fn show(v: &Value) -> Option<String> {
    let s = match v {
        Value::Null => return None,
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "yes" } else { "no" }.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    };
    Some(truncate(&s, 160))
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// Human file size: 14.2 MB.
pub fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

fn short_hash(h: &str) -> String {
    if h.len() > 12 {
        format!("{}…{}", &h[..4], &h[h.len() - 4..])
    } else {
        h.to_string()
    }
}

fn get<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(|v| v.get(key)).filter(|v| !v.is_null())
}

fn get_str<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a str> {
    get(v, key).and_then(Value::as_str)
}

fn humanize(s: &str) -> String {
    let s = s.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Noun for an entity in a sentence ("job #12", "template 5").
pub fn entity_label(entity: &str, id: Option<&str>) -> String {
    let id = id.unwrap_or("");
    match entity {
        "job" => format!("job #{id}"),
        "job_row" | "job_row_exception" => match id.split_once(':') {
            Some((job, row)) => format!("record {row} of job #{job}"),
            None => format!("record {id}"),
        },
        "rule_template" => format!("template #{id}"),
        "source" => format!("file #{id}"),
        "release" => format!("release {id}"),
        "user" => format!("user {id}"),
        "audit_log" => "the activity log".to_string(),
        "master_key" => "the platform master key".to_string(),
        other => format!("{} {id}", other.replace('_', " "))
            .trim()
            .to_string(),
    }
}

/// Status change implied by a job control action when the entry carries no
/// `before` status.
fn implied_job_status(action: &str) -> Option<(&'static str, &'static str)> {
    match action {
        "pause" => Some(("running", "paused")),
        "resume" => Some(("paused", "running")),
        _ => None,
    }
}

fn status_change(action: &str, before: Option<&Value>, after: Option<&Value>) -> Option<Change> {
    let b = get_str(before, "status").map(str::to_string);
    let a = get_str(after, "status").map(str::to_string);
    let (b, a) = match (b, a, implied_job_status(action)) {
        (None, a, Some((ib, ia))) => (Some(ib.to_string()), a.or(Some(ia.to_string()))),
        (b, a, _) => (b, a),
    };
    if a.is_none() || b == a {
        return None;
    }
    Some(Change::new("Status", b, a))
}

/// Summary and changes for an audit entry from its raw content.
pub fn describe(
    entity: &str,
    action: &str,
    entity_id: Option<&str>,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Description {
    let label = entity_label(entity, entity_id);
    let mut changes = Vec::new();
    let summary = match (entity, action) {
        ("job", "create") => {
            if let Some(t) = get(after, "rule_template_id") {
                let v = get(after, "rule_template_version")
                    .map(|v| format!(" v{v}"))
                    .unwrap_or_default();
                changes.push(Change::new(
                    "Template",
                    None,
                    Some(format!("template #{t}{v}")),
                ));
            }
            if let Some(f) = get(after, "source_ref").and_then(|s| s.get("filename")) {
                changes.push(Change::new("File", None, show(f)));
            }
            if let Some(m) = get_str(after, "execution_mode") {
                let run = if m == "test" { "Test run" } else { "Full run" };
                changes.push(Change::new("Run type", None, Some(run.into())));
            }
            format!("Started {label}")
        }
        ("job", "pause" | "resume" | "cancel") => {
            changes.extend(status_change(action, before, after));
            let verb = match action {
                "pause" => "Paused",
                "resume" => "Resumed",
                _ => "Cancelled",
            };
            format!("{verb} {label}")
        }
        ("job", "retry_all_failed") => format!("Retried the failed records of {label}"),
        ("job", "retry_export") => format!("Retried the results export of {label}"),
        ("job", "reconcile") => format!("Reconciled {label}"),
        ("job_row", "retry") => format!("Retried {label}"),
        ("rule_template", "create") => {
            let name = get_str(after, "name").unwrap_or("a template");
            format!("Created template {name}")
        }
        ("rule_template", "create_version") => {
            let name = get_str(after, "name").unwrap_or("template");
            let v = get(after, "version")
                .map(|v| format!(" v{v}"))
                .unwrap_or_default();
            format!("Saved {name}{v}")
        }
        ("rule_template", "publish") => {
            let name = get_str(after, "name").unwrap_or("template");
            let v = get(after, "version")
                .map(|v| format!(" v{v}"))
                .unwrap_or_default();
            format!("Published {name}{v}")
        }
        ("rule_template", "delete") => format!("Deleted draft {label}"),
        ("auth", "login") => {
            changes.push(Change::new("Method", None, Some("password".into())));
            "Signed in".to_string()
        }
        ("auth", "login_failed") => {
            let email = get_str(after, "email").unwrap_or("an unknown account");
            let reason = match get_str(after, "reason") {
                Some("wrong_password") => "wrong password",
                Some("unknown_user") => "no such account",
                Some("disabled") => "account disabled",
                _ => "rejected",
            };
            changes.push(Change::new(
                "Result",
                None,
                Some(format!("rejected · {reason}")),
            ));
            format!("Failed sign-in for {email} ({reason})")
        }
        ("source", "upload") => {
            let name = get_str(after, "filename").unwrap_or("a file");
            let size = get(after, "size").and_then(Value::as_i64);
            let mut file = name.to_string();
            if let Some(size) = size {
                file.push_str(&format!(" · {}", human_size(size)));
            }
            if let Some(sha) = get_str(after, "sha256") {
                file.push_str(&format!(" · sha256 {}", short_hash(sha)));
            }
            changes.push(Change::new("File", None, Some(file)));
            match size {
                Some(size) => format!("Uploaded {name} ({})", human_size(size)),
                None => format!("Uploaded {name}"),
            }
        }
        ("user", "create" | "update") => {
            let email = get_str(after, "email").unwrap_or("a user");
            for key in ["role", "org_id"] {
                let b = get(before, key).and_then(show);
                let a = get(after, key).and_then(show);
                if b != a {
                    changes.push(Change::new(humanize(key), b, a));
                }
            }
            if get(after, "password_changed").and_then(Value::as_bool) == Some(true) {
                changes.push(Change::new("Password", None, Some("set (hidden)".into())));
            }
            let verb = if action == "create" {
                "Created"
            } else {
                "Updated"
            };
            format!("{verb} user {email}")
        }
        ("master_key", "rewrap") => {
            let n = get(after, "rewrapped").and_then(Value::as_i64).unwrap_or(0);
            let what = match get_str(after, "material") {
                Some("data_keys") => "data key versions",
                Some("lookup_keys") => "token-vault lookup keys",
                _ => "stored credentials",
            };
            changes.push(Change::new("Re-wrapped", None, Some(format!("{n} {what}"))));
            format!("Re-wrapped {n} {what} with the current master key")
        }
        ("audit_log", "prune") => {
            let n = get(after, "deleted").and_then(Value::as_i64).unwrap_or(0);
            changes.push(Change::new(
                "Entries removed",
                None,
                Some(format!("{n} older than the retention period")),
            ));
            format!("Removed {n} activity entries past retention")
        }
        _ => {
            changes.extend(status_change(action, before, after));
            changes.extend(field_changes(before, after));
            format!("{} {label}", humanize(action))
        }
    };
    Description { summary, changes }
}

/// Keys never listed as changes: bookkeeping or bulky.
const NOISY: &[&str] = &[
    "updated_at",
    "created_at",
    "schema_json",
    "totals_json",
    "bundle_json",
    "status",
    "version",
    "id",
    "org_id",
];

/// Top-level scalar fields that differ between before and after (both
/// objects), at most eight.
fn field_changes(before: Option<&Value>, after: Option<&Value>) -> Vec<Change> {
    let (Some(Value::Object(b)), Some(Value::Object(a))) = (before, after) else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = b.keys().chain(a.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| !NOISY.contains(&k.as_str()))
        .filter_map(|k| {
            let bv = b.get(k).unwrap_or(&Value::Null);
            let av = a.get(k).unwrap_or(&Value::Null);
            (bv != av).then(|| Change::new(humanize(k), show(bv), show(av)))
        })
        .take(8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn job_control_shows_the_state_change() {
        let d = describe(
            "job",
            "pause",
            Some("46"),
            None,
            Some(&json!({"status": "paused"})),
        );
        assert_eq!(d.summary, "Paused job #46");
        assert_eq!(
            d.changes,
            vec![Change::new(
                "Status",
                Some("running".into()),
                Some("paused".into())
            )]
        );
        let d = describe(
            "job",
            "cancel",
            Some("46"),
            Some(&json!({"status": "running"})),
            Some(&json!({"status": "cancelled"})),
        );
        assert_eq!(d.summary, "Cancelled job #46");
        assert_eq!(d.changes[0].after.as_deref(), Some("cancelled"));
    }

    #[test]
    fn uploads_and_sign_ins_read_naturally() {
        let d = describe(
            "source",
            "upload",
            Some("7"),
            None,
            Some(
                &json!({"filename": "loyalty.csv", "size": 14_200_000, "sha256": "c01d0000000077b2"}),
            ),
        );
        assert_eq!(d.summary, "Uploaded loyalty.csv (14.2 MB)");
        assert_eq!(
            d.changes[0].after.as_deref(),
            Some("loyalty.csv · 14.2 MB · sha256 c01d…77b2")
        );
        let d = describe(
            "auth",
            "login_failed",
            None,
            None,
            Some(&json!({"email": "riya@example.com", "reason": "wrong_password"})),
        );
        assert_eq!(
            d.summary,
            "Failed sign-in for riya@example.com (wrong password)"
        );
    }

    #[test]
    fn unknown_entries_list_changed_fields() {
        let d = describe(
            "schedule",
            "update",
            Some("3"),
            Some(&json!({"name": "a", "enabled": true, "updated_at": "x"})),
            Some(&json!({"name": "b", "enabled": true, "updated_at": "y"})),
        );
        assert_eq!(d.summary, "Update schedule 3");
        assert_eq!(
            d.changes,
            vec![Change::new("Name", Some("a".into()), Some("b".into()))]
        );
    }
}
