//! The manifest flow's one host call: [`convert_manifest`] turns the code GitHub's redirect
//! carries into the created App's identifiers and secrets, with
//! `POST /app-manifests/{code}/conversions`.
//!
//! The call takes no credential, and is made once with no retry: the code is single-use and
//! expires an hour after GitHub issues it, so sending it again after an ambiguous failure could
//! find it spent. The code is a [`ManifestCode`] and every secret the answer holds a
//! [`SecretBytes`], all with a redacted `Debug`, and no [`ConversionError`] carries the code,
//! a secret or GitHub's own text: each names the endpoint only as its template.

use std::fmt;

use reqwest::header::{ACCEPT, USER_AGENT};
use serde_json::Value;

use crate::secret::SecretBytes;
use crate::token::{CONNECT_TIMEOUT, REQUEST_TIMEOUT};

/// The conversion endpoint as every error names it, with the code left as its template.
pub const CONVERSION_ENDPOINT: &str = "POST /app-manifests/{code}/conversions";

/// The longest code accepted.
const MAX_CODE_LEN: usize = 256;

/// A manifest flow's code, as GitHub's redirect carries it: a secret, since it converts once into
/// the App's keys. Its `Debug` is redacted and it has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct ManifestCode(String);

impl ManifestCode {
    /// The code `text`, when it is 1 to 256 ASCII letters, digits, `.`, `_` or `-`; `None`
    /// otherwise, so no other text reaches the request's path.
    pub fn new(text: &str) -> Option<Self> {
        let plain = !text.is_empty()
            && text.len() <= MAX_CODE_LEN
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        plain.then(|| Self(text.to_owned()))
    }

    /// The code itself, for the one request that sends it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ManifestCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ManifestCode(<redacted>)")
    }
}

/// The account that owns a created App.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppOwner {
    /// The account's login.
    pub login: String,
    /// The account's type, `Organization` or `User`.
    pub kind: String,
}

/// A created App, as the conversion answers: its identifiers and its secrets. Its `Debug` shows
/// the identifiers only.
#[derive(Clone)]
pub struct ConvertedApp {
    /// The App's numeric id.
    pub id: u64,
    /// The App's slug.
    pub slug: String,
    /// The App's OAuth client id, which is not secret.
    pub client_id: String,
    /// The account that owns the App.
    pub owner: AppOwner,
    /// The App's private key, in PEM, as GitHub sent it.
    pub pem: SecretBytes,
    /// The App's OAuth client secret.
    pub client_secret: SecretBytes,
    /// The App's webhook secret, `None` when GitHub sent none.
    pub webhook_secret: Option<SecretBytes>,
}

impl fmt::Debug for ConvertedApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConvertedApp")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("client_id", &self.client_id)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

/// Why a conversion failed. No variant carries the code, a secret or GitHub's own text.
#[derive(Debug, thiserror::Error)]
pub enum ConversionError {
    /// The code is not of the form a manifest code takes; nothing was sent.
    #[error("the manifest code is not of the form GitHub issues")]
    InvalidCode,
    /// GitHub refused the conversion, with a 404 for a spent or expired code.
    #[error("{CONVERSION_ENDPOINT}: refused with status {status}")]
    Refused {
        /// The HTTP status.
        status: u16,
    },
    /// The request could not be sent, or its answer not read.
    #[error("{CONVERSION_ENDPOINT}: transport error")]
    Transport,
    /// The answer is not the created App this client expects.
    #[error("{CONVERSION_ENDPOINT}: malformed answer")]
    Malformed,
}

/// Converts `code` into the created App with `POST {api_base}/app-manifests/{code}/conversions`,
/// once, with no credential and no retry.
///
/// # Errors
///
/// [`ConversionError::Refused`] with GitHub's status for any answer that is not a success,
/// [`ConversionError::Transport`] when the request cannot be sent or its answer read, and
/// [`ConversionError::Malformed`] for a success whose body is not a created App.
pub async fn convert_manifest(
    api_base: &str,
    code: &ManifestCode,
) -> Result<ConvertedApp, ConversionError> {
    let http = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| ConversionError::Transport)?;
    let url = format!(
        "{}/app-manifests/{}/conversions",
        api_base.trim_end_matches('/'),
        code.expose()
    );
    let response = http
        .post(url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "mintswarm")
        .send()
        .await
        .map_err(|_| ConversionError::Transport)?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|_| ConversionError::Transport)?;
    tracing::debug!(
        endpoint = CONVERSION_ENDPOINT,
        status = status.as_u16(),
        "manifest conversion answered"
    );
    if !status.is_success() {
        return Err(ConversionError::Refused {
            status: status.as_u16(),
        });
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| ConversionError::Malformed)?;
    converted(&body).ok_or(ConversionError::Malformed)
}

/// The created App in a conversion's answer `body`, or `None` when a field is missing.
fn converted(body: &Value) -> Option<ConvertedApp> {
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
    };
    let secret = |key: &str| text(key).map(|t| SecretBytes::new(t.as_bytes().to_vec()));
    let owner = body.get("owner")?;
    let owner = AppOwner {
        login: owner.get("login")?.as_str()?.to_owned(),
        kind: owner.get("type")?.as_str()?.to_owned(),
    };
    let webhook_secret = match body.get("webhook_secret") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) if t.is_empty() => None,
        Some(Value::String(_)) => secret("webhook_secret"),
        Some(_) => return None,
    };
    Some(ConvertedApp {
        id: body.get("id")?.as_u64().filter(|id| *id > 0)?,
        slug: text("slug")?.to_owned(),
        client_id: text("client_id")?.to_owned(),
        owner,
        pem: secret("pem")?,
        client_secret: secret("client_secret")?,
        webhook_secret,
    })
}

#[cfg(test)]
mod tests {
    use super::ManifestCode;

    #[test]
    fn a_code_is_plain_text_of_at_most_256_bytes() {
        assert!(ManifestCode::new("a1B2.c_d-e").is_some());
        assert!(ManifestCode::new(&"a".repeat(256)).is_some());
        for bad in ["", "a/b", "a b", "a?b", "../x", "é", &"a".repeat(257)] {
            assert!(ManifestCode::new(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_code_is_redacted() {
        let code = ManifestCode::new("visible-code").expect("a plain code");
        assert_eq!(format!("{code:?}"), "ManifestCode(<redacted>)");
    }
}
