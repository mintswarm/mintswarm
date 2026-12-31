//! The plane's client of one OpenID Connect issuer: discovery, the JWKS, the authorise URL, the
//! token endpoint's code exchange and device-code poll, the device authorisation request, and the
//! ID token's checks.
//!
//! - **The HTTP client.** [`IssuerHttp`] reaches every issuer with one request timeout and one
//!   cap on the size of a response body, and follows no redirect.
//! - **Discovery.** [`Issuer::metadata`] reads `<issuer>/.well-known/openid-configuration` on
//!   first use and keeps it. The metadata's `issuer` must equal the configured one byte for byte,
//!   and every endpoint it names must be `https`, or `http` on a loopback host; otherwise the
//!   login is [`AuthError::Misconfigured`], naming the metadata key and `providers.<id>.issuer`.
//! - **A fresh sign-in.** With `fresh`, [`Issuer::authorise_url`] and [`Issuer::start_device`]
//!   also send `prompt=login` and `max_age=0`, so the issuer authenticates the person again and
//!   states when in the ID token's `auth_time`; a login sends neither.
//! - **The JWKS.** Kept after its first read, and read again once when an ID token names a key
//!   it does not hold. A key of a kind the plane cannot verify with, or one for encryption only,
//!   is left out.
//! - **The ID token.** [`Issuer::verify_id_token`] takes the key by the token's `kid`, fixes the
//!   algorithm from that key's type and `alg`, and refuses a token whose header names another;
//!   only asymmetric algorithms are accepted. It then checks `iss`, `aud`, `azp`, `exp` and `nbf`
//!   with 60 seconds of leeway, `sub`, and on the code flows `nonce`. Any failure is
//!   [`AuthError::WrongCredentials`], with one warning line naming the failed check, never the
//!   token.
//!
//! No error, `Debug` output or log carries a code, a verifier, a device code, a token or the
//! client secret.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, Jwk, KeyAlgorithm, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use mintswarm_config::OidcSettings;
use mintswarm_domain::ids::ProviderId;
use reqwest::Url;
use serde_json::{Map, Value};
use tokio::sync::Mutex;

use crate::ext::AuthError;

/// How long one request to an issuer may take, connecting included.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest response body read from an issuer, in bytes.
pub const DEFAULT_MAX_BODY: usize = 256 * 1024;
/// The leeway on `exp` and `nbf`.
pub const LEEWAY: Duration = Duration::from_secs(60);
/// What a fresh sign-in adds to the authorise request and the device authorisation request: the
/// person signs in again, and the ID token states when in `auth_time` (OpenID Connect Core 1.0,
/// section 3.1.2.1).
const FRESH_PARAMETERS: [(&str, &str); 2] = [("prompt", "login"), ("max_age", "0")];
/// What a `slow_down` adds to the interval (RFC 8628, section 3.5).
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);
/// The interval of a device grant that names none (RFC 8628, section 3.2).
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
/// The message of an issuer that cannot be reached or did not answer as OpenID Connect says.
pub(crate) const ISSUER_UNAVAILABLE: &str = "the OpenID Connect issuer could not be reached";

/// The HTTP client every issuer is reached with: one request timeout, one cap on a response
/// body's size, and no redirects followed.
#[derive(Clone)]
pub struct IssuerHttp {
    client: reqwest::Client,
    max_body: usize,
}

impl fmt::Debug for IssuerHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuerHttp")
            .field("max_body", &self.max_body)
            .finish_non_exhaustive()
    }
}

/// The HTTP client could not be built, such as when TLS cannot be set up.
#[derive(Debug, thiserror::Error)]
#[error("the OpenID Connect HTTP client could not be built")]
pub struct IssuerHttpError;

/// Why a request to an issuer gave no usable answer.
#[derive(Debug)]
enum Fetch {
    /// The request failed or timed out, the body was too large, or it was not JSON.
    Failed(&'static str),
    /// The issuer answered JSON with a status that is not a success.
    Status(u16, Value),
}

impl IssuerHttp {
    /// The client with a 10-second request timeout and a 256 KiB cap on a response body.
    ///
    /// # Errors
    ///
    /// [`IssuerHttpError`] when the client cannot be built.
    pub fn new() -> Result<Self, IssuerHttpError> {
        Self::with_limits(DEFAULT_TIMEOUT, DEFAULT_MAX_BODY)
    }

    /// The client with a request `timeout` and a cap of `max_body` bytes on a response body.
    ///
    /// # Errors
    ///
    /// [`IssuerHttpError`] when the client cannot be built.
    pub fn with_limits(timeout: Duration, max_body: usize) -> Result<Self, IssuerHttpError> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| IssuerHttpError)?;
        Ok(Self { client, max_body })
    }

    /// The JSON body of `GET url`.
    async fn get(&self, url: &str) -> Result<Value, Fetch> {
        let response = self
            .client
            .get(url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|_| Fetch::Failed("the request failed"))?;
        self.answer(response).await
    }

    /// The status and JSON body of a form `POST url`, with `basic` as HTTP Basic credentials
    /// when given.
    async fn post(
        &self,
        url: &str,
        form: &[(&str, &str)],
        basic: Option<&str>,
    ) -> Result<Value, Fetch> {
        let mut request = self
            .client
            .post(url)
            .header("accept", "application/json")
            .form(form);
        if let Some(basic) = basic {
            request = request.header("authorization", basic);
        }
        let response = request
            .send()
            .await
            .map_err(|_| Fetch::Failed("the request failed"))?;
        self.answer(response).await
    }

    /// The JSON body of `response`, read up to the cap.
    async fn answer(&self, mut response: reqwest::Response) -> Result<Value, Fetch> {
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > self.max_body as u64)
        {
            return Err(Fetch::Failed("the response is too large"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| Fetch::Failed("the response could not be read"))?
        {
            if body.len() + chunk.len() > self.max_body {
                return Err(Fetch::Failed("the response is too large"));
            }
            body.extend_from_slice(&chunk);
        }
        let value: Value =
            serde_json::from_slice(&body).map_err(|_| Fetch::Failed("the response is not JSON"))?;
        if status.is_success() {
            Ok(value)
        } else {
            Err(Fetch::Status(status.as_u16(), value))
        }
    }
}

/// The plane's client secret at one issuer. Its `Debug` output is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct ClientSecret(String);

impl ClientSecret {
    /// The secret `value`.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl fmt::Debug for ClientSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClientSecret([redacted])")
    }
}

/// What the plane reads of an issuer's metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// `authorization_endpoint`.
    pub authorization_endpoint: String,
    /// `token_endpoint`.
    pub token_endpoint: String,
    /// `jwks_uri`.
    pub jwks_uri: String,
    /// `device_authorization_endpoint`, when the issuer offers the device grant.
    pub device_authorization_endpoint: Option<String>,
    /// `token_endpoint_auth_methods_supported`; empty when absent.
    pub auth_methods: Vec<String>,
}

/// A started device grant.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceGrant {
    /// The device code the plane polls with.
    pub device_code: String,
    /// The code the person enters.
    pub user_code: String,
    /// Where the person enters it.
    pub verification_uri: String,
    /// The least time between two polls.
    pub interval: Duration,
    /// How long the device code lives.
    pub expires_in: Duration,
}

impl fmt::Debug for DeviceGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceGrant")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("interval", &self.interval)
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

/// What one device-code poll of the token endpoint found.
#[derive(Clone, PartialEq, Eq)]
pub enum DeviceAnswer {
    /// `authorization_pending`.
    Pending,
    /// `slow_down`: the interval to keep from now on.
    SlowDown(Duration),
    /// The grant's ID token.
    Granted(String),
    /// `access_denied`: the person declined.
    Denied,
    /// `expired_token`, or a device code the issuer no longer knows.
    Expired,
}

impl fmt::Debug for DeviceAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("Pending"),
            Self::SlowDown(interval) => f.debug_tuple("SlowDown").field(interval).finish(),
            Self::Granted(_) => f.write_str("Granted([redacted])"),
            Self::Denied => f.write_str("Denied"),
            Self::Expired => f.write_str("Expired"),
        }
    }
}

/// One oidc provider's issuer, with its client at that issuer.
pub struct Issuer {
    provider: ProviderId,
    settings: OidcSettings,
    secret: Option<ClientSecret>,
    http: IssuerHttp,
    metadata: Mutex<Option<Arc<Metadata>>>,
    keys: Mutex<Option<Arc<Vec<Jwk>>>>,
}

impl fmt::Debug for Issuer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Issuer")
            .field("provider", &self.provider)
            .field("issuer", &self.settings.issuer)
            .field("client_id", &self.settings.client_id)
            .field("confidential", &self.secret.is_some())
            .finish_non_exhaustive()
    }
}

impl Issuer {
    /// The issuer of the oidc provider `provider` set by `settings`, reached with `http`, the
    /// plane a confidential client with `secret` and a public one without.
    #[must_use]
    pub fn new(
        provider: ProviderId,
        settings: OidcSettings,
        secret: Option<ClientSecret>,
        http: IssuerHttp,
    ) -> Self {
        Self {
            provider,
            settings,
            secret,
            http,
            metadata: Mutex::new(None),
            keys: Mutex::new(None),
        }
    }

    /// The provider's settings.
    #[must_use]
    pub fn settings(&self) -> &OidcSettings {
        &self.settings
    }

    /// The issuer's metadata, read on first use and kept.
    ///
    /// # Errors
    ///
    /// [`AuthError::Unavailable`] when the issuer cannot be read, and
    /// [`AuthError::Misconfigured`] when its metadata names another issuer, lacks a required
    /// endpoint or names one that is neither `https` nor `http` on a loopback host.
    pub async fn metadata(&self) -> Result<Arc<Metadata>, AuthError> {
        let mut held = self.metadata.lock().await;
        if let Some(metadata) = held.as_ref() {
            return Ok(metadata.clone());
        }
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.settings.issuer.trim_end_matches('/')
        );
        let document = self.http.get(&url).await.map_err(|fetch| {
            self.unavailable("discovery", &fetch);
            AuthError::Unavailable(ISSUER_UNAVAILABLE.to_owned())
        })?;
        let metadata = Arc::new(self.read_metadata(&document)?);
        *held = Some(metadata.clone());
        Ok(metadata)
    }

    /// The metadata of `document`, checked.
    fn read_metadata(&self, document: &Value) -> Result<Metadata, AuthError> {
        let issuer_key = format!("providers.{}.issuer", self.provider.0);
        if document.get("issuer").and_then(Value::as_str) != Some(self.settings.issuer.as_str()) {
            return Err(AuthError::Misconfigured(format!(
                "the issuer's metadata names another issuer than {issuer_key}"
            )));
        }
        let endpoint = |key: &str, required: bool| -> Result<Option<String>, AuthError> {
            match document.get(key).and_then(Value::as_str) {
                None if required => Err(AuthError::Misconfigured(format!(
                    "the issuer's metadata has no {key}; check {issuer_key}"
                ))),
                None => Ok(None),
                Some(url) if secure_url(url) => Ok(Some(url.to_owned())),
                Some(_) => Err(AuthError::Misconfigured(format!(
                    "the issuer's metadata {key} is neither https nor http on a loopback host; check {issuer_key}"
                ))),
            }
        };
        let auth_methods = document
            .get("token_endpoint_auth_methods_supported")
            .and_then(Value::as_array)
            .map(|methods| {
                methods
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Metadata {
            authorization_endpoint: endpoint("authorization_endpoint", true)?.unwrap_or_default(),
            token_endpoint: endpoint("token_endpoint", true)?.unwrap_or_default(),
            jwks_uri: endpoint("jwks_uri", true)?.unwrap_or_default(),
            device_authorization_endpoint: endpoint("device_authorization_endpoint", false)?,
            auth_methods,
        })
    }

    /// The scopes asked for: `openid` and the provider's `scopes`.
    fn scope(&self) -> String {
        std::iter::once("openid")
            .chain(
                self.settings
                    .scopes
                    .iter()
                    .map(String::as_str)
                    .filter(|scope| *scope != "openid"),
            )
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The authorise URL of a code flow returning to `redirect_uri`, with `state`, `nonce` and
    /// the S256 PKCE `challenge`; with `fresh`, also `prompt=login` and `max_age=0`.
    ///
    /// # Errors
    ///
    /// What [`Issuer::metadata`] gives, and [`AuthError::Misconfigured`] for an authorisation
    /// endpoint that is not a URL.
    pub async fn authorise_url(
        &self,
        redirect_uri: &str,
        state: &str,
        nonce: &str,
        challenge: &str,
        fresh: bool,
    ) -> Result<String, AuthError> {
        let metadata = self.metadata().await?;
        let mut url = Url::parse(&metadata.authorization_endpoint).map_err(|_| {
            AuthError::Misconfigured(format!(
                "the issuer's metadata authorization_endpoint is not a URL; check providers.{}.issuer",
                self.provider.0
            ))
        })?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.settings.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", &self.scope())
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256");
        if fresh {
            url.query_pairs_mut()
                .extend_pairs(FRESH_PARAMETERS.iter().copied());
        }
        Ok(url.into())
    }

    /// `form` with the client's authentication: `client_secret_basic` or `client_secret_post`
    /// as the metadata lists them, or only `client_id` for a public client. Gives the form and
    /// the `authorization` header, when there is one.
    fn authenticated<'a>(
        &'a self,
        metadata: &Metadata,
        mut form: Vec<(&'a str, &'a str)>,
    ) -> (Vec<(&'a str, &'a str)>, Option<String>) {
        let Some(ClientSecret(secret)) = &self.secret else {
            form.push(("client_id", &self.settings.client_id));
            return (form, None);
        };
        let lists = |method: &str| metadata.auth_methods.iter().any(|known| known == method);
        if !lists("client_secret_basic") && lists("client_secret_post") {
            form.push(("client_id", &self.settings.client_id));
            form.push(("client_secret", secret));
            return (form, None);
        }
        let credentials = format!(
            "{}:{}",
            form_encode(&self.settings.client_id),
            form_encode(secret)
        );
        (
            form,
            Some(format!("Basic {}", STANDARD.encode(credentials))),
        )
    }

    /// Exchanges the authorisation `code` with the PKCE `verifier` and the `redirect_uri` of the
    /// authorise request, giving the ID token.
    ///
    /// # Errors
    ///
    /// [`AuthError::WrongCredentials`] for a code the issuer refuses or an answer with no ID
    /// token, [`AuthError::Misconfigured`] when it refuses the plane's client, and
    /// [`AuthError::Unavailable`] when it cannot be reached.
    pub async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<String, AuthError> {
        let metadata = self.metadata().await?;
        let (form, basic) = self.authenticated(
            &metadata,
            vec![
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("code_verifier", verifier),
            ],
        );
        match self
            .http
            .post(&metadata.token_endpoint, &form, basic.as_deref())
            .await
        {
            Ok(answer) => self.id_token(&answer),
            Err(Fetch::Status(_, answer)) => Err(self.token_refused(&answer)),
            Err(fetch) => {
                self.unavailable("the code exchange", &fetch);
                Err(AuthError::Unavailable(ISSUER_UNAVAILABLE.to_owned()))
            }
        }
    }

    /// Starts the device grant at the metadata's `device_authorization_endpoint`; with `fresh`,
    /// the form also carries `prompt=login` and `max_age=0`.
    ///
    /// # Errors
    ///
    /// [`AuthError::Misconfigured`] when the issuer offers no device grant or refuses the
    /// plane's client, and [`AuthError::Unavailable`] when it cannot be reached or its answer
    /// lacks a field.
    pub async fn start_device(&self, fresh: bool) -> Result<DeviceGrant, AuthError> {
        let metadata = self.metadata().await?;
        let Some(endpoint) = &metadata.device_authorization_endpoint else {
            return Err(AuthError::Misconfigured(format!(
                "the issuer of providers.{} offers no device grant",
                self.provider.0
            )));
        };
        let scope = self.scope();
        let mut form = vec![("scope", scope.as_str())];
        if fresh {
            form.extend(FRESH_PARAMETERS.iter().copied());
        }
        let (form, basic) = self.authenticated(&metadata, form);
        let answer = match self.http.post(endpoint, &form, basic.as_deref()).await {
            Ok(answer) => answer,
            Err(Fetch::Status(_, answer)) => return Err(self.token_refused(&answer)),
            Err(fetch) => {
                self.unavailable("the device authorisation", &fetch);
                return Err(AuthError::Unavailable(ISSUER_UNAVAILABLE.to_owned()));
            }
        };
        let text = |key: &str| answer.get(key).and_then(Value::as_str).map(str::to_owned);
        let incomplete = || {
            tracing::warn!(provider = %self.provider.0, "the issuer's device authorisation answer is incomplete");
            AuthError::Unavailable(ISSUER_UNAVAILABLE.to_owned())
        };
        Ok(DeviceGrant {
            device_code: text("device_code").ok_or_else(incomplete)?,
            user_code: text("user_code").ok_or_else(incomplete)?,
            verification_uri: text("verification_uri")
                .or_else(|| text("verification_url"))
                .ok_or_else(incomplete)?,
            interval: answer
                .get("interval")
                .and_then(Value::as_u64)
                .map_or(DEFAULT_INTERVAL, Duration::from_secs),
            expires_in: answer
                .get("expires_in")
                .and_then(Value::as_u64)
                .map(Duration::from_secs)
                .ok_or_else(incomplete)?,
        })
    }

    /// Polls the token endpoint once with `device_code`, whose interval is `interval`.
    ///
    /// # Errors
    ///
    /// [`AuthError::Misconfigured`] when the issuer refuses the plane's client, and
    /// [`AuthError::Unavailable`] when it cannot be reached or answers an error the device grant
    /// does not name.
    pub async fn poll_device(
        &self,
        device_code: &str,
        interval: Duration,
    ) -> Result<DeviceAnswer, AuthError> {
        let metadata = self.metadata().await?;
        let (form, basic) = self.authenticated(
            &metadata,
            vec![
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code),
            ],
        );
        match self
            .http
            .post(&metadata.token_endpoint, &form, basic.as_deref())
            .await
        {
            Ok(answer) => self.id_token(&answer).map(DeviceAnswer::Granted),
            Err(Fetch::Status(_, answer)) => match answer.get("error").and_then(Value::as_str) {
                Some("authorization_pending") => Ok(DeviceAnswer::Pending),
                Some("slow_down") => Ok(DeviceAnswer::SlowDown(interval + SLOW_DOWN_STEP)),
                Some("access_denied") => Ok(DeviceAnswer::Denied),
                Some("expired_token" | "invalid_grant") => Ok(DeviceAnswer::Expired),
                _ => Err(self.token_refused(&answer)),
            },
            Err(fetch) => {
                self.unavailable("the device poll", &fetch);
                Err(AuthError::Unavailable(ISSUER_UNAVAILABLE.to_owned()))
            }
        }
    }

    /// The ID token of a token endpoint's `answer`.
    fn id_token(&self, answer: &Value) -> Result<String, AuthError> {
        answer
            .get("id_token")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                tracing::warn!(provider = %self.provider.0, "the issuer's token answer has no ID token");
                AuthError::WrongCredentials
            })
    }

    /// The error of a token or device endpoint's refusal `answer`.
    fn token_refused(&self, answer: &Value) -> AuthError {
        match answer.get("error").and_then(Value::as_str) {
            Some("invalid_client" | "unauthorized_client") => AuthError::Misconfigured(format!(
                "the issuer refuses the plane's client; check providers.{0}.client_id and providers.{0}.client_secret",
                self.provider.0
            )),
            Some("invalid_grant") => AuthError::WrongCredentials,
            _ => {
                tracing::warn!(provider = %self.provider.0, "the issuer's token endpoint answered an error");
                AuthError::Unavailable(ISSUER_UNAVAILABLE.to_owned())
            }
        }
    }

    /// Logs that `what` failed with `fetch`, naming neither the request nor the answer.
    fn unavailable(&self, what: &str, fetch: &Fetch) {
        let cause = match fetch {
            Fetch::Failed(cause) => (*cause).to_owned(),
            Fetch::Status(status, _) => format!("the issuer answered {status}"),
        };
        tracing::warn!(provider = %self.provider.0, what, cause, "an OpenID Connect request failed");
    }

    /// The JWKS, read on first use; read again when `refresh` and it was read before.
    async fn keys(&self, refresh: bool) -> Result<Arc<Vec<Jwk>>, AuthError> {
        let mut held = self.keys.lock().await;
        if let Some(keys) = held.as_ref()
            && !refresh
        {
            return Ok(keys.clone());
        }
        let metadata = self.metadata().await?;
        let document = self.http.get(&metadata.jwks_uri).await.map_err(|fetch| {
            self.unavailable("the JWKS", &fetch);
            AuthError::Unavailable(ISSUER_UNAVAILABLE.to_owned())
        })?;
        let keys: Vec<Jwk> = document
            .get("keys")
            .and_then(Value::as_array)
            .map(|keys| {
                keys.iter()
                    .filter_map(|key| serde_json::from_value::<Jwk>(key.clone()).ok())
                    .filter(|key| key.common.public_key_use != Some(PublicKeyUse::Encryption))
                    .filter(|key| !key_algorithms(key).is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let keys = Arc::new(keys);
        *held = Some(keys.clone());
        Ok(keys)
    }

    /// The claims of the ID token `token`, once every check passes at `now`; `nonce` is the
    /// code flow's, and `None` on the device grant.
    ///
    /// # Errors
    ///
    /// [`AuthError::WrongCredentials`] when a check fails, with one warning line naming it;
    /// what [`Issuer::metadata`] gives, and [`AuthError::Unavailable`] when the JWKS cannot be
    /// read.
    pub async fn verify_id_token(
        &self,
        token: &str,
        nonce: Option<&str>,
        now: SystemTime,
    ) -> Result<Map<String, Value>, AuthError> {
        let refused = |check: &'static str| {
            tracing::warn!(provider = %self.provider.0, check, "an ID token is refused");
            AuthError::WrongCredentials
        };
        let header = jsonwebtoken::decode_header(token).map_err(|_| refused("header"))?;
        let mut keys = self.keys(false).await?;
        let mut key = pick_key(&keys, header.kid.as_deref(), header.alg);
        if key.is_none() && header.kid.is_some() {
            keys = self.keys(true).await?;
            key = pick_key(&keys, header.kid.as_deref(), header.alg);
        }
        let key = key.ok_or_else(|| refused("key"))?;
        let algorithms = key_algorithms(key);
        if !algorithms.contains(&header.alg) {
            return Err(refused("algorithm"));
        }
        let decoding = DecodingKey::from_jwk(key).map_err(|_| refused("key"))?;
        let mut validation = Validation::new(header.alg);
        validation.algorithms = vec![header.alg];
        validation.validate_exp = false;
        validation.validate_nbf = false;
        validation.validate_aud = false;
        validation.required_spec_claims.clear();
        let claims = jsonwebtoken::decode::<Map<String, Value>>(token, &decoding, &validation)
            .map_err(|_| refused("signature"))?
            .claims;
        if claims.get("iss").and_then(Value::as_str) != Some(self.settings.issuer.as_str()) {
            return Err(refused("issuer"));
        }
        let client_id = self.settings.client_id.as_str();
        let audiences: Vec<&str> = match claims.get("aud") {
            Some(Value::String(one)) => vec![one.as_str()],
            Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !audiences.contains(&client_id) {
            return Err(refused("audience"));
        }
        match claims.get("azp").map(Value::as_str) {
            Some(Some(azp)) if azp == client_id => {}
            None if audiences.len() == 1 => {}
            _ => return Err(refused("azp")),
        }
        let now_secs = unix_secs(now);
        let leeway = LEEWAY.as_secs();
        match claims.get("exp").and_then(Value::as_u64) {
            Some(exp) if exp.saturating_add(leeway) > now_secs => {}
            _ => return Err(refused("expiry")),
        }
        if let Some(nbf) = claims.get("nbf") {
            match nbf.as_u64() {
                Some(nbf) if nbf <= now_secs.saturating_add(leeway) => {}
                _ => return Err(refused("not before")),
            }
        }
        match claims.get("sub").and_then(Value::as_str) {
            Some(sub) if !sub.is_empty() => {}
            _ => return Err(refused("subject")),
        }
        if let Some(expected) = nonce
            && claims.get("nonce").and_then(Value::as_str) != Some(expected)
        {
            return Err(refused("nonce"));
        }
        Ok(claims)
    }
}

/// The key of `keys` a token signed with `alg` names by `kid`; with no `kid`, the one key that
/// can verify `alg`, when exactly one can.
fn pick_key<'a>(keys: &'a [Jwk], kid: Option<&str>, alg: Algorithm) -> Option<&'a Jwk> {
    match kid {
        Some(kid) => keys
            .iter()
            .find(|key| key.common.key_id.as_deref() == Some(kid)),
        None => {
            let mut fitting = keys.iter().filter(|key| key_algorithms(key).contains(&alg));
            match (fitting.next(), fitting.next()) {
                (Some(key), None) => Some(key),
                _ => None,
            }
        }
    }
}

/// The algorithms `key` verifies: those of its type and curve, narrowed to its `alg` when it
/// names one. Only asymmetric ones: a symmetric key, an unsupported curve or an `alg` of another
/// type gives none.
fn key_algorithms(key: &Jwk) -> Vec<Algorithm> {
    let by_type: &[Algorithm] = match &key.algorithm {
        AlgorithmParameters::RSA(_) => &[
            Algorithm::RS256,
            Algorithm::RS384,
            Algorithm::RS512,
            Algorithm::PS256,
            Algorithm::PS384,
            Algorithm::PS512,
        ],
        AlgorithmParameters::EllipticCurve(params) => match params.curve {
            EllipticCurve::P256 => &[Algorithm::ES256],
            EllipticCurve::P384 => &[Algorithm::ES384],
            _ => &[],
        },
        AlgorithmParameters::OctetKeyPair(params) => match params.curve {
            EllipticCurve::Ed25519 => &[Algorithm::EdDSA],
            _ => &[],
        },
        AlgorithmParameters::OctetKey(_) => &[],
    };
    match key.common.key_algorithm {
        None => by_type.to_vec(),
        Some(named) => signing_algorithm(named)
            .filter(|named| by_type.contains(named))
            .into_iter()
            .collect(),
    }
}

/// The asymmetric signing algorithm a JWK's `alg` names; `None` for a symmetric or an
/// encryption one.
fn signing_algorithm(named: KeyAlgorithm) -> Option<Algorithm> {
    Some(match named {
        KeyAlgorithm::ES256 => Algorithm::ES256,
        KeyAlgorithm::ES384 => Algorithm::ES384,
        KeyAlgorithm::RS256 => Algorithm::RS256,
        KeyAlgorithm::RS384 => Algorithm::RS384,
        KeyAlgorithm::RS512 => Algorithm::RS512,
        KeyAlgorithm::PS256 => Algorithm::PS256,
        KeyAlgorithm::PS384 => Algorithm::PS384,
        KeyAlgorithm::PS512 => Algorithm::PS512,
        KeyAlgorithm::EdDSA => Algorithm::EdDSA,
        _ => return None,
    })
}

/// Whether `url` is `https`, or `http` on a loopback host, with no user info.
fn secure_url(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            let lower = host.to_ascii_lowercase();
            lower == "localhost"
                || lower.ends_with(".localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

/// `text` form-encoded as RFC 6749 section 2.3.1 asks of Basic credentials: every byte but the
/// unreserved ones percent-encoded, a space as `+`.
fn form_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                encoded.push(char::from(byte));
            }
            b' ' => encoded.push('+'),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// `at` as whole seconds since the Unix epoch, 0 before it.
fn unix_secs(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use super::{form_encode, secure_url};

    #[test]
    fn only_https_or_loopback_http_endpoints_are_secure() {
        for url in [
            "https://id.example.test/token",
            "http://127.0.0.1:9000/token",
            "http://localhost/jwks",
            "http://[::1]:80/jwks",
        ] {
            assert!(secure_url(url), "{url}");
        }
        for url in [
            "http://id.example.test/jwks",
            "ftp://id.example.test/jwks",
            "https://u:p@id.example.test/jwks",
            "not a url",
        ] {
            assert!(!secure_url(url), "{url}");
        }
    }

    #[test]
    fn basic_credentials_are_form_encoded() {
        assert_eq!(form_encode("a b:c/é"), "a+b%3Ac%2F%C3%A9");
        assert_eq!(form_encode("mint-swarm_1.0*"), "mint-swarm_1.0*");
    }
}
