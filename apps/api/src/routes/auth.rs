use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::db::User;
use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::AuthUser;
use crate::security::audit::{record, AuditEntry};
use crate::security::passwords::verify_password;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/login", post(login))
        .route("/auth/me", get(me))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub token: String,
    pub role: String,
    pub org_id: i64,
    pub user_id: i64,
}

async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Json<LoginResponse>> {
    let user: Option<User> = sqlx::query_as(
        "SELECT id, org_id, email::text AS email, role::text AS role, password_hash, disabled, created_at, updated_at
         FROM users WHERE email = $1",
    )
    .bind(&req.email)
    .fetch_optional(&state.db)
    .await?;

    let Some(user) = user else {
        audit_failed_login(&state, None, &req.email, "unknown_user").await;
        return Err(ApiError::Unauthorized);
    };
    if user.disabled {
        audit_failed_login(&state, Some(&user), &req.email, "disabled").await;
        return Err(ApiError::Forbidden);
    }
    if !verify_password(&req.password, &user.password_hash)? {
        audit_failed_login(&state, Some(&user), &req.email, "wrong_password").await;
        return Err(ApiError::Unauthorized);
    }

    let token = state.jwt.issue(user.id, user.org_id, &user.role)?;
    record(
        &state.db,
        AuditEntry {
            org_id: user.org_id,
            actor: &user.id.to_string(),
            entity: "auth",
            entity_id: Some(user.id.to_string()),
            action: "login",
            after: Some(&json!({"email": user.email, "method": "password"})),
            ..Default::default()
        },
    )
    .await?;
    Ok(Json(LoginResponse {
        token,
        role: user.role,
        org_id: user.org_id,
        user_id: user.id,
    }))
}

/// Records a rejected sign-in: the email attempted and why, never the
/// password. The entry belongs to the account's organization; an email that
/// matches no account is recorded only when the installation has a single
/// organization (otherwise there is no organization to show it to). Failures
/// to record are logged, not returned, so they cannot change the response.
async fn audit_failed_login(state: &AppState, user: Option<&User>, email: &str, reason: &str) {
    let org = match user {
        Some(u) => Some(u.org_id),
        None => {
            sqlx::query_scalar::<_, i64>("SELECT min(id) FROM organizations HAVING count(*) = 1")
                .fetch_optional(&state.db)
                .await
                .ok()
                .flatten()
        }
    };
    let Some(org) = org else {
        tracing::warn!(reason, "failed sign-in for an unknown account");
        return;
    };
    let email: String = email.chars().take(254).collect();
    let result = record(
        &state.db,
        AuditEntry {
            org_id: org,
            actor: "anonymous",
            entity: "auth",
            entity_id: Some(email.clone()),
            action: "login_failed",
            after: Some(&json!({"email": email, "reason": reason})),
            actor_name: Some("unknown user".into()),
            actor_email: Some(email.clone()),
            actor_role: user.map(|u| u.role.clone()),
            ..Default::default()
        },
    )
    .await;
    if let Err(e) = result {
        tracing::error!(error = %e, "could not record a failed sign-in");
    }
}

#[derive(Serialize)]
pub struct MeResponse {
    pub id: i64,
    /// `null` for a service account (BL-009).
    pub email: Option<String>,
    pub org_id: i64,
    pub role: String,
    /// `person` or `service`.
    pub kind: String,
    /// The service account's name, for machine sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_account: Option<String>,
    /// The API key the request was authenticated with, for machine sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<i64>,
}

async fn me(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
) -> ApiResult<Json<MeResponse>> {
    let id: i64 = claims.sub.parse().map_err(|_| ApiError::Unauthorized)?;
    let row: Option<(Option<String>, String, Option<String>)> = sqlx::query_as(
        "SELECT u.email::text, u.account_kind, sa.name
           FROM users u LEFT JOIN service_accounts sa ON sa.user_id = u.id
          WHERE u.id = $1 AND u.org_id = $2",
    )
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?;
    let Some((email, kind, service_account)) = row else {
        // Token is valid but the user has been deleted since it was issued.
        return Err(ApiError::Unauthorized);
    };
    Ok(Json(MeResponse {
        id,
        email,
        org_id: claims.org,
        role: claims.role,
        kind,
        service_account,
        api_key_id: claims.api_key_id,
    }))
}
