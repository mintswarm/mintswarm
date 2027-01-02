#![cfg(test)]
//! The proxy-header step over one loopback listener, with its value rule built from a proxy
//! provider's `ProxySettings` as `serve` builds it: over gRPC and over HTTP JSON, a header from
//! an untrusted peer reaches the service as no metadata, even with an `X-Forwarded-For` naming a
//! trusted address, a trusted peer's header reaches it as its value, a doubled or unfit value as
//! no metadata, and a request carrying the internal name itself is refused before the service.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use mintswarm_config::{ProxySettings, TrustedProxy};
use mintswarm_proto::auth::v1::auth_service_client::AuthServiceClient;
use mintswarm_proto::auth::v1::auth_service_server::{AuthService, AuthServiceServer};
use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptOwnersResponse, BeginFreshSignInRequest, BeginFreshSignInResponse,
    BeginHostConfirmRequest, BeginHostConfirmResponse, BeginLinkRequest, BeginLinkResponse,
    BeginLoginRequest, BeginLoginResponse, CompleteFreshSignInRequest, CompleteFreshSignInResponse,
    CompleteLinkRequest, CompleteLinkResponse, CompleteLoginRequest, CompleteLoginResponse,
    GetAcceptedStateRequest, GetAcceptedStateResponse, GetLinkRequest, GetLinkResponse,
    GetSessionRequest, GetSessionResponse, ListProvidersRequest, ListProvidersResponse,
    ListSessionsRequest, ListSessionsResponse, LogoutRequest, LogoutResponse,
    PollDeviceLinkRequest, PollDeviceLinkResponse, PollDeviceLoginRequest, PollDeviceLoginResponse,
    PollFreshSignInRequest, PollFreshSignInResponse, RevokeSessionRequest, RevokeSessionResponse,
    UnlinkRequest, UnlinkResponse,
};
use mintswarm_transcode::{ApiInfo, ProxySubject, Transcoder};
use tokio::sync::oneshot;
use tonic::metadata::{MetadataKey, MetadataValue};
use tonic::service::Routes;
use tonic::transport::Channel;
use tonic::{Code, Request, Response, Status};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The header the trusted provider reads, from `127.0.0.1`, the tests' own peer.
const TRUSTED: &str = "x-forwarded-user";

/// The header the untrusted provider reads, only from [`ELSEWHERE`].
const UNTRUSTED: &str = "x-remote-user";

/// The one address the untrusted provider trusts, which the tests never connect from.
const ELSEWHERE: &str = "192.0.2.1";

/// The internal name `header`'s trusted value is passed on under, as `serve` names it.
fn internal(header: &str) -> String {
    format!("x-mintswarm-proxy-{header}")
}

/// What one `GetSession` call's metadata held under each internal name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Seen {
    /// The value under the trusted header's internal name.
    trusted: Option<String>,
    /// The value under the untrusted header's internal name.
    untrusted: Option<String>,
}

/// The test service: `GetSession` records what its metadata held and answers an empty session;
/// every other call is `UNIMPLEMENTED`.
#[derive(Clone, Default)]
struct Recording {
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Recording {
    /// What the last call saw.
    fn last(&self) -> Seen {
        self.seen
            .lock()
            .expect("the record")
            .last()
            .cloned()
            .expect("a call reached the service")
    }

    /// How many calls reached the service.
    fn calls(&self) -> usize {
        self.seen.lock().expect("the record").len()
    }
}

/// `UNIMPLEMENTED`, for every call but `GetSession`.
fn unimplemented<T>() -> Result<Response<T>, Status> {
    Err(Status::unimplemented("not in the test"))
}

#[tonic::async_trait]
impl AuthService for Recording {
    async fn list_providers(
        &self,
        _request: Request<ListProvidersRequest>,
    ) -> Result<Response<ListProvidersResponse>, Status> {
        unimplemented()
    }

    async fn begin_login(
        &self,
        _request: Request<BeginLoginRequest>,
    ) -> Result<Response<BeginLoginResponse>, Status> {
        unimplemented()
    }

    async fn poll_device_login(
        &self,
        _request: Request<PollDeviceLoginRequest>,
    ) -> Result<Response<PollDeviceLoginResponse>, Status> {
        unimplemented()
    }

    async fn complete_login(
        &self,
        _request: Request<CompleteLoginRequest>,
    ) -> Result<Response<CompleteLoginResponse>, Status> {
        unimplemented()
    }

    async fn get_session(
        &self,
        request: Request<GetSessionRequest>,
    ) -> Result<Response<GetSessionResponse>, Status> {
        let read = |header: &str| {
            request
                .metadata()
                .get(internal(header))
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let seen = Seen {
            trusted: read(TRUSTED),
            untrusted: read(UNTRUSTED),
        };
        self.seen.lock().expect("the record").push(seen);
        Ok(Response::new(GetSessionResponse::default()))
    }

    async fn list_sessions(
        &self,
        _request: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        unimplemented()
    }

    async fn revoke_session(
        &self,
        _request: Request<RevokeSessionRequest>,
    ) -> Result<Response<RevokeSessionResponse>, Status> {
        unimplemented()
    }

    async fn logout(
        &self,
        _request: Request<LogoutRequest>,
    ) -> Result<Response<LogoutResponse>, Status> {
        unimplemented()
    }

    async fn begin_link(
        &self,
        _request: Request<BeginLinkRequest>,
    ) -> Result<Response<BeginLinkResponse>, Status> {
        unimplemented()
    }

    async fn poll_device_link(
        &self,
        _request: Request<PollDeviceLinkRequest>,
    ) -> Result<Response<PollDeviceLinkResponse>, Status> {
        unimplemented()
    }

    async fn complete_link(
        &self,
        _request: Request<CompleteLinkRequest>,
    ) -> Result<Response<CompleteLinkResponse>, Status> {
        unimplemented()
    }

    async fn unlink(
        &self,
        _request: Request<UnlinkRequest>,
    ) -> Result<Response<UnlinkResponse>, Status> {
        unimplemented()
    }

    async fn get_link(
        &self,
        _request: Request<GetLinkRequest>,
    ) -> Result<Response<GetLinkResponse>, Status> {
        unimplemented()
    }

    async fn begin_fresh_sign_in(
        &self,
        _request: Request<BeginFreshSignInRequest>,
    ) -> Result<Response<BeginFreshSignInResponse>, Status> {
        unimplemented()
    }

    async fn poll_fresh_sign_in(
        &self,
        _request: Request<PollFreshSignInRequest>,
    ) -> Result<Response<PollFreshSignInResponse>, Status> {
        unimplemented()
    }

    async fn complete_fresh_sign_in(
        &self,
        _request: Request<CompleteFreshSignInRequest>,
    ) -> Result<Response<CompleteFreshSignInResponse>, Status> {
        unimplemented()
    }

    async fn begin_host_confirm(
        &self,
        _request: Request<BeginHostConfirmRequest>,
    ) -> Result<Response<BeginHostConfirmResponse>, Status> {
        unimplemented()
    }

    async fn get_accepted_state(
        &self,
        _request: Request<GetAcceptedStateRequest>,
    ) -> Result<Response<GetAcceptedStateResponse>, Status> {
        unimplemented()
    }

    async fn accept_owners(
        &self,
        _request: Request<AcceptOwnersRequest>,
    ) -> Result<Response<AcceptOwnersResponse>, Status> {
        unimplemented()
    }
}

/// The value rule of a proxy provider reading `header` from `trusted`, built from its
/// `ProxySettings` as `serve` builds it.
fn subject(header: &str, trusted: &str) -> ProxySubject {
    let settings = ProxySettings {
        header: header.to_owned(),
        trusted_proxies: vec![TrustedProxy::parse(trusted).expect("an address")],
    };
    Arc::new(move |peer, values| settings.subject(peer, values))
}

/// A served transcoder: its address, the recording service and the sender that stops it.
struct Served {
    addr: SocketAddr,
    service: Recording,
    _stop: oneshot::Sender<()>,
}

/// Serves [`Recording`] on `127.0.0.1:0` with the two proxy headers.
async fn start() -> Result<Served, Box<dyn std::error::Error>> {
    let pool = mintswarm_proto::descriptor_pool()?.clone();
    let recording = Recording::default();
    let service = Transcoder::new(pool, ApiInfo::new("mintswarm Control API", "1"))
        .proxy_header(TRUSTED, internal(TRUSTED), subject(TRUSTED, "127.0.0.1"))
        .proxy_header(
            UNTRUSTED,
            internal(UNTRUSTED),
            subject(UNTRUSTED, ELSEWHERE),
        )
        .service(Routes::new(AuthServiceServer::new(recording.clone())))?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(service.serve(listener, async {
        let _ = stopped.await;
    }));
    Ok(Served {
        addr,
        service: recording,
        _stop: stop,
    })
}

/// `GET /v1/auth/session` over HTTP JSON with `headers`, each value as raw bytes: the status
/// and the body.
async fn http_json(
    addr: SocketAddr,
    headers: &[(&str, &[u8])],
) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let mut request = reqwest::Client::new().get(format!("http://{addr}/v1/auth/session"));
    for (name, value) in headers {
        request = request.header(*name, reqwest::header::HeaderValue::from_bytes(value)?);
    }
    let response = request.send().await?;
    Ok((response.status().as_u16(), response.text().await?))
}

/// `GetSession` over gRPC with `metadata`, each entry appended.
async fn grpc(addr: SocketAddr, metadata: &[(&str, &str)]) -> Result<(), Status> {
    let channel = Channel::from_shared(format!("http://{addr}"))
        .expect("a URI")
        .connect()
        .await
        .expect("connects");
    let mut request = Request::new(GetSessionRequest {});
    for (name, value) in metadata {
        let name = MetadataKey::from_bytes(name.as_bytes()).expect("a metadata key");
        let value: MetadataValue<_> = value.parse().expect("an ASCII value");
        request.metadata_mut().append(name, value);
    }
    AuthServiceClient::new(channel)
        .get_session(request)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn an_untrusted_peers_header_reaches_the_service_as_no_metadata() -> TestResult {
    let served = start().await?;
    let untrusted = Seen::default();

    let (status, body) = http_json(served.addr, &[(UNTRUSTED, b"mallory")]).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(served.service.last(), untrusted);
    grpc(served.addr, &[(UNTRUSTED, "mallory")]).await?;
    assert_eq!(served.service.last(), untrusted);

    // The step reads the connection's peer, `RequestParts::client.peer()`, never the resolved
    // client address `ip()`, so an `X-Forwarded-For` naming the trusted address changes nothing.
    let (status, body) = http_json(
        served.addr,
        &[
            (UNTRUSTED, b"mallory"),
            ("x-forwarded-for", ELSEWHERE.as_bytes()),
        ],
    )
    .await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(served.service.last(), untrusted);
    grpc(
        served.addr,
        &[(UNTRUSTED, "mallory"), ("x-forwarded-for", ELSEWHERE)],
    )
    .await?;
    assert_eq!(served.service.last(), untrusted);
    Ok(())
}

#[tokio::test]
async fn a_trusted_peers_header_reaches_the_service_as_its_value() -> TestResult {
    let served = start().await?;
    let alice = Seen {
        trusted: Some("alice".to_owned()),
        untrusted: None,
    };

    let (status, body) = http_json(served.addr, &[(TRUSTED, b"alice")]).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(served.service.last(), alice);
    grpc(served.addr, &[(TRUSTED, "alice")]).await?;
    assert_eq!(served.service.last(), alice);

    let (status, body) = http_json(served.addr, &[]).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(served.service.last(), Seen::default());
    Ok(())
}

#[tokio::test]
async fn a_doubled_or_unfit_value_reaches_the_service_as_no_metadata() -> TestResult {
    let served = start().await?;

    // Each HTTP JSON call answers as the service does, never 400 for the value.
    for headers in [
        &[(TRUSTED, &b"alice"[..]), (TRUSTED, &b"bob"[..])][..],
        &[(TRUSTED, "José".as_bytes())][..],
        &[(TRUSTED, &b"al\tice"[..])][..],
    ] {
        let (status, body) = http_json(served.addr, headers).await?;
        assert_eq!(status, 200, "{body}");
        assert_eq!(served.service.last(), Seen::default(), "{headers:?}");
    }
    // gRPC metadata carries only visible ASCII, and HTTP/1.1 trims a value's surrounding spaces,
    // so a doubled value and one with a leading space stand for the unfit ones over gRPC.
    for metadata in [
        &[(TRUSTED, "alice"), (TRUSTED, "bob")][..],
        &[(TRUSTED, " alice")][..],
    ] {
        grpc(served.addr, metadata).await?;
        assert_eq!(served.service.last(), Seen::default(), "{metadata:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_client_sent_internal_name_is_refused_before_the_service() -> TestResult {
    let served = start().await?;
    let forged = internal(TRUSTED);

    let (status, body) = http_json(served.addr, &[(forged.as_str(), b"alice")]).await?;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("PROXY_METADATA_FORBIDDEN"), "{body}");
    let (status, body) = http_json(
        served.addr,
        &[(TRUSTED, b"alice"), (internal(UNTRUSTED).as_str(), b"bob")],
    )
    .await?;
    assert_eq!(status, 403, "{body}");

    let refused = grpc(served.addr, &[(forged.as_str(), "alice")])
        .await
        .expect_err("refused");
    assert_eq!(refused.code(), Code::PermissionDenied, "{refused:?}");
    assert_eq!(served.service.calls(), 0);
    Ok(())
}
