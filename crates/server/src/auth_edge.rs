//! The HTTP edge: the hand-written `/auth/` routes `serve` answers on its listen address beside
//! the webhook receiver (design #634, §7.1, §8.1 and §13). They parse the request, call
//! [`WebSignIn`], and write the cookies, redirects and fixed JSON shapes.
//!
//! - `GET /auth/github/start?return_to=&provider=&purpose=` starts a browser flow: `302` to
//!   GitHub's authorise URL, or in the web device fallback to the public origin followed by
//!   `return_to`, setting the pre-session cookie.
//! - `GET /auth/github/callback` completes GitHub's redirect: `302` to the public origin followed
//!   by the stored `return_to`, never a value from the callback, clearing the pre-session cookie
//!   and setting the session cookie. A `purpose=link` flow's callback links the signed-in
//!   identity and sets no session cookie: it only clears the pre-session cookie. So does a
//!   `purpose=fresh_sign_in` flow's, which opens the signed-in session's admin window and keeps
//!   its session cookie.
//! - `GET /auth/oidc/start?return_to=&provider=&purpose=` starts an oidc provider's browser
//!   sign-in: `302` to the issuer's authorise URL, setting the pre-session cookie. It takes the
//!   `login` purpose and, for the session cookie's session through its own oidc provider, the
//!   `fresh_sign_in` purpose, whose authorise URL asks the issuer for a new login.
//! - `GET /auth/oidc/callback` completes the issuer's redirect as `/auth/github/callback` completes
//!   GitHub's: the same pre-session cookie check, which both callbacks share, then the session
//!   cookie and a `302` to the stored `return_to`. A `purpose=fresh_sign_in` flow's callback
//!   opens the signed-in session's admin window, when the ID token's `auth_time` shows a new
//!   login, and sets no session cookie: it only clears the pre-session cookie, keeping the
//!   session cookie. A pre-session sent to the callback of another kind's route, or one a
//!   loopback login holds, is refused and stays unused.
//! - `GET /auth/proxy/start?return_to=&provider=` signs a browser in through a proxy provider,
//!   the single one when none is named: it reads the provider's header from the connection's
//!   peer address only when that is a trusted proxy address, by the provider's value rule, opens
//!   a `web` session of its value, and answers `302` to the public origin followed by
//!   `return_to`, setting the session cookie. A request from any other peer, or with a value the
//!   rule refuses, counts as carrying no header: `401` `PROXY_HEADER_MISSING`, writing nothing.
//!   `/auth/github/start` and `/auth/oidc/start` pass each proxy provider's trusted value on to
//!   the check of the session cookie's session, so a proxy session's link or fresh sign-in is
//!   checked as its API calls are.
//! - `POST /auth/github/device/poll` polls the web device fallback: `{"state":"pending",…}` with
//!   the user code, or `{"state":"signed_in"}`, setting the session cookie.
//! - `POST /auth/logout` revokes the session cookie's session and clears the cookie.
//!
//! The two POSTs need the CSRF header ([`CSRF_HEADER`]) and answer credentialed CORS for the
//! public origin's own origin and each `--api-origin`, compared as [`AllowedOrigin`]s; a request
//! with another `Origin` is `403` `ORIGIN_NOT_ALLOWED`, and one without `Origin` is judged by the
//! CSRF header alone. Every cookie is `HttpOnly`, `Secure`, `SameSite=Lax` and on `Path=/`: the
//! session cookie with a `Max-Age` to the session's absolute expiry, the pre-session cookie for
//! 600 seconds, and a cleared cookie with `Max-Age=0`. A cookie sent more
//! than once counts as absent. A refusal is a JSON `google.rpc.Status` with the HTTP status of
//! its code; until the API services resolve, every route answers `503`. No body carries a
//! session token.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::extract::rejection::QueryRejection;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE, CACHE_CONTROL, CONTENT_TYPE, LOCATION,
    ORIGIN, SET_COOKIE, VARY,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use mintswarm_config::ProxySettings;
use mintswarm_core::auth_service::web::{
    CSRF_HEADER, CallbackOutcome, CallbackRequest, CookieNames, DevicePoll, ProxyStartRequest,
    SignedIn, StartRequest, WebRefusal, WebSignIn,
};
use mintswarm_domain::ids::ProviderId;
use mintswarm_transcode::{AllowedOrigin, only_cookie};
use serde::Deserialize;
use tonic::Code;

/// The start route.
pub const START_PATH: &str = "/auth/github/start";
/// The callback route.
pub const CALLBACK_PATH: &str = mintswarm_core::auth_service::web::CALLBACK_PATH;
/// The oidc start route.
pub const OIDC_START_PATH: &str = "/auth/oidc/start";
/// The oidc callback route.
pub const OIDC_CALLBACK_PATH: &str = mintswarm_core::auth_service::web::OIDC_CALLBACK_PATH;
/// The proxy start route.
pub const PROXY_START_PATH: &str = "/auth/proxy/start";
/// The web device fallback's poll route.
pub const DEVICE_POLL_PATH: &str = "/auth/github/device/poll";
/// The logout route.
pub const LOGOUT_PATH: &str = "/auth/logout";

/// The pre-session cookie's lifetime, in seconds: a pre-session's one-time lifetime.
const PRE_SESSION_MAX_AGE: u64 = 600;
/// The `ErrorInfo` domain of a refusal.
const ERROR_DOMAIN: &str = "mintswarm.dev";
/// How long a browser may keep a preflight's answer.
const PREFLIGHT_MAX_AGE: &str = "600";

/// What the edge serves with: the web sign-in, once the API services resolve, and the origins
/// whose pages may call its two POSTs.
#[derive(Clone, Debug)]
pub struct Edge {
    web: Arc<OnceLock<WebSignIn>>,
    origins: Arc<Vec<AllowedOrigin>>,
    names: CookieNames,
    /// The proxy providers, by id, with the header and trusted proxy addresses each reads.
    proxies: Arc<Vec<(ProviderId, ProxySettings)>>,
}

impl Edge {
    /// An edge that answers `503` until [`Edge::serve`], letting the pages of `public_origin`'s
    /// own origin and of each of `api_origins` call its POSTs, with the cookie names of
    /// `names`.
    #[must_use]
    pub fn pending(public_origin: &str, api_origins: &[AllowedOrigin], names: CookieNames) -> Self {
        let mut origins: Vec<AllowedOrigin> = api_origins.to_vec();
        if let Ok(own) = public_origin.parse::<AllowedOrigin>() {
            origins.push(own);
        }
        Self {
            web: Arc::new(OnceLock::new()),
            origins: Arc::new(origins),
            names,
            proxies: Arc::new(Vec::new()),
        }
    }

    /// The edge reading the headers of the proxy providers `proxies` from their trusted proxy
    /// addresses. The router must then be served with the connection's peer address
    /// (`into_make_service_with_connect_info::<SocketAddr>`); without it every peer is
    /// untrusted.
    #[must_use]
    pub fn with_proxies(mut self, proxies: Vec<(ProviderId, ProxySettings)>) -> Self {
        self.proxies = Arc::new(proxies);
        self
    }

    /// Each proxy provider's header with the value a trusted proxy set in it, for a request from
    /// `peer` with `headers`, by the provider's value rule.
    fn trusted_values(&self, peer: Option<IpAddr>, headers: &HeaderMap) -> Vec<(String, String)> {
        self.proxies
            .iter()
            .filter_map(|(_, settings)| {
                let value = settings.subject(peer, &values(headers, &settings.header))?;
                Some((settings.header.clone(), value))
            })
            .collect()
    }

    /// Serves `web` from now on; a second call is ignored.
    pub fn serve(&self, web: WebSignIn) {
        let _ = self.web.set(web);
    }

    fn web(&self) -> Result<&WebSignIn, WebRefusal> {
        self.web.get().ok_or_else(|| WebRefusal {
            code: Code::Unavailable,
            reason: "NOT_READY",
            message: "the plane's API services have not started yet".to_owned(),
        })
    }

    /// The request's allowed `Origin`, `None` when it has none.
    ///
    /// # Errors
    ///
    /// The `ORIGIN_NOT_ALLOWED` refusal for an `Origin` that is not allowed, or sent twice.
    fn origin(&self, headers: &HeaderMap) -> Result<Option<HeaderValue>, WebRefusal> {
        let mut values = headers.get_all(ORIGIN).iter();
        let value = match (values.next(), values.next()) {
            (None, _) => return Ok(None),
            (Some(value), None) => value,
            (Some(_), Some(_)) => return Err(origin_refused()),
        };
        let allowed = value
            .to_str()
            .ok()
            .and_then(|text| text.parse::<AllowedOrigin>().ok())
            .is_some_and(|origin| self.origins.contains(&origin));
        if allowed {
            Ok(Some(value.clone()))
        } else {
            Err(origin_refused())
        }
    }
}

/// The `/auth/` routes over `edge`.
pub fn router(edge: Edge) -> Router {
    Router::new()
        .route(START_PATH, get(start))
        .route(CALLBACK_PATH, get(callback))
        .route(OIDC_START_PATH, get(start_oidc))
        .route(OIDC_CALLBACK_PATH, get(oidc_callback))
        .route(PROXY_START_PATH, get(start_proxy))
        .route(DEVICE_POLL_PATH, post(device_poll).options(preflight))
        .route(LOGOUT_PATH, post(logout).options(preflight))
        .with_state(edge)
}

/// The start route's query.
#[derive(Debug, Default, Deserialize)]
struct StartQuery {
    return_to: Option<String>,
    provider: Option<String>,
    purpose: Option<String>,
}

/// The callback's query; any other parameter, such as a `return_to`, is ignored.
#[derive(Debug, Default, Deserialize)]
struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

/// The connection's peer address, when the router is served with it.
type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

/// The IP address of `peer`, when there is one.
fn peer_ip(peer: Peer) -> Option<IpAddr> {
    peer.map(|Extension(ConnectInfo(address))| address.ip())
}

/// Every value of the header `name` in `headers`, as bytes.
fn values<'a>(headers: &'a HeaderMap, name: &str) -> Vec<&'a [u8]> {
    headers
        .get_all(name)
        .iter()
        .map(HeaderValue::as_bytes)
        .collect()
}

async fn start(
    State(edge): State<Edge>,
    peer: Peer,
    query: Result<Query<StartQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    started(&edge, peer_ip(peer), query, &headers, false).await
}

async fn start_oidc(
    State(edge): State<Edge>,
    peer: Peer,
    query: Result<Query<StartQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    started(&edge, peer_ip(peer), query, &headers, true).await
}

/// Signs a browser in through a proxy provider, from the value a trusted proxy set in its
/// header.
async fn start_proxy(
    State(edge): State<Edge>,
    peer: Peer,
    query: Result<Query<StartQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(rejected) => return refusal(&query_refused(&rejected)),
    };
    let web = match edge.web() {
        Ok(web) => web,
        Err(refused) => return refusal(&refused),
    };
    let settings = match query.provider.as_deref() {
        Some(name) => edge
            .proxies
            .iter()
            .find(|(id, _)| id.0 == name)
            .map(|(_, settings)| settings),
        None => match edge.proxies.as_slice() {
            [(_, settings)] => Some(settings),
            _ => None,
        },
    };
    let peer = peer_ip(peer);
    let subject =
        settings.and_then(|settings| settings.subject(peer, &values(&headers, &settings.header)));
    let signed = web
        .start_proxy(ProxyStartRequest {
            return_to: query.return_to.as_deref(),
            provider: query.provider.as_deref(),
            purpose: query.purpose.as_deref(),
            subject: subject.as_deref(),
        })
        .await;
    match signed {
        Ok(signed) => {
            let mut response = match redirect(&signed.location) {
                Ok(response) => response,
                Err(refused) => return refusal(&refused),
            };
            set_cookie(
                &mut response,
                &session_cookie(edge.names.session, signed.session.expose(), signed.lifetime),
            );
            response
        }
        Err(refused) => refusal(&refused),
    }
}

/// Starts a browser flow from `peer`, through an oidc provider when `oidc` holds and a github
/// one otherwise.
async fn started(
    edge: &Edge,
    peer: Option<IpAddr>,
    query: Result<Query<StartQuery>, QueryRejection>,
    headers: &HeaderMap,
    oidc: bool,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(rejected) => return refusal(&query_refused(&rejected)),
    };
    let web = match edge.web() {
        Ok(web) => web,
        Err(refused) => return refusal(&refused),
    };
    let proxy = edge.trusted_values(peer, headers);
    let request = StartRequest {
        return_to: query.return_to.as_deref(),
        provider: query.provider.as_deref(),
        purpose: query.purpose.as_deref(),
        session: only_cookie(headers, edge.names.session),
        proxy: &proxy,
    };
    let started = if oidc {
        web.start_oidc(request).await
    } else {
        web.start(request).await
    };
    match started {
        Ok(started) => {
            let mut response = match redirect(&started.location) {
                Ok(response) => response,
                Err(refused) => return refusal(&refused),
            };
            set_cookie(
                &mut response,
                &pre_session_cookie(edge.names.pre_session, started.pre_session.expose()),
            );
            response
        }
        Err(refused) => refusal(&refused),
    }
}

async fn callback(
    State(edge): State<Edge>,
    query: Result<Query<CallbackQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(rejected) => return refusal(&query_refused(&rejected)),
    };
    let web = match edge.web() {
        Ok(web) => web,
        Err(refused) => return refusal(&refused),
    };
    let signed = web
        .callback(CallbackRequest {
            pre_session: only_cookie(&headers, edge.names.pre_session),
            state: query.state.as_deref(),
            code: query.code.as_deref(),
            error: query.error.as_deref(),
        })
        .await;
    match signed {
        Ok(CallbackOutcome::SignedIn(signed)) => {
            let mut response = match redirect(&signed.location) {
                Ok(response) => response,
                Err(refused) => return refusal(&refused),
            };
            signed_in(&mut response, &edge.names, &signed);
            response
        }
        Ok(CallbackOutcome::Linked { location } | CallbackOutcome::WindowOpened { location }) => {
            let mut response = match redirect(&location) {
                Ok(response) => response,
                Err(refused) => return refusal(&refused),
            };
            set_cookie(&mut response, &cleared(edge.names.pre_session));
            response
        }
        Err(refused) => refusal(&refused),
    }
}

async fn oidc_callback(
    State(edge): State<Edge>,
    query: Result<Query<CallbackQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(rejected) => return refusal(&query_refused(&rejected)),
    };
    let web = match edge.web() {
        Ok(web) => web,
        Err(refused) => return refusal(&refused),
    };
    let signed = web
        .oidc_callback(CallbackRequest {
            pre_session: only_cookie(&headers, edge.names.pre_session),
            state: query.state.as_deref(),
            code: query.code.as_deref(),
            error: query.error.as_deref(),
        })
        .await;
    match signed {
        Ok(CallbackOutcome::SignedIn(signed)) => {
            let mut response = match redirect(&signed.location) {
                Ok(response) => response,
                Err(refused) => return refusal(&refused),
            };
            signed_in(&mut response, &edge.names, &signed);
            response
        }
        Ok(CallbackOutcome::Linked { location } | CallbackOutcome::WindowOpened { location }) => {
            let mut response = match redirect(&location) {
                Ok(response) => response,
                Err(refused) => return refusal(&refused),
            };
            set_cookie(&mut response, &cleared(edge.names.pre_session));
            response
        }
        Err(refused) => refusal(&refused),
    }
}

async fn device_poll(State(edge): State<Edge>, headers: HeaderMap) -> Response {
    let origin = match edge.origin(&headers) {
        Ok(origin) => origin,
        Err(refused) => return refusal(&refused),
    };
    let web = match checked(&edge, &headers) {
        Ok(web) => web,
        Err(refused) => return with_cors(refusal(&refused), origin.as_ref()),
    };
    let polled = web
        .poll_device(only_cookie(&headers, edge.names.pre_session))
        .await;
    let response = match polled {
        Ok(DevicePoll::Pending {
            user_code,
            verification_uri,
            interval,
            expires_in,
        }) => json(
            StatusCode::OK,
            &serde_json::json!({
                "state": "pending",
                "userCode": user_code,
                "verificationUri": verification_uri,
                "intervalSeconds": interval.as_secs(),
                "expiresInSeconds": expires_in.as_secs(),
            }),
        ),
        Ok(DevicePoll::SignedIn(signed)) => {
            let mut response = json(StatusCode::OK, &serde_json::json!({"state": "signed_in"}));
            signed_in(&mut response, &edge.names, &signed);
            response
        }
        Err(refused) => refusal(&refused),
    };
    with_cors(response, origin.as_ref())
}

async fn logout(State(edge): State<Edge>, headers: HeaderMap) -> Response {
    let origin = match edge.origin(&headers) {
        Ok(origin) => origin,
        Err(refused) => return refusal(&refused),
    };
    let web = match checked(&edge, &headers) {
        Ok(web) => web,
        Err(refused) => return with_cors(refusal(&refused), origin.as_ref()),
    };
    let response = match web.logout(only_cookie(&headers, edge.names.session)).await {
        Ok(()) => {
            let mut response = json(StatusCode::OK, &serde_json::json!({}));
            set_cookie(&mut response, &cleared(edge.names.session));
            response
        }
        Err(refused) => refusal(&refused),
    };
    with_cors(response, origin.as_ref())
}

/// The answer to a preflight of a POST route: credentialed CORS for an allowed origin, `403`
/// for any other.
async fn preflight(State(edge): State<Edge>, headers: HeaderMap) -> Response {
    let origin = match edge.origin(&headers) {
        Ok(Some(origin)) => origin,
        Ok(None) => return refusal(&origin_refused()),
        Err(refused) => return refusal(&refused),
    };
    let mut response = StatusCode::NO_CONTENT.into_response();
    let answer = response.headers_mut();
    answer.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST"),
    );
    answer.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_str(&format!("{CSRF_HEADER}, content-type"))
            .expect("the CSRF header's name is a valid header value"),
    );
    answer.insert(
        ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static(PREFLIGHT_MAX_AGE),
    );
    with_cors(response, Some(&origin))
}

/// The web sign-in a POST is served by, once its CSRF header is checked.
fn checked<'a>(edge: &'a Edge, headers: &HeaderMap) -> Result<&'a WebSignIn, WebRefusal> {
    if !headers.contains_key(CSRF_HEADER) {
        return Err(WebRefusal {
            code: Code::PermissionDenied,
            reason: "CSRF_HEADER_MISSING",
            message: "a sign-in POST needs the CSRF header".to_owned(),
        });
    }
    edge.web()
}

/// `response` with credentialed CORS headers for `origin`, when there is one.
fn with_cors(mut response: Response, origin: Option<&HeaderValue>) -> Response {
    let headers = response.headers_mut();
    headers.insert(VARY, HeaderValue::from_static("origin"));
    if let Some(origin) = origin {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    }
    response
}

/// The `ORIGIN_NOT_ALLOWED` refusal.
fn origin_refused() -> WebRefusal {
    WebRefusal {
        code: Code::PermissionDenied,
        reason: "ORIGIN_NOT_ALLOWED",
        message: "the Origin is neither the public origin nor an allowed origin".to_owned(),
    }
}

/// A `302` to `location`, or the `INTERNAL` refusal when `location` cannot be a `Location`
/// header, so the edge never answers a `302` without one.
fn redirect(location: &str) -> Result<Response, WebRefusal> {
    let value = HeaderValue::from_str(location).map_err(|_| WebRefusal {
        code: Code::Internal,
        reason: "INTERNAL",
        message: "the redirect's location cannot be sent".to_owned(),
    })?;
    let mut response = StatusCode::FOUND.into_response();
    response.headers_mut().insert(LOCATION, value);
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// The `INVALID_ARGUMENT` refusal of a query that does not deserialise, such as one naming a
/// parameter twice.
fn query_refused(rejected: &QueryRejection) -> WebRefusal {
    WebRefusal {
        code: Code::InvalidArgument,
        reason: "QUERY_INVALID",
        message: format!("the query is not valid: {}", rejected.body_text()),
    }
}

/// Sets the session cookie of `signed` and clears the pre-session cookie on `response`.
fn signed_in(response: &mut Response, names: &CookieNames, signed: &SignedIn) {
    set_cookie(response, &cleared(names.pre_session));
    set_cookie(
        response,
        &session_cookie(names.session, signed.session.expose(), signed.lifetime),
    );
}

/// Appends the `Set-Cookie` `cookie` to `response`.
fn set_cookie(response: &mut Response, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(SET_COOKIE, value);
    }
}

/// The attributes every edge cookie carries.
const ATTRIBUTES: &str = "HttpOnly; Secure; SameSite=Lax";

/// The pre-session cookie `name` holding `value`.
fn pre_session_cookie(name: &str, value: &str) -> String {
    format!("{name}={value}; Path=/; Max-Age={PRE_SESSION_MAX_AGE}; {ATTRIBUTES}")
}

/// The session cookie `name` holding `value` for `lifetime`.
fn session_cookie(name: &str, value: &str, lifetime: Duration) -> String {
    format!(
        "{name}={value}; Path=/; Max-Age={}; {ATTRIBUTES}",
        lifetime.as_secs()
    )
}

/// The cookie `name` on `/`, cleared.
fn cleared(name: &str) -> String {
    format!("{name}=; Path=/; Max-Age=0; {ATTRIBUTES}")
}

/// `body` as JSON with `status`.
fn json(status: StatusCode, body: &serde_json::Value) -> Response {
    let mut response = (status, body.to_string()).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The JSON `google.rpc.Status` of `refused`, with the HTTP status of its code.
fn refusal(refused: &WebRefusal) -> Response {
    json(
        http_status(refused.code),
        &serde_json::json!({
            "code": refused.code as i32,
            "message": refused.message,
            "details": [{
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": refused.reason,
                "domain": ERROR_DOMAIN,
                "metadata": {},
            }],
        }),
    )
}

/// The standard HTTP status of a gRPC `code`.
fn http_status(code: Code) -> StatusCode {
    match code {
        Code::InvalidArgument | Code::FailedPrecondition | Code::OutOfRange => {
            StatusCode::BAD_REQUEST
        }
        Code::Unauthenticated => StatusCode::UNAUTHORIZED,
        Code::PermissionDenied => StatusCode::FORBIDDEN,
        Code::NotFound => StatusCode::NOT_FOUND,
        Code::AlreadyExists | Code::Aborted => StatusCode::CONFLICT,
        Code::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
        Code::Unimplemented => StatusCode::NOT_IMPLEMENTED,
        Code::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Code::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use axum::http::header::LOCATION;
    use tonic::Code;

    use super::redirect;

    #[test]
    fn a_location_no_header_can_carry_is_an_internal_refusal_never_a_bare_302() {
        let refused = redirect("https://plane.example.test/a\nb").expect_err("not a header");
        assert_eq!(refused.code, Code::Internal);
        let sent = redirect("https://plane.example.test/items/1").expect("a header");
        assert_eq!(sent.status(), StatusCode::FOUND);
        assert_eq!(
            sent.headers().get(LOCATION).map(|value| value.as_bytes()),
            Some(b"https://plane.example.test/items/1".as_slice())
        );
    }
}
