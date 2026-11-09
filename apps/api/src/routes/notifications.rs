//! Notification channels, subscriptions, settings, delivery log and template
//! SLA targets (BL-006 / R14, BL-008).
//!
//! Channel secrets (webhook signing key, Slack incoming-webhook URL) are
//! write-only: they are encrypted into `secrets` (kind `internal`) and never
//! returned. Reads are open to admin/editor/operator; changing channels and
//! settings is admin-only.

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::notifications::dispatcher::Dispatcher;
use crate::notifications::transport::{check_email, check_url_shape};
use crate::notifications::{self, is_event_type, EVENT_TYPES};
use crate::security::audit::record_audit;
use crate::state::AppState;

const READ_ROLES: &[&str] = &["admin", "editor", "operator"];
const MAX_RECIPIENTS: usize = 20;
const MIN_SIGNING_SECRET: usize = 16;
const MAX_SECRET: usize = 4096;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/notifications/capabilities", get(capabilities))
        .route(
            "/notification-channels",
            get(list_channels).post(create_channel),
        )
        .route(
            "/notification-channels/:id",
            get(get_channel)
                .patch(update_channel)
                .delete(delete_channel),
        )
        .route("/notification-channels/:id/test", post(test_channel))
        .route(
            "/notification-settings",
            get(get_settings).put(put_settings),
        )
        .route("/notification-events", get(list_events))
        .route("/notification-deliveries", get(list_deliveries))
        .route("/notification-deliveries/:id", get(get_delivery))
        .route("/notification-deliveries/:id/retry", post(retry_delivery))
        .route("/sla-targets", get(list_sla_targets))
        .route(
            "/sla-targets/:template_key",
            axum::routing::put(put_sla_target).delete(delete_sla_target),
        )
}

async fn capabilities(AuthUser(claims): AuthUser) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    let cfg = notifications::config();
    let mut kinds = vec!["webhook", "slack"];
    if cfg.smtp.is_some() {
        kinds.push("email");
    }
    Ok(Json(json!({
        "event_types": EVENT_TYPES.iter().map(|(t, d)| json!({"type": t, "description": d})).collect::<Vec<_>>(),
        "channel_kinds": kinds,
        "email_available": cfg.smtp.is_some(),
        "app_base_url": cfg.app_base_url,
        "private_targets_allowed": cfg.allow_private,
        "max_attempts": cfg.max_attempts,
    })))
}

// ---------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct ChannelRow {
    id: i64,
    name: String,
    kind: String,
    enabled: bool,
    config_json: Value,
    secret_id: Option<i64>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    events: Vec<String>,
    delivered_7d: i64,
    failed_7d: i64,
    pending: i64,
    last_failure_at: Option<DateTime<Utc>>,
    last_failure_error: Option<String>,
}

const CHANNEL_SELECT: &str = "SELECT c.id, c.name, c.kind, c.enabled, c.config_json, c.secret_id,
        c.created_at, c.updated_at,
        COALESCE((SELECT array_agg(s.event_type ORDER BY s.event_type) FROM notification_subscriptions s
                  WHERE s.channel_id = c.id), '{}') AS events,
        (SELECT count(*) FROM notification_deliveries d WHERE d.channel_id = c.id
            AND d.status = 'delivered' AND d.updated_at > now() - interval '7 days') AS delivered_7d,
        (SELECT count(*) FROM notification_deliveries d WHERE d.channel_id = c.id
            AND d.status = 'failed' AND d.updated_at > now() - interval '7 days') AS failed_7d,
        (SELECT count(*) FROM notification_deliveries d WHERE d.channel_id = c.id
            AND d.status IN ('pending', 'sending')) AS pending,
        lf.updated_at AS last_failure_at, lf.last_error AS last_failure_error
     FROM notification_channels c
     LEFT JOIN LATERAL (
         SELECT d.updated_at, d.last_error FROM notification_deliveries d
         WHERE d.channel_id = c.id AND d.last_error IS NOT NULL
         ORDER BY d.updated_at DESC LIMIT 1) lf ON true";

fn channel_json(c: ChannelRow) -> Value {
    let mut v = json!({
        "id": c.id,
        "name": c.name,
        "kind": c.kind,
        "enabled": c.enabled,
        "events": c.events,
        "has_secret": c.secret_id.is_some(),
        "created_at": c.created_at,
        "updated_at": c.updated_at,
        "health": {
            "delivered_7d": c.delivered_7d,
            "failed_7d": c.failed_7d,
            "pending": c.pending,
            "last_failure_at": c.last_failure_at,
            "last_failure_error": c.last_failure_error,
        },
    });
    match c.kind.as_str() {
        "webhook" => v["url"] = c.config_json.get("url").cloned().unwrap_or(Value::Null),
        "email" => {
            v["recipients"] = c
                .config_json
                .get("recipients")
                .cloned()
                .unwrap_or_else(|| json!([]))
        }
        _ => {}
    }
    v
}

async fn load_channel(state: &AppState, org: i64, id: i64) -> ApiResult<ChannelRow> {
    sqlx::query_as(&format!(
        "{CHANNEL_SELECT} WHERE c.id = $1 AND c.org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)
}

async fn list_channels(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    let rows: Vec<ChannelRow> = sqlx::query_as(&format!(
        "{CHANNEL_SELECT} WHERE c.org_id = $1 ORDER BY c.name"
    ))
    .bind(claims.org)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        json!({ "items": rows.into_iter().map(channel_json).collect::<Vec<_>>() }),
    ))
}

async fn get_channel(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    Ok(Json(channel_json(
        load_channel(&state, claims.org, id).await?,
    )))
}

#[derive(Deserialize, Default)]
pub struct ChannelInput {
    pub name: Option<String>,
    pub kind: Option<String>,
    pub enabled: Option<bool>,
    /// Webhook target (not secret).
    pub url: Option<String>,
    /// Webhook HMAC signing key. Omitted = keep; empty string = remove.
    pub signing_secret: Option<String>,
    /// Slack-compatible incoming-webhook URL (secret). Omitted = keep.
    pub webhook_url: Option<String>,
    /// Email recipients.
    pub recipients: Option<Vec<String>>,
    pub events: Option<Vec<String>>,
}

fn validate_name(name: &str) -> ApiResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::BadRequest(
            "channel name must be 1-100 characters".into(),
        ));
    }
    Ok(name.to_string())
}

fn validate_events(events: &[String]) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for e in events {
        if !is_event_type(e) {
            return Err(ApiError::BadRequest(format!("unknown event type {e:?}")));
        }
        if !out.contains(e) {
            out.push(e.clone());
        }
    }
    Ok(out)
}

fn validate_recipients(r: &[String]) -> ApiResult<Vec<String>> {
    let r: Vec<String> = r
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if r.is_empty() || r.len() > MAX_RECIPIENTS {
        return Err(ApiError::BadRequest(format!(
            "an email channel needs 1-{MAX_RECIPIENTS} recipients"
        )));
    }
    for a in &r {
        check_email(a).map_err(ApiError::BadRequest)?;
    }
    Ok(r)
}

fn validate_target(url: &str) -> ApiResult<String> {
    let allow_private = notifications::config().allow_private;
    check_url_shape(url.trim(), allow_private)
        .map(|u| u.to_string())
        .map_err(|e| {
            ApiError::BadRequest(format!(
                "{e}{}",
                if allow_private {
                    ""
                } else {
                    " (private network targets need ALLOW_PRIVATE_DESTINATIONS=true)"
                }
            ))
        })
}

async fn store_secret(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: i64,
    existing: Option<i64>,
    value: &str,
) -> ApiResult<i64> {
    if value.len() > MAX_SECRET {
        return Err(ApiError::BadRequest("secret is too long".into()));
    }
    let (ct, nonce) = state.master_key.encrypt(value.as_bytes())?;
    if let Some(id) = existing {
        sqlx::query(
            "UPDATE secrets SET ciphertext = $1, nonce = $2, revoked_at = NULL, updated_at = now()
             WHERE id = $3 AND org_id = $4",
        )
        .bind(&ct)
        .bind(&nonce)
        .bind(id)
        .bind(org)
        .execute(&mut **tx)
        .await?;
        return Ok(id);
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO secrets (org_id, name, ciphertext, nonce, kind)
         VALUES ($1, $2, $3, $4, 'internal') RETURNING id",
    )
    .bind(org)
    .bind(format!("notify-channel-{}", Uuid::new_v4().simple()))
    .bind(&ct)
    .bind(&nonce)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

async fn set_events(
    tx: &mut Transaction<'_, Postgres>,
    org: i64,
    channel: i64,
    events: &[String],
) -> ApiResult<()> {
    sqlx::query("DELETE FROM notification_subscriptions WHERE channel_id = $1")
        .bind(channel)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO notification_subscriptions (channel_id, org_id, event_type)
         SELECT $1, $2, unnest($3::text[])",
    )
    .bind(channel)
    .bind(org)
    .bind(events)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn conflict_on_name(e: sqlx::Error) -> ApiError {
    match &e {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => {
            ApiError::Conflict("a notification channel with that name already exists".into())
        }
        _ => ApiError::Database(e),
    }
}

async fn create_channel(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<ChannelInput>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    let name = validate_name(req.name.as_deref().unwrap_or(""))?;
    let kind = req.kind.clone().unwrap_or_default();
    let events = validate_events(req.events.as_deref().unwrap_or(&[]))?;
    let mut tx = state.db.begin().await?;
    let (config, secret_id) = match kind.as_str() {
        "webhook" => {
            let url = validate_target(req.url.as_deref().unwrap_or(""))?;
            let secret = match req.signing_secret.as_deref().filter(|s| !s.is_empty()) {
                Some(s) if s.len() < MIN_SIGNING_SECRET => {
                    return Err(ApiError::BadRequest(format!(
                        "signing secret must be at least {MIN_SIGNING_SECRET} characters"
                    )))
                }
                Some(s) => Some(store_secret(&state, &mut tx, claims.org, None, s).await?),
                None => None,
            };
            (json!({ "url": url }), secret)
        }
        "slack" => {
            let url = validate_target(req.webhook_url.as_deref().unwrap_or(""))?;
            let id = store_secret(&state, &mut tx, claims.org, None, &url).await?;
            (json!({}), Some(id))
        }
        "email" => {
            if notifications::config().smtp.is_none() {
                return Err(ApiError::BadRequest(
                    "email is not configured on this installation (set SMTP_HOST and SMTP_FROM on the API)"
                        .into(),
                ));
            }
            let r = validate_recipients(req.recipients.as_deref().unwrap_or(&[]))?;
            (json!({ "recipients": r }), None)
        }
        _ => {
            return Err(ApiError::BadRequest(
                "kind must be webhook, slack or email".into(),
            ))
        }
    };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO notification_channels (org_id, name, kind, enabled, config_json, secret_id, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(claims.org)
    .bind(&name)
    .bind(&kind)
    .bind(req.enabled.unwrap_or(true))
    .bind(&config)
    .bind(secret_id)
    .bind(claims.sub.parse::<i64>().ok())
    .fetch_one(&mut *tx)
    .await
    .map_err(conflict_on_name)?;
    set_events(&mut tx, claims.org, id, &events).await?;
    tx.commit().await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "notification_channel",
        Some(id.to_string()),
        "create",
        None,
        Some(&json!({"name": name, "kind": kind, "events": events})),
    )
    .await?;
    Ok(Json(channel_json(
        load_channel(&state, claims.org, id).await?,
    )))
}

async fn update_channel(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<ChannelInput>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    let current = load_channel(&state, claims.org, id).await?;
    if req.kind.as_deref().is_some_and(|k| k != current.kind) {
        return Err(ApiError::BadRequest(
            "a channel's kind cannot change; create a new channel".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    let mut config = current.config_json.clone();
    let mut secret_id = current.secret_id;
    match current.kind.as_str() {
        "webhook" => {
            if let Some(url) = &req.url {
                config["url"] = json!(validate_target(url)?);
            }
            match req.signing_secret.as_deref() {
                None => {}
                Some("") => secret_id = None,
                Some(s) if s.len() < MIN_SIGNING_SECRET => {
                    return Err(ApiError::BadRequest(format!(
                        "signing secret must be at least {MIN_SIGNING_SECRET} characters"
                    )))
                }
                Some(s) => {
                    secret_id = Some(store_secret(&state, &mut tx, claims.org, secret_id, s).await?)
                }
            }
        }
        "slack" => {
            if let Some(url) = req.webhook_url.as_deref().filter(|u| !u.is_empty()) {
                let url = validate_target(url)?;
                secret_id = Some(store_secret(&state, &mut tx, claims.org, secret_id, &url).await?);
            }
        }
        "email" => {
            if let Some(r) = &req.recipients {
                config["recipients"] = json!(validate_recipients(r)?);
            }
        }
        _ => {}
    }
    let name = match &req.name {
        Some(n) => validate_name(n)?,
        None => current.name.clone(),
    };
    sqlx::query(
        "UPDATE notification_channels SET name = $1, enabled = $2, config_json = $3, secret_id = $4,
             updated_at = now()
         WHERE id = $5 AND org_id = $6",
    )
    .bind(&name)
    .bind(req.enabled.unwrap_or(current.enabled))
    .bind(&config)
    .bind(secret_id)
    .bind(id)
    .bind(claims.org)
    .execute(&mut *tx)
    .await
    .map_err(conflict_on_name)?;
    if current.secret_id.is_some() && secret_id.is_none() {
        erase_secret(&mut tx, claims.org, current.secret_id).await?;
    }
    if let Some(events) = &req.events {
        set_events(&mut tx, claims.org, id, &validate_events(events)?).await?;
    }
    tx.commit().await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "notification_channel",
        Some(id.to_string()),
        "update",
        None,
        Some(&json!({
            "name": name,
            "enabled": req.enabled,
            "events": req.events,
            "secret_changed": req.signing_secret.is_some() || req.webhook_url.is_some(),
        })),
    )
    .await?;
    Ok(Json(channel_json(
        load_channel(&state, claims.org, id).await?,
    )))
}

async fn erase_secret(
    tx: &mut Transaction<'_, Postgres>,
    org: i64,
    secret_id: Option<i64>,
) -> ApiResult<()> {
    if let Some(sid) = secret_id {
        sqlx::query("DELETE FROM secrets WHERE id = $1 AND org_id = $2 AND kind = 'internal'")
            .bind(sid)
            .bind(org)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn delete_channel(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    let mut tx = state.db.begin().await?;
    let secret: Option<Option<i64>> = sqlx::query_scalar(
        "DELETE FROM notification_channels WHERE id = $1 AND org_id = $2 RETURNING secret_id",
    )
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(secret) = secret else {
        return Err(ApiError::NotFound);
    };
    erase_secret(&mut tx, claims.org, secret).await?;
    tx.commit().await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "notification_channel",
        Some(id.to_string()),
        "delete",
        None,
        None,
    )
    .await?;
    Ok(Json(json!({ "deleted": id })))
}

/// Send a test message to one channel now. The delivery is recorded like any
/// other and, if it fails with a retryable error, is retried by the worker.
async fn test_channel(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    load_channel(&state, claims.org, id).await?;
    let mut tx = state.db.begin().await?;
    let key = format!("test:{id}:{}", Uuid::new_v4().simple());
    let event: i64 = sqlx::query_scalar(
        "INSERT INTO notification_events (event_id, org_id, event_type, subject_kind, subject_id, dedupe_key, facts, fanned_out_at)
         VALUES (md5($1::text || '/' || $4)::uuid, $1, 'test', 'channel', $2, $4, $3, now())
         RETURNING id",
    )
    .bind(claims.org)
    .bind(id)
    .bind(json!({}))
    .bind(&key)
    .fetch_one(&mut *tx)
    .await?;
    let delivery: i64 = sqlx::query_scalar(
        "INSERT INTO notification_deliveries (event_id, channel_id, org_id) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(event)
    .bind(id)
    .bind(claims.org)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let dispatcher = Dispatcher::new(
        state.db.clone(),
        state.master_key.clone(),
        notifications::config().clone(),
    );
    dispatcher.deliver_due(Some(delivery)).await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "notification_channel",
        Some(id.to_string()),
        "test",
        None,
        None,
    )
    .await?;
    Ok(Json(load_delivery(&state, claims.org, delivery).await?))
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

async fn get_settings(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    let stall: Option<i32> =
        sqlx::query_scalar("SELECT stall_minutes FROM notification_settings WHERE org_id = $1")
            .bind(claims.org)
            .fetch_optional(&state.db)
            .await?;
    Ok(Json(json!({
        "stall_minutes": stall.unwrap_or(crate::progress::DEFAULT_STALL_MINUTES),
        "is_default": stall.is_none(),
    })))
}

#[derive(Deserialize)]
pub struct SettingsInput {
    pub stall_minutes: i32,
}

async fn put_settings(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<SettingsInput>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin"])?;
    if !(1..=1440).contains(&req.stall_minutes) {
        return Err(ApiError::BadRequest(
            "stall_minutes must be between 1 and 1440".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO notification_settings (org_id, stall_minutes, updated_by)
         VALUES ($1, $2, $3)
         ON CONFLICT (org_id) DO UPDATE SET stall_minutes = $2, updated_by = $3, updated_at = now()",
    )
    .bind(claims.org)
    .bind(req.stall_minutes)
    .bind(claims.sub.parse::<i64>().ok())
    .execute(&state.db)
    .await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "notification_settings",
        None,
        "update",
        None,
        Some(&json!({"stall_minutes": req.stall_minutes})),
    )
    .await?;
    Ok(Json(
        json!({ "stall_minutes": req.stall_minutes, "is_default": false }),
    ))
}

// ---------------------------------------------------------------------------
// Events and deliveries
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct ListQuery {
    pub limit: Option<i64>,
    pub cursor: Option<i64>,
    pub status: Option<String>,
    pub channel_id: Option<i64>,
    pub event_type: Option<String>,
}

async fn list_events(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    // (id, event_id, type, subject kind, subject id, occurred_at, facts, deliveries)
    type EventRow = (i64, Uuid, String, String, i64, DateTime<Utc>, Value, i64);
    let rows: Vec<EventRow> = sqlx::query_as(
        "SELECT e.id, e.event_id, e.event_type, e.subject_kind, e.subject_id, e.occurred_at, e.facts,
                (SELECT count(*) FROM notification_deliveries d WHERE d.event_id = e.id)
         FROM notification_events e
         WHERE e.org_id = $1 AND e.id < $2 AND ($3::text IS NULL OR e.event_type = $3)
         ORDER BY e.id DESC LIMIT $4",
    )
    .bind(claims.org)
    .bind(q.cursor.unwrap_or(i64::MAX))
    .bind(&q.event_type)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    let next = rows.last().map(|r| r.0);
    let items: Vec<Value> = rows
        .into_iter()
        .map(
            |(id, event_id, event_type, kind, subject, at, facts, deliveries)| {
                json!({
                    "id": id, "event_id": event_id, "event_type": event_type,
                    "subject": {"kind": kind, "id": subject},
                    "occurred_at": at, "facts": facts, "deliveries": deliveries,
                })
            },
        )
        .collect();
    Ok(Json(json!({ "items": items, "next_cursor": next })))
}

#[derive(sqlx::FromRow)]
struct DeliveryRow {
    id: i64,
    status: String,
    attempts: i32,
    next_attempt_at: DateTime<Utc>,
    last_error: Option<String>,
    last_http_status: Option<i32>,
    delivered_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    channel_id: i64,
    channel_name: String,
    channel_kind: String,
    event_id: Uuid,
    event_type: String,
    subject_kind: String,
    subject_id: i64,
    occurred_at: DateTime<Utc>,
}

const DELIVERY_SELECT: &str = "SELECT d.id, d.status, d.attempts, d.next_attempt_at, d.last_error,
        d.last_http_status, d.delivered_at, d.created_at, d.updated_at,
        c.id AS channel_id, c.name AS channel_name, c.kind AS channel_kind,
        e.event_id, e.event_type, e.subject_kind, e.subject_id, e.occurred_at
     FROM notification_deliveries d
     JOIN notification_channels c ON c.id = d.channel_id
     JOIN notification_events e ON e.id = d.event_id";

fn delivery_json(d: DeliveryRow) -> Value {
    json!({
        "id": d.id,
        "status": d.status,
        "attempts": d.attempts,
        "next_attempt_at": if d.status == "pending" { Some(d.next_attempt_at) } else { None },
        "last_error": d.last_error,
        "last_http_status": d.last_http_status,
        "delivered_at": d.delivered_at,
        "created_at": d.created_at,
        "updated_at": d.updated_at,
        "channel": {"id": d.channel_id, "name": d.channel_name, "kind": d.channel_kind},
        "event": {
            "event_id": d.event_id, "event_type": d.event_type,
            "subject": {"kind": d.subject_kind, "id": d.subject_id},
            "occurred_at": d.occurred_at,
        },
    })
}

async fn load_delivery(state: &AppState, org: i64, id: i64) -> ApiResult<Value> {
    let row: DeliveryRow = sqlx::query_as(&format!(
        "{DELIVERY_SELECT} WHERE d.id = $1 AND d.org_id = $2"
    ))
    .bind(id)
    .bind(org)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)?;
    // (attempt_no, started_at, finished_at, outcome, http_status, error)
    type AttemptRow = (
        i32,
        DateTime<Utc>,
        Option<DateTime<Utc>>,
        String,
        Option<i32>,
        Option<String>,
    );
    let attempts: Vec<AttemptRow> = sqlx::query_as(
        "SELECT attempt_no, started_at, finished_at, outcome, http_status, error
             FROM notification_delivery_attempts WHERE delivery_id = $1 ORDER BY attempt_no",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let mut v = delivery_json(row);
    v["attempt_log"] = attempts
        .into_iter()
        .map(|(n, started, finished, outcome, status, error)| {
            json!({"attempt": n, "started_at": started, "finished_at": finished,
                   "outcome": outcome, "http_status": status, "error": error})
        })
        .collect();
    Ok(v)
}

async fn list_deliveries(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows: Vec<DeliveryRow> = sqlx::query_as(&format!(
        "{DELIVERY_SELECT}
         WHERE d.org_id = $1 AND d.id < $2
           AND ($3::text IS NULL OR d.status = $3)
           AND ($4::bigint IS NULL OR d.channel_id = $4)
         ORDER BY d.id DESC LIMIT $5"
    ))
    .bind(claims.org)
    .bind(q.cursor.unwrap_or(i64::MAX))
    .bind(&q.status)
    .bind(q.channel_id)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    let next = rows.last().map(|r| r.id);
    Ok(Json(json!({
        "items": rows.into_iter().map(delivery_json).collect::<Vec<_>>(),
        "next_cursor": next,
    })))
}

async fn get_delivery(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    Ok(Json(load_delivery(&state, claims.org, id).await?))
}

/// Re-queue a failed delivery. The event identity is unchanged, so a
/// receiver that already processed it can drop the repeat.
async fn retry_delivery(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "operator"])?;
    let updated = sqlx::query(
        "UPDATE notification_deliveries SET status = 'pending', next_attempt_at = now(), updated_at = now()
         WHERE id = $1 AND org_id = $2 AND status = 'failed'",
    )
    .bind(id)
    .bind(claims.org)
    .execute(&state.db)
    .await?
    .rows_affected();
    if updated == 0 {
        load_delivery(&state, claims.org, id).await?;
        return Err(ApiError::Conflict(
            "only a failed delivery can be retried".into(),
        ));
    }
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "notification_delivery",
        Some(id.to_string()),
        "retry",
        None,
        None,
    )
    .await?;
    Ok(Json(load_delivery(&state, claims.org, id).await?))
}

// ---------------------------------------------------------------------------
// SLA targets
// ---------------------------------------------------------------------------

async fn list_sla_targets(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<Value>> {
    require_role(&claims, READ_ROLES)?;
    let rows: Vec<(String, i32, DateTime<Utc>, Option<String>)> = sqlx::query_as(
        "SELECT s.template_key, s.target_seconds, s.updated_at,
                (SELECT name FROM rule_templates rt WHERE rt.org_id = s.org_id AND rt.template_key = s.template_key
                 ORDER BY version DESC LIMIT 1)
         FROM template_sla_targets s WHERE s.org_id = $1 ORDER BY s.template_key",
    )
    .bind(claims.org)
    .fetch_all(&state.db)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|(key, secs, at, name)| {
            json!({"template_key": key, "template_name": name, "target_seconds": secs,
                   "target_minutes": secs / 60, "updated_at": at})
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
pub struct SlaInput {
    pub target_minutes: i32,
}

async fn put_sla_target(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(template_key): Path<String>,
    Json(req): Json<SlaInput>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    if !(1..=43_200).contains(&req.target_minutes) {
        return Err(ApiError::BadRequest(
            "target_minutes must be between 1 and 43200 (30 days)".into(),
        ));
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM rule_templates WHERE org_id = $1 AND template_key = $2)",
    )
    .bind(claims.org)
    .bind(&template_key)
    .fetch_one(&state.db)
    .await?;
    if !exists {
        return Err(ApiError::NotFound);
    }
    let secs = req.target_minutes * 60;
    sqlx::query(
        "INSERT INTO template_sla_targets (org_id, template_key, target_seconds, updated_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (org_id, template_key) DO UPDATE SET target_seconds = $3, updated_by = $4, updated_at = now()",
    )
    .bind(claims.org)
    .bind(&template_key)
    .bind(secs)
    .bind(claims.sub.parse::<i64>().ok())
    .execute(&state.db)
    .await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "template_sla_target",
        Some(template_key.clone()),
        "set",
        None,
        Some(&json!({"target_seconds": secs})),
    )
    .await?;
    Ok(Json(json!({
        "template_key": template_key, "target_seconds": secs, "target_minutes": req.target_minutes,
    })))
}

async fn delete_sla_target(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(template_key): Path<String>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    let n = sqlx::query("DELETE FROM template_sla_targets WHERE org_id = $1 AND template_key = $2")
        .bind(claims.org)
        .bind(&template_key)
        .execute(&state.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "template_sla_target",
        Some(template_key.clone()),
        "delete",
        None,
        None,
    )
    .await?;
    Ok(Json(json!({ "deleted": template_key })))
}
