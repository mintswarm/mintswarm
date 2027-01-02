//! Serves tonic routes as gRPC and as HTTP JSON on one port.
//!
//! An RPC is reachable over HTTP JSON only at the route its `google.api.http`
//! annotation names; the answers are ProtoJSON, with camelCase names, enum
//! names, 64-bit integers as strings and default values written, and a
//! `google.rpc.Status` error is answered with its standard HTTP status. Beside
//! the annotated routes the service answers only [`OPENAPI_PATH`] and
//! [`HEALTH_PATHS`]; every other HTTP path gets 404.
//!
//! Only web pages of the service's own origin and of the
//! [allowed origins](Transcoder::allowed_origins) may call it, over either
//! protocol. Every request is judged before a service or a route runs:
//!
//! 1. Its `Host`, when it has one, is an IP address, `localhost` or the host
//!    of an allowed origin, on any port; otherwise it could be a DNS name
//!    rebound to the listener's address.
//! 2. Its `Origin`, when it has one, is an allowed origin or `http://`
//!    followed by its `Host`.
//!
//! Any other request is answered 403 with a `google.rpc.Status` whose
//! `ErrorInfo` reason is `HOST_NOT_ALLOWED` or `ORIGIN_NOT_ALLOWED`, and over
//! gRPC and gRPC-Web `PERMISSION_DENIED`. Only allowed origins get CORS
//! headers. Browsers send no `Origin` on some `GET`s, so a foreign page can
//! make a `GET` run without reading its answer: an RPC bound to `GET` must
//! never change anything.
//!
//! With a [session cookie](Transcoder::session_cookie), a request that passed
//! those steps is judged once more, on HTTP JSON only: a gRPC or gRPC-Web
//! request, and one with its own `authorization` header, pass unchanged. When
//! the request's `Cookie` headers carry the named cookie exactly once (a
//! cookie sent twice counts as absent), a method other than `GET`, `HEAD` or
//! `OPTIONS` without the CSRF header is answered 403 with the `ErrorInfo`
//! reason `CSRF_HEADER_MISSING`, and any other gets
//! `authorization: Bearer <the cookie's value>`, which reaches the service
//! when `authorization` is among the
//! [forwarded headers](Transcoder::forwarded_headers). A foreign page cannot
//! set the CSRF header without a CORS preflight, which only allowed origins
//! pass.
//!
//! With [proxy headers](Transcoder::proxy_header), every request that passed the origin rule,
//! gRPC and gRPC-Web included, is judged by the proxy-header step before the session-cookie
//! step. A request that carries one of the internal metadata names itself is answered 403 with
//! the `ErrorInfo` reason `PROXY_METADATA_FORBIDDEN`, and over gRPC `PERMISSION_DENIED`. For any
//! other, each configured header's values are judged, with the connection's peer address, by the
//! value rule the caller gives; the peer is the TCP peer, never the client address resolved
//! from `X-Forwarded-For`, which a client could set. A value the rule gives is passed on under
//! the header's internal metadata name, and when it gives nothing, nothing is. The configured
//! header itself is never forwarded over HTTP JSON; over gRPC it reaches the services as
//! ordinary metadata, which only the internal name is to be trusted over.
//!
//! This crate is the only code that names the transcoding library,
//! structured-proxy in embedded mode: no public item here names one of its
//! types.
//!
//! ```no_run
//! # async fn run(routes: tonic::service::Routes) -> Result<(), Box<dyn std::error::Error>> {
//! use mintswarm_transcode::{ApiInfo, Transcoder};
//!
//! let pool = mintswarm_proto::descriptor_pool()?.clone();
//! let info = ApiInfo::new("mintswarm Control API", "1");
//! let service = Transcoder::new(pool, info).service(routes)?;
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
//! service.serve(listener, std::future::pending()).await?;
//! # Ok(())
//! # }
//! ```

use std::future::Future;
use std::sync::Arc;

use http::header::CONTENT_TYPE;
use http::{HeaderValue, Method, StatusCode};
use prost_reflect::DescriptorPool;
use structured_proxy::config::{OpenApiConfig, ProxyConfig, ScopeConfig, Traffic};
use structured_proxy::hooks::{ExtraRoute, ExtraRouteHandler, RouteRequest, RouteResponse};
use structured_proxy::transcode::RpcSelection;
use structured_proxy::{ProxyServer, ProxyService, ServeOptions};
use tokio::net::TcpListener;
use tonic::service::Routes;

use crate::origins::OriginRule;
pub use crate::origins::{AllowedOrigin, InvalidOrigin};
use crate::proxy_header::ProxyHeader;
pub use crate::proxy_header::ProxySubject;
pub use crate::session_cookie::only_cookie;
use crate::session_cookie::{Gate, SessionCookie};

mod origins;
mod proxy_header;
mod session_cookie;

/// Where the library mounts its forward-auth endpoint, which comes with the
/// decision hook and cannot be left out. `#` ends the path of a request
/// target, so no request reaches this one.
const UNREACHABLE_PATH: &str = "/#";

/// The path the OpenAPI document is served at.
pub const OPENAPI_PATH: &str = "/openapi.json";

/// The health probes the service answers: the aggregate, liveness, readiness
/// and startup probes. The readiness probe asks the routes'
/// `grpc.health.v1` service, and answers 503 when the routes have none.
pub const HEALTH_PATHS: [&str; 4] = [
    "/health",
    "/health/live",
    "/health/ready",
    "/health/startup",
];

/// The identity of the API served: the OpenAPI document's title and version.
/// The title also names the service in the `/health` answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiInfo {
    /// The API's title, such as `mintswarm Control API`.
    pub title: String,
    /// The API's version.
    pub version: String,
}

impl ApiInfo {
    /// The API titled `title` at `version`.
    pub fn new(title: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            version: version.into(),
        }
    }
}

/// Why the transcoder could not be built.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The library refused the configuration or the descriptors, as it
    /// reports it.
    #[error("the transcoder does not build: {0}")]
    Build(String),
}

/// Builds a [`TranscodeService`] over a descriptor pool.
#[derive(Clone)]
pub struct Transcoder {
    /// The descriptors of the services served, with their annotations.
    pool: DescriptorPool,
    /// The API's identity.
    info: ApiInfo,
    /// The request headers passed to the services as metadata.
    forwarded_headers: Vec<String>,
    /// The origins whose pages may call, beside the service's own.
    allowed_origins: Vec<AllowedOrigin>,
    /// The session cookie's name and the CSRF header's, when the session-cookie step runs.
    session_cookie: Option<(String, String)>,
    /// Each configured proxy header, its internal metadata name and its value rule.
    proxy_headers: Vec<(String, String, ProxySubject)>,
}

impl std::fmt::Debug for Transcoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let proxies: Vec<(&str, &str)> = self
            .proxy_headers
            .iter()
            .map(|(header, metadata, _)| (header.as_str(), metadata.as_str()))
            .collect();
        f.debug_struct("Transcoder")
            .field("info", &self.info)
            .field("forwarded_headers", &self.forwarded_headers)
            .field("allowed_origins", &self.allowed_origins)
            .field("session_cookie", &self.session_cookie)
            .field("proxy_headers", &proxies)
            .finish_non_exhaustive()
    }
}

impl Transcoder {
    /// A transcoder of the annotated RPCs in `pool`, for the API `info`
    /// names, forwarding no request header and allowing no origin but its own.
    pub fn new(pool: DescriptorPool, info: ApiInfo) -> Self {
        Self {
            pool,
            info,
            forwarded_headers: Vec::new(),
            allowed_origins: Vec::new(),
            session_cookie: None,
            proxy_headers: Vec::new(),
        }
    }

    /// Passes the HTTP request headers `names` to the services as gRPC
    /// metadata; only these reach them. Replaces any earlier list.
    #[must_use]
    pub fn forwarded_headers(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.forwarded_headers = names.into_iter().map(Into::into).collect();
        self
    }

    /// Lets the web pages of `origins` call the service and read its answers,
    /// beside those of its own origin. Replaces any earlier list.
    #[must_use]
    pub fn allowed_origins(mut self, origins: impl IntoIterator<Item = AllowedOrigin>) -> Self {
        self.allowed_origins = origins.into_iter().collect();
        self
    }

    /// Turns the session cookie `cookie_name` of an HTTP JSON request into
    /// `authorization` metadata, after the origin rule, and requires the
    /// header `csrf_header` on a state-changing request that carries it, as
    /// the crate docs describe. Replaces any earlier cookie.
    #[must_use]
    pub fn session_cookie(
        mut self,
        cookie_name: impl Into<String>,
        csrf_header: impl Into<String>,
    ) -> Self {
        self.session_cookie = Some((cookie_name.into(), csrf_header.into()));
        self
    }

    /// Passes the value a trusted proxy sets in `header` on to the services as the metadata
    /// `metadata_name`, as the crate docs describe: `subject` judges the header's values with
    /// the connection's peer address, and only a value it gives is passed on. A request that
    /// carries `metadata_name` itself is refused. Adds `metadata_name` to the forwarded headers;
    /// each call adds one header.
    #[must_use]
    pub fn proxy_header(
        mut self,
        header: impl Into<String>,
        metadata_name: impl Into<String>,
        subject: ProxySubject,
    ) -> Self {
        self.proxy_headers
            .push((header.into(), metadata_name.into(), subject));
        self
    }

    /// The service answering `routes` over gRPC and their annotated RPCs over
    /// HTTP JSON, with [`OPENAPI_PATH`] and [`HEALTH_PATHS`].
    ///
    /// # Errors
    ///
    /// [`Error::Build`] when the library refuses the descriptors or the
    /// configuration, the OpenAPI document cannot be configured, or the CSRF
    /// header, a proxy header or its metadata name is not a header name.
    pub fn service(self, routes: Routes) -> Result<TranscodeService, Error> {
        let document = openapi(&self.pool, &self.info, &[] as &[&str])?;
        let body = serde_json::to_string_pretty(&document).map_err(build_error)?;
        let route = ExtraRoute::new(Method::GET, OPENAPI_PATH, Arc::new(OpenApiRoute { body }));

        let mut config = ProxyConfig::default();
        config.service.name = self.info.title;
        config.metrics.enabled = false;
        let rule = Arc::new(OriginRule::new(self.allowed_origins));
        let cookie = match self.session_cookie {
            Some((name, csrf)) => Some(SessionCookie::new(
                name,
                http::HeaderName::try_from(csrf).map_err(build_error)?,
            )),
            None => None,
        };
        let mut forwarded = self.forwarded_headers;
        let mut proxies = Vec::with_capacity(self.proxy_headers.len());
        for (header, metadata, subject) in self.proxy_headers {
            let header = http::HeaderName::try_from(header).map_err(build_error)?;
            let metadata_name = http::HeaderName::try_from(metadata).map_err(build_error)?;
            forwarded.push(metadata_name.as_str().to_owned());
            proxies.push(ProxyHeader {
                header,
                metadata: metadata_name,
                subject,
            });
        }
        let gate = Arc::new(Gate {
            origins: rule.clone(),
            proxies,
            cookie,
        });
        let service = ProxyServer::from_config(config)
            .with_descriptors(self.pool)
            .with_forwarded_headers(forwarded)
            .with_extra_routes([route])
            .with_auth_decider(gate)
            .with_auth_decider_scope(ScopeConfig::traffic([Traffic::All]))
            .with_verify_path(UNREACHABLE_PATH)
            // Always set: without it and with no listed origin the library
            // gives every origin CORS headers.
            .with_cors_origins(rule)
            .service(routes)
            .map_err(build_error)?;
        Ok(TranscodeService { service })
    }
}

/// gRPC and HTTP JSON over one set of tonic routes, ready to serve.
pub struct TranscodeService {
    /// The library's service over the routes.
    service: ProxyService<Routes>,
}

impl std::fmt::Debug for TranscodeService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscodeService").finish_non_exhaustive()
    }
}

impl TranscodeService {
    /// Serves HTTP/1.1 and HTTP/2 without TLS on `listener` until `shutdown`
    /// completes.
    ///
    /// # Errors
    ///
    /// The listener fails.
    pub async fn serve(
        self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> std::io::Result<()> {
        structured_proxy::serve_with_shutdown(listener, self.service, ServeOptions::new(), shutdown)
            .await
    }
}

/// The OpenAPI document of the annotated RPCs of `services` in `pool`, titled
/// as `info` says; built from the descriptors alone, with nothing served.
///
/// Each of `services` is a full service name, such as
/// `mintswarm.control.v1.ObserveService`; an empty list selects every
/// annotated RPC in `pool`.
///
/// # Errors
///
/// [`Error::Build`] when the library does not take the title and version, or
/// one of `services` is no service of `pool`.
pub fn openapi(
    pool: &DescriptorPool,
    info: &ApiInfo,
    services: &[impl AsRef<str>],
) -> Result<serde_json::Value, Error> {
    let config: OpenApiConfig = serde_json::from_value(serde_json::json!({
        "title": info.title,
        "version": info.version,
    }))
    .map_err(build_error)?;
    let selection =
        RpcSelection::new(pool, services.iter().map(AsRef::as_ref)).map_err(build_error)?;
    Ok(structured_proxy::openapi::generate(
        pool,
        &config,
        &[],
        &selection,
    ))
}

/// The handler of [`OPENAPI_PATH`]: the document, built once.
struct OpenApiRoute {
    /// The document as pretty-printed JSON.
    body: String,
}

#[tonic::async_trait]
impl ExtraRouteHandler for OpenApiRoute {
    async fn handle(&self, _request: RouteRequest) -> RouteResponse {
        let mut response = RouteResponse::new(StatusCode::OK, self.body.clone());
        response.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        response
    }
}

/// Turns the library's error into [`Error::Build`].
fn build_error(error: impl std::fmt::Display) -> Error {
    Error::Build(format!("{error:#}"))
}
