//! Serves tonic routes as gRPC and as HTTP JSON on one port.
//!
//! An RPC is reachable over HTTP JSON only at the route its `google.api.http`
//! annotation names; the answers are ProtoJSON, with camelCase names, enum
//! names, 64-bit integers as strings and default values written, and a
//! `google.rpc.Status` error is answered with its standard HTTP status. Beside
//! the annotated routes the service answers only [`OPENAPI_PATH`] and
//! [`HEALTH_PATHS`]; every other HTTP path gets 404.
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
use structured_proxy::config::{OpenApiConfig, ProxyConfig};
use structured_proxy::hooks::{ExtraRoute, ExtraRouteHandler, RouteRequest, RouteResponse};
use structured_proxy::transcode::RpcSelection;
use structured_proxy::{ProxyServer, ProxyService, ServeOptions};
use tokio::net::TcpListener;
use tonic::service::Routes;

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
#[derive(Clone, Debug)]
pub struct Transcoder {
    /// The descriptors of the services served, with their annotations.
    pool: DescriptorPool,
    /// The API's identity.
    info: ApiInfo,
    /// The request headers passed to the services as metadata.
    forwarded_headers: Vec<String>,
}

impl Transcoder {
    /// A transcoder of the annotated RPCs in `pool`, for the API `info`
    /// names, forwarding no request header.
    pub fn new(pool: DescriptorPool, info: ApiInfo) -> Self {
        Self {
            pool,
            info,
            forwarded_headers: Vec::new(),
        }
    }

    /// Passes the HTTP request headers `names` to the services as gRPC
    /// metadata; only these reach them. Replaces any earlier list.
    #[must_use]
    pub fn forwarded_headers(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.forwarded_headers = names.into_iter().map(Into::into).collect();
        self
    }

    /// The service answering `routes` over gRPC and their annotated RPCs over
    /// HTTP JSON, with [`OPENAPI_PATH`] and [`HEALTH_PATHS`].
    ///
    /// # Errors
    ///
    /// [`Error::Build`] when the library refuses the descriptors or the
    /// configuration, or the OpenAPI document cannot be configured.
    pub fn service(self, routes: Routes) -> Result<TranscodeService, Error> {
        let document = openapi(&self.pool, &self.info, &[] as &[&str])?;
        let body = serde_json::to_string_pretty(&document).map_err(build_error)?;
        let route = ExtraRoute::new(Method::GET, OPENAPI_PATH, Arc::new(OpenApiRoute { body }));

        let mut config = ProxyConfig::default();
        config.service.name = self.info.title;
        config.metrics.enabled = false;
        let service = ProxyServer::from_config(config)
            .with_descriptors(self.pool)
            .with_forwarded_headers(self.forwarded_headers)
            .with_extra_routes([route])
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
