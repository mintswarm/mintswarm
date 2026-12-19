#![cfg(test)]
//! `mintswarm-transcode` over one loopback listener: a test `ObserveService` answers the same
//! over gRPC and over HTTP JSON at its annotated route, unannotated paths get 404, the JSON is
//! ProtoJSON, an `ErrorInfo` error keeps its standard HTTP status and its detail, forwarded
//! headers reach the service, and the OpenAPI document is built offline.

use std::net::SocketAddr;

use mintswarm_proto::control::v1::observe_service_client::ObserveServiceClient;
use mintswarm_proto::control::v1::observe_service_server::{ObserveService, ObserveServiceServer};
use mintswarm_proto::control::v1::{
    Budget, GetBudgetRequest, GetItemRequest, GetJobRequest, GetPullRequest, Item, ItemKind,
    ItemState, Job, ListDirectivesRequest, ListDirectivesResponse, ListItemsRequest,
    ListItemsResponse, ListJobsRequest, ListJobsResponse, ListProjectsRequest,
    ListProjectsResponse, ListPullsRequest, ListPullsResponse, ListReviewLogRequest,
    ListReviewLogResponse, ListStageRunsRequest, ListStageRunsResponse, ListWarningsRequest,
    ListWarningsResponse, Pull,
};
use mintswarm_transcode::{ApiInfo, HEALTH_PATHS, OPENAPI_PATH, Transcoder, openapi};
use prost_reflect::DynamicMessage;
use serde_json::Value;
use tokio::sync::oneshot;
use tonic::service::Routes;
use tonic::transport::Channel;
use tonic::{Code, Request, Response, Status};
use tonic_types::{ErrorDetails, StatusExt as _};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API title the tests serve under.
const TITLE: &str = "mintswarm Control API";

/// The header the tests forward to the service.
const FORWARDED: &str = "x-test-forwarded";

/// The `ErrorInfo` reason of the missing item.
const REASON: &str = "ITEM_NOT_FOUND";

/// The `ErrorInfo` domain of the missing item.
const DOMAIN: &str = "mintswarm";

/// The item number `GetItem` answers.
const FOUND: u64 = 42;

/// The item number `GetItem` refuses with `NOT_FOUND` and an `ErrorInfo`.
const MISSING: u64 = 404;

/// The test service: `GetItem` answers [`FOUND`] and refuses [`MISSING`]; every other call is
/// `UNIMPLEMENTED`.
struct TestObserve;

/// The item the service answers for [`FOUND`]: `owner` carries the forwarded header, empty
/// when the call has none; `unread_blockers`, `admitted` and `labels` stay at their defaults.
fn item(project: String, owner: String) -> Item {
    Item {
        project,
        number: FOUND,
        kind: ItemKind::Implementation.into(),
        short_title: "transcode".to_owned(),
        open_state: ItemState::Open.into(),
        owner,
        ..Item::default()
    }
}

#[tonic::async_trait]
impl ObserveService for TestObserve {
    async fn list_projects(
        &self,
        _request: Request<ListProjectsRequest>,
    ) -> Result<Response<ListProjectsResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn list_items(
        &self,
        _request: Request<ListItemsRequest>,
    ) -> Result<Response<ListItemsResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn get_item(&self, request: Request<GetItemRequest>) -> Result<Response<Item>, Status> {
        let owner = request
            .metadata()
            .get(FORWARDED)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let request = request.into_inner();
        match request.number {
            FOUND => Ok(Response::new(item(request.project, owner))),
            MISSING => Err(Status::with_error_details(
                Code::NotFound,
                "no item 404",
                ErrorDetails::with_error_info(
                    REASON,
                    DOMAIN,
                    [("number".to_owned(), MISSING.to_string())],
                ),
            )),
            _ => Err(Status::unimplemented("not in the test")),
        }
    }

    async fn list_pulls(
        &self,
        _request: Request<ListPullsRequest>,
    ) -> Result<Response<ListPullsResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn get_pull(&self, _request: Request<GetPullRequest>) -> Result<Response<Pull>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn list_jobs(
        &self,
        _request: Request<ListJobsRequest>,
    ) -> Result<Response<ListJobsResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn get_job(&self, _request: Request<GetJobRequest>) -> Result<Response<Job>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn list_stage_runs(
        &self,
        _request: Request<ListStageRunsRequest>,
    ) -> Result<Response<ListStageRunsResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn get_budget(
        &self,
        _request: Request<GetBudgetRequest>,
    ) -> Result<Response<Budget>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn list_directives(
        &self,
        _request: Request<ListDirectivesRequest>,
    ) -> Result<Response<ListDirectivesResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn list_warnings(
        &self,
        _request: Request<ListWarningsRequest>,
    ) -> Result<Response<ListWarningsResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }

    async fn list_review_log(
        &self,
        _request: Request<ListReviewLogRequest>,
    ) -> Result<Response<ListReviewLogResponse>, Status> {
        Err(Status::unimplemented("not in the test"))
    }
}

/// A served transcoder: its address, and the sender that stops it when dropped.
struct Served {
    /// The loopback address gRPC and HTTP JSON share.
    addr: SocketAddr,
    /// Stops the server when sent or dropped.
    _stop: oneshot::Sender<()>,
}

/// Serves [`TestObserve`] through the transcoder on `127.0.0.1:0`.
async fn start() -> Result<Served, Box<dyn std::error::Error>> {
    let pool = mintswarm_proto::descriptor_pool()?.clone();
    let service = Transcoder::new(pool, ApiInfo::new(TITLE, "1"))
        .forwarded_headers([FORWARDED])
        .service(Routes::new(ObserveServiceServer::new(TestObserve)))?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(service.serve(listener, async {
        let _ = stopped.await;
    }));
    Ok(Served { addr, _stop: stop })
}

/// A gRPC client on `addr`.
async fn grpc(
    addr: SocketAddr,
) -> Result<ObserveServiceClient<Channel>, Box<dyn std::error::Error>> {
    let channel = Channel::from_shared(format!("http://{addr}"))?
        .connect()
        .await?;
    Ok(ObserveServiceClient::new(channel))
}

/// `GET path` on `addr`: the status, the content type and the body.
async fn get(
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<(u16, String, String), reqwest::Error> {
    let mut request = reqwest::Client::new().get(format!("http://{addr}{path}"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    Ok((status, content_type, response.text().await?))
}

/// A `GetItemRequest` for item `number` of project `p`.
fn get_item(number: u64) -> GetItemRequest {
    GetItemRequest {
        project: "p".to_owned(),
        number,
        view: 0,
    }
}

#[tokio::test]
async fn same_answer_over_grpc_and_http_json() -> TestResult {
    let served = start().await?;

    let over_grpc = grpc(served.addr)
        .await?
        .get_item(get_item(FOUND))
        .await?
        .into_inner();

    let (status, content_type, body) = get(served.addr, "/v1/projects/p/items/42", &[]).await?;
    assert_eq!(status, 200, "{body}");
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    let descriptor = mintswarm_proto::descriptor_pool()?
        .get_message_by_name("mintswarm.control.v1.Item")
        .ok_or("no Item descriptor")?;
    let mut json = serde_json::Deserializer::from_str(&body);
    let over_http: Item = DynamicMessage::deserialize(descriptor, &mut json)?.transcode_to()?;

    assert_eq!(over_http, over_grpc);
    assert_eq!(over_grpc, item("p".to_owned(), String::new()));
    Ok(())
}

#[tokio::test]
async fn unannotated_paths_get_404() -> TestResult {
    let served = start().await?;

    for path in ["/", "/v1/nothing", "/docs", "/metrics"] {
        let (status, _, body) = get(served.addr, path, &[]).await?;
        assert_eq!(status, 404, "GET {path}: {body}");
    }
    let response = reqwest::Client::new()
        .post(format!(
            "http://{}/mintswarm.control.v1.ObserveService/GetItem",
            served.addr
        ))
        .header("content-type", "application/json")
        .body(r#"{"project":"p","number":"42"}"#)
        .send()
        .await?;
    assert_eq!(response.status().as_u16(), 404);

    let (status, _, body) = get(served.addr, OPENAPI_PATH, &[]).await?;
    assert_eq!(status, 200, "{body}");
    let document: Value = serde_json::from_str(&body)?;
    assert!(
        document["paths"]["/v1/projects/{project}/items/{number}"]["get"].is_object(),
        "{document}"
    );

    let (status, _, body) = get(served.addr, HEALTH_PATHS[0], &[]).await?;
    assert_eq!(status, 200, "{body}");
    let health: Value = serde_json::from_str(&body)?;
    assert_eq!(health["service"], TITLE, "{health}");
    let (status, _, body) = get(served.addr, HEALTH_PATHS[1], &[]).await?;
    assert_eq!(status, 200, "{body}");
    Ok(())
}

#[tokio::test]
async fn protojson_names_enums_strings_defaults() -> TestResult {
    let served = start().await?;

    let (status, _, body) = get(served.addr, "/v1/projects/p/items/42", &[]).await?;
    assert_eq!(status, 200, "{body}");
    let item: Value = serde_json::from_str(&body)?;
    assert_eq!(item["shortTitle"], "transcode", "{item}");
    assert!(item.get("short_title").is_none(), "{item}");
    assert_eq!(item["openState"], "ITEM_STATE_OPEN", "{item}");
    assert_eq!(item["number"], "42", "{item}");
    assert_eq!(item["unreadBlockers"], "0", "{item}");
    assert_eq!(item["admitted"], false, "{item}");
    assert_eq!(item["labels"], serde_json::json!([]), "{item}");
    Ok(())
}

#[tokio::test]
async fn error_info_over_http() -> TestResult {
    let served = start().await?;

    let (status, _, body) = get(served.addr, "/v1/projects/p/items/404", &[]).await?;
    assert_eq!(status, 404, "{body}");
    let error: Value = serde_json::from_str(&body)?;
    assert_eq!(error["code"], 5, "{error}");
    let detail = &error["details"][0];
    assert_eq!(
        detail["@type"], "type.googleapis.com/google.rpc.ErrorInfo",
        "{error}"
    );
    assert_eq!(detail["reason"], REASON, "{error}");
    assert_eq!(detail["domain"], DOMAIN, "{error}");
    assert_eq!(detail["metadata"]["number"], "404", "{error}");

    let refused = grpc(served.addr)
        .await?
        .get_item(get_item(MISSING))
        .await
        .err()
        .ok_or("GetItem 404 answered over gRPC")?;
    assert_eq!(refused.code(), Code::NotFound);
    let info = refused
        .get_details_error_info()
        .ok_or("no ErrorInfo over gRPC")?;
    assert_eq!(info.reason, REASON);
    assert_eq!(info.domain, DOMAIN);
    assert_eq!(info.metadata.get("number").map(String::as_str), Some("404"));
    Ok(())
}

#[tokio::test]
async fn forwarded_header_reaches_the_service() -> TestResult {
    let served = start().await?;

    let (status, _, body) = get(
        served.addr,
        "/v1/projects/p/items/42",
        &[(FORWARDED, "seen")],
    )
    .await?;
    assert_eq!(status, 200, "{body}");
    let item: Value = serde_json::from_str(&body)?;
    assert_eq!(item["owner"], "seen", "{item}");
    Ok(())
}

#[test]
fn openapi_lists_annotated_routes() -> TestResult {
    let pool = mintswarm_proto::descriptor_pool()?;
    let document = openapi(pool, &ApiInfo::new(TITLE, "1.2.3"), &[] as &[&str])?;
    assert!(
        document["paths"]["/v1/projects/{project}/items/{number}"]["get"].is_object(),
        "{document}"
    );
    assert_eq!(document["info"]["title"], TITLE);
    assert_eq!(document["info"]["version"], "1.2.3");
    Ok(())
}

#[test]
fn openapi_selects_services() -> TestResult {
    let pool = mintswarm_proto::descriptor_pool()?;
    let info = ApiInfo::new(TITLE, "1");
    let document = openapi(pool, &info, &["mintswarm.control.v1.ObserveService"])?;
    let paths = document["paths"].as_object().ok_or("no paths")?;
    assert!(
        paths.contains_key("/v1/projects/{project}/items/{number}"),
        "{document}"
    );
    assert!(
        paths.keys().all(|path| !path.starts_with("/v1/auth/")),
        "{document}"
    );
    let tags = document["tags"].as_array().ok_or("no tags")?;
    assert!(!tags.is_empty(), "{document}");
    assert!(
        tags.iter().all(|tag| tag["name"] == "ObserveService"),
        "{document}"
    );
    assert!(matches!(
        openapi(pool, &info, &["mintswarm.control.v1.NoSuchService"]),
        Err(mintswarm_transcode::Error::Build(_))
    ));
    Ok(())
}
