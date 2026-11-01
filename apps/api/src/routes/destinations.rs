//! `POST /destinations/test` (DEF-013): check a destination's reachability
//! and credentials before a job runs, without creating anything there.
//!
//! The orchestrator does the outbound work (one HTTP and auth
//! implementation, the same egress guard as real calls): an OAuth2
//! destination runs only its token request; any other destination gets a
//! HEAD (GET when HEAD is not allowed) with its auth header.

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_role, AuthUser};
use crate::routes::templates::validate_auth;
use crate::rule_template_types::Auth;
use crate::security::audit::record_audit;
use crate::state::AppState;

const MAX_HEADERS: usize = 50;

pub fn router() -> Router<AppState> {
    Router::new().route("/destinations/test", post(test_destination))
}

#[derive(Deserialize)]
pub struct TestRequest {
    pub destination: DestinationIn,
}

#[derive(Deserialize)]
pub struct DestinationIn {
    pub url: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub auth: Option<Auth>,
    /// Static headers: plain strings or `{"$literal": "…"}`. Per-row
    /// values (`$from`, `$fromResponse`, …) are skipped.
    #[serde(default)]
    pub headers: Option<Map<String, Value>>,
}

/// The probe sent to the orchestrator, after validation.
pub(crate) fn probe_body(d: &DestinationIn, allow_private: bool) -> Result<Value, String> {
    let url = d.url.trim();
    let parsed = url::Url::parse(url).map_err(|e| format!("url: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("url must be an absolute http(s) URL".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("url must not embed credentials; use auth with a destination secret".into());
    }
    let method = d.method.as_deref().unwrap_or("POST").to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(format!("method {method:?} is not supported"));
    }
    if let Some(auth) = &d.auth {
        validate_auth(auth, allow_private)?;
    }
    let mut headers = Map::new();
    if let Some(given) = &d.headers {
        if given.len() > MAX_HEADERS {
            return Err(format!("at most {MAX_HEADERS} headers"));
        }
        for (name, value) in given {
            let valid_name = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
            if !valid_name {
                return Err(format!("header name {name:?} is not valid"));
            }
            let literal = match value {
                Value::String(s) => Some(s.as_str()),
                Value::Object(o) => o.get("$literal").and_then(Value::as_str),
                _ => None,
            };
            if let Some(v) = literal {
                headers.insert(name.clone(), Value::String(v.to_string()));
            }
        }
    }
    let mut body = json!({"url": url, "method": method, "headers": headers});
    if let Some(auth) = &d.auth {
        body["auth"] = serde_json::to_value(auth).map_err(|e| e.to_string())?;
    }
    Ok(body)
}

/// `POST /destinations/test` → `{ok, status, message, details?}`.
async fn test_destination(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Json(req): Json<TestRequest>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, &["admin", "editor"])?;
    let allow_private = crate::notifications::config().allow_private;
    let body = probe_body(&req.destination, allow_private).map_err(ApiError::BadRequest)?;
    let result = state
        .temporal
        .test_destination(claims.org, &body)
        .await
        .map_err(|e| ApiError::External(format!("test connection: {e}")))?;

    // Audit what was checked and the verdict; never a value, never the
    // URL's query string.
    let parsed = url::Url::parse(req.destination.url.trim()).ok();
    let target = parsed.as_ref().map(|u| {
        format!(
            "{}://{}{}",
            u.scheme(),
            u.host_str().unwrap_or(""),
            u.path()
        )
    });
    let auth = req.destination.auth.as_ref();
    let after = json!({
        "target": target,
        "auth_type": auth.map(|a| serde_json::to_value(&a.auth_type).unwrap_or(Value::Null)),
        "secret_ref": auth.and_then(|a| a.secret_ref.clone()),
        "ok": result.get("ok").cloned().unwrap_or(Value::Bool(false)),
        "status": result.get("status").cloned().unwrap_or(Value::Null),
    });
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "destination",
        parsed.and_then(|u| u.host_str().map(str::to_string)),
        "test_connection",
        None,
        Some(&after),
    )
    .await?;
    Ok(Json(json!({
        "ok": result.get("ok").and_then(Value::as_bool).unwrap_or(false),
        "status": result.get("status").and_then(Value::as_i64).unwrap_or(0),
        "message": result.get("message").and_then(Value::as_str).unwrap_or(""),
        "details": result.get("details").cloned().unwrap_or(Value::Null),
    })))
}

#[cfg(test)]
mod tests {
    use super::{probe_body, DestinationIn};
    use serde_json::json;

    fn dest(v: serde_json::Value) -> DestinationIn {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn keeps_static_headers_and_auth() {
        let body = probe_body(
            &dest(json!({"url": "https://api.example.com/v1/contacts", "method": "post",
                "auth": {"type": "bearer", "secretRef": "crm_token"},
                "headers": {"X-Tenant": "acme", "X-Lit": {"$literal": "1"}, "X-Row": {"$from": "id"}}})),
            false,
        )
        .unwrap();
        assert_eq!(body["method"], "POST");
        assert_eq!(body["headers"], json!({"X-Tenant": "acme", "X-Lit": "1"}));
        assert_eq!(
            body["auth"],
            json!({"type": "bearer", "secretRef": "crm_token"})
        );
    }

    #[test]
    fn rejects_bad_input() {
        for (d, needle) in [
            (json!({"url": "ftp://x/y"}), "http(s)"),
            (json!({"url": "nope"}), "url"),
            (json!({"url": "https://u:p@x/y"}), "credentials"),
            (json!({"url": "https://x/y", "method": "TRACE"}), "method"),
            (
                json!({"url": "https://x/y", "auth": {"type": "bearer"}}),
                "secretRef",
            ),
            (
                json!({"url": "https://x/y", "auth": {"type": "oauth2_client", "secretRef": "s",
                    "clientId": "c"}}),
                "tokenUrl",
            ),
            (
                json!({"url": "https://x/y", "auth": {"type": "oauth2_client", "secretRef": "s",
                    "clientId": "c", "tokenUrl": "http://idp/t"}}),
                "https",
            ),
            (
                json!({"url": "https://x/y", "headers": {"bad name": "v"}}),
                "header name",
            ),
        ] {
            let err = probe_body(&dest(d.clone()), false).unwrap_err();
            assert!(err.contains(needle), "{d}: {err}");
        }
    }
}
