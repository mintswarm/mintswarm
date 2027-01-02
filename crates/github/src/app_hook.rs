//! An App's own webhook configuration, read with [`read_hook_config`] and changed with
//! [`update_hook_config`], `GET` and `PATCH /app/hook/config`, each signed with that App's JWT.
//!
//! Each call is one request with no retry, with the timeouts of the token client. The update
//! sends the fields GitHub documents for the endpoint, `url`, `content_type`, `secret` and
//! `insecure_ssl`: the endpoint has no field that marks a webhook active, so an inactive hook
//! stays inactive (R22). GitHub answers both calls with the secret masked, and [`HookConfig`]
//! never keeps it. No [`HookConfigError`] carries a URL, a secret, the JWT or GitHub's own text:
//! each names the endpoint only as its template.

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde_json::{Value, json};

use crate::secret::{SecretBytes, Token};
use crate::token::{CONNECT_TIMEOUT, REQUEST_TIMEOUT};

/// The read endpoint as every error names it.
pub const HOOK_CONFIG_READ: &str = "GET /app/hook/config";
/// The update endpoint as every error names it.
pub const HOOK_CONFIG_UPDATE: &str = "PATCH /app/hook/config";

/// An App's webhook configuration as GitHub reports it, without its secret, which GitHub masks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookConfig {
    /// The URL GitHub posts the App's webhooks to, empty when none is set.
    pub url: String,
    /// The payload's media type, `json` or `form`, when GitHub reports one.
    pub content_type: Option<String>,
    /// `"0"` when GitHub checks the URL's TLS certificate and `"1"` when it does not, when
    /// GitHub reports it.
    pub insecure_ssl: Option<String>,
}

/// Why a hook-config call failed. No variant carries a URL, a secret, the JWT or GitHub's text.
#[derive(Debug, thiserror::Error)]
pub enum HookConfigError {
    /// GitHub answered with a status that is not a success.
    #[error("{endpoint}: refused with status {status}")]
    Refused {
        /// The endpoint's template.
        endpoint: &'static str,
        /// The HTTP status.
        status: u16,
    },
    /// The request could not be sent, or its answer not read.
    #[error("{endpoint}: transport error")]
    Transport {
        /// The endpoint's template.
        endpoint: &'static str,
    },
    /// The answer is not the hook configuration this client expects, or an update's answer does
    /// not hold the URL sent.
    #[error("{endpoint}: malformed answer")]
    Malformed {
        /// The endpoint's template.
        endpoint: &'static str,
    },
    /// The webhook secret is not UTF-8 text, so it cannot be sent; nothing was sent.
    #[error("the webhook secret is not UTF-8 text")]
    SecretNotText,
}

/// The App's hook configuration, with `GET {api_base}/app/hook/config` signed with the App JWT
/// `jwt`, once, with no retry. A missing `url` reads as empty.
///
/// # Errors
///
/// [`HookConfigError::Refused`] for an answer that is not a success,
/// [`HookConfigError::Transport`] when the request cannot be sent or its answer read, and
/// [`HookConfigError::Malformed`] for a success whose body is not a hook configuration.
pub async fn read_hook_config(api_base: &str, jwt: &Token) -> Result<HookConfig, HookConfigError> {
    let body = call(api_base, jwt, HOOK_CONFIG_READ, None).await?;
    hook_config(&body).ok_or(HookConfigError::Malformed {
        endpoint: HOOK_CONFIG_READ,
    })
}

/// Sets the App's webhook URL to `url` and its secret to `secret`, with `PATCH
/// {api_base}/app/hook/config` signed with the App JWT `jwt`, once, with no retry. The body is
/// `{url, content_type: "json", secret, insecure_ssl: "0"}`; it has no `active` field, which the
/// endpoint does not take. Gives the configuration GitHub answers.
///
/// # Errors
///
/// [`HookConfigError::SecretNotText`] before any request when `secret` is not UTF-8,
/// [`HookConfigError::Refused`] for an answer that is not a success,
/// [`HookConfigError::Transport`] when the request cannot be sent or its answer read, and
/// [`HookConfigError::Malformed`] for a success whose body is not a hook configuration or whose
/// `url` is not `url`.
pub async fn update_hook_config(
    api_base: &str,
    jwt: &Token,
    url: &str,
    secret: &SecretBytes,
) -> Result<HookConfig, HookConfigError> {
    let secret =
        std::str::from_utf8(secret.expose()).map_err(|_| HookConfigError::SecretNotText)?;
    let body = json!({
        "url": url,
        "content_type": "json",
        "secret": secret,
        "insecure_ssl": "0",
    });
    let answer = call(api_base, jwt, HOOK_CONFIG_UPDATE, Some(&body)).await?;
    hook_config(&answer)
        .filter(|config| config.url == url)
        .ok_or(HookConfigError::Malformed {
            endpoint: HOOK_CONFIG_UPDATE,
        })
}

/// Sends `endpoint`'s one request, with `body` as JSON when given, and gives the answer's JSON.
async fn call(
    api_base: &str,
    jwt: &Token,
    endpoint: &'static str,
    body: Option<&Value>,
) -> Result<Value, HookConfigError> {
    let transport = || HookConfigError::Transport { endpoint };
    let http = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| transport())?;
    let url = format!("{}/app/hook/config", api_base.trim_end_matches('/'));
    let request = match body {
        Some(body) => http
            .patch(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string()),
        None => http.get(url),
    };
    let response = request
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "mintswarm")
        .header(AUTHORIZATION, format!("Bearer {}", jwt.expose()))
        .send()
        .await
        .map_err(|_| transport())?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(|_| transport())?;
    tracing::debug!(endpoint, status = status.as_u16(), "hook config answered");
    if !status.is_success() {
        return Err(HookConfigError::Refused {
            endpoint,
            status: status.as_u16(),
        });
    }
    serde_json::from_slice(&bytes).map_err(|_| HookConfigError::Malformed { endpoint })
}

/// The hook configuration in `body`, or `None` when it is not an object of the documented
/// fields' types. The secret is not read.
fn hook_config(body: &Value) -> Option<HookConfig> {
    let body = body.as_object()?;
    let text = |key: &str| match body.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    };
    let insecure_ssl = match body.get("insecure_ssl") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Number(number)) => Some(number.to_string()),
        Some(_) => return None,
    };
    Some(HookConfig {
        url: text("url")?.unwrap_or_default(),
        content_type: text("content_type")?,
        insecure_ssl,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{HookConfig, hook_config};

    #[test]
    fn a_config_is_read_without_its_secret() {
        let read = hook_config(&json!({
            "url": "https://example.test/hook",
            "content_type": "json",
            "insecure_ssl": "0",
            "secret": "********",
        }));
        assert_eq!(
            read,
            Some(HookConfig {
                url: "https://example.test/hook".to_owned(),
                content_type: Some("json".to_owned()),
                insecure_ssl: Some("0".to_owned()),
            })
        );
    }

    #[test]
    fn a_missing_url_reads_as_empty_and_a_number_as_text() {
        let read = hook_config(&json!({ "insecure_ssl": 0 })).expect("a config");
        assert_eq!(read.url, "");
        assert_eq!(read.content_type, None);
        assert_eq!(read.insecure_ssl.as_deref(), Some("0"));
    }

    #[test]
    fn a_field_of_the_wrong_type_is_malformed() {
        assert_eq!(hook_config(&json!({ "url": 1 })), None);
        assert_eq!(hook_config(&json!([])), None);
        assert_eq!(hook_config(&json!({ "insecure_ssl": true })), None);
    }
}
