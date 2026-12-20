//! The admission settings read and the trust loop: a `GitHubTrustSource` reading
//! `.mintswarm/config.yaml` at the work branch's head from a scripted GitHub, the settings it
//! loads and the tracker reads it builds from them, a trusted author classed MAINTAINER through
//! `Ingest`, the loop's waits and reports under paused tokio time, one project's failure leaving
//! the others' deliveries ingested, and the not-loaded lookup. Each project is a record whose
//! code repository carries its work branch, and its senders are found through the routes.

#![cfg(test)]

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use mintswarm_config::{ActionTable, Trust};
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::project::record;
use mintswarm_core::tracker::github::InstallationTokens;
use mintswarm_core::watch::{
    AdmissionLookup, AdmissionSettings, ComponentLabels, Filter, GitHubTrustSource, Ingest,
    LoadTrustError, MemoryWatchLog, PERMANENT_RETRY, ProjectAdmission, ProjectSenders,
    SenderClasses, Senders, TRANSIENT_RETRY_MIN, TrustError, TrustReport, TrustSource,
    WEBHOOK_KIND, WatchLog, load_error, trust_loop,
};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::hosting::{Host, RepoReadError};
use mintswarm_domain::ids::{IssueNumber, ProjectId, RevId};
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::tracker::{IssueType, Kinds, Login};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{GitHubRepoReads, Permissions, Token, TokenError};
use mintswarm_proto::watch::v1::{ActorClass, WatchFilter};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::Instant;

const REPOSITORY: &str = "acme/widgets";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const PLANE: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
/// The smallest config the loader accepts that trusts `alice`.
const CONFIG: &str = "tracker:
  ingest:
    trusted:
      authors: [alice]
components:
  core:
    paths: [\"x/**\"]
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// [`CONFIG`] with `tracker.kinds`, `tracker.state` in labels mode, `tracker.short_title` in
/// field mode and a 45-second de-admission grace.
const ADMISSION_CONFIG: &str = "tracker:
  kinds:
    source: issue_types
    design:         { issue_type: Design }
    plan:           { issue_type: Plan }
    implementation: { issue_type: Task }
  state:
    source: labels
    label: \"s:{option}\"
    status: off
    options:
      - { name: none }
      - { name: queued }
      - { name: blocked }
      - { name: planning }
      - { name: awaiting approval }
      - { name: implementing }
      - { name: in review }
      - { name: awaiting merge }
      - { name: escalated }
      - { name: done }
  short_title:
    source: field
    field: msw-short-title
    label: \"t:{option}\"
  ingest:
    trusted:
      authors: [alice]
components:
  core:
    paths: [\"x/**\"]
pipeline:
  deadmission_grace_seconds: 45
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

/// Hands out one fixed token and records each set of permissions asked for.
#[derive(Default)]
struct FixedTokens {
    asked: Mutex<Vec<Permissions>>,
}

impl InstallationTokens for FixedTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(permissions.clone());
        Ok(Token::new("ghs_fixed".to_owned(), u64::MAX))
    }
}

/// A local GitHub that answers each `GET <path>` from a fixed table, 404 for any other, and
/// records the request lines.
struct ScriptedGitHub {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl ScriptedGitHub {
    async fn start(replies: HashMap<String, String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut data = Vec::new();
                let mut buffer = [0u8; 4096];
                while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => data.extend_from_slice(&buffer[..read]),
                    }
                }
                let head = String::from_utf8_lossy(&data);
                let line = head.lines().next().unwrap_or_default();
                let request: String = line.split(' ').take(2).collect::<Vec<_>>().join(" ");
                recorded
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request.clone());
                let (status, body) = match replies.get(&request) {
                    Some(body) => (200, body.clone()),
                    None => (404, r#"{"message":"Not Found"}"#.to_owned()),
                };
                let response = format!(
                    "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Self { base, requests }
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// `bytes` in standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let triple = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(triple[0]) << 16 | u32::from(triple[1]) << 8 | u32::from(triple[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// An `issue_comment` body on `repository` sent by the user `sender`.
fn body(repository: &str, sender: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "action": "created",
        "sender": { "login": sender, "type": "User" },
        "repository": { "full_name": repository },
    }))
    .expect("the body serialises")
}

fn base() -> Senders {
    Senders::new(&Trust::default(), vec![login(PLANE)])
}

/// Project `widgets`, whose one code repository is `REPOSITORY` with the work branch `trunk`.
fn widgets() -> ProjectRecord {
    record("widgets", &[(REPOSITORY, "trunk")], REPOSITORY)
}

/// The id of [`widgets`].
fn project() -> ProjectId {
    widgets().id().clone()
}

/// Senders over the routes of `records`, classing with [`base`] until a project loads.
fn senders(records: &[ProjectRecord]) -> ProjectSenders {
    ProjectSenders::new(
        base(),
        ProjectRoutes::new(records).expect("no repository is shared"),
    )
}

/// Ingest over a fresh memory store, classing with `senders`.
fn ingest(senders: &ProjectSenders) -> (Arc<MemoryWatchLog>, Ingest<MemoryWatchLog>) {
    let store = Arc::new(MemoryWatchLog::new());
    let (head, _) = watch::channel(None);
    let ingest = Ingest::new(Arc::clone(&store), Arc::new(head), senders.clone());
    (store, ingest)
}

/// The classes of the stored webhook events, in order, by repository.
async fn classes(store: &MemoryWatchLog) -> Vec<(String, ActorClass)> {
    let filter = Filter::new(WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");
    let page = store
        .read_after(None, &filter, 100, false)
        .await
        .expect("the store reads");
    page.events
        .iter()
        .map(|event| {
            let repository = event
                .subject
                .as_ref()
                .map(|subject| subject.repository.clone())
                .unwrap_or_default();
            let class = event.actor.as_ref().expect("an actor").class();
            (repository, class)
        })
        .collect()
}

/// The request for the head of `trunk`.
fn branch_request() -> String {
    format!("GET /repos/{REPOSITORY}/branches/trunk")
}

/// The request for `.mintswarm/config.yaml` at `HEAD`.
fn contents_request() -> String {
    format!("GET /repos/{REPOSITORY}/contents/.mintswarm/config.yaml?ref={HEAD}")
}

/// The replies that serve `config` as `.mintswarm/config.yaml` at `HEAD`, the head of `trunk`.
fn config_at_head(config: &str) -> HashMap<String, String> {
    let branch = json!({ "name": "trunk", "commit": { "sha": HEAD } }).to_string();
    let contents = json!({
        "type": "file",
        "encoding": "base64",
        "size": config.len(),
        "content": base64(config.as_bytes()),
    })
    .to_string();
    HashMap::from([(branch_request(), branch), (contents_request(), contents)])
}

/// A source for the code repository of [`widgets`] at the head of its work branch, `trunk`, on
/// `github`.
fn trunk_source(
    github: &ScriptedGitHub,
    tokens: &Arc<FixedTokens>,
) -> GitHubTrustSource<FixedTokens> {
    let record = widgets();
    let repository = &record.repositories()[0];
    assert_eq!(repository.setup.work_branch, BranchName("trunk".to_owned()));
    GitHubTrustSource::new(
        &github.base,
        Arc::clone(tokens),
        &repository.repository,
        repository.setup.work_branch.clone(),
        login(PLANE),
        &[login(BEE)],
    )
    .expect("the source builds")
}

fn kinds_of_this_repository() -> Kinds {
    Kinds::issue_types([
        (IssueType::Design, "Design".to_owned()),
        (IssueType::Plan, "Plan".to_owned()),
        (IssueType::Implementation, "Task".to_owned()),
    ])
}

#[tokio::test]
async fn a_trusted_author_on_the_work_branch_is_a_maintainer() {
    let branch_request = branch_request();
    let contents_request = contents_request();
    let github = ScriptedGitHub::start(config_at_head(CONFIG)).await;
    let tokens = Arc::new(FixedTokens::default());
    let source = trunk_source(&github, &tokens);

    let settings = source.load().await.expect("the settings load");
    assert_eq!(settings.trust.authors, [login("alice")]);
    // The Apps mintswarm works as are trusted without a config entry.
    assert_eq!(settings.trust.own, [login(PLANE), login(BEE)]);

    let senders = senders(&[widgets()]);
    let admission = ProjectAdmission::default();
    let mut reports = Vec::new();
    trust_loop(source, &project(), &senders, &admission, |report| {
        reports.push(report);
    })
    .await;
    assert_eq!(reports, [TrustReport::Loaded { authors: 1 }]);

    let (store, ingest) = ingest(&senders);
    ingest
        .ingest(
            "d-1",
            "issue_comment",
            body(REPOSITORY, "alice"),
            SystemTime::now(),
            None,
        )
        .await
        .expect("the delivery is stored");
    assert_eq!(
        classes(&store).await,
        [(REPOSITORY.to_owned(), ActorClass::Maintainer)]
    );

    // Only the work branch's head and the config at that commit, twice; never the repository
    // itself, which names the default branch.
    let requests = github.requests();
    assert_eq!(
        requests,
        [
            branch_request.clone(),
            contents_request.clone(),
            branch_request,
            contents_request,
        ]
    );
    assert!(
        !requests
            .iter()
            .any(|request| request == &format!("GET /repos/{REPOSITORY}")),
        "{requests:?}"
    );
    let asked = tokens
        .asked
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let read = GitHubRepoReads::permissions();
    assert_eq!(asked, [read.clone(), read]);
}

#[tokio::test]
async fn the_settings_hold_trust_kinds_grace_state_short_title_actions_and_the_commit_they_were_read_at()
 {
    let github = ScriptedGitHub::start(config_at_head(ADMISSION_CONFIG)).await;
    let tokens = Arc::new(FixedTokens::default());
    let source = trunk_source(&github, &tokens);

    let settings = source.load().await.expect("the settings load");
    assert_eq!(settings.trust.authors, [login("alice")]);
    assert_eq!(settings.kinds, kinds_of_this_repository());
    assert_eq!(settings.grace, Duration::from_secs(45));
    let state = settings.state.as_ref().expect("tracker.state is loaded");
    assert_eq!(
        state.source,
        FieldSource::Labels {
            label: "s:{option}".to_owned()
        }
    );
    assert!(state.option("queued").is_some());
    assert_eq!(
        settings.short_title,
        Some(FieldSource::Field {
            name: "msw-short-title".to_owned()
        })
    );
    assert_eq!(settings.actions, ActionTable::default());
    assert_eq!(settings.commit, RevId(HEAD.to_owned()));
    // One read of the work branch's head and one of the config at that very commit.
    assert_eq!(github.requests(), [branch_request(), contents_request()]);

    let admission = ProjectAdmission::default();
    let senders = senders(&[widgets()]);
    trust_loop(source, &project(), &senders, &admission, |_| {}).await;
    assert_eq!(
        admission.get(&project()),
        AdmissionLookup::Loaded(Arc::new(settings.clone()))
    );
    // The repository resolves to its project in any ASCII case, as GitHub compares it.
    let resolved = senders
        .routes()
        .project_of(Host::Github, "ACME/Widgets")
        .expect("the repository routes to its project");
    assert_eq!(
        admission.get(resolved),
        AdmissionLookup::Loaded(Arc::new(settings))
    );
}

/// The `tracker.components` pattern loaded from [`CONFIG`] with `block` as its
/// `tracker.components`, or with none when `block` is empty.
async fn components_loaded(block: &str) -> Option<ComponentLabels> {
    let config = CONFIG.replacen("tracker:\n", &format!("tracker:\n{block}"), 1);
    let github = ScriptedGitHub::start(config_at_head(&config)).await;
    let tokens = Arc::new(FixedTokens::default());
    let source = trunk_source(&github, &tokens);
    source.load().await.expect("the settings load").components
}

#[tokio::test]
async fn component_label_follows_the_pattern_and_falls_back_in_field_mode() {
    let labels =
        components_loaded("  components:\n    source: labels\n    label: \"component:{name}\"\n")
            .await;
    assert_eq!(
        ComponentLabels::label(labels.as_ref(), "core"),
        "component:core"
    );
    let custom =
        components_loaded("  components:\n    source: labels\n    label: \"area/{name}-x\"\n")
            .await;
    assert_eq!(
        ComponentLabels::label(custom.as_ref(), "core"),
        "area/core-x"
    );
    let field = components_loaded("  components:\n    source: field\n    field: Component\n").await;
    assert_eq!(field, None);
    assert_eq!(
        ComponentLabels::label(field.as_ref(), "core"),
        "component:core",
        "field mode falls back to the field-mode label"
    );
}

#[tokio::test]
async fn components_load_in_labels_mode_only() {
    let labels =
        components_loaded("  components:\n    source: labels\n    label: \"component:{name}\"\n")
            .await;
    assert_eq!(
        labels,
        Some(ComponentLabels {
            prefix: "component:".to_owned(),
            suffix: String::new(),
        })
    );
    let field = components_loaded("  components:\n    source: field\n    field: Component\n").await;
    assert_eq!(field, None, "field mode serves no pattern");
    assert_eq!(components_loaded("").await, None, "no block, no pattern");
    for label in ["component", "{name}:{name}"] {
        let block = format!("  components:\n    source: labels\n    label: \"{label}\"\n");
        assert_eq!(
            components_loaded(&block).await,
            None,
            "{label:?} holds `{{name}}` other than once"
        );
    }
}

#[tokio::test]
async fn the_settings_hold_the_component_names_at_the_work_branchs_head() {
    let config = CONFIG.replacen(
        "components:\n",
        "components:\n  docs:\n    paths: [\"docs/**\"]\n",
        1,
    );
    let github = ScriptedGitHub::start(config_at_head(&config)).await;
    let tokens = Arc::new(FixedTokens::default());
    let settings = trunk_source(&github, &tokens)
        .load()
        .await
        .expect("the settings load");
    assert_eq!(
        settings.component_names,
        BTreeSet::from(["core".to_owned(), "docs".to_owned()])
    );
    assert_eq!(settings.components, None, "the names need no label pattern");
    assert_eq!(settings.commit, RevId(HEAD.to_owned()));
    assert_eq!(github.requests(), [branch_request(), contents_request()]);
}

#[test]
fn component_labels_name_the_components_in_label_order_once() {
    let pattern = ComponentLabels::parse("component:{name}").expect("one {name}");
    let labels = [
        "mintswarm",
        "component:docs",
        "component:core",
        "component:",
        "component:docs",
        "msw-state:queued",
    ]
    .map(str::to_owned);
    assert_eq!(pattern.of(&labels), ["docs", "core"]);
    let wrapped = ComponentLabels::parse("[{name}]").expect("one {name}");
    assert_eq!(wrapped.of(&["[api]".to_owned(), "[x".to_owned()]), ["api"]);
    assert_eq!(ComponentLabels::parse("component"), None);
    assert_eq!(ComponentLabels::parse("{name}-{name}"), None);
}

/// An issue numbered `number` of GitHub type `type_name`, untyped when `None`.
fn issue_json(number: u64, type_name: Option<&str>) -> String {
    json!({
        "number": number,
        "title": format!("Issue {number}"),
        "body": null,
        "state": "open",
        "labels": [],
        "type": type_name.map(|name| json!({ "name": name })),
        "user": { "login": "alice", "type": "User" },
        "html_url": format!("https://github.com/{REPOSITORY}/issues/{number}"),
        "created_at": "2026-12-01T10:00:00Z",
    })
    .to_string()
}

#[tokio::test]
async fn the_project_reads_resolve_kinds_through_the_loaded_settings() {
    let issues = [
        (1, Some("Design"), Some(IssueType::Design)),
        (2, Some("Plan"), Some(IssueType::Plan)),
        (3, Some("Task"), Some(IssueType::Implementation)),
        (4, Some("Idea"), None),
        (5, None, None),
    ];
    let mut replies = config_at_head(mintswarm_config::test_fixtures::REPO_CONFIG);
    for (number, type_name, _) in issues {
        let path = format!("/repos/{REPOSITORY}/issues/{number}");
        replies.insert(format!("GET {path}"), issue_json(number, type_name));
        replies.insert(
            format!("GET {path}/comments?per_page=100&page=1"),
            "[]".to_owned(),
        );
    }
    let github = ScriptedGitHub::start(replies).await;
    let tokens = Arc::new(FixedTokens::default());
    let source = trunk_source(&github, &tokens);

    let settings = source.load().await.expect("the snapshot's settings load");
    assert_eq!(settings.kinds, kinds_of_this_repository());
    let reads = source
        .project_reads(&settings)
        .expect("the project's reads build");
    let token = Token::new("ghs_fixed".to_owned(), u64::MAX);
    for (number, type_name, kind) in issues {
        let read = reads
            .read_issue(&token, IssueNumber(number), None)
            .await
            .expect("the issue reads");
        assert_eq!(read.issue.issue_type, kind, "{type_name:?}");
    }
}

#[test]
fn an_unknown_project_is_not_loaded() {
    let admission = ProjectAdmission::default();
    assert_eq!(
        admission.get(&ProjectId("unknown".to_owned())),
        AdmissionLookup::NotLoaded
    );
}

/// A source answering from a script, recording the instant of each call; once the script is
/// used up it fails with a missing config.
struct Scripted {
    script: Mutex<VecDeque<Result<AdmissionSettings, TrustError>>>,
    calls: Arc<Mutex<Vec<Instant>>>,
}

impl Scripted {
    fn new(script: Vec<Result<AdmissionSettings, TrustError>>) -> (Self, Arc<Mutex<Vec<Instant>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Self {
            script: Mutex::new(script.into()),
            calls: Arc::clone(&calls),
        };
        (source, calls)
    }
}

impl TrustSource for Scripted {
    async fn load(&self) -> Result<AdmissionSettings, TrustError> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Instant::now());
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(|| Err(missing()))
    }
}

fn read(error: RepoReadError) -> TrustError {
    load_error(&LoadTrustError::Read(error))
}

fn rate_limited(seconds: Option<u64>) -> TrustError {
    read(RepoReadError::RateLimited {
        retry_after: seconds.map(Duration::from_secs),
    })
}

fn missing() -> TrustError {
    load_error(&LoadTrustError::Missing)
}

/// Settings that trust `name`, read at `HEAD`.
fn trusting(name: &str) -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust {
            authors: vec![login(name)],
            ..Trust::default()
        },
        kinds: kinds_of_this_repository(),
        grace: Duration::from_secs(600),
        state: None,
        actions: ActionTable::default(),
        components: None,
        component_names: BTreeSet::new(),
        commit: RevId(HEAD.to_owned()),
        short_title: None,
    }
}

/// The gaps between successive calls.
fn gaps(calls: &Mutex<Vec<Instant>>) -> Vec<Duration> {
    let calls = calls.lock().unwrap_or_else(PoisonError::into_inner);
    calls.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

#[tokio::test(start_paused = true)]
async fn a_transient_error_waits_the_larger_of_its_delay_and_the_floor() {
    let cases = [
        (rate_limited(Some(45)), Duration::from_secs(45)),
        (rate_limited(Some(10)), TRANSIENT_RETRY_MIN),
        (rate_limited(None), TRANSIENT_RETRY_MIN),
        (
            read(RepoReadError::Transport("reset".to_owned())),
            TRANSIENT_RETRY_MIN,
        ),
    ];
    assert_eq!(TRANSIENT_RETRY_MIN, Duration::from_secs(30));
    for (error, wait) in cases {
        let (source, calls) = Scripted::new(vec![Err(error.clone()), Ok(trusting("alice"))]);
        let senders = senders(&[widgets()]);
        trust_loop(
            source,
            &project(),
            &senders,
            &ProjectAdmission::default(),
            |_| {},
        )
        .await;
        assert_eq!(gaps(&calls), [wait], "{error:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_permanent_error_waits_ten_minutes() {
    assert_eq!(PERMANENT_RETRY, Duration::from_secs(600));
    let (source, calls) = Scripted::new(vec![Err(missing()), Ok(trusting("alice"))]);
    let senders = senders(&[widgets()]);
    trust_loop(
        source,
        &project(),
        &senders,
        &ProjectAdmission::default(),
        |_| {},
    )
    .await;
    assert_eq!(gaps(&calls), [PERMANENT_RETRY]);
}

#[tokio::test(start_paused = true)]
async fn each_change_of_class_is_reported_once_and_a_success_sets_the_senders() {
    let transport = read(RepoReadError::Transport("reset".to_owned()));
    let (source, calls) = Scripted::new(vec![
        Err(transport.clone()),
        Err(read(RepoReadError::Transport("timeout".to_owned()))),
        Err(missing()),
        Err(missing()),
        Err(rate_limited(Some(5))),
        Err(rate_limited(Some(40))),
        Ok(trusting("alice")),
    ]);
    let senders = senders(&[widgets()]);
    assert_eq!(
        senders.class_of(REPOSITORY, "alice", false),
        ActorClass::Person
    );
    let mut reports = Vec::new();
    trust_loop(
        source,
        &project(),
        &senders,
        &ProjectAdmission::default(),
        |report| reports.push(report),
    )
    .await;
    let classes: Vec<&str> = reports
        .iter()
        .map(|report| match report {
            TrustReport::Failing { class, .. } => *class,
            TrustReport::Loaded { .. } => "loaded",
        })
        .collect();
    assert_eq!(
        classes,
        [
            transport.class(),
            missing().class(),
            rate_limited(None).class(),
            "loaded"
        ]
    );
    assert_eq!(
        reports.first(),
        Some(&TrustReport::Failing {
            class: transport.class(),
            error: transport.to_string(),
        })
    );
    assert_eq!(reports.last(), Some(&TrustReport::Loaded { authors: 1 }));
    assert_eq!(
        calls.lock().unwrap_or_else(PoisonError::into_inner).len(),
        7
    );
    assert_eq!(
        senders.class_of(REPOSITORY, "alice", false),
        ActorClass::Maintainer
    );
    assert_eq!(senders.class_of(REPOSITORY, PLANE, true), ActorClass::Self_);
}

#[tokio::test]
async fn a_failing_project_stays_self_only_and_holds_back_no_other() {
    let failing = "acme/failing";
    let loaded = "acme/loaded";
    let failing_project = record("failing", &[(failing, "main")], failing);
    let loaded_project = record("loaded", &[(loaded, "trunk")], loaded);
    let senders = senders(&[failing_project.clone(), loaded_project.clone()]);
    let (failing_id, loaded_id) = (failing_project.id().clone(), loaded_project.id().clone());
    let admission = ProjectAdmission::default();
    assert_eq!(admission.get(&failing_id), AdmissionLookup::NotLoaded);
    assert_eq!(admission.get(&loaded_id), AdmissionLookup::NotLoaded);
    let (failing_source, failing_calls) = Scripted::new(Vec::new());
    let (loaded_source, _) = Scripted::new(vec![Ok(trusting("alice"))]);
    let failing_loop = tokio::spawn({
        let senders = senders.clone();
        let admission = admission.clone();
        let project = failing_id.clone();
        async move { trust_loop(failing_source, &project, &senders, &admission, |_| {}).await }
    });
    let loaded_loop = tokio::spawn({
        let senders = senders.clone();
        let admission = admission.clone();
        let project = loaded_id.clone();
        async move { trust_loop(loaded_source, &project, &senders, &admission, |_| {}).await }
    });
    loaded_loop.await.expect("the loaded project's loop ends");
    // The failing loop has tried once and now waits ten minutes.
    for _ in 0..100 {
        if !failing_calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
        {
            break;
        }
        tokio::task::yield_now().await;
    }

    let (store, ingest) = ingest(&senders);
    let deliveries = [
        (failing, "alice"),
        (failing, PLANE),
        (loaded, "alice"),
        (loaded, "someone"),
    ];
    for (n, (repository, sender)) in deliveries.iter().enumerate() {
        ingest
            .ingest(
                &format!("d-{n}"),
                "issue_comment",
                body(repository, sender),
                SystemTime::now(),
                None,
            )
            .await
            .expect("the delivery is stored");
    }
    assert!(!failing_loop.is_finished(), "the failing loop still runs");
    assert_eq!(admission.get(&failing_id), AdmissionLookup::NotLoaded);
    assert_eq!(
        admission.get(&loaded_id),
        AdmissionLookup::Loaded(Arc::new(trusting("alice")))
    );
    assert_eq!(
        classes(&store).await,
        [
            (failing.to_owned(), ActorClass::Person),
            (failing.to_owned(), ActorClass::Self_),
            (loaded.to_owned(), ActorClass::Maintainer),
            (loaded.to_owned(), ActorClass::Person),
        ]
    );
    failing_loop.abort();
}
