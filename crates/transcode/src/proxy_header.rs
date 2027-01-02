//! The proxy-header step: the value a trusted proxy sets in a configured header is passed on to
//! the services under an internal metadata name, and a request whose client sent that internal
//! name itself is refused. It runs after the origin rule, on every request, gRPC included, as
//! part of the one decider every request is judged by.

use std::net::IpAddr;
use std::sync::Arc;

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use structured_proxy::hooks::{Decision, RequestParts};

use crate::origins::permission_denied;

/// Whether a header's values give a subject for a request from a peer: the value, or nothing.
/// The caller's one value rule; the step has none of its own.
pub type ProxySubject = Arc<dyn Fn(Option<IpAddr>, &[&[u8]]) -> Option<String> + Send + Sync>;

/// One configured header: where its trusted value is passed on, and the rule that decides it.
#[derive(Clone)]
pub(crate) struct ProxyHeader {
    /// The header a trusted proxy sets.
    pub(crate) header: HeaderName,
    /// The internal metadata name its trusted value is passed on under.
    pub(crate) metadata: HeaderName,
    /// The value rule.
    pub(crate) subject: ProxySubject,
}

impl std::fmt::Debug for ProxyHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyHeader")
            .field("header", &self.header)
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

/// The decision of the step over every configured header, on a request that passed the origin
/// rule.
///
/// A request that carries any internal name itself is denied. Otherwise each header's values
/// are judged by its rule, with the connection's peer, [`ClientAddress::peer`], never the
/// resolved client address [`ClientAddress::ip`], which a client's `X-Forwarded-For` could set;
/// a value the rule gives is injected under the internal name, and nothing is injected for a
/// header whose rule gives nothing.
///
/// [`ClientAddress::peer`]: structured_proxy::ClientAddress::peer
/// [`ClientAddress::ip`]: structured_proxy::ClientAddress::ip
pub(crate) fn decide(headers: &[ProxyHeader], request: &RequestParts<'_>) -> Decision {
    if headers
        .iter()
        .any(|proxy| request.headers.contains_key(&proxy.metadata))
    {
        return Decision::Deny {
            status: StatusCode::FORBIDDEN,
            body: permission_denied(
                "PROXY_METADATA_FORBIDDEN",
                "a request may not carry the metadata the plane passes a trusted proxy's header on under",
            )
            .to_string()
            .into(),
        };
    }
    let peer = request.client.peer().map(|peer| peer.ip());
    let mut inject = HeaderMap::new();
    for proxy in headers {
        let values: Vec<&[u8]> = request
            .headers
            .get_all(&proxy.header)
            .iter()
            .map(HeaderValue::as_bytes)
            .collect();
        let Some(subject) = (proxy.subject)(peer, &values) else {
            continue;
        };
        if let Ok(value) = HeaderValue::from_str(&subject) {
            inject.insert(proxy.metadata.clone(), value);
        }
    }
    Decision::Allow {
        inject_headers: inject,
    }
}
