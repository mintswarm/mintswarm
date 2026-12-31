#![cfg(test)]
//! The read commands against a stub `ObserveService`: each makes exactly the one RPC it is
//! named after, with the request its flags give, and prints the answer as ProtoJSON with
//! default values written; the address and project come from the CLI's own config.

mod stub;

use std::process::Output;

use mintswarm_proto::control::v1::{
    GetItemRequest, GetJobRequest, GetPullRequest, ListItemsRequest, ListJobsRequest,
    ListProjectsRequest, ListPullsRequest, ListStageRunsRequest,
};
use prost::Name;
use prost_reflect::DynamicMessage;
use stub::{Home, Stub};

/// A home whose default config points at `stub`, with the project `widgets`.
fn home_for(stub: &Stub) -> Home {
    let home = Home::new();
    home.write_default(&format!(
        "address = \"{}\"\nproject = \"widgets\"\n",
        stub.address()
    ));
    home
}

/// Asserts that `output` succeeded and that its stdout is `expected` as ProtoJSON, with
/// `default_key`, a field left at its default, written.
fn assert_prints<M>(output: &Output, expected: &M, default_key: &str)
where
    M: prost::Message + Name + Default + PartialEq + std::fmt::Debug,
{
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let pool = mintswarm_proto::descriptor_pool().expect("the descriptor pool decodes");
    let descriptor = pool
        .get_message_by_name(&M::full_name())
        .expect("the response has a descriptor");
    let mut json = serde_json::Deserializer::from_slice(&output.stdout);
    let dynamic = DynamicMessage::deserialize(descriptor, &mut json).expect("stdout is ProtoJSON");
    let printed: M = dynamic.transcode_to().expect("stdout is the response");
    assert_eq!(&printed, expected);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("stdout is JSON");
    assert!(
        value.get(default_key).is_some(),
        "the default field {default_key} is written"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_list() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home
        .run(&[
            "projects",
            "list",
            "--page-size",
            "5",
            "--page-token",
            "tok",
        ])
        .await;
    assert_prints(&output, &stub::projects(), "nextPageToken");
    assert_eq!(
        stub.single::<ListProjectsRequest>("ListProjects"),
        ListProjectsRequest {
            page_size: 5,
            page_token: "tok".to_owned(),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn items_list() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home
        .run(&[
            "items",
            "list",
            "--state",
            "ready",
            "--state",
            "blocked",
            "--waiting",
        ])
        .await;
    assert_prints(&output, &stub::items(), "nextPageToken");
    assert_eq!(
        stub.single::<ListItemsRequest>("ListItems"),
        ListItemsRequest {
            project: "widgets".to_owned(),
            states: vec!["ready".to_owned(), "blocked".to_owned()],
            waiting: Some(true),
            ..ListItemsRequest::default()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn items_list_not_waiting() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["items", "list", "--waiting=false"]).await;
    assert_prints(&output, &stub::items(), "nextPageToken");
    assert_eq!(
        stub.single::<ListItemsRequest>("ListItems"),
        ListItemsRequest {
            project: "widgets".to_owned(),
            waiting: Some(false),
            ..ListItemsRequest::default()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn items_get() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["items", "get", "42"]).await;
    assert_prints(&output, &stub::item(), "admitted");
    assert_eq!(
        stub.single::<GetItemRequest>("GetItem"),
        GetItemRequest {
            project: "widgets".to_owned(),
            number: 42,
            ..GetItemRequest::default()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pulls_list() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["pulls", "list", "--linked"]).await;
    assert_prints(&output, &stub::pulls(), "pulls");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("stdout is JSON");
    assert!(value["pulls"][0].get("draft").is_some(), "draft is written");
    assert_eq!(
        stub.single::<ListPullsRequest>("ListPulls"),
        ListPullsRequest {
            project: "widgets".to_owned(),
            linked: Some(true),
            ..ListPullsRequest::default()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pulls_get() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["pulls", "get", "acme/widgets", "7"]).await;
    assert_prints(&output, &stub::pull(), "draft");
    assert_eq!(
        stub.single::<GetPullRequest>("GetPull"),
        GetPullRequest {
            project: "widgets".to_owned(),
            owner: "acme".to_owned(),
            repo: "widgets".to_owned(),
            number: 7,
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_list() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["jobs", "list"]).await;
    assert_prints(&output, &stub::jobs(), "nextPageToken");
    assert_eq!(
        stub.single::<ListJobsRequest>("ListJobs"),
        ListJobsRequest {
            project: "widgets".to_owned(),
            ..ListJobsRequest::default()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_get() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["jobs", "get", "job-1"]).await;
    assert_prints(&output, &stub::job(), "ready");
    assert_eq!(
        stub.single::<GetJobRequest>("GetJob"),
        GetJobRequest {
            job: "job-1".to_owned(),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_list() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["runs", "list", "--item", "42"]).await;
    assert_prints(&output, &stub::runs(), "nextPageToken");
    assert_eq!(
        stub.single::<ListStageRunsRequest>("ListStageRuns"),
        ListStageRunsRequest {
            project: "widgets".to_owned(),
            item: 42,
            ..ListStageRunsRequest::default()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn config_address_is_used() {
    let stub = Stub::start().await;
    let home = Home::new();
    // The default path names a port nothing listens on, so only the explicit file reaches the
    // stub.
    home.write_default("address = \"http://127.0.0.1:1\"\n");
    let explicit = home.write(
        &home.home().join("other.toml"),
        &format!("address = \"{}\"\n", stub.address()),
    );
    let config = explicit.to_str().expect("the path is UTF-8");
    let output = home.run(&["--config", config, "projects", "list"]).await;
    assert_prints(&output, &stub::projects(), "nextPageToken");
    stub.single::<ListProjectsRequest>("ListProjects");
}

#[tokio::test(flavor = "multi_thread")]
async fn default_config_path_is_read() {
    let stub = Stub::start().await;
    let home = Home::new();
    home.write_default(&format!("address = \"{}\"\n", stub.address()));
    let output = home.run(&["projects", "list"]).await;
    assert_prints(&output, &stub::projects(), "nextPageToken");
    stub.single::<ListProjectsRequest>("ListProjects");
}

#[tokio::test(flavor = "multi_thread")]
async fn home_config_path_is_read_without_xdg() {
    let stub = Stub::start().await;
    let home = Home::new();
    home.write(
        &home.home().join(".config/mintswarm/cli.toml"),
        &format!("address = \"{}\"\n", stub.address()),
    );
    let output = home.run_with(false, &["projects", "list"]).await;
    assert_prints(&output, &stub::projects(), "nextPageToken");
    stub.single::<ListProjectsRequest>("ListProjects");
}

#[tokio::test(flavor = "multi_thread")]
async fn project_from_config() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["jobs", "list"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        stub.single::<ListJobsRequest>("ListJobs").project,
        "widgets"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn project_flag_overrides_config() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["jobs", "list", "--project", "gadgets"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        stub.single::<ListJobsRequest>("ListJobs").project,
        "gadgets"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_project_is_usage_error() {
    let home = Home::new();
    let output = home.run(&["items", "list"]).await;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stub::class(&output), "USAGE");
    assert!(output.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_repository_is_usage_error() {
    let home = Home::new();
    let output = home
        .run(&["--project", "widgets", "pulls", "get", "widgets", "7"])
        .await;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stub::class(&output), "USAGE");
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_explicit_config_is_config_error() {
    let home = Home::new();
    let missing = home.home().join("absent.toml");
    let config = missing.to_str().expect("the path is UTF-8");
    let output = home.run(&["--config", config, "projects", "list"]).await;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stub::class(&output), "CONFIG");
}

#[tokio::test(flavor = "multi_thread")]
async fn address_without_http_scheme_is_config_error() {
    for address in ["127.0.0.1:8788", "https://127.0.0.1:8788"] {
        let home = Home::new();
        home.write_default(&format!("address = \"{address}\"\n"));
        let output = home.run(&["projects", "list"]).await;
        assert_eq!(output.status.code(), Some(2), "{address}");
        assert_eq!(stub::class(&output), "CONFIG", "{address}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_timeout_is_config_error() {
    for timeout in ["0", "-5", "2.5", "\"30\""] {
        let home = Home::new();
        home.write_default(&format!("timeout = {timeout}\n"));
        let output = home.run(&["projects", "list"]).await;
        assert_eq!(output.status.code(), Some(2), "{timeout}");
        assert_eq!(stub::class(&output), "CONFIG", "{timeout}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn crate_links_only_proto() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("the manifest reads");
    let manifest: toml::Table = toml::from_str(&manifest).expect("the manifest parses");
    let mut paths = Vec::new();
    for table in ["dependencies", "build-dependencies", "dev-dependencies"] {
        let Some(deps) = manifest.get(table).and_then(toml::Value::as_table) else {
            continue;
        };
        for (name, spec) in deps {
            if let Some(path) = spec.get("path") {
                paths.push((
                    table,
                    name.clone(),
                    path.clone(),
                    spec.get("features").cloned(),
                ));
            }
        }
    }
    let path = |table, name: &str, dir: &str| {
        (
            table,
            name.to_owned(),
            toml::Value::String(dir.to_owned()),
            None,
        )
    };
    assert_eq!(
        paths,
        vec![
            path("dependencies", "mintswarm-proto", "../proto"),
            path("dev-dependencies", "mintswarm-core", "../core"),
            path("dev-dependencies", "mintswarm-rules", "../rules"),
            path("dev-dependencies", "mintswarm-server", "../server"),
        ],
        "the binary's only workspace dependency is mintswarm-proto, with no features; the \
         Postgres test alone dev-depends on mintswarm-core, mintswarm-rules and \
         mintswarm-server, with no features"
    );
    let features: toml::Table = toml::from_str("pg-tests = [\"mintswarm-core/pg-tests\"]")
        .expect("the expected features parse");
    assert_eq!(
        manifest.get("features").and_then(toml::Value::as_table),
        Some(&features),
        "the only feature is pg-tests, which enables only mintswarm-core/pg-tests"
    );
    let deps = manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .expect("the manifest has dependencies");
    for name in ["prost", "prost-reflect"] {
        assert_eq!(
            deps.get(name).and_then(|spec| spec.get("workspace")),
            Some(&toml::Value::Boolean(true)),
            "{name} is a workspace dependency"
        );
    }
}
