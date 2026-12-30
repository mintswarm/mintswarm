#![cfg(test)]
//! The session-cookie step of `mintswarm-transcode`, over a recording `AuthService`: the cookie
//! becomes `authorization` metadata on HTTP JSON, a state-changing request without the CSRF
//! header is refused before the service runs, safe methods need no CSRF header, gRPC and an
//! explicit `authorization` pass unchanged, and a doubled cookie injects nothing.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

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
use mintswarm_transcode::{ApiInfo, Transcoder};
use serde_json::Value;
use tokio::sync::oneshot;
use tonic::service::Routes;
use tonic::transport::Channel;
use tonic::{Request, Response, Status};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The session cookie's name.
const COOKIE: &str = "mintswarm_session";
/// The CSRF header's name.
const CSRF: &str = "x-mintswarm-csrf";

/// What the service saw: each call's RPC name and its `authorization`, if any.
type Seen = Arc<Mutex<Vec<(&'static str, Option<String>)>>>;

/// An `AuthService` that records `GetSession` and `RevokeSession` and answers them; every other
/// call is `UNIMPLEMENTED`.
#[derive(Clone, Default)]
struct Recording {
    seen: Seen,
}

impl Recording {
    fn record<T>(&self, name: &'static str, request: &Request<T>) {
        let authorization = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        self.seen
            .lock()
            .expect("the record is not poisoned")
            .push((name, authorization));
    }

    fn seen(&self) -> Vec<(&'static str, Option<String>)> {
        self.seen
            .lock()
            .expect("the record is not poisoned")
            .clone()
    }
}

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
        self.record("GetSession", &request);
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
        request: Request<RevokeSessionRequest>,
    ) -> Result<Response<RevokeSessionResponse>, Status> {
        self.record("RevokeSession", &request);
        Ok(Response::new(RevokeSessionResponse {}))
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

/// A served transcoder: its address, the recording service and the sender that stops it.
struct Served {
    addr: SocketAddr,
    service: Recording,
    _stop: oneshot::Sender<()>,
}

/// Serves [`Recording`] through the transcoder with the session-cookie step on `127.0.0.1:0`,
/// forwarding `authorization`.
async fn start() -> Result<Served, Box<dyn std::error::Error>> {
    let recording = Recording::default();
    let pool = mintswarm_proto::descriptor_pool()?.clone();
    let service = Transcoder::new(pool, ApiInfo::new("mintswarm Control API", "1"))
        .forwarded_headers(["authorization"])
        .session_cookie(COOKIE, CSRF)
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

/// An HTTP JSON call: `method` on `path` with `headers`, giving the status and the body.
async fn call(
    addr: SocketAddr,
    method: reqwest::Method,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<(u16, Value), Box<dyn std::error::Error>> {
    let mut request = reqwest::Client::new()
        .request(method, format!("http://{addr}{path}"))
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.body("{}").send().await?;
    let status = response.status().as_u16();
    let text = response.text().await?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

const REVOKE: &str = "/v1/auth/sessions/s-1/revoke";
const SESSION: &str = "/v1/auth/session";

#[tokio::test]
async fn the_cookie_becomes_authorization_with_the_csrf_header() -> TestResult {
    let served = start().await?;
    let cookie = format!("theme=dark; {COOKIE}=token-123");
    let (status, _) = call(
        served.addr,
        reqwest::Method::POST,
        REVOKE,
        &[("cookie", &cookie), (CSRF, "1")],
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(
        served.service.seen(),
        [("RevokeSession", Some("Bearer token-123".to_owned()))]
    );
    Ok(())
}

#[tokio::test]
async fn a_state_changing_request_without_the_csrf_header_is_refused() -> TestResult {
    let served = start().await?;
    let cookie = format!("{COOKIE}=token-123");
    let (status, body) = call(
        served.addr,
        reqwest::Method::POST,
        REVOKE,
        &[("cookie", &cookie)],
    )
    .await?;
    assert_eq!(status, 403);
    assert_eq!(body["code"], 7);
    assert_eq!(body["details"][0]["reason"], "CSRF_HEADER_MISSING");
    assert!(served.service.seen().is_empty(), "the service never ran");
    Ok(())
}

#[tokio::test]
async fn a_safe_method_needs_no_csrf_header() -> TestResult {
    let served = start().await?;
    let cookie = format!("{COOKIE}=token-123");
    let (status, _) = call(
        served.addr,
        reqwest::Method::GET,
        SESSION,
        &[("cookie", &cookie)],
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(
        served.service.seen(),
        [("GetSession", Some("Bearer token-123".to_owned()))]
    );
    Ok(())
}

#[tokio::test]
async fn an_explicit_authorization_passes_unchanged_and_unchecked() -> TestResult {
    let served = start().await?;
    let cookie = format!("{COOKIE}=token-123");
    let (status, _) = call(
        served.addr,
        reqwest::Method::POST,
        REVOKE,
        &[("cookie", &cookie), ("authorization", "Bearer own-token")],
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(
        served.service.seen(),
        [("RevokeSession", Some("Bearer own-token".to_owned()))]
    );
    Ok(())
}

#[tokio::test]
async fn a_doubled_cookie_injects_nothing() -> TestResult {
    let served = start().await?;
    let doubled = format!("{COOKIE}=one; {COOKIE}=two");
    let (status, _) = call(
        served.addr,
        reqwest::Method::GET,
        SESSION,
        &[("cookie", &doubled)],
    )
    .await?;
    assert_eq!(status, 200);
    // Across two Cookie headers too.
    let mut request = reqwest::Client::new().get(format!("http://{}{SESSION}", served.addr));
    request = request
        .header("cookie", format!("{COOKIE}=one"))
        .header("cookie", format!("{COOKIE}=two"));
    assert_eq!(request.send().await?.status().as_u16(), 200);
    // And a doubled cookie on a write is not refused for its CSRF header: it carries no session.
    let (status, _) = call(
        served.addr,
        reqwest::Method::POST,
        REVOKE,
        &[("cookie", &doubled)],
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(
        served.service.seen(),
        [
            ("GetSession", None),
            ("GetSession", None),
            ("RevokeSession", None)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn grpc_is_left_alone() -> TestResult {
    let served = start().await?;
    let channel = Channel::from_shared(format!("http://{}", served.addr))?
        .connect()
        .await?;
    let mut client = AuthServiceClient::new(channel);
    let mut request = Request::new(RevokeSessionRequest {
        session_id: "s-1".to_owned(),
    });
    request.metadata_mut().insert(
        "cookie",
        format!("{COOKIE}=token-123")
            .parse()
            .expect("valid metadata"),
    );
    client.revoke_session(request).await?;
    assert_eq!(served.service.seen(), [("RevokeSession", None)]);
    Ok(())
}
