//! The control plane's `mintswarm.yaml`: its keys and defaults, the project entries parsed into
//! records, the Apps by role and the SecretStore settings, the environment overrides and their
//! `_FILE` forms, the plane source repository and its token, and that neither the database URL,
//! the password, the SecretStore key nor the source repository's token is ever shown.

#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_config::{APP_ROLE_SUFFIXES, AppSettings, KeyEntry, KeySource};
use mintswarm_config::{
    ApprovalsSettings, DATABASE_PASSWORD_ENV, DATABASE_URL_ENV, DEFAULT_ASSIGNMENT_TIMEOUT,
    DEFAULT_GIT_HOST, DEFAULT_GITHUB_API, DEFAULT_GITHUB_STATUS_ENDPOINT,
    DEFAULT_GITHUB_STATUS_INTERVAL, DEFAULT_GITHUB_WEB, DEFAULT_MEMORY_BRANCH,
    DEFAULT_PHASE2_GUARD, DEFAULT_PRIORITY_KNEE, DEFAULT_SOURCE_REPOSITORY, DevelopmentRunner,
    Error, GithubSettings, GithubStatusSettings, Host, LISTEN_ENV, MAX_ASSIGNMENT_TIMEOUT,
    MAX_GITHUB_STATUS_INTERVAL, MAX_PHASE2_GUARD, MAX_PRIORITY_KNEE, PlaneConfig, PrioritySettings,
    QueueSettings, SECRET_STORE_KEY_ENV, SOURCE_TOKEN_ENV, Secret, app_name, load_plane_config,
};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{
    GitHubUserId, InstallationId, MappingName, ProjectId, RepoKey, TrackerKey,
};
use mintswarm_domain::key_store::KeyStore;
use mintswarm_domain::priority::{Priority, ShareState};
use mintswarm_domain::project::{
    AppRole, CodeRepository, Installation, Location, MemoryBackend, MemoryStore, Owner, OwnerKind,
    ProjectMode, ProjectParts, ProjectRecord, ProjectRecordError, Tracker, TrackerRole,
};
use mintswarm_domain::setup::{ProjectSetup, SetupError};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;

const PLANTED: &str = "s3cr3t-plant";

const FULL: &str = "\
listen: 127.0.0.1:8080
database:
  url: postgres://mintswarm@db:5432/mintswarm
  password: from-the-file
apps:
  bee:
    slug: acme-bee
    id: 101
    private_key: bee-key
    webhook_secret: hooks
  keeper:
    slug: acme-keeper
    id: 102
    private_key: keeper-key
  sign-in:
    slug: acme
    id: 103
    client_id: Iv23liAcme
    client_secret: envoy-client
    webhook_secret: hooks
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
installation:
  config_repository: mintswarm/mintswarm
projects:
  - project_id: mintswarm
    name: Mintswarm
    owner:
      kind: organisation
      id: 77
    weight: 3
    installations:
      - host: github
        installation_id: 4242
        account: mintswarm
        role: keeper
    repositories:
      - repo_key: mintswarm--mintswarm
        repo: mintswarm/mintswarm
        host: github
        installation_id: 4242
        work_branch: master
      - repo_key: mintswarm--tenets
        repo: mintswarm/tenets
        work_branch: main
    trackers:
      - tracker_key: mintswarm--mintswarm
        kind: github
        repo: mintswarm/mintswarm
        field_account: mintswarm
        installation_id: 4242
        role: tracking
        mapping: default
      - tracker_key: upstream
        repo: acme/upstream
        role: source
        mapping: upstream
        target: mintswarm--mintswarm
    locations:
      definitions:
        repo: mintswarm/mintswarm
        ref: master
        path: .mintswarm
        installation_id: 4242
      settings:
        repo: mintswarm/mintswarm
        host: github
        ref: mintswarm-settings
        path: ''
        installation_id: 4242
    memories:
      backend: github-branch
      repo: mintswarm/memories
      branch: memories
      installation_id: 4242
    decision_tracker: mintswarm--mintswarm
  - project_id: landings
    repositories:
      - repo_key: landings
        repo: mintswarm/landings
        work_branch: trunk
    trackers:
      - tracker_key: landings
        repo: mintswarm/landings
        mapping: default
    locations:
      definitions:
        repo: mintswarm/landings
        ref: trunk
        path: .mintswarm
      settings:
        repo: mintswarm/landings-settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: landings
";

const MINIMAL: &str = "\
listen: 127.0.0.1:8080
database:
  url: postgres://db/mintswarm
secret_store:
  key: { store: file, service: mintswarm-secret-store, account: plane }
";

/// A `secret_store` block naming a key-store entry, for the inline documents that load.
const SECRET_STORE: &str = "\
secret_store:
  key: { store: file, service: mintswarm-secret-store, account: plane }
";

/// The keys of a minimal valid project entry after `project_id: a`, indented as an entry's.
const ENTRY_KEYS: &str = "    repositories:
      - repo_key: n
        repo: o/n
        work_branch: main
    trackers:
      - tracker_key: n
        repo: o/n
        mapping: default
    locations:
      definitions:
        repo: o/n
        ref: main
        path: .mintswarm
      settings:
        repo: o/n
        ref: mintswarm-settings
        path: ''
    decision_tracker: n
";

/// A document with one minimal project entry `a`, `extra` appended to the entry.
fn entry(extra: &str) -> String {
    format!("{MINIMAL}projects:\n  - project_id: a\n{ENTRY_KEYS}{extra}")
}

/// [`entry`] with every line holding `needle` removed, as one whole line.
fn entry_without(needle: &str) -> String {
    entry("")
        .lines()
        .filter(|line| line.trim() != needle)
        .map(|line| format!("{line}\n"))
        .collect()
}

/// A lookup over a fixed set of variables.
fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
    let vars: BTreeMap<String, OsString> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
        .collect();
    move |name| vars.get(name).cloned()
}

fn no_env() -> impl Fn(&str) -> Option<OsString> {
    |_| None
}

fn load(text: &str) -> Result<PlaneConfig, Error> {
    load_plane_config(text, no_env())
}

/// A directory of this test's own under Cargo's temporary directory, emptied first.
fn dir(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("plane-config")
        .join(test);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the test directory is created");
    dir
}

fn schema_error_at(result: Result<PlaneConfig, Error>, path: &str) -> Error {
    let error = result.expect_err("the config is refused");
    assert!(matches!(error, Error::Schema { .. }), "{error:?}");
    assert_eq!(error.path(), path, "{error}");
    error
}

fn branch(name: &str) -> BranchName {
    BranchName(name.to_owned())
}

fn location(repo: &str, git_ref: &str, path: &str, installation: Option<i64>) -> Location {
    Location {
        host: Host::Github,
        repository: repo.to_owned(),
        git_ref: branch(git_ref),
        path: path.to_owned(),
        installation_id: installation.map(InstallationId),
    }
}

#[test]
fn full_document_loads() {
    let config = load(FULL).expect("loads");
    assert_eq!(
        config.listen,
        "127.0.0.1:8080".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(
        config.database.url.expose(),
        "postgres://mintswarm@db:5432/mintswarm"
    );
    assert_eq!(
        config.database.password.as_ref().map(|p| p.expose()),
        Some("from-the-file")
    );
    let mintswarm = ProjectRecord::new(ProjectParts {
        id: ProjectId("mintswarm".to_owned()),
        name: "Mintswarm".to_owned(),
        owner: Some(Owner {
            kind: OwnerKind::Organisation,
            id: GitHubUserId(77),
        }),
        mode: ProjectMode::Observed,
        weight: 3,
        repositories: vec![
            CodeRepository {
                repo_key: RepoKey::new("mintswarm--mintswarm").expect("a key"),
                host: Host::Github,
                repository: "mintswarm/mintswarm".to_owned(),
                installation_id: Some(InstallationId(4242)),
                setup: ProjectSetup::new(branch("master")).expect("valid"),
            },
            CodeRepository {
                repo_key: RepoKey::new("mintswarm--tenets").expect("a key"),
                host: Host::Github,
                repository: "mintswarm/tenets".to_owned(),
                installation_id: None,
                setup: ProjectSetup::new(branch("main")).expect("valid"),
            },
        ],
        trackers: vec![
            Tracker {
                tracker_key: TrackerKey::new("mintswarm--mintswarm").expect("a key"),
                kind: Host::Github,
                locator: "mintswarm/mintswarm".to_owned(),
                field_account: Some(Login("mintswarm".to_owned())),
                installation_id: Some(InstallationId(4242)),
                role: TrackerRole::Tracking,
                mapping: MappingName::new("default").expect("a name"),
                target: None,
            },
            Tracker {
                tracker_key: TrackerKey::new("upstream").expect("a key"),
                kind: Host::Github,
                locator: "acme/upstream".to_owned(),
                field_account: None,
                installation_id: None,
                role: TrackerRole::Source,
                mapping: MappingName::new("upstream").expect("a name"),
                target: Some(TrackerKey::new("mintswarm--mintswarm").expect("a key")),
            },
        ],
        installations: vec![Installation {
            host: Host::Github,
            id: InstallationId(4242),
            account: Login("mintswarm".to_owned()),
            role: AppRole::Keeper,
        }],
        definitions: location("mintswarm/mintswarm", "master", ".mintswarm", Some(4242)),
        settings: Some(location(
            "mintswarm/mintswarm",
            "mintswarm-settings",
            "",
            Some(4242),
        )),
        memories: MemoryStore {
            backend: MemoryBackend::GithubBranch,
            host: Host::Github,
            repository: "mintswarm/memories".to_owned(),
            branch: branch("memories"),
            installation_id: Some(InstallationId(4242)),
        },
        decision_tracker: TrackerKey::new("mintswarm--mintswarm").expect("a key"),
    })
    .expect("a valid record");
    assert_eq!(config.projects.len(), 2);
    assert_eq!(config.projects[0], mintswarm);
    assert_eq!(
        config.installation.config_repository.as_deref(),
        Some("mintswarm/mintswarm")
    );
    assert_eq!(config.installation.public_origin, "http://127.0.0.1:8080");
}

#[test]
fn an_entry_takes_the_defaults_for_what_it_omits() {
    let config = load(FULL).expect("loads");
    let landings = &config.projects[1];
    assert_eq!(landings.id(), &ProjectId("landings".to_owned()));
    assert_eq!(landings.name(), "landings", "the name is the id");
    assert_eq!(landings.owner(), None);
    assert_eq!(landings.mode(), ProjectMode::Observed);
    assert_eq!(landings.weight(), 1);
    assert!(landings.installations().is_empty());
    assert_eq!(landings.repositories()[0].host, Host::Github);
    assert_eq!(landings.repositories()[0].installation_id, None);
    let tracker = &landings.trackers()[0];
    assert_eq!(
        (tracker.kind, tracker.role, &tracker.field_account),
        (Host::Github, TrackerRole::Tracking, &None)
    );
    assert_eq!(
        landings.memories(),
        &MemoryStore {
            backend: MemoryBackend::GithubBranch,
            host: Host::Github,
            repository: "mintswarm/landings-settings".to_owned(),
            branch: branch(DEFAULT_MEMORY_BRANCH),
            installation_id: None,
        },
        "the memories are on the settings location's repository"
    );
}

#[test]
fn absent_memories_take_the_settings_installation_and_given_ones_fill_their_gaps() {
    let text = entry("").replace(
        "        ref: mintswarm-settings\n",
        "        ref: mintswarm-settings\n        installation_id: 9\n",
    );
    let text = text.replace(
        "    decision_tracker: n\n",
        "    installations:\n      - installation_id: 9\n        account: o\n        role: keeper\n    decision_tracker: n\n",
    );
    let config = load(&text).expect("loads");
    assert_eq!(
        config.projects[0].memories().installation_id,
        Some(InstallationId(9))
    );
    let config = load(&format!("{text}    memories:\n      branch: notes\n")).expect("loads");
    let memories = config.projects[0].memories();
    assert_eq!(memories.repository, "o/n");
    assert_eq!(memories.branch, branch("notes"));
    assert_eq!(memories.installation_id, None);
}

#[test]
fn minimal_document_has_no_password_and_no_projects() {
    let config = load(MINIMAL).expect("loads");
    assert_eq!(config.database.password, None);
    assert!(config.projects.is_empty());
}

#[test]
fn act_as_user_is_false_when_absent_or_null() {
    assert!(!load(MINIMAL).expect("loads").act_as_user);
    assert!(
        !load(&format!("{MINIMAL}act_as_user: null\n"))
            .expect("loads")
            .act_as_user
    );
}

#[test]
fn act_as_user_takes_true_and_false_as_given() {
    assert!(
        load(&format!("{MINIMAL}act_as_user: true\n"))
            .expect("loads")
            .act_as_user
    );
    assert!(
        !load(&format!("{MINIMAL}act_as_user: false\n"))
            .expect("loads")
            .act_as_user
    );
}

#[test]
fn act_as_user_refuses_anything_but_a_boolean() {
    for value in ["yes-please", "1", "[true]", "{ on: true }"] {
        let error = schema_error_at(
            load(&format!("{MINIMAL}act_as_user: {value}\n")),
            "act_as_user",
        );
        assert!(
            error.to_string().contains("must be true or false"),
            "{value}: {error}"
        );
    }
}

#[test]
fn without_the_github_status_block_the_plane_polls_githubstatus_every_minute() {
    let config = load(MINIMAL).expect("loads");
    assert_eq!(config.github_status, GithubStatusSettings::default());
    assert_eq!(config.github_status.interval, Duration::from_secs(60));
    assert_eq!(DEFAULT_GITHUB_STATUS_INTERVAL, Duration::from_secs(60));
    assert_eq!(
        config.github_status.endpoint,
        "https://www.githubstatus.com/api/v2/components.json"
    );
    assert_eq!(
        config.github_status.endpoint,
        DEFAULT_GITHUB_STATUS_ENDPOINT
    );
    let empty = load(&format!("{MINIMAL}github_status:\n")).expect("loads");
    assert_eq!(empty.github_status, GithubStatusSettings::default());
}

#[test]
fn the_github_status_block_takes_an_interval_and_an_endpoint() {
    let config = load(&format!(
        "{MINIMAL}github_status:\n  interval: 15\n  endpoint: http://127.0.0.1:9/components.json\n"
    ))
    .expect("loads");
    assert_eq!(
        config.github_status,
        GithubStatusSettings {
            interval: Duration::from_secs(15),
            endpoint: "http://127.0.0.1:9/components.json".to_owned(),
        }
    );
    let interval_only =
        load(&format!("{MINIMAL}github_status:\n  interval: 120\n")).expect("loads");
    assert_eq!(
        interval_only.github_status.interval,
        Duration::from_secs(120)
    );
    assert_eq!(
        interval_only.github_status.endpoint,
        DEFAULT_GITHUB_STATUS_ENDPOINT
    );
}

#[test]
fn a_zero_or_unparsable_github_status_interval_is_refused() {
    for interval in ["0", "-5", "1.5", "60s", "\"60\"", "true", "[60]"] {
        schema_error_at(
            load(&format!(
                "{MINIMAL}github_status:\n  interval: {interval}\n"
            )),
            "github_status.interval",
        );
    }
}

#[test]
fn the_github_status_interval_is_at_most_one_day() {
    assert_eq!(MAX_GITHUB_STATUS_INTERVAL, Duration::from_secs(86_400));
    let day = load(&format!("{MINIMAL}github_status:\n  interval: 86400\n")).expect("loads");
    assert_eq!(day.github_status.interval, Duration::from_secs(86_400));
    for interval in ["86401", "10000000000000000"] {
        schema_error_at(
            load(&format!(
                "{MINIMAL}github_status:\n  interval: {interval}\n"
            )),
            "github_status.interval",
        );
    }
}

#[test]
fn a_github_status_endpoint_that_is_not_an_http_url_is_refused() {
    for endpoint in [
        "\"\"",
        "www.githubstatus.com/api/v2/components.json",
        "ftp://example.com/components.json",
        "https://",
        "https:///components.json",
        "http://:8080/components.json",
        "\"https://example.com/a b\"",
        "42",
    ] {
        schema_error_at(
            load(&format!(
                "{MINIMAL}github_status:\n  endpoint: {endpoint}\n"
            )),
            "github_status.endpoint",
        );
    }
}

#[test]
fn the_github_status_block_refuses_unknown_keys_and_non_mappings() {
    schema_error_at(
        load(&format!("{MINIMAL}github_status:\n  timeout: 5\n")),
        "github_status.timeout",
    );
    schema_error_at(
        load(&format!("{MINIMAL}github_status: 60\n")),
        "github_status",
    );
}

#[test]
fn without_the_github_block_the_plane_reaches_github() {
    let config = load(MINIMAL).expect("loads");
    assert_eq!(config.github, GithubSettings::default());
    assert_eq!(config.github.api, "https://api.github.com");
    assert_eq!(config.github.api, DEFAULT_GITHUB_API);
    assert_eq!(config.github.web, "https://github.com");
    assert_eq!(config.github.web, DEFAULT_GITHUB_WEB);
    assert_eq!(config.github.git.as_str(), "github.com");
    assert_eq!(config.github.git.as_str(), DEFAULT_GIT_HOST);
    let empty = load(&format!("{MINIMAL}github:\n")).expect("loads");
    assert_eq!(empty.github, GithubSettings::default());
}

#[test]
fn the_github_block_takes_an_api_a_web_base_and_a_git_host() {
    let config = load(&format!(
        "{MINIMAL}github:\n  api: http://127.0.0.1:9/api/\n  web: https://git.example.test/\n  git: localhost:8443\n"
    ))
    .expect("loads");
    assert_eq!(
        config.github,
        GithubSettings {
            api: "http://127.0.0.1:9/api".to_owned(),
            web: "https://git.example.test".to_owned(),
            git: GitHost::parse("localhost:8443").unwrap(),
        }
    );
    let config = load(&format!("{MINIMAL}github:\n  git: Git.Example.test\n")).expect("loads");
    assert_eq!(config.github.git.as_str(), "git.example.test");
    assert_eq!(config.github.api, DEFAULT_GITHUB_API);
}

#[test]
fn a_git_host_outside_the_grammar_is_refused_at_git() {
    for value in [
        "https://git.example.test",
        "git.example.test/x",
        "user@git.example.test",
        "git.example.test:0",
        "git.example.test:70000",
        "-git.example.test",
        "git example.test",
    ] {
        schema_error_at(
            load(&format!("{MINIMAL}github:\n  git: {value:?}\n")),
            "github.git",
        );
    }
    schema_error_at(
        load(&format!("{MINIMAL}github:\n  git: 8443\n")),
        "github.git",
    );
}

#[test]
fn the_github_block_refuses_other_keys_and_bad_urls() {
    for (block, path) in [
        ("  ca_file: root.pem\n", "github.ca_file"),
        ("  token: x\n", "github.token"),
        ("  api: api.github.com\n", "github.api"),
        ("  web: 'ftp://github.com'\n", "github.web"),
    ] {
        schema_error_at(load(&format!("{MINIMAL}github:\n{block}")), path);
    }
    schema_error_at(load(&format!("{MINIMAL}github: 1\n")), "github");
}

#[test]
fn queue_assignment_timeout_defaults_to_120() {
    let config = load(MINIMAL).expect("loads");
    assert_eq!(config.queue, QueueSettings::default());
    assert_eq!(config.queue.assignment_timeout, Duration::from_secs(120));
    assert_eq!(DEFAULT_ASSIGNMENT_TIMEOUT, Duration::from_secs(120));
    let empty = load(&format!("{MINIMAL}queue:\n")).expect("loads");
    assert_eq!(empty.queue, QueueSettings::default());
}

#[test]
fn the_queue_block_takes_an_assignment_timeout() {
    let config = load(&format!("{MINIMAL}queue:\n  assignment_timeout: 300\n")).expect("loads");
    assert_eq!(config.queue.assignment_timeout, Duration::from_secs(300));
    assert_eq!(MAX_ASSIGNMENT_TIMEOUT, Duration::from_secs(86_400));
    let day = load(&format!("{MINIMAL}queue:\n  assignment_timeout: 86400\n")).expect("loads");
    assert_eq!(day.queue.assignment_timeout, MAX_ASSIGNMENT_TIMEOUT);
}

#[test]
fn a_zero_too_large_or_unparsable_assignment_timeout_is_refused() {
    for timeout in ["0", "-5", "1.5", "120s", "\"120\"", "true", "86401"] {
        schema_error_at(
            load(&format!(
                "{MINIMAL}queue:\n  assignment_timeout: {timeout}\n"
            )),
            "queue.assignment_timeout",
        );
    }
}

#[test]
fn the_queue_block_refuses_unknown_keys_and_non_mappings() {
    schema_error_at(
        load(&format!("{MINIMAL}queue:\n  lease_seconds: 60\n")),
        "queue.lease_seconds",
    );
    schema_error_at(load(&format!("{MINIMAL}queue: 120\n")), "queue");
}

#[test]
fn unknown_keys_are_refused() {
    schema_error_at(load(&format!("{MINIMAL}extra: 1\n")), "extra");
    schema_error_at(
        load("listen: 127.0.0.1:1\ndatabase:\n  url: u\n  user: x\n"),
        "database.user",
    );
    schema_error_at(load(&entry("    mode: owned\n")), "projects[0].mode");
    let nested = [
        (
            entry("").replace(
                "        work_branch: main\n",
                "        work_branch: main\n        extra: 1\n",
            ),
            "projects[0].repositories[0].extra",
        ),
        (
            entry("").replace(
                "        mapping: default\n",
                "        mapping: default\n        extra: 1\n",
            ),
            "projects[0].trackers[0].extra",
        ),
        (
            entry("").replace(
                "        path: .mintswarm\n",
                "        path: .mintswarm\n        extra: 1\n",
            ),
            "projects[0].locations.definitions.extra",
        ),
        (
            entry("    memories:\n      extra: 1\n"),
            "projects[0].memories.extra",
        ),
        (
            entry("    owner:\n      kind: person\n      id: 1\n      extra: 1\n"),
            "projects[0].owner.extra",
        ),
        (
            entry(
                "    installations:\n      - installation_id: 1\n        account: o\n        role: keeper\n        extra: 1\n",
            ),
            "projects[0].installations[0].extra",
        ),
    ];
    for (text, path) in nested {
        schema_error_at(load(&text), path);
    }
}

#[test]
fn a_top_level_repo_or_work_branch_is_refused_as_an_unknown_key() {
    for (extra, path) in [
        ("    repo: o/n\n", "projects[0].repo"),
        ("    work_branch: main\n", "projects[0].work_branch"),
    ] {
        let error = schema_error_at(load(&entry(extra)), path);
        assert_eq!(error.message(), "unknown key", "{error}");
    }
}

#[test]
fn required_keys_are_checked() {
    schema_error_at(load("database:\n  url: u\n"), "listen");
    schema_error_at(load("listen: 127.0.0.1:1\n"), "database.url");
    schema_error_at(load("listen: 127.0.0.1:1\ndatabase: {}\n"), "database.url");
    schema_error_at(load("listen: 127.0.0.1\ndatabase:\n  url: u\n"), "listen");
    assert!(load(&entry("")).is_ok(), "the minimal entry loads");
    let without_id = entry("").replace("  - project_id: a\n", "  -\n");
    schema_error_at(load(&without_id), "projects[0].project_id");
    let cases = [
        (
            entry("").replace(
                "    repositories:\n      - repo_key: n\n        repo: o/n\n        work_branch: main\n",
                "",
            ),
            "projects[0].repositories",
        ),
        (
            entry_without("decision_tracker: n"),
            "projects[0].decision_tracker",
        ),
        (
            entry("").replace("      - repo_key: n\n        repo: o/n\n", "      - repo: o/n\n"),
            "projects[0].repositories[0].repo_key",
        ),
        (
            entry_without("work_branch: main"),
            "projects[0].repositories[0].work_branch",
        ),
        (
            entry("").replace(
                "      - tracker_key: n\n        repo: o/n\n",
                "      - repo: o/n\n",
            ),
            "projects[0].trackers[0].tracker_key",
        ),
        (
            entry_without("mapping: default"),
            "projects[0].trackers[0].mapping",
        ),
        (
            entry_without("ref: main"),
            "projects[0].locations.definitions.ref",
        ),
        (
            entry_without("path: .mintswarm"),
            "projects[0].locations.definitions.path",
        ),
    ];
    for (text, path) in cases {
        let error = schema_error_at(load(&text), path);
        assert_eq!(error.message(), "is missing", "{path}: {error}");
    }
    let without_settings = entry("").replace(
        "      settings:\n        repo: o/n\n        ref: mintswarm-settings\n        path: ''\n",
        "",
    );
    schema_error_at(load(&without_settings), "projects[0].locations.settings");
    let no_trackers = entry("").replace(
        "    trackers:\n      - tracker_key: n\n        repo: o/n\n        mapping: default\n",
        "    trackers: []\n",
    );
    schema_error_at(load(&no_trackers), "projects[0].trackers");
}

#[test]
fn project_values_are_checked() {
    let cases = [
        (entry("    weight: 0\n"), "projects[0].weight"),
        (entry("    weight: 2147483648\n"), "projects[0].weight"),
        (entry("    name: ''\n"), "projects[0].name"),
        (
            entry("    owner:\n      kind: team\n      id: 1\n"),
            "projects[0].owner.kind",
        ),
        (
            entry("    owner:\n      kind: person\n      id: 0\n"),
            "projects[0].owner.id",
        ),
        (
            entry(
                "    installations:\n      - installation_id: 0\n        account: o\n        role: keeper\n",
            ),
            "projects[0].installations[0].installation_id",
        ),
        (
            entry(
                "    installations:\n      - installation_id: 1\n        account: ''\n        role: keeper\n",
            ),
            "projects[0].installations[0].account",
        ),
        (
            entry("").replace(
                "        work_branch: main\n",
                "        work_branch: main\n        host: gitlab\n",
            ),
            "projects[0].repositories[0].host",
        ),
        (
            entry("").replace("      - repo_key: n\n", "      - repo_key: .n\n"),
            "projects[0].repositories[0].repo_key",
        ),
        (
            entry("").replace(
                "        mapping: default\n",
                "        mapping: default\n        role: writer\n",
            ),
            "projects[0].trackers[0].role",
        ),
        (
            entry("").replace("        ref: main\n", "        ref: bad..name\n"),
            "projects[0].locations.definitions.ref",
        ),
        (
            entry("").replace("        path: .mintswarm\n", "        path: ../up\n"),
            "projects[0].locations.definitions.path",
        ),
        (
            entry("    memories:\n      backend: s3\n"),
            "projects[0].memories.backend",
        ),
        (
            entry("").replace("    decision_tracker: n\n", "    decision_tracker: .n\n"),
            "projects[0].decision_tracker",
        ),
    ];
    for (text, path) in cases {
        schema_error_at(load(&text), path);
    }
    for repo in ["name", "o/n/x", "/n", "o/"] {
        let text = entry("").replace(
            "      - repo_key: n\n        repo: o/n\n",
            &format!("      - repo_key: n\n        repo: {repo}\n"),
        );
        schema_error_at(load(&text), "projects[0].repositories[0].repo");
    }
    let twice = format!(
        "{MINIMAL}projects:\n  - project_id: a\n{ENTRY_KEYS}  - project_id: a\n{ENTRY_KEYS}"
    );
    schema_error_at(load(&twice), "projects[1].project_id");
}

#[test]
fn a_record_error_is_reported_at_the_entry() {
    let unknown = entry("").replace("    decision_tracker: n\n", "    decision_tracker: other\n");
    let error = schema_error_at(load(&unknown), "projects[0]");
    assert_eq!(
        error.message(),
        ProjectRecordError::UnknownDecisionTracker(TrackerKey::new("other").expect("a key"))
            .to_string()
    );
    let uncovered = entry("").replace(
        "        work_branch: main\n",
        "        work_branch: main\n        installation_id: 5\n",
    );
    let error = schema_error_at(load(&uncovered), "projects[0]");
    assert_eq!(
        error.message(),
        ProjectRecordError::UnknownInstallation {
            host: Host::Github,
            id: InstallationId(5),
        }
        .to_string()
    );
}

#[test]
fn the_work_branch_is_checked_per_repository() {
    let path = "projects[0].repositories[0].work_branch";
    let with = |value: &str| {
        entry("").replace(
            "        work_branch: main\n",
            &format!("        work_branch: {value}\n"),
        )
    };
    let not_string = schema_error_at(load(&with("[main]")), path);
    assert_eq!(not_string.message(), "must be a string");
    let invalid = schema_error_at(load(&with("bad..name")), path);
    let expected = SetupError::InvalidWorkBranch("bad..name".to_owned()).to_string();
    assert_eq!(invalid.message(), expected);
    let loaded = load(&with("release/2.x")).expect("loads");
    let key = RepoKey::new("n").expect("a key");
    assert_eq!(
        loaded.projects[0].work_branch(&key),
        Some(&branch("release/2.x"))
    );
}

#[test]
fn the_required_ci_is_read_per_repository() {
    let with = |value: &str| {
        entry("").replace(
            "        work_branch: main\n",
            &format!("        work_branch: main\n        required_ci: {value}\n"),
        )
    };
    let required_ci = |text: &str| {
        load(text).expect("loads").projects[0].repositories()[0]
            .setup
            .required_ci
            .clone()
    };
    assert_eq!(
        required_ci(&with("[gates]")),
        Some(vec!["gates".to_owned()])
    );
    assert_eq!(required_ci(&with("[]")), Some(Vec::new()));
    assert_eq!(required_ci(&entry("")), None);
    let path = "projects[0].repositories[0].required_ci";
    schema_error_at(load(&with("gates")), path);
    schema_error_at(load(&with("[1]")), &format!("{path}[0]"));
    schema_error_at(load(&with("['']")), &format!("{path}[0]"));
    schema_error_at(load(&with("[ci, '']")), &format!("{path}[1]"));
}

#[test]
fn required_keys_given_only_by_overrides_are_enough() {
    let config = load_plane_config(
        "",
        env(&[
            (LISTEN_ENV, "[::1]:9000"),
            (DATABASE_URL_ENV, "postgres://env/mintswarm"),
            (SECRET_STORE_KEY_ENV, "key-from-the-env"),
        ]),
    )
    .expect("loads from the overrides alone");
    assert_eq!(config.listen, "[::1]:9000".parse::<SocketAddr>().unwrap());
    assert_eq!(config.database.url.expose(), "postgres://env/mintswarm");
}

#[test]
fn each_override_beats_the_file() {
    let config = load_plane_config(
        FULL,
        env(&[
            (LISTEN_ENV, "127.0.0.1:9999"),
            (DATABASE_URL_ENV, "postgres://env/db"),
            (DATABASE_PASSWORD_ENV, "from-the-env"),
        ]),
    )
    .expect("loads");
    assert_eq!(
        config.listen,
        "127.0.0.1:9999".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(config.database.url.expose(), "postgres://env/db");
    assert_eq!(
        config.database.password.as_ref().map(|p| p.expose()),
        Some("from-the-env")
    );
}

#[test]
fn each_file_form_is_read_with_one_trailing_newline_removed() {
    let dir = dir("file_forms");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).expect("the value file is written");
        path.display().to_string()
    };
    let listen = write("listen", "127.0.0.1:7000\n");
    let url = write("url", "postgres://file/db\n");
    let password = write("password", "from-a-file\n\n");
    let config = load_plane_config(
        FULL,
        env(&[
            ("MINTSWARM_LISTEN_FILE", &listen),
            ("MINTSWARM_DATABASE_URL_FILE", &url),
            ("MINTSWARM_DATABASE_PASSWORD_FILE", &password),
        ]),
    )
    .expect("loads");
    assert_eq!(
        config.listen,
        "127.0.0.1:7000".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(config.database.url.expose(), "postgres://file/db");
    assert_eq!(
        config.database.password.as_ref().map(|p| p.expose()),
        Some("from-a-file\n"),
        "only one trailing newline is removed"
    );
}

#[test]
fn unusable_overrides_are_refused_at_the_variable() {
    let dir = dir("unusable");
    let value_file = dir.join("value");
    std::fs::write(&value_file, "x").expect("written");
    let value_file = value_file.display().to_string();
    let empty_file = dir.join("empty");
    std::fs::write(&empty_file, "\n").expect("written");
    let empty_file = empty_file.display().to_string();
    let missing = dir.join("missing").display().to_string();

    let both = [
        (DATABASE_PASSWORD_ENV, "x"),
        ("MINTSWARM_DATABASE_PASSWORD_FILE", value_file.as_str()),
    ];
    schema_error_at(load_plane_config(FULL, env(&both)), DATABASE_PASSWORD_ENV);
    schema_error_at(
        load_plane_config(FULL, env(&[(DATABASE_URL_ENV, "")])),
        DATABASE_URL_ENV,
    );
    schema_error_at(
        load_plane_config(FULL, env(&[("MINTSWARM_DATABASE_URL_FILE", "")])),
        "MINTSWARM_DATABASE_URL_FILE",
    );
    schema_error_at(
        load_plane_config(FULL, env(&[("MINTSWARM_DATABASE_PASSWORD_FILE", &missing)])),
        "MINTSWARM_DATABASE_PASSWORD_FILE",
    );
    schema_error_at(
        load_plane_config(
            FULL,
            env(&[("MINTSWARM_DATABASE_PASSWORD_FILE", &empty_file)]),
        ),
        "MINTSWARM_DATABASE_PASSWORD_FILE",
    );
    schema_error_at(
        load_plane_config(FULL, env(&[(LISTEN_ENV, "localhost")])),
        LISTEN_ENV,
    );
    schema_error_at(
        load_plane_config(FULL, env(&[("MINTSWARM_LISTEN_FILE", &value_file)])),
        "MINTSWARM_LISTEN_FILE",
    );
}

/// Neither `Display` nor `Debug` of `result`, loaded or refused, holds the planted secret.
fn assert_hidden(result: &Result<PlaneConfig, Error>, case: &str) {
    let shown = match result {
        Ok(config) => format!("{config:?}"),
        Err(error) => format!("{error} {error:?}"),
    };
    assert!(!shown.contains(PLANTED), "{case}: {shown}");
}

#[test]
fn the_url_and_password_are_never_shown() {
    let in_url = format!(
        "listen: 127.0.0.1:1\ndatabase:\n  url: postgres://u:{PLANTED}@db/x\n{SECRET_STORE}"
    );
    let result = load(&in_url);
    assert!(result.is_ok());
    assert_hidden(&result, "in the URL");

    let in_password = format!(
        "listen: 127.0.0.1:1\ndatabase:\n  url: postgres://db/x\n  password: {PLANTED}\n{SECRET_STORE}"
    );
    let result = load(&in_password);
    assert!(result.is_ok());
    assert_hidden(&result, "in database.password");

    let mistyped =
        format!("listen: 127.0.0.1:1\ndatabase:\n  url: postgres://db/x\n  pasword: {PLANTED}\n");
    let result = load(&mistyped);
    assert!(result.is_err());
    assert_hidden(&result, "under a mistyped key");

    let top_level = format!("{MINIMAL}password: {PLANTED}\n");
    let result = load(&top_level);
    assert!(result.is_err());
    assert_hidden(&result, "under a top-level key");

    let unconvertible =
        "listen: 127.0.0.1:1\ndatabase:\n  url: postgres://db/x\n  password: 0b1101\n";
    let result = load(unconvertible);
    let error = result.as_ref().expect_err("yq cannot marshal 0b1101");
    assert_eq!(error.path(), "database.password");
    assert!(!format!("{error} {error:?}").contains("0b1101"), "{error}");

    let not_a_string = format!("listen: 127.0.0.1:1\ndatabase:\n  url: [{PLANTED}]\n");
    let result = load(&not_a_string);
    assert!(result.is_err());
    assert_hidden(&result, "as a sequence");

    let dir = dir("hidden");
    let file = dir.join("password");
    std::fs::write(&file, format!("{PLANTED}\n")).expect("written");
    let file = file.display().to_string();
    let result = load_plane_config(MINIMAL, env(&[("MINTSWARM_DATABASE_PASSWORD_FILE", &file)]));
    assert!(result.is_ok());
    assert_hidden(&result, "in a _FILE file");

    let both = [
        (DATABASE_PASSWORD_ENV, PLANTED),
        ("MINTSWARM_DATABASE_PASSWORD_FILE", file.as_str()),
    ];
    let result = load_plane_config(MINIMAL, env(&both));
    assert!(result.is_err());
    assert_hidden(&result, "with both forms set");
}

#[test]
fn an_installation_without_a_role_is_refused_at_its_path() {
    let error = schema_error_at(
        load(&entry(
            "    installations:\n      - installation_id: 1\n        account: o\n        role: bee\n      - installation_id: 2\n        account: o\n",
        )),
        "projects[0].installations[1].role",
    );
    assert_eq!(error.message(), "is missing");
}

#[test]
fn an_installation_takes_its_role() {
    let config = load(&entry(
        "    installations:\n      - installation_id: 1\n        account: o\n        role: keeper\n",
    ))
    .expect("loads");
    assert_eq!(config.projects[0].installations()[0].role, AppRole::Keeper);
    let error = schema_error_at(
        load(&entry(
            "    installations:\n      - installation_id: 1\n        account: o\n        role: admin\n",
        )),
        "projects[0].installations[0].role",
    );
    assert_eq!(error.message(), "must be bee, keeper or sign-in");
}

/// [`entry`] with a second tracker, a source on `o/up`, whose entry ends with `extra`.
fn with_source(extra: &str) -> String {
    entry("").replace(
        "        mapping: default\n",
        &format!(
            "        mapping: default\n      - tracker_key: up\n        repo: o/up\n        role: source\n        mapping: default\n{extra}"
        ),
    )
}

#[test]
fn a_source_tracker_takes_its_target() {
    let config = load(&with_source("        target: n\n")).expect("loads");
    let source = &config.projects[0].trackers()[1];
    assert_eq!(source.role, TrackerRole::Source);
    assert_eq!(source.target, Some(TrackerKey::new("n").expect("a key")));
    schema_error_at(
        load(&with_source("        target: .n\n")),
        "projects[0].trackers[1].target",
    );
    let error = schema_error_at(load(&with_source("")), "projects[0]");
    assert_eq!(
        error.message(),
        ProjectRecordError::SourceWithoutTarget(TrackerKey::new("up").expect("a key")).to_string()
    );
}

#[test]
fn a_mapping_that_is_not_a_mapping_name_is_refused() {
    let text = entry("").replace("        mapping: default\n", "        mapping: a/b\n");
    let error = schema_error_at(load(&text), "projects[0].trackers[0].mapping");
    assert!(
        error.message().starts_with("is not a mapping name"),
        "{error}"
    );
}

#[test]
fn development_runner_is_none_when_absent() {
    assert_eq!(load(MINIMAL).expect("loads").development_runner, None);
    assert_eq!(load(&entry("")).expect("loads").development_runner, None);
    let empty = load(&format!("{MINIMAL}development_runner:\n")).expect("loads");
    assert_eq!(empty.development_runner, None);
}

#[test]
fn development_runner_takes_a_listen_address_and_a_project() {
    let config = load(&format!(
        "{}development_runner:\n  listen: 127.0.0.1:7443\n  project_id: a\n",
        entry("")
    ))
    .expect("loads");
    assert_eq!(
        config.development_runner,
        Some(DevelopmentRunner {
            listen: "127.0.0.1:7443".parse::<SocketAddr>().expect("an address"),
            project_id: ProjectId("a".to_owned()),
        })
    );
}

#[test]
fn development_runner_refuses_an_unknown_key() {
    schema_error_at(
        load(&format!(
            "{}development_runner:\n  listen: 127.0.0.1:7443\n  project_id: a\n  token: x\n",
            entry("")
        )),
        "development_runner.token",
    );
    schema_error_at(
        load(&format!("{}development_runner: 7443\n", entry(""))),
        "development_runner",
    );
}

#[test]
fn development_runner_refuses_a_project_that_is_not_listed() {
    schema_error_at(
        load(&format!(
            "{}development_runner:\n  listen: 127.0.0.1:7443\n  project_id: b\n",
            entry("")
        )),
        "development_runner.project_id",
    );
    schema_error_at(
        load(&format!(
            "{MINIMAL}development_runner:\n  listen: 127.0.0.1:7443\n  project_id: a\n"
        )),
        "development_runner.project_id",
    );
}

#[test]
fn development_runner_requires_listen_and_project_id() {
    schema_error_at(
        load(&format!(
            "{}development_runner:\n  project_id: a\n",
            entry("")
        )),
        "development_runner.listen",
    );
    schema_error_at(
        load(&format!(
            "{}development_runner:\n  listen: 127.0.0.1:7443\n",
            entry("")
        )),
        "development_runner.project_id",
    );
    schema_error_at(
        load(&format!(
            "{}development_runner:\n  listen: loopback\n  project_id: a\n",
            entry("")
        )),
        "development_runner.listen",
    );
}

#[test]
fn without_the_approvals_block_every_comment_counts() {
    let config = load(MINIMAL).expect("loads");
    assert_eq!(config.approvals, ApprovalsSettings::default());
    assert_eq!(config.approvals.since, None);
    let empty = load(&format!("{MINIMAL}approvals:\n")).expect("loads");
    assert_eq!(empty.approvals.since, None);
}

#[test]
fn the_approvals_block_takes_a_since_time() {
    let config = load(&format!(
        "{MINIMAL}approvals:\n  since: \"2026-12-12T10:20:30Z\"\n"
    ))
    .expect("loads");
    assert_eq!(
        config.approvals.since.as_deref(),
        Some("2026-12-12T10:20:30Z")
    );
}

#[test]
fn an_approvals_since_that_is_not_a_utc_time_is_refused() {
    for since in [
        "\"2026-12-12\"",
        "\"2026-12-12T10:20:30+01:00\"",
        "\"2026-12-12T10:20:30.5Z\"",
        "\"2026-13-12T10:20:30Z\"",
        "\"\"",
        "12",
        "true",
    ] {
        schema_error_at(
            load(&format!("{MINIMAL}approvals:\n  since: {since}\n")),
            "approvals.since",
        );
    }
}

#[test]
fn the_approvals_block_refuses_unknown_keys_and_non_mappings() {
    schema_error_at(
        load(&format!(
            "{MINIMAL}approvals:\n  until: \"2026-12-12T10:20:30Z\"\n"
        )),
        "approvals.until",
    );
    schema_error_at(load(&format!("{MINIMAL}approvals: 1\n")), "approvals");
}

/// The priority settings of entry `a` in `text`.
fn priority_of(text: &str) -> PrioritySettings {
    let config = load(text).expect("loads");
    assert_eq!(config.priority.len(), config.projects.len());
    config.priority[&ProjectId("a".into())].clone()
}

/// A `priority_scores` mapping of the given lines, indented as an entry's key.
fn scores(lines: &str) -> String {
    entry(&format!("    priority_scores:\n{lines}"))
}

#[test]
fn absent_priority_keys_resolve_to_8_4_2_1_a_knee_of_16_and_30_minutes() {
    let settings = priority_of(&entry(""));
    assert_eq!(settings, PrioritySettings::default());
    assert_eq!(settings.scores, [1, 2, 4, 8]);
    assert_eq!(settings.knee, 16);
    assert_eq!(DEFAULT_PRIORITY_KNEE, 16);
    assert_eq!(settings.phase2_guard, Duration::from_secs(1800));
    assert_eq!(DEFAULT_PHASE2_GUARD, Duration::from_secs(1800));
    assert_eq!(settings.share_state(), ShareState::default());
    assert!(load(MINIMAL).expect("loads").priority.is_empty());
}

#[test]
fn priority_scores_are_taken_by_level() {
    let settings = priority_of(&scores(
        "      urgent: 16\n      high: 3\n      medium: 2\n      low: 1\n",
    ));
    assert_eq!(settings.scores, [1, 2, 3, 16]);
    assert_eq!(settings.knee, DEFAULT_PRIORITY_KNEE);
    assert_eq!(settings.phase2_guard, DEFAULT_PHASE2_GUARD);
    let state = settings.share_state();
    assert_eq!(state.score(Priority::High), 3);
    assert_eq!(state.score(Priority::Urgent), 16);
}

#[test]
fn priority_scores_out_of_range_or_with_a_missing_or_unknown_level_are_refused() {
    let at = |level: &str| format!("projects[0].priority_scores.{level}");
    let rest = "      high: 4\n      medium: 2\n      low: 1\n";
    for urgent in ["0", "17", "-1", "1.5", "\"8\""] {
        schema_error_at(
            load(&scores(&format!("      urgent: {urgent}\n{rest}"))),
            &at("urgent"),
        );
    }
    for low in ["1", "16"] {
        let settings = priority_of(&scores(&format!(
            "      urgent: 8\n      high: 4\n      medium: 2\n      low: {low}\n"
        )));
        assert_eq!(settings.scores[0].to_string(), low);
    }
    schema_error_at(
        load(&scores("      urgent: 8\n      high: 4\n      medium: 2\n")),
        &at("low"),
    );
    schema_error_at(
        load(&scores(&format!(
            "      urgent: 8\n{rest}      critical: 3\n"
        ))),
        &at("critical"),
    );
    schema_error_at(
        load(&entry("    priority_scores: 8\n")),
        "projects[0].priority_scores",
    );
}

#[test]
fn priority_knee_is_a_whole_number_from_1_to_1024() {
    for knee in ["0", "-1", "1025", "1.5", "\"16\"", "sixteen"] {
        schema_error_at(
            load(&entry(&format!("    priority_knee: {knee}\n"))),
            "projects[0].priority_knee",
        );
    }
    let low = priority_of(&entry("    priority_knee: 1\n"));
    assert_eq!(low.knee, 1);
    assert_eq!(low.scores, PrioritySettings::default().scores);
    assert_eq!(low.share_state().knee(), 1);
    let high = priority_of(&entry("    priority_knee: 1024\n"));
    assert_eq!(high.knee, MAX_PRIORITY_KNEE);
    assert_eq!(MAX_PRIORITY_KNEE, 1024);
}

#[test]
fn priority_shares_is_an_unknown_key() {
    let error = schema_error_at(
        load(&entry(
            "    priority_shares:\n      urgent: 8\n      high: 4\n      medium: 2\n      low: 1\n",
        )),
        "projects[0].priority_shares",
    );
    assert_eq!(error.message(), "unknown key", "{error}");
}

#[test]
fn a_phase2_guard_that_is_not_whole_seconds_is_refused() {
    for guard in ["\"30m\"", "30m", "0", "-5", "1.5", "86401"] {
        schema_error_at(
            load(&entry(&format!("    phase2_guard: {guard}\n"))),
            "projects[0].phase2_guard",
        );
    }
    let settings = priority_of(&entry("    phase2_guard: 600\n"));
    assert_eq!(settings.phase2_guard, Duration::from_secs(600));
    assert_eq!(settings.scores, PrioritySettings::default().scores);
    let day = priority_of(&entry("    phase2_guard: 86400\n"));
    assert_eq!(day.phase2_guard, MAX_PHASE2_GUARD);
}

/// `listen` and `database` alone, without `secret_store`.
const BARE: &str = "\
listen: 127.0.0.1:8080
database:
  url: postgres://db/mintswarm
";

/// [`MINIMAL`] with `apps` holding `entries`, each line indented under `apps:`.
fn with_apps(entries: &str) -> String {
    format!("{MINIMAL}apps:\n{entries}")
}

/// The keys of a complete entry for `role`, as `key: value` pairs.
fn app_keys(role: AppRole) -> Vec<(&'static str, &'static str)> {
    match role {
        AppRole::SignIn => vec![
            ("slug", "acme"),
            ("id", "103"),
            ("client_secret", "envoy-client"),
            ("webhook_secret", "hooks"),
        ],
        _ => vec![("slug", "acme-x"), ("id", "101"), ("private_key", "x-key")],
    }
}

/// One `apps` entry for `role` as a flow mapping of `keys`.
fn app_entry(role: AppRole, keys: &[(&str, &str)]) -> String {
    let pairs: Vec<String> = keys.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    format!("  {}: {{ {} }}\n", role.as_str(), pairs.join(", "))
}

fn sref(name: &str) -> Option<SecretRef> {
    Some(SecretRef(name.to_owned()))
}

#[test]
fn full_document_loads_the_apps_and_the_secret_store() {
    let config = load(FULL).expect("loads");
    let expected = BTreeMap::from([
        (
            AppRole::Bee,
            AppSettings {
                slug: "acme-bee".to_owned(),
                id: 101,
                private_key: sref("bee-key"),
                client_secret: None,
                client_id: None,
                webhook_secret: sref("hooks"),
            },
        ),
        (
            AppRole::Keeper,
            AppSettings {
                slug: "acme-keeper".to_owned(),
                id: 102,
                private_key: sref("keeper-key"),
                client_secret: None,
                client_id: None,
                webhook_secret: None,
            },
        ),
        (
            AppRole::SignIn,
            AppSettings {
                slug: "acme".to_owned(),
                id: 103,
                private_key: None,
                client_secret: sref("envoy-client"),
                client_id: Some("Iv23liAcme".to_owned()),
                webhook_secret: sref("hooks"),
            },
        ),
    ]);
    assert_eq!(config.apps, expected);
    assert_eq!(
        config.secret_store.key,
        KeySource::Entry(KeyEntry {
            store: KeyStore::File,
            service: "mintswarm-secret-store".to_owned(),
            account: "plane".to_owned(),
        })
    );
}

#[test]
fn apps_are_empty_when_absent_and_a_role_may_be_absent() {
    assert!(load(MINIMAL).expect("loads").apps.is_empty());
    assert!(
        load(&format!("{MINIMAL}apps:\n"))
            .expect("loads")
            .apps
            .is_empty()
    );
    let only_bee = with_apps(&app_entry(AppRole::Bee, &app_keys(AppRole::Bee)));
    let apps = load(&only_bee).expect("loads").apps;
    assert_eq!(apps.keys().copied().collect::<Vec<_>>(), [AppRole::Bee]);
}

#[test]
fn app_role_keys_come_from_the_suffix_constant() {
    for role in AppRole::ALL {
        let held = APP_ROLE_SUFFIXES
            .iter()
            .filter(|(known, _)| known == role)
            .count();
        assert_eq!(held, 1, "{role:?} is in the constant once");
    }
    assert_eq!(APP_ROLE_SUFFIXES.len(), AppRole::ALL.len());

    let entries: String = APP_ROLE_SUFFIXES
        .iter()
        .map(|(role, _)| app_entry(*role, &app_keys(*role)))
        .collect();
    let config = load(&with_apps(&entries)).expect("every role of the constant loads");
    let roles: Vec<AppRole> = APP_ROLE_SUFFIXES.iter().map(|(role, _)| *role).collect();
    assert_eq!(config.apps.keys().copied().collect::<Vec<_>>(), roles);

    for key in ["steward", "envoy", "runner"] {
        let text = with_apps(&format!("  {key}: {{ slug: s, id: 1, private_key: k }}\n"));
        let error = schema_error_at(load(&text), &format!("apps.{key}"));
        assert!(error.message().starts_with("unknown key"), "{error}");
    }

    assert_eq!(app_name("acme", AppRole::Bee), "acme-bee");
    assert_eq!(app_name("acme", AppRole::Keeper), "acme-keeper");
    assert_eq!(app_name("acme", AppRole::SignIn), "acme");
}

#[test]
fn app_entry_missing_key_is_refused_at_its_path() {
    for role in [AppRole::Bee, AppRole::Keeper] {
        for missing in ["slug", "id", "private_key"] {
            let keys: Vec<_> = app_keys(role)
                .into_iter()
                .filter(|(key, _)| *key != missing)
                .collect();
            let path = format!("apps.{}.{missing}", role.as_str());
            let error = schema_error_at(load(&with_apps(&app_entry(role, &keys))), &path);
            assert_eq!(error.message(), "is missing", "{error}");
        }
    }
    for missing in ["slug", "id"] {
        let keys: Vec<_> = app_keys(AppRole::SignIn)
            .into_iter()
            .filter(|(key, _)| *key != missing)
            .collect();
        let path = format!("apps.sign-in.{missing}");
        let error = schema_error_at(load(&with_apps(&app_entry(AppRole::SignIn, &keys))), &path);
        assert_eq!(error.message(), "is missing", "{error}");
    }
    let sign_in = load(&with_apps(&app_entry(
        AppRole::SignIn,
        &[("slug", "acme"), ("id", "103")],
    )))
    .expect("a sign-in entry without private_key loads");
    assert_eq!(sign_in.apps[&AppRole::SignIn].private_key, None);

    let mut keys = app_keys(AppRole::SignIn);
    keys.push(("private_key", "envoy-key"));
    let with_key = load(&with_apps(&app_entry(AppRole::SignIn, &keys)))
        .expect("a sign-in entry with private_key loads");
    assert_eq!(
        with_key.apps[&AppRole::SignIn].private_key,
        Some(SecretRef("envoy-key".to_owned()))
    );
    let mut keys = app_keys(AppRole::SignIn);
    keys.push(("private_key", "''"));
    schema_error_at(
        load(&with_apps(&app_entry(AppRole::SignIn, &keys))),
        "apps.sign-in.private_key",
    );
}

#[test]
fn app_entry_values_are_checked() {
    let cases = [
        (
            vec![("slug", "''"), ("id", "1"), ("private_key", "k")],
            "slug",
        ),
        (vec![("slug", "s"), ("id", "0"), ("private_key", "k")], "id"),
        (vec![("slug", "s"), ("id", "x"), ("private_key", "k")], "id"),
        (
            vec![("slug", "s"), ("id", "1"), ("private_key", "''")],
            "private_key",
        ),
        (
            vec![
                ("slug", "s"),
                ("id", "1"),
                ("private_key", "k"),
                ("webhook_secret", "[]"),
            ],
            "webhook_secret",
        ),
    ];
    for (keys, key) in cases {
        schema_error_at(
            load(&with_apps(&app_entry(AppRole::Bee, &keys))),
            &format!("apps.bee.{key}"),
        );
    }
    schema_error_at(load(&format!("{MINIMAL}apps: []\n")), "apps");
    schema_error_at(load(&with_apps("  bee: acme-bee\n")), "apps.bee");
}

#[test]
fn client_id_is_taken_only_on_the_sign_in_app() {
    let mut keys = app_keys(AppRole::SignIn);
    keys.push(("client_id", "Iv23liAcme"));
    let config = load(&with_apps(&app_entry(AppRole::SignIn, &keys))).expect("loads");
    assert_eq!(
        config.apps[&AppRole::SignIn].client_id.as_deref(),
        Some("Iv23liAcme")
    );
    let without = load(&with_apps(&app_entry(
        AppRole::SignIn,
        &app_keys(AppRole::SignIn),
    )))
    .expect("loads");
    assert_eq!(without.apps[&AppRole::SignIn].client_id, None);

    for role in [AppRole::Bee, AppRole::Keeper] {
        let mut keys = app_keys(role);
        keys.push(("client_id", "Iv23liAcme"));
        let path = format!("apps.{}.client_id", role.as_str());
        let error = schema_error_at(load(&with_apps(&app_entry(role, &keys))), &path);
        assert_eq!(error.message(), "unknown key", "{error}");
    }
    for value in ["''", "[]", "7"] {
        let mut keys = app_keys(AppRole::SignIn);
        keys.push(("client_id", value));
        schema_error_at(
            load(&with_apps(&app_entry(AppRole::SignIn, &keys))),
            "apps.sign-in.client_id",
        );
    }
}

#[test]
fn secret_store_key_is_required() {
    for text in [
        BARE.to_owned(),
        format!("{BARE}secret_store: {{}}\n"),
        format!("{BARE}secret_store:\n"),
    ] {
        let error = schema_error_at(load(&text), "secret_store.key");
        assert_eq!(error.message(), "is missing", "{error}");
    }
    let with_key = |key: &str| format!("{BARE}secret_store:\n  key: {key}\n");
    let cases = [
        (
            "{ store: vault, service: s, account: a }",
            "secret_store.key.store",
        ),
        ("{ service: s, account: a }", "secret_store.key.store"),
        (
            "{ store: file, service: '-s', account: a }",
            "secret_store.key.service",
        ),
        ("{ store: file, account: a }", "secret_store.key.service"),
        (
            "{ store: file, service: s, account: 'a b' }",
            "secret_store.key.account",
        ),
        ("{ store: file, service: s }", "secret_store.key.account"),
        ("plane-key", "secret_store.key"),
    ];
    for (key, path) in cases {
        schema_error_at(load(&with_key(key)), path);
    }
    for store in KeyStore::ALL {
        let text = with_key(&format!(
            "{{ store: {}, service: s, account: a }}",
            store.name()
        ));
        match load(&text)
            .expect("every store name loads")
            .secret_store
            .key
        {
            KeySource::Entry(entry) => assert_eq!(entry.store, *store),
            KeySource::Given(_) => panic!("no variable was set"),
        }
    }
    schema_error_at(load(&format!("{BARE}secret_store: []\n")), "secret_store");
}

#[test]
fn secret_store_key_override() {
    let given = |config: PlaneConfig| match config.secret_store.key {
        KeySource::Given(secret) => secret,
        KeySource::Entry(entry) => panic!("the file's entry won: {entry:?}"),
    };
    let config = load_plane_config(FULL, env(&[(SECRET_STORE_KEY_ENV, PLANTED)])).expect("loads");
    assert_eq!(given(config), Secret::new(PLANTED));
    let config = load_plane_config(BARE, env(&[(SECRET_STORE_KEY_ENV, PLANTED)])).expect("loads");
    assert_eq!(given(config), Secret::new(PLANTED));

    let dir = dir("secret_store_key");
    let file = dir.join("key");
    std::fs::write(&file, format!("{PLANTED}\n")).expect("written");
    let file = file.display().to_string();
    let file_env = format!("{SECRET_STORE_KEY_ENV}_FILE");
    let config = load_plane_config(FULL, env(&[(&file_env, &file)])).expect("loads");
    assert_eq!(given(config), Secret::new(PLANTED));
    let config = load_plane_config(BARE, env(&[(&file_env, &file)])).expect("loads");
    assert_eq!(given(config), Secret::new(PLANTED));
}

#[test]
fn secret_store_key_is_never_shown() {
    let dir = dir("secret_store_hidden");
    let file = dir.join("key");
    std::fs::write(&file, format!("{PLANTED}\n")).expect("written");
    let file = file.display().to_string();
    let empty = dir.join("empty");
    std::fs::write(&empty, "\n").expect("written");
    let empty = empty.display().to_string();
    let missing = dir.join("missing").display().to_string();
    let file_env = format!("{SECRET_STORE_KEY_ENV}_FILE");

    let result = load_plane_config(FULL, env(&[(SECRET_STORE_KEY_ENV, PLANTED)]));
    assert!(result.is_ok());
    assert_hidden(&result, "given by the variable");
    let result = load_plane_config(FULL, env(&[(&file_env, &file)]));
    assert!(result.is_ok());
    assert_hidden(&result, "given by the _FILE form");

    let both = [
        (SECRET_STORE_KEY_ENV, PLANTED),
        (file_env.as_str(), file.as_str()),
    ];
    let result = load_plane_config(FULL, env(&both));
    assert_hidden(&result, "with both forms set");
    schema_error_at(result, SECRET_STORE_KEY_ENV);

    schema_error_at(
        load_plane_config(FULL, env(&[(SECRET_STORE_KEY_ENV, "")])),
        SECRET_STORE_KEY_ENV,
    );
    for (value, case) in [
        (empty.as_str(), "an empty file"),
        (missing.as_str(), "an unreadable file"),
        ("", "an empty name"),
    ] {
        let result = load_plane_config(FULL, env(&[(&file_env, value)]));
        assert_hidden(&result, case);
        schema_error_at(result, &file_env);
    }

    let planted_service = format!(
        "{BARE}secret_store:\n  key: {{ store: file, service: '-{PLANTED}', account: a }}\n"
    );
    let result = load(&planted_service);
    assert_hidden(&result, "in an invalid service");
    schema_error_at(result, "secret_store.key.service");
}

#[test]
fn unknown_keys_under_apps_and_secret_store_are_refused() {
    let mut bee = app_keys(AppRole::Bee);
    bee.push(("extra", "1"));
    let mut sign_in = app_keys(AppRole::SignIn);
    sign_in.push(("extra", "1"));
    let mut keeper = app_keys(AppRole::Keeper);
    keeper.push(("client_secret", "c"));
    let cases = [
        (with_apps(&app_entry(AppRole::Bee, &bee)), "apps.bee.extra"),
        (
            with_apps(&app_entry(AppRole::SignIn, &sign_in)),
            "apps.sign-in.extra",
        ),
        (
            with_apps(&app_entry(AppRole::Keeper, &keeper)),
            "apps.keeper.client_secret",
        ),
        (
            MINIMAL.replace("secret_store:\n", "secret_store:\n  extra: 1\n"),
            "secret_store.extra",
        ),
        (
            format!(
                "{BARE}secret_store:\n  key: {{ store: file, service: s, account: a, extra: 1 }}\n"
            ),
            "secret_store.key.extra",
        ),
    ];
    for (text, path) in cases {
        let error = schema_error_at(load(&text), path);
        assert_eq!(error.message(), "unknown key", "{error}");
    }
    let error = schema_error_at(
        load_plane_config(
            &format!("{BARE}secret_store:\n  extra: 1\n"),
            env(&[(SECRET_STORE_KEY_ENV, PLANTED)]),
        ),
        "secret_store.extra",
    );
    assert_eq!(error.message(), "unknown key", "{error}");
}

/// [`MINIMAL`] with `source_repository` set to `block`, written after the key.
fn with_source_repository(block: &str) -> String {
    format!("{MINIMAL}source_repository:{block}\n")
}

/// The source repository's token as loaded, exposed.
fn source_token(config: &PlaneConfig) -> Option<&str> {
    config.source_repository.token.as_ref().map(Secret::expose)
}

#[test]
fn without_the_source_repository_the_plane_reads_mintswarm() {
    assert_eq!(DEFAULT_SOURCE_REPOSITORY, "mintswarm/mintswarm");
    for text in [MINIMAL.to_owned(), with_source_repository(" null")] {
        let config = load(&text).expect("loads");
        assert_eq!(config.source_repository.repo, DEFAULT_SOURCE_REPOSITORY);
        assert_eq!(config.source_repository.token, None);
    }
}

#[test]
fn a_source_repository_without_a_repo_keeps_the_default_with_its_token() {
    for block in [
        format!(" {{ token: {PLANTED} }}"),
        format!(" {{ repo: null, token: {PLANTED} }}"),
    ] {
        let config = load(&with_source_repository(&block)).expect("loads");
        assert_eq!(config.source_repository.repo, DEFAULT_SOURCE_REPOSITORY);
        assert_eq!(source_token(&config), Some(PLANTED), "{block}");
    }
}

#[test]
fn the_source_repository_takes_another_owner_and_name() {
    let config = load(&with_source_repository(" { repo: acme/fork }")).expect("loads");
    assert_eq!(config.source_repository.repo, "acme/fork");
    assert_eq!(config.source_repository.token, None);
}

#[test]
fn a_malformed_source_repository_is_refused_at_its_path() {
    for repo in ["mintswarm", "a/b/c", "/x", "'a b/c'", "''", "7"] {
        let text = with_source_repository(&format!(" {{ repo: {repo} }}"));
        schema_error_at(load(&text), "source_repository.repo");
    }
    schema_error_at(load(&with_source_repository(" 7")), "source_repository");
    schema_error_at(
        load(&with_source_repository(
            " { repo: acme/fork, branch: main }",
        )),
        "source_repository.branch",
    );
}

#[test]
fn the_source_token_comes_from_the_key_the_variable_or_its_file() {
    let dir = dir("source_token");
    let file = dir.join("token");
    std::fs::write(&file, "from-a-file\n").expect("written");
    let file = file.display().to_string();
    let file_env = format!("{SOURCE_TOKEN_ENV}_FILE");
    let keyed = with_source_repository(" { token: from-the-key }");

    let config = load(&keyed).expect("loads");
    assert_eq!(source_token(&config), Some("from-the-key"));
    let config =
        load_plane_config(MINIMAL, env(&[(SOURCE_TOKEN_ENV, "from-the-env")])).expect("loads");
    assert_eq!(source_token(&config), Some("from-the-env"));
    let config = load_plane_config(MINIMAL, env(&[(&file_env, &file)])).expect("loads");
    assert_eq!(source_token(&config), Some("from-a-file"));

    let config =
        load_plane_config(&keyed, env(&[(SOURCE_TOKEN_ENV, "from-the-env")])).expect("loads");
    assert_eq!(
        source_token(&config),
        Some("from-the-env"),
        "the variable wins"
    );
    let config = load_plane_config(&keyed, env(&[(&file_env, &file)])).expect("loads");
    assert_eq!(source_token(&config), Some("from-a-file"), "the file wins");
}

#[test]
fn an_unusable_source_token_override_is_refused_at_the_variable() {
    let dir = dir("source_token_unusable");
    let file = dir.join("token");
    std::fs::write(&file, "x").expect("written");
    let file = file.display().to_string();
    let empty = dir.join("empty");
    std::fs::write(&empty, "\n").expect("written");
    let empty = empty.display().to_string();
    let missing = dir.join("missing").display().to_string();
    let file_env = format!("{SOURCE_TOKEN_ENV}_FILE");

    let both = [(SOURCE_TOKEN_ENV, "x"), (file_env.as_str(), file.as_str())];
    schema_error_at(load_plane_config(MINIMAL, env(&both)), SOURCE_TOKEN_ENV);
    schema_error_at(
        load_plane_config(MINIMAL, env(&[(SOURCE_TOKEN_ENV, "")])),
        SOURCE_TOKEN_ENV,
    );
    for value in [empty.as_str(), missing.as_str()] {
        schema_error_at(
            load_plane_config(MINIMAL, env(&[(&file_env, value)])),
            &file_env,
        );
    }
}

#[test]
fn the_source_token_is_never_shown() {
    let dir = dir("source_token_hidden");
    let file = dir.join("token");
    std::fs::write(&file, format!("{PLANTED}\n")).expect("written");
    let file = file.display().to_string();
    let file_env = format!("{SOURCE_TOKEN_ENV}_FILE");

    let result = load(&with_source_repository(&format!(" {{ token: {PLANTED} }}")));
    assert!(result.is_ok());
    assert_hidden(&result, "given by the key");
    let result = load_plane_config(MINIMAL, env(&[(SOURCE_TOKEN_ENV, PLANTED)]));
    assert!(result.is_ok());
    assert_hidden(&result, "given by the variable");
    let result = load_plane_config(MINIMAL, env(&[(&file_env, &file)]));
    assert!(result.is_ok());
    assert_hidden(&result, "given by the _FILE form");

    let both = [
        (SOURCE_TOKEN_ENV, PLANTED),
        (file_env.as_str(), file.as_str()),
    ];
    let result = load_plane_config(MINIMAL, env(&both));
    assert_hidden(&result, "with both forms set");
    schema_error_at(result, SOURCE_TOKEN_ENV);

    for block in [
        format!(" {{ token: [{PLANTED}] }}"),
        format!(" {{ token: {{ {PLANTED}: 1 }} }}"),
        " { token: '' }".to_owned(),
    ] {
        let result = load(&with_source_repository(&block));
        assert_hidden(&result, &block);
        schema_error_at(result, "source_repository.token");
    }

    // An unquoted integer beyond i64, and a binary literal, are scalars YAML cannot convert:
    // each is refused with its message replaced.
    for unconvertible in ["18446744073709551615", "0b1101011101"] {
        let result = load(&with_source_repository(&format!(
            "\n  token: {unconvertible}"
        )));
        let error = result.as_ref().expect_err("YAML cannot convert the scalar");
        assert!(matches!(error, Error::Yaml { .. }), "{error:?}");
        assert_eq!(error.path(), "source_repository.token", "{error}");
        assert!(
            !format!("{error} {error:?}").contains(unconvertible),
            "{error}"
        );
    }

    // An unquoted 30-digit integer converts to a number, which is not a token, and is refused
    // without its digits.
    let digits = "123456789012345678901234567890";
    let result = load(&with_source_repository(&format!("\n  token: {digits}")));
    assert_hidden(&result, "a 30-digit integer");
    let error = schema_error_at(result, "source_repository.token");
    assert!(!format!("{error} {error:?}").contains(digits), "{error}");
}
