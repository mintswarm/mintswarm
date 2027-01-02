//! A canned `JobToolsService` on a Unix socket, to test the runner's local clients against,
//! such as the Connect for Node client of the job MCP, before they meet the real service.
//!
//! It takes the socket's path as its one argument, binds it, and serves gRPC over h2c (HTTP/2
//! without TLS) on it. It is Unix-only: elsewhere it says so on stderr and exits with 2.
//!
//! Its stdout holds exactly one line, `ready`, flushed as soon as the socket is bound. Anything
//! else it writes goes to stderr. It serves until it is killed.
//!
//! `Status` answers the runner version `job-tools-stub` and `PLANE_CONNECTION_STATE_CONNECTED`.
//! `Recall` answers one match that echoes the call's binding: with the metadata
//! `x-mintswarm-job` and `x-mintswarm-step`, its path is `bound/<job>/<step>.md` and its title
//! `job <job> step <step>`; with neither, its path is `unbound.md` and its title `unbound`.
//! `SaveMemory`, `BindStage`, `EndJob`, `ProjectFacts`, `ReportPush`, `DecidePermission`,
//! `RequestPermission` and `AssessMemory` answer `UNIMPLEMENTED`.
//!
//! Run it with `cargo run -p mintswarm-proto --example job_tools_stub -- <socket path>`.

#[cfg(unix)]
mod stub {
    use mintswarm_proto::runner::local::v1::job_tools_service_server::JobToolsService;
    use mintswarm_proto::runner::local::v1::{
        AssessMemoryRequest, AssessMemoryResponse, BindStageRequest, BindStageResponse,
        DecidePermissionRequest, DecidePermissionResponse, EndJobRequest, EndJobResponse,
        MemoryScope, PlaneConnectionState, ProjectFactsRequest, ProjectFactsResponse, ProjectScope,
        RecallMatch, RecallRequest, RecallResponse, ReportPushRequest, ReportPushResponse,
        RequestPermissionRequest, RequestPermissionResponse, SaveMemoryRequest, SaveMemoryResponse,
        StatusRequest, StatusResponse, memory_scope,
    };
    use tonic::{Request, Response, Status};

    /// The runner version `Status` answers.
    const RUNNER_VERSION: &str = "job-tools-stub";

    /// The metadata key of a bound call's job.
    const JOB_KEY: &str = "x-mintswarm-job";

    /// The metadata key of a bound call's step.
    const STEP_KEY: &str = "x-mintswarm-step";

    /// The canned match's `applies_when`.
    const APPLIES_WHEN: &str = "when testing a job tools client";

    /// The canned match's text.
    const TEXT: &str = "A canned memory from the job tools stub.\n";

    /// The canned match's sha256; a fixed value, not the hash of `TEXT`.
    const SHA256: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    /// The message of every method the stub does not serve.
    const UNSERVED: &str = "the job tools stub serves Status and Recall only";

    /// The value of the metadata `key`, when it is present and readable.
    fn metadata<'a, T>(request: &'a Request<T>, key: &str) -> Option<&'a str> {
        request
            .metadata()
            .get(key)
            .and_then(|value| value.to_str().ok())
    }

    /// The canned service.
    pub struct Stub;

    #[tonic::async_trait]
    impl JobToolsService for Stub {
        async fn save_memory(
            &self,
            _request: Request<SaveMemoryRequest>,
        ) -> Result<Response<SaveMemoryResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }

        async fn recall(
            &self,
            request: Request<RecallRequest>,
        ) -> Result<Response<RecallResponse>, Status> {
            let (path, title) = match (metadata(&request, JOB_KEY), metadata(&request, STEP_KEY)) {
                (Some(job), Some(step)) => (
                    format!("bound/{job}/{step}.md"),
                    format!("job {job} step {step}"),
                ),
                (None, None) => ("unbound.md".to_owned(), "unbound".to_owned()),
                _ => {
                    return Err(Status::invalid_argument(
                        "a bound call carries both x-mintswarm-job and x-mintswarm-step",
                    ));
                }
            };
            Ok(Response::new(RecallResponse {
                matches: vec![RecallMatch {
                    path,
                    title,
                    applies_when: APPLIES_WHEN.to_owned(),
                    scope: Some(MemoryScope {
                        scope: Some(memory_scope::Scope::Project(ProjectScope {})),
                    }),
                    text: TEXT.to_owned(),
                    sha256: SHA256.to_owned(),
                }],
            }))
        }

        async fn bind_stage(
            &self,
            _request: Request<BindStageRequest>,
        ) -> Result<Response<BindStageResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }

        async fn end_job(
            &self,
            _request: Request<EndJobRequest>,
        ) -> Result<Response<EndJobResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }

        async fn project_facts(
            &self,
            _request: Request<ProjectFactsRequest>,
        ) -> Result<Response<ProjectFactsResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }

        async fn status(
            &self,
            _request: Request<StatusRequest>,
        ) -> Result<Response<StatusResponse>, Status> {
            Ok(Response::new(StatusResponse {
                runner_version: RUNNER_VERSION.to_owned(),
                plane_connection: PlaneConnectionState::Connected.into(),
            }))
        }

        async fn report_push(
            &self,
            _request: Request<ReportPushRequest>,
        ) -> Result<Response<ReportPushResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }

        async fn decide_permission(
            &self,
            _request: Request<DecidePermissionRequest>,
        ) -> Result<Response<DecidePermissionResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }

        async fn request_permission(
            &self,
            _request: Request<RequestPermissionRequest>,
        ) -> Result<Response<RequestPermissionResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }

        async fn assess_memory(
            &self,
            _request: Request<AssessMemoryRequest>,
        ) -> Result<Response<AssessMemoryResponse>, Status> {
            Err(Status::unimplemented(UNSERVED))
        }
    }
}

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;

    use mintswarm_proto::runner::local::v1::job_tools_service_server::JobToolsServiceServer;
    use tokio::net::UnixListener;
    use tonic::codegen::tokio_stream::wrappers::UnixListenerStream;
    use tonic::transport::Server;

    let mut args = std::env::args_os().skip(1);
    let (Some(socket), None) = (args.next(), args.next()) else {
        eprintln!("usage: job_tools_stub <socket path>");
        std::process::exit(2);
    };
    let listener = UnixListener::bind(&socket)?;
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "ready")?;
    stdout.flush()?;
    drop(stdout);
    eprintln!(
        "job tools stub: serving on {} over h2c",
        std::path::Path::new(&socket).display()
    );
    Server::builder()
        .add_service(JobToolsServiceServer::new(stub::Stub))
        .serve_with_incoming(UnixListenerStream::new(listener))
        .await?;
    Ok(())
}

#[cfg(not(unix))]
fn main() {
    eprintln!("job_tools_stub: the job tools stub serves on a Unix socket, so it is Unix-only");
    std::process::exit(2);
}
