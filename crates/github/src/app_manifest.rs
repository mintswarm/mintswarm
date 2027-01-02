//! The manifest flow's host calls. [`convert_manifest`] turns the code GitHub's redirect carries
//! into the created App's identifiers, secrets, permissions and events, with
//! `POST /app-manifests/{code}/conversions`. [`public_app`] tells, with no credential, whether a
//! public App holds a slug. [`authenticated_app`] reads an App's own record with `GET /app` under
//! a JWT its client id issues, and [`set_webhook_secret`] sets only its webhook secret with
//! `PATCH /app/hook/config`.
//!
//! Every call is made once with no retry. The conversion takes no credential: the code is
//! single-use and expires an hour after GitHub issues it, so sending it again after an ambiguous
//! failure could find it spent. The code is a [`ManifestCode`] and every secret the answer holds a
//! [`SecretBytes`], all with a redacted `Debug`. No [`ConversionError`] or [`AppCallError`]
//! carries the code, a key, a JWT, a secret or GitHub's own text: each names the endpoint only as
//! its template.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde_json::{Value, json};

use crate::identity::valid_slug;
use crate::jwt::sign_jwt;
use crate::secret::SecretBytes;
use crate::token::{CONNECT_TIMEOUT, REQUEST_TIMEOUT};

/// The conversion endpoint as every error names it, with the code left as its template.
pub const CONVERSION_ENDPOINT: &str = "POST /app-manifests/{code}/conversions";

/// The public App read, as [`public_app`] names it.
pub const PUBLIC_APP_ENDPOINT: &str = "GET /apps/{app_slug}";

/// The App's own read under its JWT, as [`AppCallError`] names it.
pub const APP_ENDPOINT: &str = "GET /app";

/// The App's webhook configuration write, as [`AppCallError`] names it.
pub const HOOK_CONFIG_ENDPOINT: &str = "PATCH /app/hook/config";

/// An App's permissions, each name with its access (`read` or `write`), in name order.
pub type AppPermissions = BTreeMap<String, String>;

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

/// A created App, as the conversion answers: its identifiers, its secrets, and the permissions and
/// events GitHub gave it. Its `Debug` shows the identifiers only.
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
    /// The permissions and events GitHub created the App with, or `None` when the answer lists
    /// them in another shape: the App and its secrets are kept all the same, since a code
    /// converts once.
    pub grants: Option<Grants>,
}

/// The permissions and events of an App, as GitHub lists them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grants {
    /// The permissions; empty when the answer lists none.
    pub permissions: AppPermissions,
    /// The events; empty when the answer lists none.
    pub events: Vec<String>,
}

impl Grants {
    /// The `permissions` and `events` of an App record `body`, as GitHub's answers list them,
    /// each empty when absent or `null`; `None` when either has another shape.
    pub fn from_record(body: &Value) -> Option<Self> {
        grants(body)
    }
}

impl fmt::Debug for ConvertedApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConvertedApp")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("client_id", &self.client_id)
            .field("owner", &self.owner)
            .field("grants", &self.grants)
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
    let http = http().ok_or(ConversionError::Transport)?;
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
    let owner = owner_of(body)?;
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
        grants: grants(body),
    })
}

/// The `permissions` and `events` of an App record `body`, each empty when absent or `null`;
/// `None` when either has another shape.
fn grants(body: &Value) -> Option<Grants> {
    let permissions = match body.get("permissions") {
        None | Some(Value::Null) => AppPermissions::new(),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(name, access)| Some((name.clone(), access.as_str()?.to_owned())))
            .collect::<Option<_>>()?,
        Some(_) => return None,
    };
    let events = match body.get("events") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|event| event.as_str().map(str::to_owned))
            .collect::<Option<_>>()?,
        Some(_) => return None,
    };
    Some(Grants {
        permissions,
        events,
    })
}

/// The owner of an App record `body`.
fn owner_of(body: &Value) -> Option<AppOwner> {
    let owner = body.get("owner")?;
    Some(AppOwner {
        login: owner.get("login")?.as_str()?.to_owned(),
        kind: owner.get("type")?.as_str()?.to_owned(),
    })
}

/// The HTTP client every call here builds: bounded connect and request times, no retry.
fn http() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .ok()
}

/// What `GET /apps/{app_slug}` with no credential says of a slug.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicApp {
    /// A 200: a public App holds the slug, so GitHub would refuse the name.
    Taken,
    /// A 404: no public App holds it. A private App, or a renamed App's held slug, may still.
    FreeOrPrivate,
    /// Any other answer, or none: the slug was not checked. The status when GitHub answered.
    Unchecked {
        /// GitHub's status, `None` when no answer was read or the slug is not one.
        status: Option<u16>,
    },
}

/// Reads `GET {api_base}/apps/{slug}` once with no credential and no retry, and tells whether a
/// public App holds `slug`. A `slug` that is not letters, digits and `-` is never sent.
pub async fn public_app(api_base: &str, slug: &str) -> PublicApp {
    let unchecked = PublicApp::Unchecked { status: None };
    if !valid_slug(slug) {
        return unchecked;
    }
    let Some(http) = http() else {
        return unchecked;
    };
    let url = format!("{}/apps/{slug}", api_base.trim_end_matches('/'));
    let Ok(response) = http
        .get(url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "mintswarm")
        .send()
        .await
    else {
        return unchecked;
    };
    let status = response.status().as_u16();
    tracing::debug!(
        endpoint = PUBLIC_APP_ENDPOINT,
        status,
        "public App read answered"
    );
    match status {
        200 => PublicApp::Taken,
        404 => PublicApp::FreeOrPrivate,
        status => PublicApp::Unchecked {
            status: Some(status),
        },
    }
}

/// An App's own record, as `GET /app` under its JWT answers: its identifiers, owner,
/// permissions and events. It holds no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedApp {
    /// The App's numeric id.
    pub id: u64,
    /// The App's slug.
    pub slug: String,
    /// The App's OAuth client id.
    pub client_id: String,
    /// The account that owns the App.
    pub owner: AppOwner,
    /// The App's permissions.
    pub permissions: AppPermissions,
    /// The App's events.
    pub events: Vec<String>,
}

/// Why a call under the App's JWT failed. No variant carries the key, the JWT, a secret or
/// GitHub's own text: each names its endpoint as a template.
#[derive(Debug, thiserror::Error)]
pub enum AppCallError {
    /// The key is not an RSA private key in PEM, or no JWT could be signed with it; nothing was
    /// sent.
    #[error("the App's key is not an RSA private key in PEM")]
    Key,
    /// GitHub refused the call, with a 401 for a key that is not one of the App's.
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
    /// The answer is not what this client expects.
    #[error("{endpoint}: malformed answer")]
    Malformed {
        /// The endpoint's template.
        endpoint: &'static str,
    },
}

/// The bearer value of a JWT issued by `client_id` and signed with `key`, now.
fn bearer(client_id: &str, key: &SecretBytes) -> Result<String, AppCallError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AppCallError::Key)?
        .as_secs();
    let jwt = sign_jwt(client_id, key, now).map_err(|_| AppCallError::Key)?;
    Ok(format!("Bearer {}", jwt.expose()))
}

/// Reads the App's own record with `GET {api_base}/app`, once with no retry, under a JWT issued by
/// `client_id` and signed with `key`.
///
/// # Errors
///
/// [`AppCallError::Key`] before any request when `key` cannot sign, [`AppCallError::Refused`]
/// with GitHub's status for an answer that is not a success, [`AppCallError::Transport`] when the
/// request cannot be sent or its answer read, and [`AppCallError::Malformed`] for a success that
/// is not an App record.
pub async fn authenticated_app(
    api_base: &str,
    client_id: &str,
    key: &SecretBytes,
) -> Result<AuthenticatedApp, AppCallError> {
    const ENDPOINT: &str = APP_ENDPOINT;
    let authorization = bearer(client_id, key)?;
    let http = http().ok_or(AppCallError::Transport { endpoint: ENDPOINT })?;
    let response = http
        .get(format!("{}/app", api_base.trim_end_matches('/')))
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "mintswarm")
        .header(AUTHORIZATION, authorization)
        .send()
        .await
        .map_err(|_| AppCallError::Transport { endpoint: ENDPOINT })?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|_| AppCallError::Transport { endpoint: ENDPOINT })?;
    tracing::debug!(
        endpoint = ENDPOINT,
        status = status.as_u16(),
        "App read answered"
    );
    if !status.is_success() {
        return Err(AppCallError::Refused {
            endpoint: ENDPOINT,
            status: status.as_u16(),
        });
    }
    let malformed = || AppCallError::Malformed { endpoint: ENDPOINT };
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| malformed())?;
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
    };
    let Grants {
        permissions,
        events,
    } = grants(&body).ok_or_else(malformed)?;
    Ok(AuthenticatedApp {
        id: body
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .ok_or_else(malformed)?,
        slug: text("slug").ok_or_else(malformed)?,
        client_id: text("client_id").ok_or_else(malformed)?,
        owner: owner_of(&body).ok_or_else(malformed)?,
        permissions,
        events,
    })
}

/// Sets only the App's webhook secret to `secret` with `PATCH {api_base}/app/hook/config`, once with
/// no retry, under a JWT issued by `client_id` and signed with `key`. The body holds `secret` alone,
/// so the hook's URL and content type stay as they are.
///
/// # Errors
///
/// As [`authenticated_app`]'s, with the endpoint `PATCH /app/hook/config`; an answer's body is not
/// read.
pub async fn set_webhook_secret(
    api_base: &str,
    client_id: &str,
    key: &SecretBytes,
    secret: &SecretBytes,
) -> Result<(), AppCallError> {
    const ENDPOINT: &str = HOOK_CONFIG_ENDPOINT;
    let authorization = bearer(client_id, key)?;
    let secret = std::str::from_utf8(secret.expose()).map_err(|_| AppCallError::Key)?;
    let http = http().ok_or(AppCallError::Transport { endpoint: ENDPOINT })?;
    let response = http
        .patch(format!(
            "{}/app/hook/config",
            api_base.trim_end_matches('/')
        ))
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "mintswarm")
        .header(AUTHORIZATION, authorization)
        .header(CONTENT_TYPE, "application/json")
        .body(json!({ "secret": secret }).to_string())
        .send()
        .await
        .map_err(|_| AppCallError::Transport { endpoint: ENDPOINT })?;
    let status = response.status();
    tracing::debug!(
        endpoint = ENDPOINT,
        status = status.as_u16(),
        "webhook configuration write answered"
    );
    if status.is_success() {
        Ok(())
    } else {
        Err(AppCallError::Refused {
            endpoint: ENDPOINT,
            status: status.as_u16(),
        })
    }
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
