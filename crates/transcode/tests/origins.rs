#![cfg(test)]
//! The origin rule of `mintswarm-transcode` over one loopback listener: a counting
//! `IntakeService` shows which requests reach a service, and raw HTTP/1.1 carries the `Host` and
//! `Origin` headers an HTTP client would refuse to send. The origins' own parsing and the list of
//! the `GET` routes need no server.

use std::collections::BTreeSet;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mintswarm_proto::control::v1::intake_service_client::IntakeServiceClient;
use mintswarm_proto::control::v1::intake_service_server::{IntakeService, IntakeServiceServer};
use mintswarm_proto::control::v1::{
    DraftTicketRequest, SearchTicketsRequest, SearchTicketsResponse, SubmitTicketRequest,
    TicketDraft, ValidateTicketRequest, ValidateTicketResponse,
};
use mintswarm_transcode::{AllowedOrigin, ApiInfo, InvalidOrigin, Transcoder, openapi};
use serde_json::Value;
use tokio::sync::oneshot;
use tonic::service::Routes;
use tonic::transport::Endpoint;
use tonic::{Code, Request, Response, Status};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The origin the tests allow, as the UI's development server has it.
const DEV_UI: &str = "http://localhost:5173";

/// An origin nothing allows.
const FOREIGN: &str = "http://evil.example";

/// A read at its annotated route.
const READ: &str = "/v1/projects/p/tickets:search";

/// A write at its annotated route.
const WRITE: &str = "/v1/projects/p/ticketDrafts";

/// A read at its gRPC path.
const GRPC_READ: &str = "/mintswarm.control.v1.IntakeService/SearchTickets";

/// An empty message in a gRPC frame.
const EMPTY_FRAME: &str = "\0\0\0\0\0";

/// How long one answer may take.
const ANSWER: Duration = Duration::from_secs(10);

/// Answers every call with its default and counts it.
struct Counting(Arc<AtomicUsize>);

impl Counting {
    /// Counts a call and answers it.
    fn answer<T: Default>(&self) -> Result<Response<T>, Status> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Response::new(T::default()))
    }
}

#[tonic::async_trait]
impl IntakeService for Counting {
    async fn draft_ticket(
        &self,
        _request: Request<DraftTicketRequest>,
    ) -> Result<Response<TicketDraft>, Status> {
        self.answer()
    }

    async fn validate_ticket(
        &self,
        _request: Request<ValidateTicketRequest>,
    ) -> Result<Response<ValidateTicketResponse>, Status> {
        self.answer()
    }

    async fn search_tickets(
        &self,
        _request: Request<SearchTicketsRequest>,
    ) -> Result<Response<SearchTicketsResponse>, Status> {
        self.answer()
    }

    async fn submit_ticket(
        &self,
        _request: Request<SubmitTicketRequest>,
    ) -> Result<Response<TicketDraft>, Status> {
        self.answer()
    }
}

/// A served transcoder; it stops when dropped.
struct Served {
    /// The loopback address gRPC and HTTP JSON share.
    addr: SocketAddr,
    /// How many calls reached the service.
    calls: Arc<AtomicUsize>,
    /// Stops the server when dropped.
    _stop: oneshot::Sender<()>,
}

/// One HTTP/1.1 answer.
#[derive(Debug)]
struct Answer {
    status: u16,
    /// The header lines, in lower case.
    head: Vec<String>,
    body: String,
    /// How many calls the request made reach the service.
    calls: usize,
}

impl Answer {
    /// The value of the header `name`, in lower case.
    fn header(&self, name: &str) -> Option<&str> {
        self.head
            .iter()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim)
    }

    /// The origin whose pages may read the answer.
    fn readable_by(&self) -> Option<&str> {
        self.header("access-control-allow-origin")
    }

    /// Asserts a refusal for `reason` that reached no service and that no page can read.
    fn assert_refused(&self, reason: &str, case: &str) {
        assert_eq!((self.status, self.calls), (403, 0), "{case}: {self:?}");
        assert_eq!(self.readable_by(), None, "{case}: {self:?}");
        let error: Value = serde_json::from_str(&self.body)
            .unwrap_or_else(|error| panic!("{case}: {error}: {self:?}"));
        assert_eq!(error["code"], 7, "{case}: {self:?}");
        let detail = &error["details"][0];
        assert_eq!(
            detail["@type"], "type.googleapis.com/google.rpc.ErrorInfo",
            "{case}: {self:?}"
        );
        assert_eq!(detail["reason"], reason, "{case}: {self:?}");
        assert_eq!(detail["domain"], "mintswarm.dev", "{case}: {self:?}");
    }
}

impl Served {
    /// Serves [`Counting`] on `127.0.0.1:0`, with `allowed` as the allowed origins.
    async fn start(allowed: &[&str]) -> TestResult<Self> {
        let origins: Vec<AllowedOrigin> = allowed
            .iter()
            .map(|origin| origin.parse())
            .collect::<Result<_, _>>()?;
        let calls = Arc::new(AtomicUsize::new(0));
        let pool = mintswarm_proto::descriptor_pool()?.clone();
        let service = Transcoder::new(pool, ApiInfo::new("test", "1"))
            .allowed_origins(origins)
            .service(Routes::new(IntakeServiceServer::new(Counting(
                calls.clone(),
            ))))?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(service.serve(listener, async {
            let _ = stopped.await;
        }));
        Ok(Self {
            addr,
            calls,
            _stop: stop,
        })
    }

    /// Sends `method target` with exactly `headers`, beside those that frame `body`.
    async fn send(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> TestResult<Answer> {
        let mut request = format!("{method} {target} HTTP/1.1\r\nconnection: close\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str(&format!("content-length: {}\r\n\r\n{body}", body.len()));
        let addr = self.addr;
        let before = self.calls.load(Ordering::SeqCst);
        let bytes = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
            let mut stream = TcpStream::connect(addr)?;
            stream.set_read_timeout(Some(ANSWER))?;
            stream.write_all(request.as_bytes())?;
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .await??;
        let text = String::from_utf8_lossy(&bytes);
        let (head, body) = text.split_once("\r\n\r\n").ok_or("no answer")?;
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .ok_or("no status line")?
            .parse()?;
        Ok(Answer {
            status,
            head: lines.map(str::to_ascii_lowercase).collect(),
            body: body.to_owned(),
            calls: self.calls.load(Ordering::SeqCst) - before,
        })
    }

    /// [`Served::send`] with the listener's address as `Host` and, if any, `origin`.
    async fn send_from(
        &self,
        origin: Option<&str>,
        (method, target, content_type, body): (&str, &str, &str, &str),
    ) -> TestResult<Answer> {
        let host = self.addr.to_string();
        let mut headers = vec![("host", host.as_str())];
        headers.extend(origin.map(|origin| ("origin", origin)));
        if !content_type.is_empty() {
            headers.push(("content-type", content_type));
        }
        self.send(method, target, &headers, body).await
    }
}

/// A request: its method, target, content type and body.
type Sent = (&'static str, &'static str, &'static str, &'static str);

/// The requests of the origin tests, and how many calls each makes reach the service.
/// Browsers send all but the last without asking first.
const REQUESTS: [(Sent, usize); 6] = [
    (("GET", READ, "", ""), 1),
    (("POST", WRITE, "", ""), 1),
    (("POST", WRITE, "text/plain", r#"{"title":"t"}"#), 1),
    (("GET", "/openapi.json", "", ""), 0),
    (("GET", "/health", "", ""), 0),
    (("POST", WRITE, "application/json", r#"{"title":"t"}"#), 1),
];

#[tokio::test]
async fn allowed_foreign_and_no_origin() -> TestResult {
    let served = Served::start(&[DEV_UI]).await?;
    let own = format!("http://{}", served.addr);
    for (request, calls) in REQUESTS {
        for (origin, readable_by) in [
            (Some(DEV_UI), Some(DEV_UI)),
            (Some(own.as_str()), None),
            (None, None),
        ] {
            let case = format!("{request:?} from {origin:?}");
            let answer = served.send_from(origin, request).await?;
            assert_eq!(
                (answer.status, answer.calls),
                (200, calls),
                "{case}: {answer:?}"
            );
            assert_eq!(answer.readable_by(), readable_by, "{case}: {answer:?}");
        }
        for origin in [
            FOREIGN,
            "null",
            "",
            "http://127.0.0.1:1",
            "https://localhost:5173",
        ] {
            let answer = served.send_from(Some(origin), request).await?;
            answer.assert_refused(
                "ORIGIN_NOT_ALLOWED",
                &format!("{request:?} from {origin:?}"),
            );
        }
    }

    let host = served.addr.to_string();
    let twice = [
        ("host", host.as_str()),
        ("origin", DEV_UI),
        ("origin", &own),
    ];
    let answer = served.send("GET", READ, &twice, "").await?;
    assert_eq!((answer.status, answer.calls), (403, 0), "{answer:?}");
    Ok(())
}

#[tokio::test]
async fn no_allowed_origin_is_closed() -> TestResult {
    let served = Served::start(&[]).await?;
    let own = format!("http://{}", served.addr);
    for (request, calls) in REQUESTS {
        let refused = served.send_from(Some(DEV_UI), request).await?;
        refused.assert_refused("ORIGIN_NOT_ALLOWED", &format!("{request:?}"));
        for origin in [Some(own.as_str()), None] {
            let answer = served.send_from(origin, request).await?;
            assert_eq!((answer.status, answer.calls), (200, calls), "{answer:?}");
            assert_eq!(answer.readable_by(), None, "{answer:?}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn preflights() -> TestResult {
    let served = Served::start(&[DEV_UI]).await?;
    let host = served.addr.to_string();
    for (target, method, asked) in [
        (READ, "GET", "x-mintswarm-client"),
        (WRITE, "POST", "content-type,x-mintswarm-client"),
        (
            GRPC_READ,
            "POST",
            "content-type,x-grpc-web,x-mintswarm-client",
        ),
    ] {
        for (origin, readable_by) in [(DEV_UI, Some(DEV_UI)), (FOREIGN, None), ("null", None)] {
            let headers = [
                ("host", host.as_str()),
                ("origin", origin),
                ("access-control-request-method", method),
                ("access-control-request-headers", asked),
            ];
            let answer = served.send("OPTIONS", target, &headers, "").await?;
            let case = format!("{target} from {origin}: {answer:?}");
            assert_eq!(answer.calls, 0, "{case}");
            assert_eq!(answer.readable_by(), readable_by, "{case}");
            if readable_by.is_some() {
                assert_eq!(answer.status, 200, "{case}");
                let allowed = answer.header("access-control-allow-headers");
                assert_eq!(allowed, Some(asked), "{case}");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn grpc_and_grpc_web() -> TestResult {
    let served = Served::start(&[DEV_UI]).await?;
    for content_type in ["application/grpc-web+proto", "application/grpc"] {
        let call = ("POST", GRPC_READ, content_type, EMPTY_FRAME);
        let answer = served.send_from(Some(FOREIGN), call).await?;
        assert_eq!(answer.calls, 0, "{content_type}: {answer:?}");
        assert_eq!(answer.readable_by(), None, "{content_type}: {answer:?}");
        assert_eq!(
            answer.header("grpc-status"),
            Some("7"),
            "{content_type}: {answer:?}"
        );
    }
    let call = ("POST", GRPC_READ, "application/grpc-web+proto", EMPTY_FRAME);
    let answer = served.send_from(Some(DEV_UI), call).await?;
    assert_eq!((answer.status, answer.calls), (200, 1), "{answer:?}");
    assert_eq!(answer.readable_by(), Some(DEV_UI), "{answer:?}");

    // Native gRPC, as the console MCP and the CLI call, also by a name such as compose gives.
    let endpoint = Endpoint::from_shared(format!("http://{}", served.addr))?.timeout(ANSWER);
    let named = endpoint.clone().origin("http://serve:8788".parse()?);
    for endpoint in [endpoint, named] {
        let mut client = IntakeServiceClient::new(endpoint.connect().await?);
        client
            .search_tickets(SearchTicketsRequest::default())
            .await?;
        let before = served.calls.load(Ordering::SeqCst);
        let mut foreign = Request::new(SearchTicketsRequest::default());
        foreign.metadata_mut().insert("origin", FOREIGN.parse()?);
        let refused = client.search_tickets(foreign).await;
        let code = refused.err().map(|status| status.code());
        assert_eq!(code, Some(Code::PermissionDenied));
        assert_eq!(served.calls.load(Ordering::SeqCst), before);
    }
    Ok(())
}

#[tokio::test]
async fn hosts() -> TestResult {
    let served = Served::start(&["http://ui.example:5173"]).await?;
    for host in [
        "127.0.0.1",
        "192.0.2.7:80",
        "[::1]:8788",
        "localhost",
        "LocalHost:9",
        "ui.example",
        "UI.example:8788",
    ] {
        let answer = served.send("GET", READ, &[("host", host)], "").await?;
        assert_eq!(
            (answer.status, answer.calls),
            (200, 1),
            "{host:?}: {answer:?}"
        );
        // A page of the listener's own origin, as this Host names it.
        let own = format!("http://{host}");
        let headers = [("host", host), ("origin", own.as_str())];
        let answer = served.send("POST", WRITE, &headers, "").await?;
        assert_eq!(
            (answer.status, answer.calls),
            (200, 1),
            "{own:?}: {answer:?}"
        );
    }

    let rebound = format!("evil.example:{}", served.addr.port());
    for host in [
        rebound.as_str(),
        "localhost.",
        "localhost.evil.example",
        "127.1",
        "",
        "user@localhost",
        "localhost:",
        "localhost:x",
        "localhost:65536",
        "[::1",
    ] {
        for target in [READ, "/openapi.json"] {
            let answer = served.send("GET", target, &[("host", host)], "").await?;
            answer.assert_refused("HOST_NOT_ALLOWED", &format!("{target} at {host:?}"));
        }
    }
    let same_origin = format!("http://{rebound}");
    let page = [("host", rebound.as_str()), ("origin", same_origin.as_str())];
    let answer = served.send("POST", WRITE, &page, "").await?;
    answer.assert_refused("HOST_NOT_ALLOWED", "a rebound page's POST");
    let twice = [("host", "localhost"), ("host", "localhost")];
    let answer = served.send("GET", READ, &twice, "").await?;
    assert_eq!((answer.status, answer.calls), (403, 0), "{answer:?}");

    // An absolute-form target is judged by its Host.
    let target = format!("http://{rebound}{READ}");
    let host = served.addr.to_string();
    let answer = served
        .send("GET", &target, &[("host", host.as_str())], "")
        .await?;
    assert_eq!((answer.status, answer.calls), (200, 1), "{answer:?}");
    Ok(())
}

#[tokio::test]
async fn no_verify_endpoint() -> TestResult {
    let served = Served::start(&[DEV_UI]).await?;
    let host = served.addr.to_string();
    let absolute = format!("http://{host}/#");
    for target in ["/auth/verify", "/%23", "/#", "/", absolute.as_str()] {
        let answer = served
            .send("GET", target, &[("host", host.as_str())], "")
            .await?;
        assert_eq!(answer.status, 404, "{target}: {answer:?}");
    }
    Ok(())
}

#[test]
fn origins_parse_and_compare() -> TestResult {
    let origin = |text: &str| text.parse::<AllowedOrigin>();
    for (one, other) in [
        ("http://localhost:5173", "HTTP://LOCALHOST:5173"),
        ("http://ui.example", "http://ui.example:80"),
        ("https://ui.example", "https://ui.example:443"),
        ("http://[::1]:5173", "http://[0:0:0:0:0:0:0:1]:5173"),
    ] {
        assert_eq!(origin(one)?, origin(other)?, "{one} and {other}");
    }
    for (one, other) in [
        ("http://localhost:5173", "http://127.0.0.1:5173"),
        ("http://localhost:5173", "http://localhost:5174"),
        ("http://localhost:5173", "http://localhost.:5173"),
        ("http://ui.example", "https://ui.example"),
        ("http://ui.example:443", "https://ui.example:443"),
    ] {
        assert_ne!(origin(one)?, origin(other)?, "{one} and {other}");
    }
    for text in [
        "",
        "null",
        "*",
        "http://*",
        "http://*.example",
        "localhost:5173",
        "//localhost:5173",
        "ftp://localhost",
        "http://",
        "http://:5173",
        "http://localhost:",
        "http://localhost:x",
        "http://localhost:+80",
        "http://localhost:65536",
        "http://localhost:5173/",
        "http://localhost:5173/path",
        "http://localhost?query",
        "http://localhost#fragment",
        "http://user@localhost",
        "http://user:80@localhost",
        "http://localhost@localhost",
        "http://[::1",
        "http://[localhost]",
        "http://b\u{fc}cher.example",
        " http://localhost",
        "http://localhost ",
    ] {
        assert_eq!(origin(text), Err(InvalidOrigin), "{text:?}");
    }
    Ok(())
}

/// Every RPC bound to `GET`, as the OpenAPI document names it.
///
/// A `GET` route must change nothing: browsers send no `Origin` on some `GET`s, such as those of
/// an image or a script, so a page of any origin can make one run. Add a call here only when that
/// holds for it.
const READS: [&str; 26] = [
    "AttentionService.GetItemAttention",
    "AttentionService.ListAttention",
    "AttentionService.ListDrafts",
    "AuthService.GetAcceptedState",
    "AuthService.GetLink",
    "AuthService.GetSession",
    "AuthService.ListProviders",
    "AuthService.ListSessions",
    "FactsService.GetReport",
    "FactsService.GetTotals",
    "FactsService.ListFacts",
    "IntakeService.SearchTickets",
    "IntakeService.ValidateTicket",
    "ObserveService.GetBudget",
    "ObserveService.GetItem",
    "ObserveService.GetJob",
    "ObserveService.GetPull",
    "ObserveService.ListDirectives",
    "ObserveService.ListItems",
    "ObserveService.ListJobs",
    "ObserveService.ListProjects",
    "ObserveService.ListPulls",
    "ObserveService.ListReviewLog",
    "ObserveService.ListStageRuns",
    "ObserveService.ListWarnings",
    "WatchService.Subscribe",
];

#[test]
fn every_get_route_is_a_named_read() -> TestResult {
    let pool = mintswarm_proto::descriptor_pool()?;
    let document = openapi(pool, &ApiInfo::new("test", "1"), &[] as &[&str])?;
    let paths = document["paths"].as_object().ok_or("no paths")?;
    let reads: BTreeSet<&str> = paths
        .values()
        .filter_map(|path| path.get("get"))
        .map(|get| get["operationId"].as_str().ok_or("no operationId"))
        .collect::<Result<_, _>>()?;
    assert_eq!(reads, BTreeSet::from(READS));
    Ok(())
}
