//! Sending a rendered message: signed webhook, Slack-compatible incoming
//! webhook, or SMTP email.
//!
//! Egress: webhook and Slack targets must be https (http only when private
//! destinations are allowed), are resolved once, refused when they resolve to
//! a private/loopback/link-local address unless `ALLOW_PRIVATE_DESTINATIONS`
//! is on, and the connection is pinned to the checked address so DNS cannot
//! change between check and use. Redirects are not followed. Error strings
//! never include the target URL (a Slack URL is itself a credential).

use std::net::SocketAddr;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::message::{slack_body, Message};
use super::SmtpConfig;
use crate::routes::specs::ip_is_private;

/// Outcome of one send attempt that did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// Worth retrying (network error, timeout, 408/425/429/5xx).
    Retryable {
        status: Option<u16>,
        message: String,
    },
    /// Will not succeed on retry (refused target, 4xx, bad configuration).
    Permanent {
        status: Option<u16>,
        message: String,
    },
}

impl SendError {
    pub fn status(&self) -> Option<u16> {
        match self {
            SendError::Retryable { status, .. } | SendError::Permanent { status, .. } => *status,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            SendError::Retryable { message, .. } | SendError::Permanent { message, .. } => message,
        }
    }
    fn permanent(message: impl Into<String>) -> Self {
        SendError::Permanent {
            status: None,
            message: message.into(),
        }
    }
    fn retryable(message: impl Into<String>) -> Self {
        SendError::Retryable {
            status: None,
            message: message.into(),
        }
    }
}

/// Signature header value: `t=<unix seconds>,v1=<hex HMAC-SHA256>` over
/// `"<t>.<body>"`.
pub fn signature(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!(
        "t={timestamp},v1={}",
        hex::encode(mac.finalize().into_bytes())
    )
}

/// Validate a webhook/Slack URL's shape (no network). Used when a channel is
/// saved and again before each send.
pub fn check_url_shape(raw: &str, allow_private: bool) -> Result<url::Url, String> {
    let url = url::Url::parse(raw).map_err(|e| format!("invalid url: {e}"))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_private => {}
        "http" => return Err("url must use https".into()),
        _ => return Err("url must be http(s)".into()),
    }
    if url.host_str().is_none() {
        return Err("url has no host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url must not embed credentials".into());
    }
    Ok(url)
}

/// Resolve the target and enforce the private-address policy. Returns the
/// address to pin the connection to.
async fn resolve_checked(url: &url::Url, allow_private: bool) -> Result<SocketAddr, SendError> {
    let host = url
        .host_str()
        .ok_or_else(|| SendError::permanent("url has no host"))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| SendError::retryable(format!("cannot resolve {host}: {e}")))?
        .collect();
    let first = *addrs
        .first()
        .ok_or_else(|| SendError::retryable(format!("{host} resolved to no address")))?;
    if !allow_private && addrs.iter().any(|a| ip_is_private(a.ip())) {
        return Err(SendError::permanent(format!(
            "{host} resolves to a private or internal address; refused by egress policy"
        )));
    }
    Ok(first)
}

async fn post_json(
    raw_url: &str,
    body: Vec<u8>,
    headers: Vec<(&'static str, String)>,
    timeout: Duration,
    allow_private: bool,
) -> Result<u16, SendError> {
    let url = check_url_shape(raw_url, allow_private).map_err(SendError::permanent)?;
    let addr = resolve_checked(&url, allow_private).await?;
    let host = url.host_str().unwrap_or_default().to_string();
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve(&host, addr)
        .build()
        .map_err(|e| SendError::permanent(format!("http client: {}", e.without_url())))?;
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .header("user-agent", "migration-platform-notifier/1");
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.body(body).send().await.map_err(|e| {
        let kind = if e.is_timeout() {
            "timed out"
        } else if e.is_connect() {
            "connection failed"
        } else {
            "request failed"
        };
        SendError::retryable(format!("{kind}: {}", e.without_url()))
    })?;
    let status = resp.status().as_u16();
    match status {
        200..=299 => Ok(status),
        408 | 425 | 429 | 500..=599 => Err(SendError::Retryable {
            status: Some(status),
            message: format!("receiver answered HTTP {status}"),
        }),
        300..=399 => Err(SendError::Permanent {
            status: Some(status),
            message: format!("receiver answered HTTP {status} (redirects are not followed)"),
        }),
        _ => Err(SendError::Permanent {
            status: Some(status),
            message: format!("receiver answered HTTP {status}"),
        }),
    }
}

/// Generic webhook: JSON body, HMAC signature when a signing secret is set,
/// and the event identity in headers so receivers can deduplicate.
#[allow(clippy::too_many_arguments)]
pub async fn send_webhook(
    url: &str,
    signing_secret: Option<&[u8]>,
    msg: &Message,
    event_id: &str,
    event_type: &str,
    attempt: i32,
    timeout: Duration,
    allow_private: bool,
) -> Result<u16, SendError> {
    let body = serde_json::to_vec(&msg.webhook_body)
        .map_err(|e| SendError::permanent(format!("encode body: {e}")))?;
    let ts = chrono::Utc::now().timestamp();
    let mut headers = vec![
        ("x-mp-event-id", event_id.to_string()),
        ("x-mp-event-type", event_type.to_string()),
        ("x-mp-delivery-attempt", attempt.to_string()),
        ("x-mp-timestamp", ts.to_string()),
    ];
    if let Some(secret) = signing_secret {
        headers.push(("x-mp-signature", signature(secret, ts, &body)));
    }
    post_json(url, body, headers, timeout, allow_private).await
}

/// Slack-compatible incoming webhook (also accepted by Mattermost and
/// Rocket.Chat). The URL is the credential and comes from an encrypted
/// secret.
pub async fn send_slack(
    url: &str,
    msg: &Message,
    timeout: Duration,
    allow_private: bool,
) -> Result<u16, SendError> {
    let body = serde_json::to_vec(&slack_body(msg))
        .map_err(|e| SendError::permanent(format!("encode body: {e}")))?;
    post_json(url, body, vec![], timeout, allow_private).await
}

/// Parse a recipient address; used when a channel is saved.
pub fn check_email(addr: &str) -> Result<(), String> {
    addr.parse::<lettre::message::Mailbox>()
        .map(|_| ())
        .map_err(|e| format!("invalid email address {addr:?}: {e}"))
}

pub async fn send_email(
    smtp: &SmtpConfig,
    recipients: &[String],
    msg: &Message,
    event_id: &str,
    timeout: Duration,
) -> Result<u16, SendError> {
    use lettre::message::header::ContentType;
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

    if recipients.is_empty() {
        return Err(SendError::permanent("the channel has no recipients"));
    }
    let from = smtp
        .from
        .parse::<lettre::message::Mailbox>()
        .map_err(|e| SendError::permanent(format!("SMTP_FROM is invalid: {e}")))?;
    let mut builder = lettre::Message::builder()
        .from(from)
        .subject(msg.title.clone())
        .message_id(Some(format!("<{event_id}@migration-platform>")));
    for r in recipients {
        let to = r
            .parse::<lettre::message::Mailbox>()
            .map_err(|e| SendError::permanent(format!("invalid recipient: {e}")))?;
        builder = builder.to(to);
    }
    let mail = builder
        .header(ContentType::TEXT_PLAIN)
        .body(format!("{}\n\nEvent ID: {event_id}\n", msg.text))
        .map_err(|e| SendError::permanent(format!("build email: {e}")))?;

    let transport = match smtp.security.as_str() {
        "none" => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&smtp.host),
        "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&smtp.host)
            .map_err(|e| SendError::permanent(format!("SMTP TLS setup: {e}")))?,
        _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&smtp.host)
            .map_err(|e| SendError::permanent(format!("SMTP STARTTLS setup: {e}")))?,
    };
    let mut transport = transport.port(smtp.port).timeout(Some(timeout));
    if let (Some(user), Some(pass)) = (&smtp.username, &smtp.password) {
        transport = transport.credentials(Credentials::new(user.clone(), pass.clone()));
    }
    let transport = transport.build();
    match transport.send(mail).await {
        Ok(resp) => Ok(resp.code().into()),
        Err(e) if e.is_permanent() => Err(SendError::Permanent {
            status: e.status().map(u16::from),
            message: format!("SMTP refused the message: {e}"),
        }),
        Err(e) => Err(SendError::Retryable {
            status: e.status().map(u16::from),
            message: format!("SMTP send failed: {e}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_is_stable_hmac_sha256() {
        // HMAC-SHA256(key="secret", "1700000000.{}")
        let sig = signature(b"secret", 1_700_000_000, b"{}");
        assert!(sig.starts_with("t=1700000000,v1="));
        assert_eq!(sig.len(), "t=1700000000,v1=".len() + 64);
        assert_eq!(sig, signature(b"secret", 1_700_000_000, b"{}"));
        assert_ne!(sig, signature(b"other", 1_700_000_000, b"{}"));
    }

    #[test]
    fn url_shape_rules() {
        assert!(check_url_shape("https://hooks.example.test/x", false).is_ok());
        assert!(check_url_shape("http://hooks.example.test/x", false).is_err());
        assert!(check_url_shape("http://127.0.0.1:9/x", true).is_ok());
        assert!(check_url_shape("ftp://x.test/", true).is_err());
        assert!(check_url_shape("https://u:p@x.test/", false).is_err());
        assert!(check_url_shape("not a url", false).is_err());
    }

    #[tokio::test]
    async fn private_targets_are_refused_without_the_switch() {
        let url = check_url_shape("https://127.0.0.1:1/hook", false).unwrap();
        let err = resolve_checked(&url, false).await.unwrap_err();
        assert!(matches!(err, SendError::Permanent { .. }), "{err:?}");
        assert!(resolve_checked(&url, true).await.is_ok());
    }

    #[test]
    fn email_addresses_are_validated() {
        assert!(check_email("ops@example.test").is_ok());
        assert!(check_email("Ops <ops@example.test>").is_ok());
        assert!(check_email("not-an-address").is_err());
    }
}
