//! The checks of #1639 against one `serve` on a loopback port: gRPC and HTTP JSON on the same
//! address, unary and server-streaming, the interceptor for both, `ErrorInfo` over HTTP, and
//! the offline OpenAPI document. Each test prints what it saw, as the spike's evidence.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mintswarm_transcode_spike::pb::spike_service_client::SpikeServiceClient;
use mintswarm_transcode_spike::pb::{CountRequest, EchoRequest};
use mintswarm_transcode_spike::{
    MISSING_DOMAIN, MISSING_REASON, TOKEN_HEADER, openapi_document, serve,
};
use serde_json::{Value, json};
use tonic::Code;
use tonic::transport::Channel;
use tonic_types::StatusExt;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Serves the spike on `127.0.0.1:0` and returns its address and the interceptor's counter.
async fn start() -> Result<(SocketAddr, Arc<AtomicUsize>), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let served = Arc::clone(&calls);
    tokio::spawn(async move {
        if let Err(error) = serve(listener, served).await {
            eprintln!("serve failed: {error:#}");
        }
    });
    Ok((addr, calls))
}

async fn grpc(addr: SocketAddr) -> Result<SpikeServiceClient<Channel>, tonic::transport::Error> {
    SpikeServiceClient::connect(format!("http://{addr}")).await
}

fn with_token<T>(message: T) -> tonic::Request<T> {
    let mut request = tonic::Request::new(message);
    request.metadata_mut().insert(
        TOKEN_HEADER,
        tonic::metadata::MetadataValue::from_static("t"),
    );
    request.set_timeout(Duration::from_secs(5));
    request
}

fn http() -> reqwest::Client {
    reqwest::Client::new()
}

#[tokio::test]
async fn unary_grpc_and_http() -> TestResult {
    let (addr, _) = start().await?;

    let reply = grpc(addr)
        .await?
        .echo(with_token(EchoRequest { text: "hi".into() }))
        .await?
        .into_inner();
    println!("gRPC Echo on {addr}: {reply:?}");
    assert_eq!(reply.text, "hi");

    let response = http()
        .post(format!("http://{addr}/v1/echo"))
        .header(TOKEN_HEADER, "t")
        .json(&json!({ "text": "hi" }))
        .send()
        .await?;
    let status = response.status();
    let content_type = response.headers().get("content-type").cloned();
    let body: Value = response.json().await?;
    println!("HTTP POST /v1/echo on {addr}: {status} {content_type:?} {body}");
    assert_eq!(status, 200);
    assert_eq!(body["text"], "hi");
    Ok(())
}

#[tokio::test]
async fn streaming_grpc_and_http() -> TestResult {
    let (addr, _) = start().await?;

    let mut stream = grpc(addr)
        .await?
        .count(with_token(CountRequest { n: 3 }))
        .await?
        .into_inner();
    let mut values = Vec::new();
    while let Some(message) = stream.message().await? {
        values.push(message.value);
    }
    println!("gRPC Count{{n: 3}}: {values:?}");
    assert_eq!(values, [1, 2, 3]);

    for accept in [Some("text/event-stream"), None] {
        let mut request = http()
            .get(format!("http://{addr}/v1/count/3"))
            .header(TOKEN_HEADER, "t");
        if let Some(accept) = accept {
            request = request.header("accept", accept);
        }
        let response = request.send().await?;
        let status = response.status();
        let content_type = response.headers().get("content-type").cloned();
        let body = response.text().await?;
        println!("HTTP GET /v1/count/3, Accept {accept:?}: {status} {content_type:?}\n{body:?}");
        assert_eq!(status, 200);
        for value in 1..=3 {
            assert!(
                body.contains(&format!("\"value\":{value}")),
                "no value {value} in {body:?}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn interceptor_runs_for_both() -> TestResult {
    let (addr, calls) = start().await?;
    let mut client = grpc(addr).await?;

    let reply = client
        .echo(with_token(EchoRequest { text: "a".into() }))
        .await?
        .into_inner();
    let after_grpc = calls.load(Ordering::SeqCst);
    println!(
        "gRPC: intercepted {}, counter {after_grpc}",
        reply.intercepted
    );
    assert!(reply.intercepted);
    assert_eq!(after_grpc, 1);

    let body: Value = http()
        .post(format!("http://{addr}/v1/echo"))
        .header(TOKEN_HEADER, "t")
        .json(&json!({ "text": "b" }))
        .send()
        .await?
        .json()
        .await?;
    let after_http = calls.load(Ordering::SeqCst);
    println!("HTTP: body {body}, counter {after_http}");
    assert_eq!(body["intercepted"], true);
    assert_eq!(after_http, 2);

    let mut bare = tonic::Request::new(EchoRequest { text: "c".into() });
    bare.set_timeout(Duration::from_secs(5));
    let refused = client
        .echo(bare)
        .await
        .err()
        .ok_or("gRPC call without token answered")?;
    println!(
        "gRPC without token: {:?} {:?}",
        refused.code(),
        refused.message()
    );
    assert_eq!(refused.code(), Code::Unauthenticated);

    let response = http()
        .post(format!("http://{addr}/v1/echo"))
        .json(&json!({ "text": "d" }))
        .send()
        .await?;
    let status = response.status();
    let body = response.text().await?;
    println!("HTTP without token: {status} {body}");
    assert_eq!(status, 401);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Recorded, not asserted: the proxy's own routes do not reach the tonic service.
    let response = http()
        .get(format!("http://{addr}/openapi.json"))
        .send()
        .await?;
    println!(
        "HTTP GET /openapi.json without token: {} (counter {})",
        response.status(),
        calls.load(Ordering::SeqCst)
    );
    Ok(())
}

#[tokio::test]
async fn error_info_over_http() -> TestResult {
    let (addr, _) = start().await?;

    let response = http()
        .post(format!("http://{addr}/v1/echo"))
        .header(TOKEN_HEADER, "t")
        .json(&json!({ "text": "missing" }))
        .send()
        .await?;
    let status = response.status();
    let content_type = response.headers().get("content-type").cloned();
    let body: Value = response.json().await?;
    println!("HTTP POST /v1/echo missing: {status} {content_type:?} {body}");
    assert_eq!(status, 404);
    let detail = &body["details"][0];
    assert_eq!(detail["@type"], "type.googleapis.com/google.rpc.ErrorInfo");
    assert_eq!(detail["reason"], MISSING_REASON);
    assert_eq!(detail["domain"], MISSING_DOMAIN);
    assert_eq!(detail["metadata"]["text"], "missing");

    let status = grpc(addr)
        .await?
        .echo(with_token(EchoRequest {
            text: "missing".into(),
        }))
        .await
        .err()
        .ok_or("gRPC missing answered")?;
    let info = status
        .get_details_error_info()
        .ok_or("no ErrorInfo over gRPC")?;
    println!("gRPC missing: {:?} {info:?}", status.code());
    assert_eq!(status.code(), Code::NotFound);
    assert_eq!(info.reason, MISSING_REASON);
    Ok(())
}

#[test]
fn openapi_offline() -> TestResult {
    let document = openapi_document()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .ok_or("no repository root")?;
    let out = root.join("build/spike/openapi.json");
    std::fs::create_dir_all(out.parent().ok_or("no parent")?)?;
    std::fs::write(&out, serde_json::to_string_pretty(&document)?)?;
    println!(
        "OpenAPI {} with paths {:?}, written to {}",
        document["openapi"],
        document["paths"]
            .as_object()
            .map(|paths| paths.keys().collect::<Vec<_>>()),
        out.display()
    );
    assert!(document["paths"]["/v1/echo"]["post"].is_object());
    assert!(document["paths"]["/v1/count/{n}"]["get"].is_object());
    Ok(())
}
