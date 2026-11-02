//! DB model types used by multiple modules.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct User {
    pub id: i64,
    pub org_id: i64,
    pub email: Option<String>,
    pub role: String,
    #[serde(skip)]
    pub password_hash: String,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct RuleTemplateRow {
    pub id: i64,
    pub org_id: i64,
    pub template_key: String,
    pub version: i32,
    pub name: String,
    pub schema_json: serde_json::Value,
    pub published: bool,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ConnectorRow {
    pub id: i64,
    pub org_id: i64,
    pub name: String,
    pub connector_kind: String,
    pub config_json: serde_json::Value,
    pub secret_id: Option<i64>,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct JobRow {
    pub id: i64,
    pub org_id: i64,
    pub rule_template_id: i64,
    pub rule_template_version: i32,
    pub schedule_id: Option<i64>,
    pub source_ref: serde_json::Value,
    pub status: String,
    pub totals_json: serde_json::Value,
    pub temporal_workflow_id: Option<String>,
    pub temporal_run_id: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub paused_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub batch_id: Option<i64>,
    pub batch_stage_id: Option<i64>,
    pub results_ref: Option<serde_json::Value>,
    /// Execution failure outside any row (ingest, license, termination).
    pub last_error: Option<String>,
    /// Results export state, separate from the migration outcome.
    pub export_status: Option<String>,
    pub export_error: Option<String>,
    /// Campaign the job was submitted to (the default campaign for older jobs).
    pub campaign_id: i64,
    /// Installation environment the job ran in.
    pub environment: Option<String>,
    /// `standard` or `test`, fixed at submission. Only test executions accept
    /// source corrections (UX-04).
    pub execution_mode: String,
    /// Intake priority band (BL-007), `P0`/`P1`/`P2`, fixed at admission.
    #[serde(serialize_with = "crate::priority::ser_band")]
    pub priority: i16,
    /// Where the band came from: `schedule`, `connector`, `pattern`,
    /// `metadata`, `package`, `request`, `rerun` or `default`.
    pub priority_source: Option<String>,
    /// Why, in words.
    pub priority_reason: Option<String>,
    /// `queued` while waiting for a running-job slot, `admitted` once it
    /// could start; `null` when it never went through the gate.
    pub queue_state: Option<String>,
    pub queued_at: Option<DateTime<Utc>>,
    pub admitted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct JobRowDetail {
    pub job_id: i64,
    pub row_index: i64,
    pub status: String,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub idempotency_key: Option<String>,
    pub row_json: Option<serde_json::Value>,
    pub payload_json: Option<serde_json::Value>,
    pub response_json: Option<serde_json::Value>,
    pub updated_at: DateTime<Utc>,
    /// Input revision `row_json` and the outcome came from; `None` is the
    /// record as read (revision 0).
    pub input_revision: Option<i32>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct JobRowStepDetail {
    pub job_id: i64,
    pub row_index: i64,
    pub step_index: i32,
    pub step_name: String,
    pub status: String,
    pub attempts: i32,
    pub request_url: Option<String>,
    pub request_json: Option<serde_json::Value>,
    pub response_status: Option<i32>,
    pub response_json: Option<serde_json::Value>,
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ScheduleRow {
    pub id: i64,
    pub org_id: i64,
    pub name: String,
    pub rule_template_id: i64,
    pub rule_template_version: i32,
    pub connector_id: i64,
    pub spec_json: serde_json::Value,
    pub timezone: String,
    pub overlap_policy: String,
    pub catchup_window_seconds: i32,
    pub enabled: bool,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub temporal_schedule_id: Option<String>,
    pub plan_id: Option<i64>,
    /// Explicit intake band for everything this schedule picks up
    /// (BL-007); `null` leaves it to the connector, filename rules, object
    /// metadata or the default.
    #[serde(serialize_with = "crate::priority::ser_opt_band")]
    pub priority: Option<i16>,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
