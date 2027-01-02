//! The session-cookie step: on transcoded HTTP JSON requests, the browser's session cookie
//! becomes `authorization` metadata, and a state-changing request that carries it must also carry
//! the CSRF header. It runs after the origin rule, as part of the one decider every request is
//! judged by.

use http::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use structured_proxy::hooks::{AuthDecider, Decision, RequestParts};

use crate::origins::{OriginRule, permission_denied};
use crate::proxy_header::{self, ProxyHeader};

/// The content type every gRPC and gRPC-Web request starts with.
const GRPC: &str = "application/grpc";

/// The session cookie to read and the header a state-changing request must carry with it.
#[derive(Clone, Debug)]
pub(crate) struct SessionCookie {
    /// The cookie's name.
    name: String,
    /// The CSRF header's name.
    csrf: HeaderName,
}

impl SessionCookie {
    /// The step reading cookie `name` and requiring header `csrf`.
    pub(crate) fn new(name: String, csrf: HeaderName) -> Self {
        Self { name, csrf }
    }

    /// The decision on a request that passed the origin rule.
    ///
    /// A gRPC or gRPC-Web request, one with its own `authorization`, and one whose `Cookie`
    /// headers do not carry the cookie exactly once pass unchanged. Any other with a method that
    /// is not `GET`, `HEAD` or `OPTIONS` and no CSRF header is denied; the rest get
    /// `authorization: Bearer <the cookie's value>`.
    fn decide(&self, method: &Method, headers: &HeaderMap) -> Decision {
        let pass = || Decision::Allow {
            inject_headers: HeaderMap::new(),
        };
        let grpc = headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with(GRPC));
        if grpc || headers.contains_key(AUTHORIZATION) {
            return pass();
        }
        let Some(value) = only_cookie(headers, &self.name) else {
            return pass();
        };
        let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        if !safe && !headers.contains_key(&self.csrf) {
            return Decision::Deny {
                status: StatusCode::FORBIDDEN,
                body: permission_denied(
                    "CSRF_HEADER_MISSING",
                    "a state-changing request with the session cookie needs the CSRF header",
                )
                .to_string()
                .into(),
            };
        }
        let Ok(bearer) = HeaderValue::from_str(&format!("Bearer {value}")) else {
            return pass();
        };
        let mut inject = HeaderMap::new();
        inject.insert(AUTHORIZATION, bearer);
        Decision::Allow {
            inject_headers: inject,
        }
    }
}

/// The value of cookie `name` across every `Cookie` header of `headers`, when it appears exactly
/// once with a value; a cookie that appears twice counts as absent. The HTTP edge reads its
/// cookies with it too.
pub fn only_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found = headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(key, _)| *key == name)
        .map(|(_, value)| value);
    match (found.next(), found.next()) {
        (Some(value), None) if !value.is_empty() => Some(value),
        _ => None,
    }
}

/// The decider every request is judged by: the origin rule, then the proxy-header step when a
/// header is configured, then the session-cookie step when one is set.
pub(crate) struct Gate {
    /// The origin rule.
    pub(crate) origins: std::sync::Arc<OriginRule>,
    /// The configured proxy headers, empty when the step does not run.
    pub(crate) proxies: Vec<ProxyHeader>,
    /// The session-cookie step, if any.
    pub(crate) cookie: Option<SessionCookie>,
}

/// `decision` with the headers `next` injects added to those `decision` injects, or the first
/// denial.
fn then(decision: Decision, next: impl FnOnce() -> Decision) -> Decision {
    match decision {
        Decision::Allow { inject_headers } => match next() {
            Decision::Allow {
                inject_headers: added,
            } => {
                let mut merged = inject_headers;
                merged.extend(added);
                Decision::Allow {
                    inject_headers: merged,
                }
            }
            denied => denied,
        },
        decision => decision,
    }
}

#[tonic::async_trait]
impl AuthDecider for Gate {
    async fn decide(&self, request: &RequestParts<'_>) -> Decision {
        // Each step's headers are kept, and the next step's are added to them.
        let mut decision = self.origins.decide(request).await;
        if !self.proxies.is_empty() {
            decision = then(decision, || proxy_header::decide(&self.proxies, request));
        }
        if let Some(cookie) = &self.cookie {
            decision = then(decision, || cookie.decide(request.method, request.headers));
        }
        decision
    }
}
