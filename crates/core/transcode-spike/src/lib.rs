//! The spike of #1639: a two-RPC tonic service served through structured-proxy in embedded
//! mode, gRPC and HTTP JSON on one port, with a tonic interceptor in front of the service.
//! Never lands; `tests/embedded.rs` holds the checks.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use prost_reflect::DescriptorPool;
use structured_proxy::ProxyServer;
use structured_proxy::transcode::RpcSelection;
use tokio::net::TcpListener;
use tokio_stream::Stream;
use tonic::service::Routes;
use tonic::{Code, Request, Response, Status};
use tonic_types::{ErrorDetails, StatusExt};

/// The generated `spike.v1` messages, server and client.
pub mod pb {
    tonic::include_proto!("spike.v1");
}

use pb::spike_service_server::{SpikeService, SpikeServiceServer};
use pb::{CountRequest, CountResponse, EchoRequest, EchoResponse};

/// The descriptor set `build.rs` compiles: `spike.v1`, `google.rpc`, `google.api` and the
/// well-known types they import.
pub const DESCRIPTORS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/descriptors.bin"));

/// The metadata key the interceptor requires.
pub const TOKEN_HEADER: &str = "x-spike-token";

/// The `ErrorInfo` reason of the `Echo` failure.
pub const MISSING_REASON: &str = "SPIKE_MISSING";

/// The `ErrorInfo` domain of the `Echo` failure.
pub const MISSING_DOMAIN: &str = "spike.mintswarm";

/// The request extension the interceptor inserts, which the handler reports back.
#[derive(Clone, Copy, Debug)]
struct Intercepted;

/// The service: `Echo` and `Count`.
#[derive(Debug, Default)]
struct Spike;

#[tonic::async_trait]
impl SpikeService for Spike {
    async fn echo(&self, request: Request<EchoRequest>) -> Result<Response<EchoResponse>, Status> {
        let intercepted = request.extensions().get::<Intercepted>().is_some();
        let text = request.into_inner().text;
        if text == "missing" {
            let details = ErrorDetails::with_error_info(
                MISSING_REASON,
                MISSING_DOMAIN,
                [("text".to_owned(), text)],
            );
            return Err(Status::with_error_details(
                Code::NotFound,
                "nothing is called missing",
                details,
            ));
        }
        Ok(Response::new(EchoResponse { text, intercepted }))
    }

    type CountStream = Pin<Box<dyn Stream<Item = Result<CountResponse, Status>> + Send>>;

    async fn count(
        &self,
        request: Request<CountRequest>,
    ) -> Result<Response<Self::CountStream>, Status> {
        let n = request.into_inner().n;
        let stream = tokio_stream::iter((1..=n).map(|value| Ok(CountResponse { value })));
        Ok(Response::new(Box::pin(stream)))
    }
}

/// The descriptor pool of [`DESCRIPTORS`].
///
/// # Errors
///
/// The set does not decode.
pub fn descriptor_pool() -> anyhow::Result<DescriptorPool> {
    Ok(DescriptorPool::decode(DESCRIPTORS)?)
}

/// The spike service behind its interceptor, as tonic routes: the interceptor refuses a call
/// without [`TOKEN_HEADER`], counts every call it lets through in `calls`, and marks the
/// request for the handler.
pub fn routes(calls: Arc<AtomicUsize>) -> Routes {
    let interceptor = move |mut request: Request<()>| {
        if request.metadata().get(TOKEN_HEADER).is_none() {
            return Err(Status::unauthenticated("no x-spike-token"));
        }
        calls.fetch_add(1, Ordering::SeqCst);
        request.extensions_mut().insert(Intercepted);
        Ok(request)
    };
    Routes::new(SpikeServiceServer::with_interceptor(Spike, interceptor))
}

/// The proxy: every annotated RPC transcoded, the OpenAPI document served, and the token
/// header forwarded as metadata next to the default list.
///
/// # Errors
///
/// The descriptors or the OpenAPI section do not load.
pub fn proxy_server() -> anyhow::Result<ProxyServer> {
    Ok(ProxyServer::new()
        .with_descriptors(descriptor_pool()?)
        .with_openapi(structured_proxy::config::from_yaml("title: spike\n")?)
        .with_forwarded_headers(["authorization", "x-request-id", "user-agent", TOKEN_HEADER]))
}

/// Serves gRPC and HTTP JSON on `listener` until the future is dropped.
///
/// # Errors
///
/// The proxy does not build, or the listener fails.
pub async fn serve(listener: TcpListener, calls: Arc<AtomicUsize>) -> anyhow::Result<()> {
    let service = proxy_server()?.service(routes(calls))?;
    structured_proxy::serve(listener, service).await?;
    Ok(())
}

/// The OpenAPI document of the spike service, built from the descriptor pool alone, with no
/// listener.
///
/// # Errors
///
/// The descriptors or the OpenAPI section do not load.
pub fn openapi_document() -> anyhow::Result<serde_json::Value> {
    let pool = descriptor_pool()?;
    let config = structured_proxy::config::from_yaml("title: spike\n")?;
    Ok(structured_proxy::openapi::generate(
        &pool,
        &config,
        &[],
        &RpcSelection::default(),
    ))
}
