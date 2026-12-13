#![cfg(test)]
//! The CLI's failures: an unreachable plane exits 3 with `UNREACHABLE`, and an RPC error exits
//! 1 with its gRPC code and `ErrorInfo` reason, and a plane that accepts the connection but
//! never answers exits 3 with `UNREACHABLE` once the config's `timeout` expires; neither prints anything on stdout. The checks
//! read the exit code and the class only, never the error's text.

mod stub;

use mintswarm_proto::control::v1::{GetItemRequest, GetJobRequest};
use stub::{BAD_JOB, Home, MISSING_ITEM, Stub};

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_plane() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port is free");
    let port = listener
        .local_addr()
        .expect("the listener has an address")
        .port();
    drop(listener);
    let home = Home::new();
    home.write_default(&format!("address = \"http://127.0.0.1:{port}\"\n"));
    let output = home.run(&["projects", "list"]).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(stub::class(&output), "UNREACHABLE");
    assert!(output.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn silent_plane_is_unreachable() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port is free");
    let port = listener
        .local_addr()
        .expect("the listener has an address")
        .port();
    // Accepts every connection and holds it open without a byte written.
    let silent = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let home = Home::new();
    home.write_default(&format!(
        "address = \"http://127.0.0.1:{port}\"\ntimeout = 1\n"
    ));
    let output = home.run(&["projects", "list"]).await;
    silent.abort();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(stub::class(&output), "UNREACHABLE");
    assert!(output.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn rpc_error_with_reason() {
    let stub = Stub::start().await;
    let home = Home::new();
    home.write_default(&format!(
        "address = \"{}\"\nproject = \"widgets\"\n",
        stub.address()
    ));
    let number = MISSING_ITEM.to_string();
    let output = home.run(&["items", "get", &number]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "NOT_FOUND ITEM_NOT_FOUND");
    assert!(output.stdout.is_empty());
    assert_eq!(
        stub.single::<GetItemRequest>("GetItem").number,
        MISSING_ITEM
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rpc_error_without_reason() {
    let stub = Stub::start().await;
    let home = Home::new();
    home.write_default(&format!("address = \"{}\"\n", stub.address()));
    let output = home.run(&["jobs", "get", BAD_JOB]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "INVALID_ARGUMENT");
    assert!(output.stdout.is_empty());
    assert_eq!(stub.single::<GetJobRequest>("GetJob").job, BAD_JOB);
}
