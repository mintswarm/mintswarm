//! The envoy's user tokens: [`UserTokenClient`] starts and polls GitHub's device flow, builds the
//! authorise URL of a redirect, exchanges an authorisation code, refreshes a token pair, reads the person behind a token and their own
//! membership of an organisation, and revokes the envoy's grant on unlink.
//!
//! The OAuth form posts go to GitHub's web host ([`GITHUB_WEB`]) and the grant revocation to its
//! API, both through this module's own sender, with one attempt each and no retry: a device
//! code, an authorisation code and a refresh token are single-use, so sending one again after an
//! ambiguous failure could find it spent. The caller decides whether to try again. The two reads,
//! `GET /user` and `GET /user/memberships/orgs/{org}`, are ordinary bearer reads, so they go
//! through the crate's retry layer.
//!
//! Every token and secret is a [`Token`] or a [`SecretBytes`], whose `Debug` is redacted, and no
//! error carries a credential or GitHub's own text: an OAuth error is kept only as its code.
//! The module returns tokens to its caller and stores them nowhere.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::retry::{Exhausted, RetryPolicy};
use mintswarm_domain::tracker::Login;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde_json::Value;

use crate::rest::{ClientError, Rest, path_segment};
use crate::secret::{SecretBytes, Token};
use crate::token::{CONNECT_TIMEOUT, Clock, REQUEST_TIMEOUT};

/// GitHub's web host, which serves the OAuth endpoints of the device flow, the code exchange
/// and the refresh.
pub const GITHUB_WEB: &str = "https://github.com";

/// How long a refresh may take before it fails as [`UserTokenError::Timeout`].
pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(10);

/// The expiry, as a Unix time, of the access [`Token`] in a pair that does not expire: GitHub
/// sent no `expires_in` because the App has user-token expiry turned off. Read
/// [`UserTokens::access_expires_at`], which is `None` then, rather than the token's own expiry.
pub const NEVER_EXPIRES: u64 = u64::MAX;

/// The authorise page on the web host, which a redirect flow sends the browser to.
const AUTHORIZE_PATH: &str = "/login/oauth/authorize";
/// The device-code endpoint on the web host.
const DEVICE_CODE_PATH: &str = "/login/device/code";
/// The token endpoint on the web host: device polls, code exchanges and refreshes.
const ACCESS_TOKEN_PATH: &str = "/login/oauth/access_token";
/// The `grant_type` of a device-flow poll.
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// The polling interval when GitHub names none: the device flow's documented minimum.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
/// What a `slow_down` adds to the polling interval when GitHub names none.
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);
/// The longest OAuth error code kept in [`UserTokenError::Refused`].
const MAX_CODE_LEN: usize = 64;

/// A wait between device-flow polls; the default sleeps on tokio's timer, and a test may record
/// the waits and return at once.
#[derive(Clone)]
pub struct PollSleep(Arc<SleepFn>);

/// The function behind a [`PollSleep`].
type SleepFn = dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;

impl PollSleep {
    /// Sleeps on tokio's timer.
    pub fn tokio() -> Self {
        Self(Arc::new(|wait| Box::pin(tokio::time::sleep(wait))))
    }

    /// A wait that calls `sleep` with each interval.
    pub fn from_fn<F>(sleep: impl Fn(Duration) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        Self(Arc::new(move |wait| Box::pin(sleep(wait))))
    }

    /// Waits for `wait`.
    async fn sleep(&self, wait: Duration) {
        (self.0)(wait).await;
    }
}

impl fmt::Debug for PollSleep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PollSleep")
    }
}

/// A device authorisation GitHub started: the code the person types at the verification URI,
/// and the device code this client polls with.
#[derive(Clone, Debug)]
pub struct DeviceAuthorisation {
    /// The device code, which only the poll sends, with [`DeviceAuthorisation::expires_at`] as
    /// its expiry.
    pub device_code: Token,
    /// The code the person enters at [`DeviceAuthorisation::verification_uri`].
    pub user_code: String,
    /// Where the person enters the user code.
    pub verification_uri: String,
    /// The least time between two polls.
    pub interval: Duration,
    /// The Unix time at which the device code expires.
    pub expires_at: u64,
}

/// What one device-flow poll found.
#[derive(Clone, Debug)]
pub enum DevicePoll {
    /// The person has not authorised the envoy yet.
    Pending,
    /// GitHub asks for slower polling; `interval` is the new interval when it names one, and
    /// otherwise the interval grows by five seconds.
    SlowDown {
        /// The interval GitHub named, if any.
        interval: Option<Duration>,
    },
    /// The person authorised the envoy: the token pair.
    Granted(UserTokens),
}

/// A user token pair, as a device flow, a code exchange or a refresh returns it. Only this
/// module builds one.
#[derive(Clone, Debug)]
pub struct UserTokens {
    access: Token,
    access_expires_at: Option<u64>,
    refresh: Option<Token>,
}

impl UserTokens {
    /// The access token. Its [`Token::expires_at`] is [`NEVER_EXPIRES`] when the pair does not
    /// expire; [`UserTokens::access_expires_at`] is the expiry to read.
    pub fn access(&self) -> &Token {
        &self.access
    }

    /// The Unix time at which the access token expires, or `None` when GitHub gave it no
    /// expiry. This is the one source of the access token's expiry.
    pub fn access_expires_at(&self) -> Option<u64> {
        self.access_expires_at
    }

    /// The refresh token, with its own expiry, or `None` when the access token does not expire.
    pub fn refresh(&self) -> Option<&Token> {
        self.refresh.as_ref()
    }
}

/// The person a user token belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubUser {
    /// GitHub's numeric user id, which never changes.
    pub id: u64,
    /// The login, which the person may change.
    pub login: Login,
}

/// The token's owner's own membership of an organisation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnMembership {
    /// An active member.
    Member,
    /// Not a member, or only invited.
    NotMember,
}

/// What a grant revocation found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantRevocation {
    /// The grant, and every token it issued, is revoked.
    Revoked,
    /// GitHub knows no such grant: it was revoked already, or the token is not the envoy's.
    NotFound,
}

/// Why a user-token call failed. No variant carries a credential or GitHub's own text.
#[derive(Debug, thiserror::Error)]
pub enum UserTokenError {
    /// The device code expired before the person authorised the envoy (`expired_token`).
    #[error("the device code expired")]
    DeviceExpired,
    /// The person declined the authorisation (`access_denied`).
    #[error("the authorisation was declined")]
    AccessDenied,
    /// The App does not have device flow enabled (`device_flow_disabled`).
    #[error("device flow is not enabled for the App")]
    DeviceFlowDisabled,
    /// GitHub did not accept the client id or secret (`incorrect_client_credentials`, or a
    /// revocation's 401).
    #[error("the client credentials are not accepted")]
    IncorrectClientCredentials,
    /// The device code is not one GitHub issued (`incorrect_device_code`).
    #[error("the device code is not valid")]
    IncorrectDeviceCode,
    /// GitHub refused the request with another OAuth error, such as `bad_refresh_token` or
    /// `bad_verification_code`.
    #[error("refused with {code}")]
    Refused {
        /// GitHub's OAuth error code, or `unrecognised` for one that is not a plain code.
        code: String,
    },
    /// The request timed out; for a refresh, after the client's refresh timeout.
    #[error("{endpoint}: timed out")]
    Timeout {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub did not accept the user token (401).
    #[error("{endpoint}: the token is not accepted")]
    Unauthorised {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub refused the read (403). For a membership, GitHub documents a 403 only for a request
    /// made by a GitHub App that the organisation blocks; it is never read as not a member.
    #[error("{endpoint}: forbidden")]
    Forbidden {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub refused the request as invalid (422), as it documents for a grant revocation that
    /// fails validation.
    #[error("{endpoint}: validation failed")]
    ValidationFailed {
        /// The method and path.
        endpoint: String,
    },
    /// The code exchange or the grant revocation needs the client secret, and the client has
    /// none; nothing was sent.
    #[error("the client has no client secret")]
    NoClientSecret,
    /// An organisation name GitHub would not accept; nothing was sent.
    #[error("invalid organisation name: '{value}'")]
    InvalidName {
        /// The name.
        value: String,
    },
    /// The request could not be sent, or its answer not read.
    #[error("{endpoint}: transport error")]
    Transport {
        /// The method and path.
        endpoint: String,
    },
    /// A read kept failing transiently until its retries ran out.
    #[error(transparent)]
    Exhausted(#[from] Exhausted),
    /// GitHub answered with a status or a body this client does not expect.
    #[error("{endpoint}: unexpected reply with status {status}")]
    Unexpected {
        /// The method and path.
        endpoint: String,
        /// The HTTP status.
        status: u16,
    },
}

/// The envoy's user-token client, for one App's client id on one web host and one API.
pub struct UserTokenClient {
    http: reqwest::Client,
    rest: Rest,
    /// The reads made once, cut off after the refresh timeout.
    once: Rest,
    web_base: String,
    api_base: String,
    client_id: String,
    client_secret: Option<SecretBytes>,
    refresh_timeout: Duration,
    clock: Clock,
    sleep: PollSleep,
}

impl fmt::Debug for UserTokenClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserTokenClient")
            .field("web_base", &self.web_base)
            .field("api_base", &self.api_base)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret)
            .field("refresh_timeout", &self.refresh_timeout)
            .finish_non_exhaustive()
    }
}

impl UserTokenClient {
    /// A client of the App `client_id` with its OAuth endpoints on `web_base` (normally
    /// [`GITHUB_WEB`]) and its API on `api_base` (normally [`GITHUB_API`](crate::GITHUB_API)).
    /// It has no client secret, which the device flow does not need; the system clock; tokio's
    /// sleep between polls; [`REFRESH_TIMEOUT`]; and the default [`RetryPolicy`] for its reads.
    pub fn new(web_base: &str, api_base: &str, client_id: &str) -> Result<Self, ClientError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| ClientError::Client)?;
        Ok(Self {
            http,
            rest: Rest::new(api_base, RetryPolicy::default())?,
            once: Rest::new(api_base, single_attempt(REFRESH_TIMEOUT))?,
            web_base: web_base.trim_end_matches('/').to_owned(),
            api_base: api_base.trim_end_matches('/').to_owned(),
            client_id: client_id.to_owned(),
            client_secret: None,
            refresh_timeout: REFRESH_TIMEOUT,
            clock: Clock::system(),
            sleep: PollSleep::tokio(),
        })
    }

    /// The client with the App's client secret, which the code exchange and the grant revocation
    /// need, and a refresh sends when the client has it.
    #[must_use]
    pub fn with_client_secret(mut self, secret: SecretBytes) -> Self {
        self.client_secret = Some(secret);
        self
    }

    /// The client with `timeout` in place of [`REFRESH_TIMEOUT`], for a refresh and for
    /// [`UserTokenClient::own_membership_once`].
    #[must_use]
    pub fn with_refresh_timeout(mut self, timeout: Duration) -> Self {
        self.refresh_timeout = timeout;
        self.once = self.once.with_policy(single_attempt(timeout));
        self
    }

    /// The client reading the time from `clock`.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The client waiting between device-flow polls through `sleep`.
    #[must_use]
    pub fn with_sleep(mut self, sleep: PollSleep) -> Self {
        self.sleep = sleep;
        self
    }

    /// The client retrying its reads with `policy`.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The App's client id.
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Whether the client holds the App's client secret, which the code exchange needs.
    #[must_use]
    pub fn has_client_secret(&self) -> bool {
        self.client_secret.is_some()
    }

    /// The authorise URL a redirect flow sends the browser to: `<web>/login/oauth/authorize`
    /// with the client id, `redirect_uri`, `state`, and the Proof Key for Code Exchange
    /// `code_challenge` with `code_challenge_method=S256`, each percent-encoded as a query pair.
    ///
    /// # Errors
    ///
    /// [`ClientError::InvalidName`] when the client's web base is not a URL.
    pub fn authorise_url(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> Result<String, ClientError> {
        let mut url =
            reqwest::Url::parse(&format!("{}{AUTHORIZE_PATH}", self.web_base)).map_err(|_| {
                ClientError::InvalidName {
                    what: "web base",
                    value: self.web_base.clone(),
                }
            })?;
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(url.into())
    }

    /// How long a refresh may take before it fails as [`UserTokenError::Timeout`].
    pub fn refresh_timeout(&self) -> Duration {
        self.refresh_timeout
    }

    /// Starts a device flow with the client id alone.
    pub async fn start_device(&self) -> Result<DeviceAuthorisation, UserTokenError> {
        let endpoint = format!("POST {DEVICE_CODE_PATH}");
        let (status, body) = self
            .post_form(DEVICE_CODE_PATH, &[("client_id", &self.client_id)], None)
            .await?;
        oauth_error(&body)?;
        let unexpected = || unexpected(&endpoint, status);
        if !status.is_success() {
            return Err(unexpected());
        }
        let text = |key| body.get(key).and_then(Value::as_str).map(str::to_owned);
        let number = |key| body.get(key).and_then(Value::as_u64);
        let (Some(device_code), Some(user_code), Some(verification_uri), Some(expires_in)) = (
            text("device_code"),
            text("user_code"),
            text("verification_uri"),
            number("expires_in"),
        ) else {
            return Err(unexpected());
        };
        let expires_at = self.clock.now().saturating_add(expires_in);
        tracing::debug!(endpoint, "device flow started");
        Ok(DeviceAuthorisation {
            device_code: Token::new(device_code, expires_at),
            user_code,
            verification_uri,
            interval: number("interval").map_or(DEFAULT_INTERVAL, Duration::from_secs),
            expires_at,
        })
    }

    /// Polls the device flow once.
    pub async fn poll_device(
        &self,
        device: &DeviceAuthorisation,
    ) -> Result<DevicePoll, UserTokenError> {
        let fields = [
            ("client_id", self.client_id.as_str()),
            ("device_code", device.device_code.expose()),
            ("grant_type", DEVICE_GRANT),
        ];
        let (status, body) = self.post_form(ACCESS_TOKEN_PATH, &fields, None).await?;
        match body.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => return Ok(DevicePoll::Pending),
            Some("slow_down") => {
                return Ok(DevicePoll::SlowDown {
                    interval: body
                        .get("interval")
                        .and_then(Value::as_u64)
                        .map(Duration::from_secs),
                });
            }
            _ => {}
        }
        self.token_reply(ACCESS_TOKEN_PATH, status, &body)
            .map(DevicePoll::Granted)
    }

    /// Polls the device flow until the person authorises the envoy, declines, or the device
    /// code expires. It waits the interval before each poll, adds five seconds on each
    /// `slow_down` or takes the interval GitHub names, and once the clock reaches the code's
    /// expiry it ends with [`UserTokenError::DeviceExpired`] without polling again.
    pub async fn wait_for_device(
        &self,
        device: &DeviceAuthorisation,
    ) -> Result<UserTokens, UserTokenError> {
        let mut interval = device.interval;
        loop {
            if self.clock.now() >= device.expires_at {
                return Err(UserTokenError::DeviceExpired);
            }
            self.sleep.sleep(interval).await;
            if self.clock.now() >= device.expires_at {
                return Err(UserTokenError::DeviceExpired);
            }
            match self.poll_device(device).await? {
                DevicePoll::Pending => {}
                DevicePoll::SlowDown { interval: named } => {
                    interval = named.unwrap_or(interval + SLOW_DOWN_STEP);
                }
                DevicePoll::Granted(tokens) => return Ok(tokens),
            }
        }
    }

    /// Exchanges the authorisation `code` of a redirect for a token pair, with the client
    /// secret, the `code_verifier` of Proof Key for Code Exchange when one is given, and the
    /// `redirect_uri` when one is given.
    pub async fn exchange_code(
        &self,
        code: &SecretBytes,
        code_verifier: Option<&SecretBytes>,
        redirect_uri: Option<&str>,
    ) -> Result<UserTokens, UserTokenError> {
        let secret = self.secret()?;
        let code = String::from_utf8_lossy(code.expose());
        let verifier = code_verifier.map(|verifier| String::from_utf8_lossy(verifier.expose()));
        let mut fields = vec![
            ("client_id", self.client_id.as_str()),
            ("client_secret", secret.as_ref()),
            ("code", code.as_ref()),
        ];
        if let Some(uri) = redirect_uri {
            fields.push(("redirect_uri", uri));
        }
        if let Some(verifier) = &verifier {
            fields.push(("code_verifier", verifier.as_ref()));
        }
        let (status, body) = self.post_form(ACCESS_TOKEN_PATH, &fields, None).await?;
        self.token_reply(ACCESS_TOKEN_PATH, status, &body)
    }

    /// Refreshes a token pair with its `refresh` token, giving the new pair; GitHub rotates the
    /// refresh token, so the old one is spent. The request ends as
    /// [`UserTokenError::Timeout`] after the client's refresh timeout.
    ///
    /// The client secret is sent when the client has one. GitHub needs it unless the pair came
    /// from the device flow, so a client without it can still refresh a device-flow pair; for
    /// any other pair GitHub refuses the request.
    pub async fn refresh(&self, refresh: &Token) -> Result<UserTokens, UserTokenError> {
        let secret = self.secret().ok();
        let mut fields = vec![("client_id", self.client_id.as_str())];
        if let Some(secret) = &secret {
            fields.push(("client_secret", secret.as_ref()));
        }
        fields.push(("grant_type", "refresh_token"));
        fields.push(("refresh_token", refresh.expose()));
        let (status, body) = self
            .post_form(ACCESS_TOKEN_PATH, &fields, Some(self.refresh_timeout))
            .await?;
        self.token_reply(ACCESS_TOKEN_PATH, status, &body)
    }

    /// The person `access` belongs to, from `GET /user`.
    pub async fn user(&self, access: &Token) -> Result<GitHubUser, UserTokenError> {
        let reply = self.rest.get("/user", access, None).await?;
        if !reply.status.is_success() {
            return Err(refused(&reply.endpoint, reply.status));
        }
        let unexpected = || unexpected(&reply.endpoint, reply.status);
        let body: Value = serde_json::from_slice(&reply.body).map_err(|_| unexpected())?;
        match (
            body.get("id").and_then(Value::as_u64),
            body.get("login").and_then(Value::as_str),
        ) {
            (Some(id), Some(login)) if !login.is_empty() => Ok(GitHubUser {
                id,
                login: Login(login.to_owned()),
            }),
            _ => Err(unexpected()),
        }
    }

    /// The membership of `org` of the person `access` belongs to, from
    /// `GET /user/memberships/orgs/{org}`: an `active` state is [`OwnMembership::Member`], and a
    /// `pending` state or a 404 [`OwnMembership::NotMember`]: GitHub answers 404 when the person
    /// is not affiliated with the organisation. A 403, which GitHub documents only for a request
    /// made by a GitHub App that the organisation blocks, is [`UserTokenError::Forbidden`], never
    /// not a member.
    pub async fn own_membership(
        &self,
        access: &Token,
        org: &str,
    ) -> Result<OwnMembership, UserTokenError> {
        membership(&self.rest, access, org).await
    }

    /// The membership of `org` as [`UserTokenClient::own_membership`] reads it, in a single
    /// attempt cut off after the client's refresh timeout, for a read made while a caller holds
    /// a lock: a timeout or any failure is an error, never [`OwnMembership::NotMember`].
    pub async fn own_membership_once(
        &self,
        access: &Token,
        org: &str,
    ) -> Result<OwnMembership, UserTokenError> {
        membership(&self.once, access, org).await
    }

    /// Revokes the envoy's grant for the person `access` belongs to, with
    /// `DELETE /applications/{client_id}/grant` and the client id and secret as Basic
    /// credentials. Revoking the grant revokes every token it issued.
    pub async fn revoke_grant(&self, access: &Token) -> Result<GrantRevocation, UserTokenError> {
        let secret = self.secret()?;
        let path = format!("/applications/{}/grant", path_segment(&self.client_id));
        let endpoint = format!("DELETE {path}");
        let body = serde_json::json!({ "access_token": access.expose() });
        let response = self
            .http
            .delete(format!("{}{path}", self.api_base))
            .header(ACCEPT, "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header(USER_AGENT, "mintswarm")
            .basic_auth(&self.client_id, Some(secret.as_ref()))
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|error| send_error(&endpoint, &error))?;
        let status = response.status();
        tracing::debug!(
            endpoint,
            status = status.as_u16(),
            "grant revocation answered"
        );
        match status {
            StatusCode::NO_CONTENT => Ok(GrantRevocation::Revoked),
            StatusCode::NOT_FOUND => Ok(GrantRevocation::NotFound),
            StatusCode::UNAUTHORIZED => Err(UserTokenError::IncorrectClientCredentials),
            StatusCode::UNPROCESSABLE_ENTITY => Err(UserTokenError::ValidationFailed { endpoint }),
            _ => Err(unexpected(&endpoint, status)),
        }
    }

    /// The client secret as text, or [`UserTokenError::NoClientSecret`].
    fn secret(&self) -> Result<std::borrow::Cow<'_, str>, UserTokenError> {
        self.client_secret
            .as_ref()
            .map(|secret| String::from_utf8_lossy(secret.expose()))
            .ok_or(UserTokenError::NoClientSecret)
    }

    /// One form post to `path` on the web host, asking for JSON, with `timeout` in place of the
    /// client's when given. It answers with the status and the body as JSON, `null` for a body
    /// that is not JSON.
    async fn post_form(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        timeout: Option<Duration>,
    ) -> Result<(StatusCode, Value), UserTokenError> {
        let endpoint = format!("POST {path}");
        let mut request = self
            .http
            .post(format!("{}{path}", self.web_base))
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, "mintswarm")
            .form(fields);
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = request
            .send()
            .await
            .map_err(|error| send_error(&endpoint, &error))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| send_error(&endpoint, &error))?;
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        tracing::debug!(
            endpoint,
            status = status.as_u16(),
            "OAuth endpoint answered"
        );
        Ok((status, body))
    }

    /// The token pair in a token endpoint's reply, or the class of its OAuth error.
    fn token_reply(
        &self,
        path: &str,
        status: StatusCode,
        body: &Value,
    ) -> Result<UserTokens, UserTokenError> {
        oauth_error(body)?;
        let endpoint = format!("POST {path}");
        let Some(access) = body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|_| status.is_success())
        else {
            return Err(unexpected(&endpoint, status));
        };
        let now = self.clock.now();
        let Some(expires_in) = body.get("expires_in").and_then(Value::as_u64) else {
            return Ok(UserTokens {
                access: Token::new(access.to_owned(), NEVER_EXPIRES),
                access_expires_at: None,
                refresh: None,
            });
        };
        let access_expires_at = now.saturating_add(expires_in);
        let refresh = body
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(|refresh| {
                let expires_at = body
                    .get("refresh_token_expires_in")
                    .and_then(Value::as_u64)
                    .map_or(NEVER_EXPIRES, |expires_in| now.saturating_add(expires_in));
                Token::new(refresh.to_owned(), expires_at)
            });
        Ok(UserTokens {
            access: Token::new(access.to_owned(), access_expires_at),
            access_expires_at: Some(access_expires_at),
            refresh,
        })
    }
}

/// The class of the OAuth error a body names, if it names one. GitHub's OAuth endpoints answer
/// an error with its code in `error`, whatever the status.
fn oauth_error(body: &Value) -> Result<(), UserTokenError> {
    let Some(code) = body.get("error").and_then(Value::as_str) else {
        return Ok(());
    };
    Err(match code {
        "expired_token" => UserTokenError::DeviceExpired,
        "access_denied" => UserTokenError::AccessDenied,
        "device_flow_disabled" => UserTokenError::DeviceFlowDisabled,
        "incorrect_client_credentials" => UserTokenError::IncorrectClientCredentials,
        "incorrect_device_code" => UserTokenError::IncorrectDeviceCode,
        other => UserTokenError::Refused {
            code: plain_code(other),
        },
    })
}

/// `code` when it is a plain OAuth error code, short and of lower-case letters, digits and
/// underscores, and `unrecognised` otherwise, so no other text of GitHub's is kept.
fn plain_code(code: &str) -> String {
    let plain = !code.is_empty()
        && code.len() <= MAX_CODE_LEN
        && code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if plain { code } else { "unrecognised" }.to_owned()
}

/// The class of a refusal of a bearer read.
fn refused(endpoint: &str, status: StatusCode) -> UserTokenError {
    let endpoint = endpoint.to_owned();
    match status {
        StatusCode::UNAUTHORIZED => UserTokenError::Unauthorised { endpoint },
        StatusCode::FORBIDDEN => UserTokenError::Forbidden { endpoint },
        _ => UserTokenError::Unexpected {
            endpoint,
            status: status.as_u16(),
        },
    }
}

/// [`UserTokenError::Unexpected`] for `endpoint` and `status`.
fn unexpected(endpoint: &str, status: StatusCode) -> UserTokenError {
    UserTokenError::Unexpected {
        endpoint: endpoint.to_owned(),
        status: status.as_u16(),
    }
}

/// The class of a failed send: a timeout, or anything else as a transport failure. reqwest's
/// own error, and its text, go no further.
fn send_error(endpoint: &str, error: &reqwest::Error) -> UserTokenError {
    let endpoint = endpoint.to_owned();
    if error.is_timeout() {
        UserTokenError::Timeout { endpoint }
    } else {
        UserTokenError::Transport { endpoint }
    }
}

/// The membership of `org` of the person `access` belongs to, read through `rest`.
async fn membership(
    rest: &Rest,
    access: &Token,
    org: &str,
) -> Result<OwnMembership, UserTokenError> {
    if !crate::config::valid_name(org) {
        return Err(UserTokenError::InvalidName {
            value: org.to_owned(),
        });
    }
    let path = format!("/user/memberships/orgs/{}", path_segment(org));
    let reply = rest.get(&path, access, None).await?;
    if reply.status == StatusCode::NOT_FOUND {
        return Ok(OwnMembership::NotMember);
    }
    if !reply.status.is_success() {
        return Err(refused(&reply.endpoint, reply.status));
    }
    let body: Value = serde_json::from_slice(&reply.body)
        .map_err(|_| unexpected(&reply.endpoint, reply.status))?;
    match body.get("state").and_then(Value::as_str) {
        Some("active") => Ok(OwnMembership::Member),
        Some("pending") => Ok(OwnMembership::NotMember),
        _ => Err(unexpected(&reply.endpoint, reply.status)),
    }
}

/// A policy of one attempt, cut off after `timeout`.
fn single_attempt(timeout: Duration) -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        total: timeout,
        ..RetryPolicy::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{UserTokenError, plain_code};

    #[test]
    fn only_plain_codes_are_kept() {
        assert_eq!(plain_code("bad_refresh_token"), "bad_refresh_token");
        assert_eq!(plain_code("Bad Code <b>"), "unrecognised");
        assert_eq!(plain_code(""), "unrecognised");
        assert_eq!(plain_code(&"a".repeat(65)), "unrecognised");
    }

    #[test]
    fn a_refusal_shows_only_its_code() {
        let error = UserTokenError::Refused {
            code: plain_code("bad_verification_code"),
        };
        assert_eq!(error.to_string(), "refused with bad_verification_code");
    }
}
