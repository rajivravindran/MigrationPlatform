//! Bearer extraction + RBAC enforcement.
//!
//! A bearer credential is either a signed JWT (a person who logged in) or a
//! service-account API key (`mpk_…`, BL-009). Both end in the same
//! [`Claims`], so handlers and [`require_role`] do not care which it was;
//! an API key additionally needs the scope the route requires
//! ([`crate::security::api_keys::required_scope`]).

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;
use crate::security::{api_keys, Claims};
use crate::state::AppState;

pub struct AuthUser(pub Claims);

#[async_trait::async_trait]
impl FromRequestParts<AppState> for AuthUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(auth) = parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
        else {
            return Err((StatusCode::UNAUTHORIZED, "missing bearer token").into_response());
        };
        let Some(token) = auth.strip_prefix("Bearer ").map(str::trim) else {
            return Err((StatusCode::UNAUTHORIZED, "invalid bearer scheme").into_response());
        };
        if api_keys::looks_like_key(token) {
            let method = parts.method.as_str().to_string();
            let path = parts.uri.path().to_string();
            return match api_keys::authenticate(&state.db, token, &method, &path).await {
                Ok(claims) => Ok(AuthUser(claims)),
                Err(e) => Err(e.into_response()),
            };
        }
        match state.jwt.verify(token) {
            Ok(claims) => Ok(AuthUser(claims)),
            Err(_) => Err(ApiError::Unauthorized.into_response()),
        }
    }
}

/// Refuses API-key sessions: for routes a machine identity must never use
/// (managing service accounts and keys, people, credentials).
pub fn require_person(claims: &Claims) -> Result<(), ApiError> {
    if claims.is_person() {
        Ok(())
    } else {
        Err(ApiError::ForbiddenBecause(
            "this action needs a signed-in person, not an API key".into(),
        ))
    }
}

pub fn require_role(claims: &Claims, required: &[&str]) -> Result<(), ApiError> {
    if required.contains(&claims.role.as_str()) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}
