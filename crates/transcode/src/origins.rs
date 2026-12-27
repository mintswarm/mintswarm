//! Which web pages may call the transcoder: the [`AllowedOrigin`]s, and the rule that judges the
//! `Host` and the `Origin` of every request before a service or a route runs.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use http::header::{HOST, HeaderName, ORIGIN};
use http::uri::Authority;
use http::{HeaderMap, StatusCode};
use structured_proxy::hooks::{AuthDecider, CorsOrigins, Decision, RequestParts};

/// The `ErrorInfo` domain of a refusal.
const ERROR_DOMAIN: &str = "mintswarm.dev";

/// `PERMISSION_DENIED` as a `google.rpc.Status` code.
const PERMISSION_DENIED: i32 = 7;

/// A web origin other than the listener's own whose pages may call the service, such as
/// `http://localhost:5173`.
///
/// It is parsed from `http` or `https`, `://`, a host and an optional port, with nothing after
/// them. Two origins are equal when a browser treats them as one: the case of the scheme and the
/// host does not count, a missing port is the scheme's own, and IP addresses are compared as
/// addresses. `localhost` and `127.0.0.1` are different origins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedOrigin(Origin);

/// The text is not an origin an [`AllowedOrigin`] can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "an origin is http:// or https://, a host and an optional port, with nothing after them, such as http://localhost:5173"
)]
pub struct InvalidOrigin;

impl FromStr for AllowedOrigin {
    type Err = InvalidOrigin;

    fn from_str(text: &str) -> Result<Self, InvalidOrigin> {
        Origin::parse(text).map(Self).ok_or(InvalidOrigin)
    }
}

/// The schemes of the origins that can call the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
}

/// The host of an origin or of a `Host` header.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Host {
    /// An IP address literal.
    Ip(IpAddr),
    /// Any other name, in lower case.
    Name(String),
}

/// A scheme, a host and a port.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    scheme: Scheme,
    host: Host,
    port: u16,
}

impl Origin {
    /// The origin `text` serialises, or nothing when it is not one of a web page, as `null` is.
    fn parse(text: &str) -> Option<Self> {
        let (scheme, authority) = text.split_once("://")?;
        if scheme.eq_ignore_ascii_case("http") {
            Self::of(Scheme::Http, authority)
        } else if scheme.eq_ignore_ascii_case("https") {
            Self::of(Scheme::Https, authority)
        } else {
            None
        }
    }

    /// The origin of `authority`, a host and an optional port, under `scheme`.
    fn of(scheme: Scheme, authority: &str) -> Option<Self> {
        let parsed: Authority = authority.parse().ok()?;
        let host = parsed.host();
        // User information stands before the host, so it fails here or as the port.
        let port = match authority.strip_prefix(host)? {
            "" => match scheme {
                Scheme::Http => 80,
                Scheme::Https => 443,
            },
            rest => {
                let digits = rest.strip_prefix(':')?;
                if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                digits.parse().ok()?
            }
        };
        Some(Self {
            scheme,
            host: Host::parse(host)?,
            port,
        })
    }
}

impl Host {
    /// The host `text` names: an IPv6 address in brackets, an IPv4 address in its full form, or a
    /// name of letters, digits, `-`, `.` and `_`.
    fn parse(text: &str) -> Option<Self> {
        if let Some(address) = text.strip_prefix('[') {
            let address: Ipv6Addr = address.strip_suffix(']')?.parse().ok()?;
            return Some(Self::Ip(address.into()));
        }
        if let Ok(address) = text.parse::<Ipv4Addr>() {
            return Some(Self::Ip(address.into()));
        }
        let named = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_');
        (!text.is_empty() && text.bytes().all(named)).then(|| Self::Name(text.to_ascii_lowercase()))
    }
}

/// Why a request is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// Its `Host` could be a name rebound to the listener's address.
    Host,
    /// Its `Origin` is neither allowed nor the listener's own.
    Origin,
}

impl Refusal {
    /// The `google.rpc.Status` of the refusal, as ProtoJSON.
    fn status(self) -> serde_json::Value {
        let (reason, message) = match self {
            Self::Host => (
                "HOST_NOT_ALLOWED",
                "the Host is no IP address, localhost or host of an allowed origin",
            ),
            Self::Origin => (
                "ORIGIN_NOT_ALLOWED",
                "the Origin is neither an allowed origin nor the listener's own",
            ),
        };
        permission_denied(reason, message)
    }
}

/// A `PERMISSION_DENIED` `google.rpc.Status` with an `ErrorInfo` of `reason`, as ProtoJSON.
pub(crate) fn permission_denied(reason: &str, message: &str) -> serde_json::Value {
    serde_json::json!({
        "code": PERMISSION_DENIED,
        "message": message,
        "details": [{
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            "reason": reason,
            "domain": ERROR_DOMAIN,
            "metadata": {},
        }],
    })
}

/// The rule every request is judged by, and the origins that get CORS headers.
pub(crate) struct OriginRule {
    /// The allowed origins, beside the listener's own.
    allowed: Vec<AllowedOrigin>,
}

impl OriginRule {
    /// The rule that lets pages of `allowed` and of the listener's own origin call.
    pub(crate) fn new(allowed: Vec<AllowedOrigin>) -> Self {
        Self { allowed }
    }

    /// Judges the `Host` and then the `Origin` of a request with `headers`.
    ///
    /// A request without `Host` is judged by its `Origin` alone: the hook does not see HTTP/2's
    /// `:authority`, and browsers always send `Host` over HTTP/1.1 and speak no cleartext HTTP/2.
    /// A request without `Origin` passes the second step, so a foreign page can make a `GET` run,
    /// though it cannot read the answer.
    fn judge(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        let own = match only(headers, &HOST).map_err(|Unreadable| Refusal::Host)? {
            // The listener speaks cleartext only, so its own origin is an `http` one.
            Some(host) => Some(Origin::of(Scheme::Http, host).ok_or(Refusal::Host)?),
            None => None,
        };
        if own.as_ref().is_some_and(|own| !self.takes_host(&own.host)) {
            return Err(Refusal::Host);
        }
        let Some(origin) = only(headers, &ORIGIN).map_err(|Unreadable| Refusal::Origin)? else {
            return Ok(());
        };
        let origin = Origin::parse(origin).ok_or(Refusal::Origin)?;
        if own.as_ref() == Some(&origin) || self.allows(&origin) {
            Ok(())
        } else {
            Err(Refusal::Origin)
        }
    }

    /// Whether a request may name `host`: DNS rebinding needs a name of the attacker's own, so an
    /// address, `localhost` and the hosts of the allowed origins are safe.
    fn takes_host(&self, host: &Host) -> bool {
        match host {
            Host::Ip(_) => true,
            Host::Name(name) => {
                name == "localhost" || self.allowed.iter().any(|allowed| allowed.0.host == *host)
            }
        }
    }

    /// Whether `origin` is an allowed one.
    fn allows(&self, origin: &Origin) -> bool {
        self.allowed.iter().any(|allowed| allowed.0 == *origin)
    }
}

/// A header sent more than once, or whose value is not visible ASCII.
struct Unreadable;

/// The one value of the header `name`, or nothing when it is absent.
fn only<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Option<&'a str>, Unreadable> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(value), None) => value.to_str().map(Some).map_err(|_| Unreadable),
        (Some(_), Some(_)) => Err(Unreadable),
    }
}

#[tonic::async_trait]
impl AuthDecider for OriginRule {
    async fn decide(&self, request: &RequestParts<'_>) -> Decision {
        match self.judge(request.headers) {
            Ok(()) => Decision::Allow {
                inject_headers: HeaderMap::new(),
            },
            Err(refusal) => Decision::Deny {
                status: StatusCode::FORBIDDEN,
                body: refusal.status().to_string().into(),
            },
        }
    }
}

impl CorsOrigins for OriginRule {
    fn admits(&self, origin: &str) -> bool {
        Origin::parse(origin).is_some_and(|origin| self.allows(&origin))
    }
}
