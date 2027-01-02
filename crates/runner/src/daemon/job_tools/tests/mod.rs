//! The job tools service against a fixture memory store, a seeded `FakePlane` and a scripted
//! GitHub responder: the binding metadata, the job records with their pin, their lock and their
//! unreadable forms, recall at the pin and at the head, the save path ([`save`]), the facts
//! and errors the service answers, the push reports it passes to the plane, and the
//! `AssessMemory` it does not serve yet. Each test calls the service's methods directly, with the
//! metadata set by hand.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test, and the fixture commits
//! carry fixed dates.

mod save;

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mintswarm_config::load_runner_config;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::memory::Scope;
use mintswarm_github::GITHUB_API;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_proto::fakes::plane::RunningFakePlane;
use mintswarm_proto::runner::local::v1::job_tools_service_server::JobToolsService;
use mintswarm_proto::runner::local::v1::{
    AssessMemoryRequest, BindStageRequest, ComponentScope, EndJobRequest, MemoryChangeKind,
    MemoryScope, ProjectScope, RecallRequest, ReportPushRequest, SaveMemoryRequest, memory_scope,
};
use mintswarm_proto::runner::v1 as wire;
use tempfile::TempDir;
use tonic::metadata::MetadataValue;
use tonic::{Code, Request};

use super::{JOB_KEY, JobTools, STEP_KEY, project_facts, report_repo_key};
use crate::daemon::job_records::{JobRecord, JobRecords, WriteHook};
use crate::daemon::session::Facts;
use crate::exec::git::GitHostSettings;
use crate::exec::git::tests::tls::TlsGitServer;
use crate::exec::store::{OutboxMode, Store, SystemClock};
use crate::memory::save::PullRequestHost;
use crate::memory::store::StoreClone;
use crate::memory::tests::{BOUND, Log, Source, clone_in, connected, memory, plane};

/// The repository the test host opens pull requests on.
const PR_REPOSITORY: &str = "o/memory";

/// A service over a connected session, a clone of the fixture store, fresh job records and a
/// scripted GitHub responder.
struct Fixture {
    tools: Arc<JobTools>,
    records: JobRecords,
    runner: PathBuf,
    clone: Arc<StoreClone>,
    held: Arc<Mutex<Store>>,
    plane: RunningFakePlane,
    github: Responder,
    log: Log,
    _tmp: TempDir,
    /// The TLS git server the source is served from, when the setup asks for one.
    _tls: Option<TlsGitServer>,
}

/// How a fixture is built beyond its source.
#[derive(Default)]
struct Setup<'a> {
    /// The program the clone runs in place of git.
    program: Option<&'a Path>,
    /// Whether the saves open their pull requests on GitHub's own API, for the repository the
    /// store's remote names, rather than on the responder.
    github_api: bool,
    /// Whether the source is served over HTTPS as `https://localhost:<port>/o/memory.git` by a
    /// [`TlsGitServer`], with the clone's git host settings and the pull request host built from
    /// a loaded `runner.yaml` that names that host, the server's root as `ca_file` and the
    /// responder as `api`.
    tls: bool,
}

impl Fixture {
    /// A fixture whose plane names `source` as the memory store, or no memory store.
    async fn new(source: Option<&Source>) -> Fixture {
        Fixture::with(source, Setup::default()).await
    }

    /// A fixture as `setup` says.
    async fn with(source: Option<&Source>, setup: Setup<'_>) -> Fixture {
        let log = Log::default();
        let github = Responder::start().await;
        let tls = setup.tls.then(|| {
            let source = source.expect("a TLS fixture serves a source");
            TlsGitServer::start(source.git_dir(), PR_REPOSITORY)
        });
        let store_url = match &tls {
            Some(server) => Some(server.url(PR_REPOSITORY)),
            None => source.map(Source::url),
        };
        let plane = plane(store_url).await;
        let session = connected(&plane, &log).await;
        let (tmp, runner, mut clone) = clone_in(&log);
        if let Some(program) = setup.program {
            clone.git_mut().set_program(program);
        }
        let configured = tls.as_ref().map(|server| {
            std::fs::copy(server.root(), runner.join("root.pem")).unwrap();
            let text = format!(
                "github:\n  api: {}\n  git: \"{}\"\n  ca_file: root.pem\n",
                github.base,
                server.host()
            );
            std::fs::write(runner.join("runner.yaml"), text).unwrap();
            let config =
                load_runner_config(&std::fs::read_to_string(runner.join("runner.yaml")).unwrap())
                    .unwrap();
            clone
                .git_mut()
                .set_git_host(GitHostSettings::from_config(&config, &runner));
            PullRequestHost::from_config(&config)
        });
        let clone = Arc::new(clone);
        std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o700)).unwrap();
        let store = Store::open(&runner, SystemClock, OutboxMode::Suppressed).unwrap();
        let held = Arc::new(Mutex::new(store));
        let records = JobRecords::open(&runner, Arc::clone(&held)).unwrap();
        let host = if let Some(configured) = configured {
            configured
        } else if setup.github_api {
            PullRequestHost::new(GITHUB_API, GitHost::default())
        } else {
            PullRequestHost::fixed(&github.base, PR_REPOSITORY)
        };
        let tools = JobTools::new(
            Arc::new(session),
            Arc::clone(&clone),
            records.clone(),
            Arc::clone(&held),
            host,
        );
        Fixture {
            tools: Arc::new(tools),
            records,
            runner,
            clone,
            held,
            plane,
            github,
            log,
            _tmp: tmp,
            _tls: tls,
        }
    }

    /// The path of `job`'s record.
    fn record_path(&self, job: &str) -> PathBuf {
        self.runner.join("run/jobs").join(format!("{job}.json"))
    }

    /// `job`'s record as its file holds it.
    fn record(&self, job: &str) -> JobRecord {
        serde_json::from_slice(&std::fs::read(self.record_path(job)).unwrap()).unwrap()
    }

    /// Binds `step` for `job` and returns the pin.
    async fn bind(&self, job: &str, step: &str) -> String {
        bind(&self.tools, job, step).await.unwrap()
    }
}

/// Binds `step` for `job` on `tools`; the pin, or the status code.
async fn bind(tools: &JobTools, job: &str, step: &str) -> Result<String, Code> {
    tools
        .bind_stage(Request::new(BindStageRequest {
            job_id: job.to_owned(),
            step: step.to_owned(),
            components: Vec::new(),
        }))
        .await
        .map(|response| response.into_inner().pin)
        .map_err(|status| status.code())
}

/// The binding metadata of a call: the job's and the step's bytes, each when given.
type Metadata<'a> = (Option<&'a [u8]>, Option<&'a [u8]>);

/// `message` with the metadata `job` and `step` set to the given bytes, each when given.
fn with_binding<T>(message: T, job: Option<&[u8]>, step: Option<&[u8]>) -> Request<T> {
    let mut request = Request::new(message);
    for (key, value) in [(JOB_KEY, job), (STEP_KEY, step)] {
        if let Some(value) = value {
            request
                .metadata_mut()
                .insert(key, MetadataValue::try_from(value).unwrap());
        }
    }
    request
}

/// A recall of `query` in every scope at the default limit.
fn recall_of(query: &str) -> RecallRequest {
    RecallRequest {
        query: query.to_owned(),
        scopes: Vec::new(),
        limit: 0,
    }
}

/// A memory to save.
fn save_request() -> SaveMemoryRequest {
    SaveMemoryRequest {
        title: "A title".to_owned(),
        applies_when: "always".to_owned(),
        body: "A body.\n".to_owned(),
        scope: Some(MemoryScope {
            scope: Some(memory_scope::Scope::Project(ProjectScope {})),
        }),
        paths: Vec::new(),
        evidence: None,
    }
}

/// The paths a recall on `tools` with the binding `job` and `step` returns for `query`, or the
/// status code.
async fn recalled(
    tools: &JobTools,
    query: &str,
    job: Option<&str>,
    step: Option<&str>,
) -> Result<Vec<String>, Code> {
    tools
        .recall(with_binding(
            recall_of(query),
            job.map(str::as_bytes),
            step.map(str::as_bytes),
        ))
        .await
        .map(|response| {
            response
                .into_inner()
                .matches
                .into_iter()
                .map(|found| found.path)
                .collect()
        })
        .map_err(|status| status.code())
}

/// A fixture store with one project memory titled `First`.
fn one_memory() -> Source {
    let mut source = Source::new();
    source.add_memory(&memory("First", Scope::Project, "alpha"));
    source.commit();
    source
}

/// The mode bits of `path`.
fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[tokio::test]
async fn malformed_or_half_binding_metadata_is_invalid_argument() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;
    fixture.bind("j-1", "implement").await;

    let cases: [Metadata<'_>; 10] = [
        (Some(b""), Some(b"implement")),
        (Some(b".x"), Some(b"implement")),
        (Some(b"a/b"), Some(b"implement")),
        (Some(b"j-\xc3\xa9"), Some(b"implement")),
        (Some(b"j-1"), Some(b"")),
        (Some(b"j-1"), Some(b".x")),
        (Some(b"j-1"), Some(b"a/b")),
        (Some(b"j-1"), Some(b"st\xc3\xa9p")),
        (Some(b"j-1"), None),
        (None, Some(b"implement")),
    ];
    for (job, step) in cases {
        let recall = tools
            .recall(with_binding(recall_of("alpha"), job, step))
            .await
            .unwrap_err();
        assert_eq!(recall.code(), Code::InvalidArgument, "{job:?} {step:?}");
        let save = tools
            .save_memory(with_binding(save_request(), job, step))
            .await
            .unwrap_err();
        assert_eq!(save.code(), Code::InvalidArgument, "{job:?} {step:?}");
    }
}

#[tokio::test]
async fn bind_stage_and_end_job_refuse_ids_that_are_not_one_path_component() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;

    for bad in ["", ".x", "a/b", "a\0b"] {
        assert_eq!(
            bind(tools, bad, "implement").await,
            Err(Code::InvalidArgument),
            "{bad:?}"
        );
        assert_eq!(
            bind(tools, "j-1", bad).await,
            Err(Code::InvalidArgument),
            "{bad:?}"
        );
        let end = tools
            .end_job(Request::new(EndJobRequest {
                job_id: bad.to_owned(),
            }))
            .await
            .unwrap_err();
        assert_eq!(end.code(), Code::InvalidArgument, "{bad:?}");
    }
    let jobs: Vec<_> = std::fs::read_dir(fixture.runner.join("run/jobs"))
        .unwrap()
        .collect();
    assert!(jobs.is_empty(), "{jobs:?}");
}

#[tokio::test]
async fn a_bound_call_without_a_record_or_an_unbound_step_is_failed_precondition() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;
    fixture.bind("j-1", "implement").await;

    for (job, step) in [("j-2", "implement"), ("j-1", "review")] {
        assert_eq!(
            recalled(tools, "alpha", Some(job), Some(step)).await,
            Err(Code::FailedPrecondition),
            "{job} {step}"
        );
        let save = tools
            .save_memory(with_binding(
                save_request(),
                Some(job.as_bytes()),
                Some(step.as_bytes()),
            ))
            .await
            .unwrap_err();
        assert_eq!(save.code(), Code::FailedPrecondition, "{job} {step}");
    }
}

#[tokio::test]
async fn an_unreadable_record_fails_bind_and_bound_calls_and_end_job_removes_it() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;
    let pin = "0".repeat(40);
    let unreadable = [
        "{not json".to_owned(),
        format!(r#"{{"job_id": "j-other", "pin": "{pin}", "steps": ["implement"]}}"#),
        r#"{"job_id": "j-1", "pin": "--upload-pack=x", "steps": ["implement"]}"#.to_owned(),
    ];
    for text in unreadable {
        let path = fixture.record_path("j-1");
        std::fs::write(&path, &text).unwrap();

        assert_eq!(
            bind(tools, "j-1", "implement").await,
            Err(Code::FailedPrecondition),
            "{text}"
        );
        assert_eq!(
            recalled(tools, "alpha", Some("j-1"), Some("implement")).await,
            Err(Code::FailedPrecondition),
            "{text}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

        tools
            .end_job(Request::new(EndJobRequest {
                job_id: "j-1".to_owned(),
            }))
            .await
            .unwrap();
        assert!(!path.exists(), "{text}");
    }
}

/// Whether this process can write in `dir` whatever its mode says, as root can; a test of a
/// denied permission has nothing to check then.
fn permissions_bind(dir: &Path) -> bool {
    let probe = dir.join(".probe");
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            std::fs::remove_file(&probe).unwrap();
            false
        }
        Err(_) => true,
    }
}

/// Ends `job` on `tools`; the status code when it fails.
async fn end(tools: &JobTools, job: &str) -> Result<(), Code> {
    tools
        .end_job(Request::new(EndJobRequest {
            job_id: job.to_owned(),
        }))
        .await
        .map(drop)
        .map_err(|status| status.code())
}

#[tokio::test]
async fn record_file_errors_are_internal_and_a_directory_record_is_unreadable() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;
    let jobs = fixture.runner.join("run/jobs");

    // A directory at the record's path is unreadable, and it cannot be removed.
    let directory = fixture.record_path("j-dir");
    std::fs::create_dir(&directory).unwrap();
    assert_eq!(
        bind(tools, "j-dir", "implement").await,
        Err(Code::FailedPrecondition)
    );
    assert_eq!(
        recalled(tools, "alpha", Some("j-dir"), Some("implement")).await,
        Err(Code::FailedPrecondition)
    );
    assert_eq!(end(tools, "j-dir").await, Err(Code::Internal));
    assert!(directory.is_dir());

    // A record whose file cannot be read.
    fixture.bind("j-read", "implement").await;
    let record = fixture.record_path("j-read");
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&record).is_err() {
        assert_eq!(bind(tools, "j-read", "review").await, Err(Code::Internal));
        assert_eq!(
            recalled(tools, "alpha", Some("j-read"), Some("implement")).await,
            Err(Code::Internal)
        );
        let save = tools
            .save_memory(with_binding(
                save_request(),
                Some(b"j-read"),
                Some(b"implement"),
            ))
            .await
            .unwrap_err();
        assert_eq!(save.code(), Code::Internal);
    }
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();

    // A record that cannot be written.
    std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o500)).unwrap();
    if permissions_bind(&jobs) {
        assert_eq!(
            bind(tools, "j-write", "implement").await,
            Err(Code::Internal)
        );
        assert!(!fixture.record_path("j-write").exists());
    }
    std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn the_first_bind_pins_the_head_and_a_later_bind_keeps_it_and_adds_its_step() {
    let mut source = Source::new();
    source.add_memory(&memory("First", Scope::Project, "alpha"));
    let first = source.commit();
    let fixture = Fixture::new(Some(&source)).await;

    let pin = fixture.bind("j-1", "implement").await;
    assert_eq!(pin, first.0);
    source.add_memory(&memory("Second", Scope::Project, "beta"));
    let second = source.commit();
    assert_ne!(second, first);
    assert_eq!(fixture.bind("j-1", "review").await, first.0);
    assert_eq!(fixture.bind("j-1", "implement").await, first.0);

    let record = fixture.record("j-1");
    assert_eq!(
        record,
        JobRecord {
            job_id: "j-1".to_owned(),
            pin: first.0.clone(),
            steps: vec!["implement".to_owned(), "review".to_owned()],
        }
    );
    assert_eq!(mode_of(&fixture.record_path("j-1")), 0o600);
    assert_eq!(mode_of(&fixture.runner.join("run/jobs")), 0o700);
}

#[tokio::test]
async fn a_bind_with_components_pins_as_one_without() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let pin = fixture.bind("j-1", "implement").await;
    let with = fixture
        .tools
        .bind_stage(Request::new(BindStageRequest {
            job_id: "j-1".to_owned(),
            step: "review".to_owned(),
            components: vec!["api".to_owned()],
        }))
        .await
        .unwrap()
        .into_inner()
        .pin;
    assert_eq!(with, pin);
}

#[tokio::test]
async fn assess_memory_is_unimplemented_until_the_assessment_is_built() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let status = fixture
        .tools
        .assess_memory(Request::new(AssessMemoryRequest {
            kind: MemoryChangeKind::Add.into(),
            path: "project/alpha.md".to_owned(),
            pull_request: Some(12),
            record_id: None,
        }))
        .await
        .expect_err("AssessMemory is not served");
    assert_eq!(status.code(), Code::Unimplemented);
    assert!(status.message().contains("#2730"), "{}", status.message());
}

#[tokio::test]
async fn end_job_removes_the_record_and_answers_ok_for_an_unknown_job() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;
    fixture.bind("j-1", "implement").await;
    assert!(fixture.record_path("j-1").is_file());

    for job in ["j-1", "j-1", "j-unknown"] {
        tools
            .end_job(Request::new(EndJobRequest {
                job_id: job.to_owned(),
            }))
            .await
            .unwrap();
    }
    assert!(!fixture.record_path("j-1").exists());
    assert_eq!(
        recalled(tools, "alpha", Some("j-1"), Some("implement")).await,
        Err(Code::FailedPrecondition)
    );
}

#[tokio::test]
async fn concurrent_first_binds_record_one_pin_and_both_steps() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;

    let (a, b) = tokio::time::timeout(BOUND, async {
        tokio::join!(
            bind(&fixture.tools, "j-1", "implement"),
            bind(&fixture.tools, "j-1", "review")
        )
    })
    .await
    .expect("both binds end within the bound");
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);
    let record = fixture.record("j-1");
    assert_eq!(record.pin, a);
    let steps: BTreeSet<_> = record.steps.into_iter().collect();
    assert_eq!(
        steps,
        BTreeSet::from(["implement".to_owned(), "review".to_owned()])
    );
}

#[tokio::test]
async fn a_bind_dropped_mid_write_keeps_the_lock_until_its_write_ends() {
    let mut source = Source::new();
    source.add_memory(&memory("First", Scope::Project, "alpha"));
    let first = source.commit();
    let fixture = Fixture::new(Some(&source)).await;
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    fixture.records.set_write_hook(WriteHook {
        started: started_tx,
        release: release_rx,
    });

    // 1. The bind for `a` is polled until its write has started, then dropped.
    {
        let tools = Arc::clone(&fixture.tools);
        let bind_a = bind(&tools, "j-1", "a");
        tokio::pin!(bind_a);
        let started = tokio::task::spawn_blocking(move || started_rx.recv_timeout(BOUND));
        tokio::select! {
            answer = &mut bind_a => {
                panic!("the bind for a ended while its write was held: {answer:?}")
            }
            started = started => started.unwrap().expect("the write starts within the bound"),
        }
    }

    // 2. The bind for `b` waits on the lock the dropped write still holds.
    let tools = Arc::clone(&fixture.tools);
    let bind_b = tokio::spawn(async move { bind(&tools, "j-1", "b").await });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!bind_b.is_finished(), "the bind for b passed a held lock");

    // 3. Released, the write for `a` ends, and `b` keeps its pin and adds its step.
    release_tx.send(()).unwrap();
    let pin = tokio::time::timeout(BOUND, bind_b)
        .await
        .expect("the bind for b ends within the bound")
        .unwrap()
        .unwrap();
    assert_eq!(pin, first.0);
    let record = fixture.record("j-1");
    assert_eq!(record.pin, first.0);
    assert_eq!(record.steps, ["a", "b"]);
}

#[tokio::test]
async fn bound_recall_reads_at_the_pin_and_unbound_recall_at_the_head() {
    let mut source = Source::new();
    let (first_path, _) = source.add_memory(&memory("First", Scope::Project, "shared words"));
    source.commit();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;
    fixture.bind("j-1", "implement").await;
    let (later_path, _) = source.add_memory(&memory("Later", Scope::Project, "shared words"));
    source.commit();

    let bound = recalled(tools, "shared", Some("j-1"), Some("implement"))
        .await
        .unwrap();
    assert_eq!(bound, std::slice::from_ref(&first_path));
    let unbound = recalled(tools, "shared", None, None).await.unwrap();
    let unbound: BTreeSet<_> = unbound.into_iter().collect();
    assert_eq!(unbound, BTreeSet::from([first_path, later_path]));
}

#[tokio::test]
async fn each_match_carries_path_title_applies_when_scope_text_and_sha256() {
    let mut source = Source::new();
    let mut component = memory(
        "Run the runner's tests",
        Scope::Component("runner".to_owned()),
        "Use nextest.\n",
    );
    component.applies_when = Some("a stage runs the runner's tests".to_owned());
    let (path, text) = source.add_memory(&component);
    source.add_memory(&memory("Unrelated", Scope::Project, "other"));
    source.commit();
    let fixture = Fixture::new(Some(&source)).await;

    let request = RecallRequest {
        query: "nextest".to_owned(),
        scopes: vec![MemoryScope {
            scope: Some(memory_scope::Scope::Component(ComponentScope {
                name: "runner".to_owned(),
            })),
        }],
        limit: 0,
    };
    let matches = fixture
        .tools
        .recall(Request::new(request))
        .await
        .unwrap()
        .into_inner()
        .matches;
    assert_eq!(matches.len(), 1, "{matches:?}");
    let found = &matches[0];
    assert_eq!(found.path, path);
    assert_eq!(found.title, "Run the runner's tests");
    assert_eq!(found.applies_when, "a stage runs the runner's tests");
    assert_eq!(
        found.scope,
        Some(MemoryScope {
            scope: Some(memory_scope::Scope::Component(ComponentScope {
                name: "runner".to_owned(),
            })),
        })
    );
    assert_eq!(found.text, text);
    assert_eq!(found.sha256, crate::corpus::stored::sha256_hex(&text));
}

#[tokio::test]
async fn recall_limit_zero_means_five_and_above_twenty_is_invalid_argument() {
    let mut source = Source::new();
    for index in 0..7 {
        source.add_memory(&memory(
            &format!("Memory {index}"),
            Scope::Project,
            "common",
        ));
    }
    source.commit();
    let fixture = Fixture::new(Some(&source)).await;
    let tools = &fixture.tools;
    let count = |limit| {
        let request = RecallRequest {
            limit,
            ..recall_of("common")
        };
        async move {
            tools
                .recall(Request::new(request))
                .await
                .map(|response| response.into_inner().matches.len())
                .map_err(|status| status.code())
        }
    };

    assert_eq!(count(0).await, Ok(5));
    assert_eq!(count(6).await, Ok(6));
    assert_eq!(count(20).await, Ok(7));
    assert_eq!(count(21).await, Err(Code::InvalidArgument));

    let unset = RecallRequest {
        scopes: vec![MemoryScope { scope: None }],
        ..recall_of("common")
    };
    let error = tools.recall(Request::new(unset)).await.unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
}

/// Facts with `session_id` and one repository whose remote is `remote`.
fn facts(session_id: Option<&str>, remote: &str) -> Facts {
    Facts {
        session_id: session_id.map(str::to_owned),
        repositories: vec![wire::ProjectRepository {
            repo_key: "app".to_owned(),
            remote: remote.to_owned(),
            work_branch: "main".to_owned(),
        }],
        memory_store: None,
        definitions: None,
        settings: None,
    }
}

#[test]
fn project_facts_without_a_hello_accepted_session_id_is_unavailable() {
    assert_eq!(
        project_facts(None, &GitHost::default()).unwrap_err().code(),
        Code::Unavailable
    );
    let registered = facts(None, "git@github.com:o/app.git");
    assert_eq!(
        project_facts(Some(&registered), &GitHost::default())
            .unwrap_err()
            .code(),
        Code::Unavailable
    );
    let accepted = facts(Some("s-1"), "git@github.com:o/app.git");
    let answer = project_facts(Some(&accepted), &GitHost::default()).unwrap();
    assert_eq!(answer.repositories.len(), 1);
    assert_eq!(answer.repositories[0].repo_key, "app");
    assert_eq!(answer.repositories[0].owner_name, "o/app");
    assert_eq!(answer.repositories[0].work_branch, "main");
}

#[test]
fn owner_name_is_empty_for_a_remote_that_is_not_github() {
    for remote in [
        "file:///srv/app.git",
        "https://example.com/o/app.git",
        "git@github.com:o",
    ] {
        let answer = project_facts(Some(&facts(Some("s-1"), remote)), &GitHost::default()).unwrap();
        assert_eq!(answer.repositories[0].repo_key, "app", "{remote}");
        assert_eq!(answer.repositories[0].owner_name, "", "{remote}");
        assert_eq!(answer.repositories[0].work_branch, "main", "{remote}");
    }
}

#[test]
fn owner_name_is_reported_for_a_remote_on_the_configured_host() {
    let git = GitHost::parse("Git.Example.test:8443").unwrap();
    for remote in [
        "https://git.example.test:8443/o/app.git",
        "https://GIT.Example.TEST:8443/o/app",
        "git@git.example.test:o/app.git",
    ] {
        let answer = project_facts(Some(&facts(Some("s-1"), remote)), &git).unwrap();
        assert_eq!(answer.repositories[0].owner_name, "o/app", "{remote}");
    }
    for remote in [
        "https://github.com/o/app.git",
        "https://git.example.test/o/app.git",
        "https://other.example.test:8443/o/app.git",
    ] {
        let answer = project_facts(Some(&facts(Some("s-1"), remote)), &git).unwrap();
        assert_eq!(answer.repositories[0].owner_name, "", "{remote}");
    }
}

#[tokio::test]
async fn store_errors_are_unavailable() {
    let fixture = Fixture::new(None).await;
    assert_eq!(
        recalled(&fixture.tools, "alpha", None, None).await,
        Err(Code::Unavailable)
    );
    assert_eq!(
        bind(&fixture.tools, "j-1", "implement").await,
        Err(Code::Unavailable)
    );
    assert!(!fixture.record_path("j-1").exists());
}

/// A push report for `owner_name`.
fn report(owner_name: &str) -> ReportPushRequest {
    ReportPushRequest {
        owner_name: owner_name.to_owned(),
        branch: "mintswarm/1-change".to_owned(),
        previous_head: "9a".repeat(20),
        head: "9b".repeat(20),
        shape_kept: true,
    }
}

#[tokio::test]
async fn a_push_report_the_plane_records_is_ok() {
    let fixture = Fixture::new(None).await;
    let answer = tokio::time::timeout(
        BOUND,
        fixture.tools.report_push(Request::new(report("O/App"))),
    )
    .await
    .expect("the report is answered within the bound");
    assert!(answer.is_ok(), "{answer:?}");
}

#[tokio::test]
async fn a_push_report_for_no_repository_of_the_project_is_not_found() {
    let fixture = Fixture::new(None).await;
    let error = fixture
        .tools
        .report_push(Request::new(report("o/other")))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::NotFound);
}

#[test]
fn a_push_report_maps_owner_name_to_the_repo_key_and_needs_a_hello_accepted() {
    let accepted = facts(Some("s-1"), "git@github.com:o/app.git");
    assert_eq!(
        report_repo_key(Some(&accepted), &GitHost::default(), "o/app").unwrap(),
        "app"
    );
    assert_eq!(
        report_repo_key(Some(&accepted), &GitHost::default(), "o/other")
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    let other_host = facts(Some("s-1"), "file:///srv/app.git");
    assert_eq!(
        report_repo_key(Some(&other_host), &GitHost::default(), "")
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    let registered = facts(None, "git@github.com:o/app.git");
    assert_eq!(
        report_repo_key(Some(&registered), &GitHost::default(), "o/app")
            .unwrap_err()
            .code(),
        Code::Unavailable
    );
}

#[tokio::test]
async fn a_push_report_without_a_connected_session_is_unavailable() {
    let log = Log::default();
    let session = crate::memory::tests::session("http://127.0.0.1:9", &log);
    let (_tmp, runner, clone) = clone_in(&log);
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = Store::open(&runner, SystemClock, OutboxMode::Suppressed).unwrap();
    let held = Arc::new(Mutex::new(store));
    let records = JobRecords::open(&runner, Arc::clone(&held)).unwrap();
    let tools = JobTools::new(
        Arc::new(session),
        Arc::new(clone),
        records,
        held,
        PullRequestHost::new(GITHUB_API, GitHost::default()),
    );
    let error = tools
        .report_push(Request::new(report("o/app")))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::Unavailable);
}
