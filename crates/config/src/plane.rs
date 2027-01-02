//! The control plane's settings, `mintswarm.yaml`: the address `mintswarm-server serve` listens
//! on, the database it keeps its state in, the projects it serves, how it polls GitHub's
//! status page, the job queue's assignment timeout, the development runner setting, which
//! names the address and the project of the relaxed development `RunnerService`, each
//! project's priority scores, priority knee and phase-2 guard, and the GitHub host settings: the REST base, the sign-in pages and the git host, and the time
//! from which the plane judges approval commands. It also names the installation's GitHub Apps
//! by their role, as [`APP_ROLE_SUFFIXES`] lists them, each with its SecretStore references
//! (`apps`), and the settings the SecretStore is opened with, its key source among them
//! (`secret_store`). Both are checked at load; `serve` opens the SecretStore from `secret_store`
//! at start, and reads the sign-in App's `client_id` from `apps` for the github login
//! providers. The plane source repository (`source_repository`), the repository
//! mintswarm-server itself is built from, defaults to [`DEFAULT_SOURCE_REPOSITORY`] and may
//! carry a token of its own, read without `apps` or `secret_store`. The installation settings (`installation`: the public
//! origin, each App role's webhook URL and the config repository), the login providers
//! (`providers`) and the bootstrap operators (`bootstrap_operators`) are read by the
//! `installation` module; the start-up webhook warning reads them, the admin check of
//! `mintswarm-core` reads `bootstrap_operators`, and the session check and the token and github
//! login providers of `AuthService` read `providers`.
//!
//! A fixed set of environment variables overrides keys of the file, each also in a `_FILE` form
//! that names a file holding the value. The database URL and password, the SecretStore key a
//! variable gives, and the plane source repository's token are secrets: neither the loaded
//! settings nor any error shows them, a YAML conversion error under `database` or
//! `source_repository` included.
//!
//! The caller finds and reads the file; this module parses its text.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use mintswarm_domain::auth::SecretRef;
pub use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{GitHubUserId, InstallationId, ProjectId, ProviderId};
use mintswarm_domain::key_store::{KeyStore, valid_key_name};
use mintswarm_domain::priority::{
    DEFAULT_KNEE, MAX_SCORE, MIN_SCORE, Priority, ShareError, ShareState,
};
use mintswarm_domain::project::{
    AppRole, CodeRepository, Installation, Location, MemoryBackend, MemoryStore, Owner, OwnerKind,
    ProjectMode, ProjectParts, ProjectRecord, Tracker,
};
pub use mintswarm_domain::queue::DEFAULT_ASSIGNMENT_TIMEOUT;
use mintswarm_domain::scale::Scale;
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use serde_json::{Map, Value};

use crate::github::{GITHUB, GithubSettings, plane_github};
use crate::installation::{
    BootstrapOperator, InstallationSettings, ProviderSettings, Sections, installation_sections,
};
use crate::record::{
    DEFAULT_MEMORY_BRANCH, app_role, field, host, location, mapping, mapping_name, memories,
    only_keys, optional_installation, optional_target, owner_and_name, positive, repo_key,
    required_ci, sequence, string, tracker_key, tracker_role,
};
use crate::{Error, Path, parse_yaml};

/// The variable that overrides `listen`.
pub const LISTEN_ENV: &str = "MINTSWARM_LISTEN";
/// The variable that overrides `database.url`.
pub const DATABASE_URL_ENV: &str = "MINTSWARM_DATABASE_URL";
/// The variable that overrides `database.password`.
pub const DATABASE_PASSWORD_ENV: &str = "MINTSWARM_DATABASE_PASSWORD";
/// The variable that gives the SecretStore's key itself, overriding `secret_store.key`.
pub const SECRET_STORE_KEY_ENV: &str = "MINTSWARM_SECRET_STORE_KEY";
/// The variable that overrides `source_repository.token`.
pub const SOURCE_TOKEN_ENV: &str = "MINTSWARM_SOURCE_TOKEN";
/// `source_repository.repo` when absent: the upstream repository mintswarm is built from.
pub const DEFAULT_SOURCE_REPOSITORY: &str = "mintswarm/mintswarm";
/// The suffix of the form of an override variable that names a file holding the value.
pub const FILE_SUFFIX: &str = "_FILE";
/// `github_status.interval` when absent: one poll a minute.
pub const DEFAULT_GITHUB_STATUS_INTERVAL: Duration = Duration::from_secs(60);
/// The longest `github_status.interval`: one day.
pub const MAX_GITHUB_STATUS_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest `queue.assignment_timeout`: one day.
pub const MAX_ASSIGNMENT_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// A project entry's `phase2_guard` when absent: 30 minutes.
pub const DEFAULT_PHASE2_GUARD: Duration = Duration::from_secs(30 * 60);
/// The longest `phase2_guard`: one day.
pub const MAX_PHASE2_GUARD: Duration = Duration::from_secs(24 * 60 * 60);
/// A project entry's `priority_knee` when absent: 16, so every default score weighs as itself.
pub const DEFAULT_PRIORITY_KNEE: u32 = DEFAULT_KNEE;
/// The largest `priority_knee`.
pub const MAX_PRIORITY_KNEE: u32 = 1024;
/// `github_status.endpoint` when absent: GitHub's status page components.
pub const DEFAULT_GITHUB_STATUS_ENDPOINT: &str =
    "https://www.githubstatus.com/api/v2/components.json";

/// Each App role and the suffix its App's name takes after the installation's base name: the
/// one list the keys of `apps` and the App names are built from. The sign-in App, the one people
/// see, has no suffix and takes the base name itself.
pub const APP_ROLE_SUFFIXES: [(AppRole, &str); 3] = [
    (AppRole::Bee, "-bee"),
    (AppRole::Keeper, "-keeper"),
    (AppRole::SignIn, ""),
];

/// The name of the App that plays `role` in an installation whose Apps share the base name
/// `base`: `base` followed by the role's suffix in [`APP_ROLE_SUFFIXES`].
pub fn app_name(base: &str, role: AppRole) -> String {
    let suffix = APP_ROLE_SUFFIXES
        .iter()
        .find(|(known, _)| *known == role)
        .map_or("", |(_, suffix)| suffix);
    format!("{base}{suffix}")
}

/// A text that is never shown: its `Debug` gives `Secret(<redacted>)`, and it has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// A secret holding `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The text, for the one place that uses it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The validated `mintswarm.yaml`, with the overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaneConfig {
    /// `listen`: the address `serve` listens on.
    pub listen: SocketAddr,
    /// `database`: where the plane keeps its state.
    pub database: DatabaseSettings,
    /// `projects`: the projects the plane serves, each a checked record, in the file's order.
    pub projects: Vec<ProjectRecord>,
    /// Each project's `priority_scores`, `priority_knee` and `phase2_guard`, keyed by its
    /// `project_id`: one entry for every one of `projects`, with the defaults filled in. They are
    /// not part of the record.
    pub priority: BTreeMap<ProjectId, PrioritySettings>,
    /// `github_status`: how the plane polls GitHub's status page, the defaults when absent.
    pub github_status: GithubStatusSettings,
    /// `queue`: the job queue's settings, the defaults when absent.
    pub queue: QueueSettings,
    /// `development_runner`: where and for which project `serve` hosts the relaxed development
    /// `RunnerService`; `None` when absent, and the plane then serves no `RunnerService`.
    pub development_runner: Option<DevelopmentRunner>,
    /// `github`: the REST base, the sign-in pages and the git host the plane reaches GitHub
    /// at, each GitHub's own value when absent.
    pub github: GithubSettings,
    /// `approvals`: the plane's approval settings, the defaults when absent.
    pub approvals: ApprovalsSettings,
    /// `apps`: the installation's GitHub Apps by role, empty when absent; a role may be absent.
    /// `serve` reads the sign-in App's `client_id` for the github login providers, and, at
    /// start, the bee's and the keeper's `private_key` entries, which it mints their installation
    /// tokens from.
    pub apps: BTreeMap<AppRole, AppSettings>,
    /// `secret_store`: the settings the SecretStore is opened with, which `serve` opens it from at
    /// start. Checked at load.
    pub secret_store: SecretStoreSettings,
    /// `installation`: the public origin, each App role's webhook URL, the config repository, the
    /// ownership policy and the admin window length, with the defaults and derived values filled
    /// in.
    pub installation: InstallationSettings,
    /// `providers`: the login providers by id, empty when absent. Checked at load; `serve`
    /// serves them through `AuthService`, whose session check and login providers read them,
    /// the github ones with the sign-in App's `client_id`, and its listeners read each proxy
    /// entry's header only from its trusted proxy addresses.
    pub providers: BTreeMap<ProviderId, ProviderSettings>,
    /// `bootstrap_operators`: the people who may administer the plane before the config
    /// repository's owners do, in the file's order, empty when absent. Checked at load; the admin
    /// check of `mintswarm-core` reads them.
    pub bootstrap_operators: Vec<BootstrapOperator>,
    /// `act_as_user`: whether the plane acts on GitHub as a linked person, with their user token
    /// (design #634 §9 input 7). False when absent or null, and then every GitHub action a person
    /// is offered becomes Open on GitHub.
    pub act_as_user: bool,
    /// `source_repository`: the plane source repository and its optional token, the defaults
    /// when absent.
    pub source_repository: PlaneSourceRepository,
}

impl PlaneConfig {
    /// The config repository's settings location, where `installation.yaml` is read: the
    /// settings location of the first project, in the file's order, whose repositories include
    /// [`InstallationSettings::config_repository`], compared ignoring ASCII case. `None` when the
    /// plane has no config repository.
    pub fn config_settings_location(&self) -> Option<&Location> {
        let config = self.installation.config_repository.as_deref()?;
        self.projects
            .iter()
            .find(|project| {
                project
                    .repositories()
                    .iter()
                    .any(|repository| repository.repository.eq_ignore_ascii_case(config))
            })
            .map(ProjectRecord::settings)
    }
}

/// One entry of `apps`: an App's identifiers and the SecretStore references to its secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSettings {
    /// `slug`: the App's slug.
    pub slug: String,
    /// `id`: the App's numeric id.
    pub id: u64,
    /// `private_key`: the entry holding the App's private key; required for the bee and the
    /// keeper, and optional for the sign-in App. The sign-in App acts only through user tokens:
    /// its key is stored only for its own hook configuration (#663), and nothing in `serve` reads
    /// it, since `serve` reads App keys by role, the bee's and the keeper's.
    pub private_key: Option<SecretRef>,
    /// `client_secret`: the entry holding the sign-in App's client secret; only the sign-in App
    /// has one.
    pub client_secret: Option<SecretRef>,
    /// `client_id`: the sign-in App's OAuth client id, which its device flow starts with; only
    /// the sign-in App has one.
    pub client_id: Option<String>,
    /// `webhook_secret`: the entry holding the App's webhook secret, when it has one.
    pub webhook_secret: Option<SecretRef>,
}

/// `secret_store`: the settings the SecretStore is opened with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretStoreSettings {
    /// `secret_store.key`, or [`SECRET_STORE_KEY_ENV`]: where the key the store encrypts under
    /// comes from.
    pub key: KeySource,
}

/// Where the SecretStore's key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// `secret_store.key`: an entry in a key store, read when the store is opened.
    Entry(KeyEntry),
    /// The key itself, given by [`SECRET_STORE_KEY_ENV`] or its [`FILE_SUFFIX`] form, which wins
    /// over the file's entry. Its `Debug` output never shows it.
    Given(Secret),
}

/// An entry in a key store, found by its service and account names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEntry {
    /// `store`: the key store that holds the entry.
    pub store: KeyStore,
    /// `service`: the entry's service name.
    pub service: String,
    /// `account`: the entry's account name.
    pub account: String,
}

/// A project entry's priority settings: the scores and knee of its phase-2 stride schedule
/// and its guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrioritySettings {
    /// `priority_scores`: each level's priority score, in [`Priority::ALL`] order (low, medium,
    /// high, urgent), each from [`MIN_SCORE`] to [`MAX_SCORE`]; [`ShareState::default`]'s 8, 4,
    /// 2 and 1 from urgent down to low when absent.
    pub scores: [u32; 4],
    /// `priority_knee`: the score past which a level's stride weight grows logarithmically, a
    /// whole number from 1 to [`MAX_PRIORITY_KNEE`], [`DEFAULT_PRIORITY_KNEE`] when absent.
    pub knee: u32,
    /// `phase2_guard`: whole seconds from 1 to [`MAX_PHASE2_GUARD`], [`DEFAULT_PHASE2_GUARD`]
    /// when absent.
    pub phase2_guard: Duration,
}

impl PrioritySettings {
    /// The project's base stride schedule: its scores under its knee, every pass 0 and every
    /// level inactive.
    pub fn share_state(&self) -> ShareState {
        ShareState::new(self.scores)
            .and_then(|state| state.with_knee(self.knee))
            .expect("the scores and knee were validated when the settings were read")
    }
}

impl Default for PrioritySettings {
    fn default() -> Self {
        let base = ShareState::default();
        Self {
            scores: [
                Priority::Low,
                Priority::Medium,
                Priority::High,
                Priority::Urgent,
            ]
            .map(|level| base.score(level)),
            knee: DEFAULT_PRIORITY_KNEE,
            phase2_guard: DEFAULT_PHASE2_GUARD,
        }
    }
}

/// `approvals`: the plane's approval settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovalsSettings {
    /// `since`: the time the plane took approvals over, a UTC time `YYYY-MM-DDTHH:MM:SSZ`. The
    /// plane neither judges nor answers a comment created before it by anyone but its own
    /// logins. `None` when absent: every comment counts.
    pub since: Option<String>,
}

/// `development_runner`: the relaxed development `RunnerService`'s address and project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevelopmentRunner {
    /// `listen`: the address the service listens on.
    pub listen: SocketAddr,
    /// `project_id`: the project whose repositories and memory store the service answers with,
    /// one of `projects`.
    pub project_id: ProjectId,
}

/// `queue`: the job queue's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSettings {
    /// `assignment_timeout`: how long an assigned runner has to claim a job before the assigner
    /// pass may move it, whole seconds from 1 to [`MAX_ASSIGNMENT_TIMEOUT`],
    /// [`DEFAULT_ASSIGNMENT_TIMEOUT`] when absent.
    pub assignment_timeout: Duration,
}

impl Default for QueueSettings {
    fn default() -> Self {
        Self {
            assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        }
    }
}

/// `github_status`: the poll of GitHub's status page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubStatusSettings {
    /// `interval`: the time between two polls, whole seconds from 1 to
    /// [`MAX_GITHUB_STATUS_INTERVAL`], [`DEFAULT_GITHUB_STATUS_INTERVAL`] when absent.
    pub interval: Duration,
    /// `endpoint`: the components URL, an absolute `http` or `https` URL,
    /// [`DEFAULT_GITHUB_STATUS_ENDPOINT`] when absent.
    pub endpoint: String,
}

impl Default for GithubStatusSettings {
    fn default() -> Self {
        Self {
            interval: DEFAULT_GITHUB_STATUS_INTERVAL,
            endpoint: DEFAULT_GITHUB_STATUS_ENDPOINT.to_owned(),
        }
    }
}

/// `database`: the Postgres connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseSettings {
    /// `database.url`: a Postgres connection string, URL or key-value form.
    pub url: Secret,
    /// `database.password`: replaces the URL's password when given.
    pub password: Option<Secret>,
}

/// `source_repository`: the plane source repository, the repository mintswarm-server itself is
/// built from, read through the hosting integration at `github.api` for merge commits and
/// commit ancestry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaneSourceRepository {
    /// `repo`: the repository, `owner/name`, [`DEFAULT_SOURCE_REPOSITORY`] when absent.
    pub repo: String,
    /// `token`, or [`SOURCE_TOKEN_ENV`]: the token its reads are sent with; `None` when neither
    /// gives one, and its reads are then sent without a credential. Its `Debug` output never
    /// shows it.
    pub token: Option<Secret>,
}

/// An override's value and the variable it came from.
struct Override {
    value: String,
    source: String,
}

/// Parse and validate `mintswarm.yaml`, applying the environment overrides that `lookup` gives.
///
/// The keys are `listen` (an address and port, such as `127.0.0.1:8080`, required),
/// `database`, a mapping of `url` (a non-empty Postgres connection string, required) and
/// `password` (a non-empty string, optional), `projects`, a sequence of project entries, each
/// parsed into a checked [`ProjectRecord`] with a `project_id` unique in the
/// file, `github_status`, a mapping of `interval` (whole seconds from 1 to
/// [`MAX_GITHUB_STATUS_INTERVAL`], default [`DEFAULT_GITHUB_STATUS_INTERVAL`]) and `endpoint` (an
/// absolute `http` or `https` URL, default [`DEFAULT_GITHUB_STATUS_ENDPOINT`]), and `queue`, a
/// mapping of `assignment_timeout` (whole seconds from 1 to [`MAX_ASSIGNMENT_TIMEOUT`], default
/// [`DEFAULT_ASSIGNMENT_TIMEOUT`]), and `development_runner`, a mapping of `listen` (an address
/// and port, required) and `project_id` (the `project_id` of one of `projects`, required), absent
/// by default, and `github`, a mapping of `api` and `web` (absolute `http` or `https` URLs,
/// any trailing `/` trimmed, default [`DEFAULT_GITHUB_API`] and [`DEFAULT_GITHUB_WEB`]) and
/// `git` (`hostname[:port]` as [`GitHost::parse`] reads it, default [`DEFAULT_GIT_HOST`]), and
/// `approvals`, a mapping of `since` (a UTC time `YYYY-MM-DDTHH:MM:SSZ`, absent by default),
/// `apps`, a mapping keyed by the roles of [`APP_ROLE_SUFFIXES`], each role optional, and
/// `secret_store`, a mapping of `key`, `installation`, a mapping of `public_origin`,
/// `webhook_url`, `config_repository`, `ownership` and `admin_window`, `providers`, a mapping of login providers by id, and
/// `bootstrap_operators`, a sequence of strings, and `source_repository`, a mapping of `repo`
/// (`owner/name`, default [`DEFAULT_SOURCE_REPOSITORY`], also when the mapping leaves it out or
/// it is null) and `token` (a non-empty string, optional). Any other key is rejected. An empty text holds
/// no keys.
///
/// An `apps` entry is a mapping of `slug` (a non-empty string) and `id` (a positive integer),
/// both required, and SecretStore references, each a non-empty string: `private_key`, required
/// for `bee` and `keeper` and optional for `sign-in`, `client_secret`, allowed only for
/// `sign-in`, and `webhook_secret`, optional for every role. A `sign-in` entry may also hold
/// `client_id`, the App's OAuth client id, a non-empty string. The sign-in App acts only through
/// user tokens: its `private_key` is stored only for its own hook configuration (#663), and
/// nothing in `serve` reads it, since `serve` reads App keys by role, the bee's and the keeper's.
/// `secret_store.key` is a key-store
/// entry, a mapping of `store` (one of the [`KeyStore`] names), `service` and `account` (names
/// key stores accept), all required; it is required itself unless [`SECRET_STORE_KEY_ENV`] gives
/// the key, which then wins over it. The file's `secret_store`, its `key` entry included, is
/// checked in full even when the variable is set.
///
/// `installation.public_origin` is an `http` or `https` origin, a lone trailing `/` trimmed, with
/// no user info, path, query or fragment; it defaults to `http://<listen>` when `listen`, after
/// [`LISTEN_ENV`], is a loopback address, and is required otherwise. `installation.webhook_url` is
/// a mapping keyed by the segments of [`WEBHOOK_ROLES`], each role optional, each an `http` or
/// `https` URL with no user info whose host is not a loopback address, kept exactly as given; a
/// role without one gets `public_origin` followed by [`webhook_path`] when the origin is not a
/// loopback address, and no URL otherwise. `installation.config_repository` is the `owner/name`
/// of a repository some project serves, compared ignoring ASCII case and kept as written; it
/// defaults to the one served repository, and is required when there are several.
///
/// `installation.ownership` is a mapping of `changes`, `github` (the default) or `reviewed`,
/// `bypass_by_owner`, a boolean allowed only under `changes: reviewed` and false there when
/// absent, and `stated`, a mapping of `default_branch` and `settings_branch`, each a mapping of
/// the required booleans `code_owner_review` and `dismiss_stale_approvals`. Absent or null, it
/// records no policy. `installation.admin_window` is whole seconds above 0,
/// [`DEFAULT_ADMIN_WINDOW`] (2 hours) when absent. Both are checked at load; the
/// `AuthService` and the availability loader read `installation.admin_window`, and the
/// accepted-state recompute reads `installation.ownership`'s policy.
///
/// A `providers` entry is a mapping of `kind`, `github`, `oidc`, `token` or `proxy`, and
/// `session_limits`, a mapping of `idle` and `absolute`, each whole seconds above 0, the
/// [`SessionLimits`] default for each one absent. A `github` entry also requires `admission`, a
/// mapping of `organisations` and `logins` (non-empty lists of non-empty strings) and `role`
/// (`write`, `maintain` or `admin`), at least one of the three. An `oidc` entry requires
/// `issuer` (an `https` URL, or `http` on a loopback host, with no user info, query or
/// fragment, kept as written), `client_id` (a non-empty string) and `admission.claims` (a
/// non-empty mapping of claim names to non-empty lists of non-empty strings), and takes
/// `client_secret` (a reference into the store of secrets) and `scopes` (a non-empty list of
/// non-empty strings, asked for beside `openid`). A `proxy` entry requires `header` (a gRPC text
/// metadata key of digits, letters, `_`, `-` and `.`, lowercased, not ending in `-bin`, not a
/// header the plane reads itself or a forwarding header, not starting with `grpc-` or
/// `x-mintswarm-proxy-`, and read by no other proxy entry) and `trusted_proxies` (a non-empty
/// list of IP addresses or CIDR ranges): a proxy entry without trusted proxy addresses is
/// refused, so `serve`, which loads this document before it binds anything, does not start. A
/// `bootstrap_operators` entry is `github:<user id>`, a
/// positive decimal, `token:<name>`, a non-empty name, or `oidc:<issuer>#<subject>`, an `http` or
/// `https` issuer and a non-empty subject split at the first `#`.
///
/// [`WEBHOOK_ROLES`]: crate::WEBHOOK_ROLES
/// [`webhook_path`]: crate::webhook_path
/// [`SessionLimits`]: mintswarm_domain::auth::SessionLimits
/// [`DEFAULT_ADMIN_WINDOW`]: mintswarm_domain::auth::DEFAULT_ADMIN_WINDOW
/// [`DEFAULT_GITHUB_API`]: crate::DEFAULT_GITHUB_API
/// [`DEFAULT_GITHUB_WEB`]: crate::DEFAULT_GITHUB_WEB
/// [`DEFAULT_GIT_HOST`]: crate::DEFAULT_GIT_HOST
/// [`GitHost::parse`]: mintswarm_domain::hosting::GitHost::parse
///
/// A project entry is a mapping of `project_id` (required), `name`, `owner`, `weight`,
/// `installations`, `repositories` (each with its `work_branch`), `trackers`, `locations`
/// (`definitions` and `settings`), `memories`, `decision_tracker`, `priority_scores` (a mapping
/// of `urgent`, `high`, `medium` and `low`, each from [`MIN_SCORE`] to [`MAX_SCORE`], 8, 4, 2
/// and 1 by default), `priority_knee` (a whole number from 1 to [`MAX_PRIORITY_KNEE`], default
/// [`DEFAULT_PRIORITY_KNEE`]) and `phase2_guard` (whole seconds from 1 to [`MAX_PHASE2_GUARD`],
/// default [`DEFAULT_PHASE2_GUARD`]); it has no top-level `repo` or `work_branch`, and its `mode`
/// is not a key. A record that breaks one of [`ProjectRecord::new`]'s invariants is refused at
/// the entry's path. The three priority keys go into [`PlaneConfig::priority`], not the record.
///
/// [`LISTEN_ENV`], [`DATABASE_URL_ENV`], [`DATABASE_PASSWORD_ENV`], [`SECRET_STORE_KEY_ENV`]
/// and [`SOURCE_TOKEN_ENV`] override `listen`, `database.url`, `database.password`,
/// `secret_store.key` and `source_repository.token`. Each may instead be given with [`FILE_SUFFIX`], as
/// the path of a file that holds the value, with one trailing newline removed. Required keys
/// are checked after the overrides, so a value given only by an override is enough.
///
/// An override that cannot be used is [`Error::Schema`] with the variable's name as its path:
/// both forms of one variable set, an empty or non-UTF-8 value, a file that cannot be read or is
/// empty, and a [`LISTEN_ENV`] value that is not an address. No error quotes a value, only key
/// and variable names, so neither the database URL, the password, the SecretStore key nor the
/// source repository's token can appear in one; a YAML conversion error under `database` or
/// `source_repository` has its message replaced for the same reason. The
/// exceptions are under `projects`: an invalid `work_branch`, refused with [`SetupError`]'s own
/// text, and a record refused with [`ProjectRecordError`]'s, which quote branch names, keys and
/// repositories, none of them secret.
///
/// [`SetupError`]: mintswarm_domain::setup::SetupError
/// [`ProjectRecordError`]: mintswarm_domain::project::ProjectRecordError
pub fn load_plane_config(
    text: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<PlaneConfig, Error> {
    let value = if text.trim().is_empty() {
        Value::Null
    } else {
        parse_yaml(text).map_err(redact_secrets)?
    };
    let root = Path::root();
    let empty = Map::new();
    let map = match &value {
        Value::Object(map) => map,
        // An empty file, or one whose document is null, holds no keys.
        Value::Null => &empty,
        _ => return Err(Error::schema(&root, "mintswarm.yaml must be a mapping")),
    };
    if let Some(key) = map.keys().find(|key| {
        ![
            "listen",
            "database",
            "projects",
            "github_status",
            "queue",
            "development_runner",
            GITHUB,
            "approvals",
            "apps",
            "secret_store",
            "installation",
            "providers",
            "bootstrap_operators",
            "act_as_user",
            "source_repository",
        ]
        .contains(&key.as_str())
    }) {
        return Err(Error::schema(&root.key(key), "unknown key"));
    }
    let database_path = root.key("database");
    let database = match map.get("database") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(database)) => database,
        Some(_) => return Err(Error::schema(&database_path, "must be a mapping")),
    };
    if let Some(key) = database
        .keys()
        .find(|key| !["url", "password"].contains(&key.as_str()))
    {
        return Err(Error::schema(&database_path.key(key), "unknown key"));
    }

    let listen_override = read_override(LISTEN_ENV, &lookup)?;
    let url_override = read_override(DATABASE_URL_ENV, &lookup)?;
    let password_override = read_override(DATABASE_PASSWORD_ENV, &lookup)?;

    let listen = match listen_override {
        Some(given) => given.value.parse().map_err(|_| Error::Schema {
            path: given.source,
            message: "must be an address and port, such as 127.0.0.1:8080".to_owned(),
        })?,
        None => listen(map.get("listen"), &root.key("listen"))?,
    };
    let url = match url_override {
        Some(given) => Secret(given.value),
        None => match database.get("url") {
            Some(Value::String(url)) if !url.is_empty() => Secret(url.clone()),
            Some(_) => {
                return Err(Error::schema(
                    &database_path.key("url"),
                    "must be a non-empty string",
                ));
            }
            None => return Err(Error::schema(&database_path.key("url"), "is missing")),
        },
    };
    let password = match password_override {
        Some(given) => Some(Secret(given.value)),
        None => match database.get("password") {
            None => None,
            Some(Value::String(password)) if !password.is_empty() => Some(Secret(password.clone())),
            Some(_) => {
                return Err(Error::schema(
                    &database_path.key("password"),
                    "must be a non-empty string",
                ));
            }
        },
    };
    let (projects, priority) = match map.get("projects") {
        None | Some(Value::Null) => (Vec::new(), BTreeMap::new()),
        Some(value) => projects(value, &root.key("projects"))?,
    };
    let github_status = match map.get("github_status") {
        None | Some(Value::Null) => GithubStatusSettings::default(),
        Some(value) => github_status(value, &root.key("github_status"))?,
    };
    let queue = match map.get("queue") {
        None | Some(Value::Null) => QueueSettings::default(),
        Some(value) => queue(value, &root.key("queue"))?,
    };
    let development_runner = match map.get("development_runner") {
        None | Some(Value::Null) => None,
        Some(value) => Some(development_runner(
            value,
            &root.key("development_runner"),
            &projects,
        )?),
    };
    let github = match map.get(GITHUB) {
        None => GithubSettings::default(),
        Some(value) => plane_github(value, &root.key(GITHUB))?,
    };
    let approvals = match map.get("approvals") {
        None | Some(Value::Null) => ApprovalsSettings::default(),
        Some(value) => approvals(value, &root.key("approvals"))?,
    };
    let apps = match map.get("apps") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => apps(value, &root.key("apps"))?,
    };
    let act_as_user = match map.get("act_as_user") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(act)) => *act,
        Some(_) => {
            return Err(Error::schema(
                &root.key("act_as_user"),
                "must be true or false",
            ));
        }
    };
    let secret_store = secret_store(map.get("secret_store"), &root.key("secret_store"), &lookup)?;
    let source_repository = source_repository(
        map.get("source_repository"),
        &root.key("source_repository"),
        &lookup,
    )?;
    let Sections {
        installation,
        providers,
        bootstrap_operators,
    } = installation_sections(map, listen, &projects)?;
    Ok(PlaneConfig {
        listen,
        database: DatabaseSettings { url, password },
        projects,
        priority,
        github_status,
        queue,
        development_runner,
        github,
        approvals,
        apps,
        secret_store,
        installation,
        providers,
        bootstrap_operators,
        act_as_user,
        source_repository,
    })
}

/// The `apps` mapping at `path`, keyed by the roles of [`APP_ROLE_SUFFIXES`].
fn apps(value: &Value, path: &Path) -> Result<BTreeMap<AppRole, AppSettings>, Error> {
    let map = mapping(value, path)?;
    let mut apps = BTreeMap::new();
    for (key, entry) in map {
        let Some(role) = APP_ROLE_SUFFIXES
            .iter()
            .map(|(role, _)| *role)
            .find(|role| role.as_str() == key)
        else {
            let roles: Vec<&str> = APP_ROLE_SUFFIXES
                .iter()
                .map(|(role, _)| role.as_str())
                .collect();
            return Err(Error::schema(
                &path.key(key),
                format!("unknown key; the App roles are {}", roles.join(", ")),
            ));
        };
        apps.insert(role, app(entry, &path.key(key), role)?);
    }
    Ok(apps)
}

/// One `apps` entry at `path`, for the App that plays `role`.
fn app(value: &Value, path: &Path, role: AppRole) -> Result<AppSettings, Error> {
    let map = mapping(value, path)?;
    let signs_in = role == AppRole::SignIn;
    let keys: &[&str] = if signs_in {
        &[
            "slug",
            "id",
            "private_key",
            "client_id",
            "client_secret",
            "webhook_secret",
        ]
    } else {
        &["slug", "id", "private_key", "webhook_secret"]
    };
    only_keys(map, path, keys)?;
    let slug_path = path.key("slug");
    let slug = match field(map, path, "slug")? {
        Value::String(slug) if !slug.is_empty() => slug.clone(),
        _ => return Err(Error::schema(&slug_path, "must be a non-empty string")),
    };
    let id = positive(field(map, path, "id")?, &path.key("id"))?
        .try_into()
        .expect("a positive i64 fits in u64");
    let private_key = if signs_in {
        map.get("private_key")
            .map(|value| secret_ref(value, &path.key("private_key")))
            .transpose()?
    } else {
        Some(secret_ref(
            field(map, path, "private_key")?,
            &path.key("private_key"),
        )?)
    };
    let client_id = match map.get("client_id") {
        None => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(_) => {
            return Err(Error::schema(
                &path.key("client_id"),
                "must be a non-empty string",
            ));
        }
    };
    let optional = |key: &str| {
        map.get(key)
            .map(|value| secret_ref(value, &path.key(key)))
            .transpose()
    };
    Ok(AppSettings {
        slug,
        id,
        private_key,
        client_secret: optional("client_secret")?,
        client_id,
        webhook_secret: optional("webhook_secret")?,
    })
}

/// A SecretStore reference at `path`: a non-empty string.
fn secret_ref(value: &Value, path: &Path) -> Result<SecretRef, Error> {
    match value {
        Value::String(name) if !name.is_empty() => Ok(SecretRef(name.clone())),
        _ => Err(Error::schema(path, "must be a non-empty string")),
    }
}

/// `secret_store` at `path`, `value` when the file has it, with [`SECRET_STORE_KEY_ENV`] from
/// `lookup` winning over its `key`.
fn secret_store(
    value: Option<&Value>,
    path: &Path,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<SecretStoreSettings, Error> {
    let empty = Map::new();
    let map = match value {
        None | Some(Value::Null) => &empty,
        Some(value) => mapping(value, path)?,
    };
    only_keys(map, path, &["key"])?;
    let key_path = path.key("key");
    let entry = match map.get("key") {
        None | Some(Value::Null) => None,
        Some(value) => Some(key_entry(value, &key_path)?),
    };
    let key = match (read_override(SECRET_STORE_KEY_ENV, lookup)?, entry) {
        (Some(given), _) => KeySource::Given(Secret(given.value)),
        (None, Some(entry)) => KeySource::Entry(entry),
        (None, None) => return Err(Error::schema(&key_path, "is missing")),
    };
    Ok(SecretStoreSettings { key })
}

/// `source_repository` at `path`: the repository, [`DEFAULT_SOURCE_REPOSITORY`] when absent or
/// null, and the token, [`SOURCE_TOKEN_ENV`] winning over `token`. No error quotes the token.
fn source_repository(
    value: Option<&Value>,
    path: &Path,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<PlaneSourceRepository, Error> {
    let empty = Map::new();
    let map = match value {
        None | Some(Value::Null) => &empty,
        Some(value) => mapping(value, path)?,
    };
    only_keys(map, path, &["repo", "token"])?;
    let repo = match map.get("repo") {
        None | Some(Value::Null) => DEFAULT_SOURCE_REPOSITORY.to_owned(),
        Some(value) => owner_and_name(value, &path.key("repo"))?,
    };
    let token = match map.get("token") {
        None | Some(Value::Null) => None,
        Some(Value::String(token)) if !token.is_empty() => Some(Secret(token.clone())),
        Some(_) => {
            return Err(Error::schema(
                &path.key("token"),
                "must be a non-empty string",
            ));
        }
    };
    let token = match read_override(SOURCE_TOKEN_ENV, lookup)? {
        Some(given) => Some(Secret(given.value)),
        None => token,
    };
    Ok(PlaneSourceRepository { repo, token })
}

/// `secret_store.key` at `path`: a key-store entry.
fn key_entry(value: &Value, path: &Path) -> Result<KeyEntry, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["store", "service", "account"])?;
    let store_path = path.key("store");
    let given = field(map, path, "store")?.as_str();
    let store = KeyStore::ALL
        .iter()
        .copied()
        .find(|store| Some(store.name()) == given)
        .ok_or_else(|| {
            let names: Vec<&str> = KeyStore::ALL.iter().map(|store| store.name()).collect();
            Error::schema(&store_path, format!("must be one of {}", names.join(", ")))
        })?;
    let name = |key: &str| -> Result<String, Error> {
        match field(map, path, key)? {
            Value::String(name) if valid_key_name(name) => Ok(name.clone()),
            _ => Err(Error::schema(
                &path.key(key),
                "must be a name key stores accept: [A-Za-z0-9][A-Za-z0-9._-]*",
            )),
        }
    };
    Ok(KeyEntry {
        store,
        service: name("service")?,
        account: name("account")?,
    })
}

/// The `approvals` mapping at `path`.
fn approvals(value: &Value, path: &Path) -> Result<ApprovalsSettings, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["since"])?;
    let since = match map.get("since") {
        None | Some(Value::Null) => None,
        Some(Value::String(since)) if parse_utc_seconds(since).is_some() => Some(since.clone()),
        Some(_) => {
            return Err(Error::schema(
                &path.key("since"),
                "must be a UTC time YYYY-MM-DDTHH:MM:SSZ",
            ));
        }
    };
    Ok(ApprovalsSettings { since })
}

/// The `development_runner` mapping at `path`, whose `project_id` must name one of `projects`.
fn development_runner(
    value: &Value,
    path: &Path,
    projects: &[ProjectRecord],
) -> Result<DevelopmentRunner, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["listen", "project_id"])?;
    let listen = listen(map.get("listen"), &path.key("listen"))?;
    let id_path = path.key("project_id");
    let project_id = match field(map, path, "project_id")? {
        Value::String(id) if !id.is_empty() => ProjectId(id.clone()),
        _ => return Err(Error::schema(&id_path, "must be a non-empty string")),
    };
    if !projects.iter().any(|record| record.id() == &project_id) {
        return Err(Error::schema(&id_path, "names none of projects"));
    }
    Ok(DevelopmentRunner { listen, project_id })
}

/// The `queue` mapping at `path`.
fn queue(value: &Value, path: &Path) -> Result<QueueSettings, Error> {
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping"))?;
    if let Some(key) = map.keys().find(|key| key.as_str() != "assignment_timeout") {
        return Err(Error::schema(&path.key(key), "unknown key"));
    }
    let mut settings = QueueSettings::default();
    if let Some(value) = map.get("assignment_timeout") {
        settings.assignment_timeout = value
            .as_u64()
            .filter(|&seconds| (1..=MAX_ASSIGNMENT_TIMEOUT.as_secs()).contains(&seconds))
            .map(Duration::from_secs)
            .ok_or_else(|| {
                Error::schema(
                    &path.key("assignment_timeout"),
                    format!(
                        "must be whole seconds from 1 to {}",
                        MAX_ASSIGNMENT_TIMEOUT.as_secs()
                    ),
                )
            })?;
    }
    Ok(settings)
}

/// The `github_status` mapping at `path`.
fn github_status(value: &Value, path: &Path) -> Result<GithubStatusSettings, Error> {
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping"))?;
    if let Some(key) = map
        .keys()
        .find(|key| !["interval", "endpoint"].contains(&key.as_str()))
    {
        return Err(Error::schema(&path.key(key), "unknown key"));
    }
    let mut settings = GithubStatusSettings::default();
    if let Some(value) = map.get("interval") {
        settings.interval = value
            .as_u64()
            .filter(|&seconds| (1..=MAX_GITHUB_STATUS_INTERVAL.as_secs()).contains(&seconds))
            .map(Duration::from_secs)
            .ok_or_else(|| {
                Error::schema(
                    &path.key("interval"),
                    format!(
                        "must be whole seconds from 1 to {}",
                        MAX_GITHUB_STATUS_INTERVAL.as_secs()
                    ),
                )
            })?;
    }
    if let Some(value) = map.get("endpoint") {
        settings.endpoint = match value {
            Value::String(url) if is_http_url(url) => url.clone(),
            _ => {
                return Err(Error::schema(
                    &path.key("endpoint"),
                    "must be an absolute http or https URL",
                ));
            }
        };
    }
    Ok(settings)
}

/// Whether `url` is an absolute `http://` or `https://` URL with a non-empty host and no
/// whitespace.
pub(crate) fn is_http_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    if url.contains(char::is_whitespace) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_and_port = authority.rsplit('@').next().unwrap_or_default();
    let host = match host_and_port.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host_and_port.split(':').next().unwrap_or_default(),
    };
    !host.is_empty()
}

/// A YAML error under `database` or `source_repository` with its message replaced, since a
/// message may quote the scalar it concerns.
fn redact_secrets(error: Error) -> Error {
    let secret = |path: &str| {
        ["database", "source_repository"].iter().any(|key| {
            path == *key
                || path
                    .strip_prefix(key)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    };
    match error {
        Error::Yaml { path, .. } if secret(&path) => Error::Yaml {
            path,
            message: "is not a value YAML converts; the value is not shown".to_owned(),
        },
        error => error,
    }
}

/// The value of the variable `name`, or of the file `<name>_FILE` names, if either is set.
fn read_override(
    name: &str,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<Override>, Error> {
    let file_name = format!("{name}{FILE_SUFFIX}");
    let schema = |path: &str, message: &str| Error::Schema {
        path: path.to_owned(),
        message: message.to_owned(),
    };
    match (lookup(name), lookup(&file_name)) {
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err(schema(
            name,
            &format!("is set together with {file_name}; set only one of them"),
        )),
        (Some(value), None) => {
            let value = value
                .into_string()
                .map_err(|_| schema(name, "is not UTF-8"))?;
            if value.is_empty() {
                return Err(schema(name, "is empty"));
            }
            Ok(Some(Override {
                value,
                source: name.to_owned(),
            }))
        }
        (None, Some(path)) => {
            if path.is_empty() {
                return Err(schema(&file_name, "is empty"));
            }
            let bytes = std::fs::read(&path)
                .map_err(|_| schema(&file_name, "names a file that cannot be read"))?;
            let mut value = String::from_utf8(bytes)
                .map_err(|_| schema(&file_name, "names a file that is not UTF-8"))?;
            if value.ends_with('\n') {
                value.pop();
            }
            if value.is_empty() {
                return Err(schema(&file_name, "names an empty file"));
            }
            Ok(Some(Override {
                value,
                source: file_name,
            }))
        }
    }
}

/// `listen` from the file.
fn listen(value: Option<&Value>, path: &Path) -> Result<SocketAddr, Error> {
    match value {
        Some(Value::String(text)) => text.parse().map_err(|_| {
            Error::schema(path, "must be an address and port, such as 127.0.0.1:8080")
        }),
        Some(_) => Err(Error::schema(
            path,
            "must be an address and port, such as 127.0.0.1:8080",
        )),
        None => Err(Error::schema(path, "is missing")),
    }
}

/// The keys of a `projects` entry.
const PROJECT_KEYS: &[&str] = &[
    "project_id",
    "name",
    "owner",
    "weight",
    "installations",
    "repositories",
    "trackers",
    "locations",
    "memories",
    "decision_tracker",
    "priority_scores",
    "priority_knee",
    "phase2_guard",
];

/// The keys of a `locations` entry.
const LOCATION_KEYS: &[&str] = &["repo", "host", "ref", "path", "installation_id"];

/// The keys of `memories`.
const MEMORY_KEYS: &[&str] = &["backend", "repo", "host", "branch", "installation_id"];

/// The `projects` sequence at `path`: the records, and each one's priority settings.
fn projects(
    value: &Value,
    path: &Path,
) -> Result<(Vec<ProjectRecord>, BTreeMap<ProjectId, PrioritySettings>), Error> {
    let items = sequence(value, path)?;
    let mut records: Vec<ProjectRecord> = Vec::with_capacity(items.len());
    let mut priority = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        let entry = path.index(index);
        let record = project_record(item, &entry)?;
        if records.iter().any(|earlier| earlier.id() == record.id()) {
            return Err(Error::schema(
                &entry.key("project_id"),
                "is already used by an earlier entry",
            ));
        }
        let settings = priority_settings(mapping(item, &entry)?, &entry)?;
        priority.insert(record.id().clone(), settings);
        records.push(record);
    }
    Ok((records, priority))
}

/// The `priority_scores`, `priority_knee` and `phase2_guard` of the project entry `map` at
/// `path`, the defaults for each one absent.
fn priority_settings(map: &Map<String, Value>, path: &Path) -> Result<PrioritySettings, Error> {
    let mut settings = PrioritySettings::default();
    if let Some(value) = map.get("priority_scores") {
        let scores_path = path.key("priority_scores");
        let scores = mapping(value, &scores_path)?;
        let names: Vec<&str> = Priority::ALL.iter().map(|level| level.name()).collect();
        only_keys(scores, &scores_path, &names)?;
        let out_of_range = |level: Priority| {
            Error::schema(
                &scores_path.key(level.name()),
                format!("must be an integer from {MIN_SCORE} to {MAX_SCORE}"),
            )
        };
        let mut parsed = [0; 4];
        for (slot, &level) in parsed.iter_mut().zip(Priority::ALL) {
            *slot = field(scores, &scores_path, level.name())?
                .as_u64()
                .and_then(|score| u32::try_from(score).ok())
                .ok_or_else(|| out_of_range(level))?;
        }
        ShareState::new(parsed).map_err(|error| match error {
            ShareError::OutOfRange { level, .. } => out_of_range(level),
            ShareError::ZeroKnee => Error::schema(&scores_path, error.to_string()),
        })?;
        settings.scores = parsed;
    }
    if let Some(value) = map.get("priority_knee") {
        settings.knee = value
            .as_u64()
            .filter(|&knee| (1..=u64::from(MAX_PRIORITY_KNEE)).contains(&knee))
            .and_then(|knee| u32::try_from(knee).ok())
            .ok_or_else(|| {
                Error::schema(
                    &path.key("priority_knee"),
                    format!("must be a whole number from 1 to {MAX_PRIORITY_KNEE}"),
                )
            })?;
    }
    if let Some(value) = map.get("phase2_guard") {
        settings.phase2_guard = value
            .as_u64()
            .filter(|&seconds| (1..=MAX_PHASE2_GUARD.as_secs()).contains(&seconds))
            .map(Duration::from_secs)
            .ok_or_else(|| {
                Error::schema(
                    &path.key("phase2_guard"),
                    format!(
                        "must be whole seconds from 1 to {}",
                        MAX_PHASE2_GUARD.as_secs()
                    ),
                )
            })?;
    }
    Ok(settings)
}

/// One project entry at `path`, as the record it describes.
///
/// The entry is a mapping of `project_id` (a non-empty string, required), `name` (a string, the
/// id when absent), `owner` (a mapping of `kind`, `person` or `organisation`, and `id`, a
/// positive integer; optional), `weight` (a positive integer within Postgres's `integer`, 1 when
/// absent), `installations` (a sequence of mappings of `host`, `github` when absent,
/// `installation_id`, a positive integer, `account`, a non-empty string, and `role`, `bee`,
/// `keeper` or `sign-in`, required, the part the installation's App plays; none when absent),
/// `repositories` (a sequence of mappings of `repo_key`, `repo` as `owner/name`, `host`,
/// `installation_id`, optional, `work_branch`, a valid branch name, required, and `required_ci`,
/// optional: a list of non-empty check names that github-actions posts on every pull request
/// into the work branch, `[gates]` when absent, and `[]` meaning that no particular CI check is
/// required),
/// `trackers` (a non-empty sequence of mappings of `tracker_key`, `kind`, `github` when absent,
/// `repo` as `owner/name`, the tracker's locator, `field_account` and `installation_id`, both
/// optional, `role`, `tracking` or `source`, `tracking` when absent, `mapping`, a
/// [`MappingName`](mintswarm_domain::ids::MappingName), required, and `target`, the tracker key
/// of the tracking tracker a source tracker sends its work to, given on every source tracker and
/// on no tracking tracker), `locations` (a mapping of `definitions` and `settings`, both required, each
/// a mapping of `repo`, `host`, `ref`, a valid branch name, `path`, empty or a relative path, and
/// `installation_id`, optional), `memories` (a mapping of `backend`, `github-branch` when absent,
/// `repo`, `host`, `branch` and `installation_id`; when absent, or for each key it omits but
/// `installation_id`, the settings location's repository and host and the branch
/// [`DEFAULT_MEMORY_BRANCH`]; an absent mapping also takes the settings location's installation)
/// `decision_tracker`, the tracker key of one of `trackers`, and `priority_scores`,
/// `priority_knee` and `phase2_guard`, which [`load_plane_config`] reads into
/// [`PlaneConfig::priority`] and the record does not hold.
///
/// Any other key is refused with `unknown key` at its path, at every level, so a top-level `repo`
/// or `work_branch` is refused. A value of the wrong type is refused at its own path, and a
/// record whose parts break one of [`ProjectRecord::new`]'s invariants is refused at the entry's
/// path, with [`ProjectRecordError`](mintswarm_domain::project::ProjectRecordError)'s text. The
/// mode is not a key: every record parsed is [`ProjectMode::Observed`], and the store keeps the
/// mode it holds.
pub(crate) fn project_record(value: &Value, path: &Path) -> Result<ProjectRecord, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, PROJECT_KEYS)?;
    let id_path = path.key("project_id");
    let id = match map.get("project_id") {
        Some(Value::String(id)) if !id.is_empty() => ProjectId(id.clone()),
        Some(_) => return Err(Error::schema(&id_path, "must be a non-empty string")),
        None => return Err(Error::schema(&id_path, "is missing")),
    };
    let name = match map.get("name") {
        None => id.0.clone(),
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        Some(_) => {
            return Err(Error::schema(
                &path.key("name"),
                "must be a non-empty string",
            ));
        }
    };
    let owner = map
        .get("owner")
        .map(|value| owner(value, &path.key("owner")))
        .transpose()?;
    let weight = match map.get("weight") {
        None => 1,
        Some(value) => value
            .as_i64()
            .filter(|&weight| weight > 0)
            .and_then(|weight| i32::try_from(weight).ok())
            .ok_or_else(|| {
                Error::schema(
                    &path.key("weight"),
                    format!("must be an integer from 1 to {}", i32::MAX),
                )
            })?,
    };
    let installations = match map.get("installations") {
        None => Vec::new(),
        Some(value) => sequence(value, &path.key("installations"))?
            .iter()
            .enumerate()
            .map(|(index, item)| installation(item, &path.key("installations").index(index)))
            .collect::<Result<_, _>>()?,
    };
    let repositories = sequence(field(map, path, "repositories")?, &path.key("repositories"))?
        .iter()
        .enumerate()
        .map(|(index, item)| repository(item, &path.key("repositories").index(index)))
        .collect::<Result<_, _>>()?;
    let trackers_path = path.key("trackers");
    let tracker_items = sequence(field(map, path, "trackers")?, &trackers_path)?;
    if tracker_items.is_empty() {
        return Err(Error::schema(&trackers_path, "must not be empty"));
    }
    let trackers = tracker_items
        .iter()
        .enumerate()
        .map(|(index, item)| tracker(item, &trackers_path.index(index)))
        .collect::<Result<_, _>>()?;
    let locations_path = path.key("locations");
    let locations = mapping(field(map, path, "locations")?, &locations_path)?;
    only_keys(locations, &locations_path, &["definitions", "settings"])?;
    let definitions = location(
        field(locations, &locations_path, "definitions")?,
        &locations_path.key("definitions"),
        LOCATION_KEYS,
    )?;
    let settings = location(
        field(locations, &locations_path, "settings")?,
        &locations_path.key("settings"),
        LOCATION_KEYS,
    )?;
    let memories = match map.get("memories") {
        None => MemoryStore {
            backend: MemoryBackend::GithubBranch,
            host: settings.host,
            repository: settings.repository.clone(),
            branch: BranchName(DEFAULT_MEMORY_BRANCH.to_owned()),
            installation_id: settings.installation_id.clone(),
        },
        Some(value) => memories(value, &path.key("memories"), MEMORY_KEYS, Some(&settings))?,
    };
    let decision_tracker = tracker_key(map, path, "decision_tracker")?;
    ProjectRecord::new(ProjectParts {
        id,
        name,
        owner,
        mode: ProjectMode::Observed,
        weight,
        repositories,
        trackers,
        installations,
        definitions,
        settings: Some(settings),
        memories,
        decision_tracker,
    })
    .map_err(|error| Error::schema(path, error.to_string()))
}

/// `owner` at `path`.
fn owner(value: &Value, path: &Path) -> Result<Owner, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["kind", "id"])?;
    let kind_path = path.key("kind");
    let kind = string(field(map, path, "kind")?, &kind_path)?;
    let kind = OwnerKind::ALL
        .iter()
        .copied()
        .find(|known| known.as_str() == kind)
        .ok_or_else(|| Error::schema(&kind_path, "must be person or organisation"))?;
    let id = positive(field(map, path, "id")?, &path.key("id"))?;
    Ok(Owner {
        kind,
        id: GitHubUserId(id),
    })
}

/// One `installations` item at `path`.
fn installation(value: &Value, path: &Path) -> Result<Installation, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["host", "installation_id", "account", "role"])?;
    let account_path = path.key("account");
    let account = string(field(map, path, "account")?, &account_path)?;
    if account.is_empty() {
        return Err(Error::schema(&account_path, "must not be empty"));
    }
    Ok(Installation {
        host: host(map, path, "host")?,
        id: InstallationId(positive(
            field(map, path, "installation_id")?,
            &path.key("installation_id"),
        )?),
        account: Login(account.to_owned()),
        role: app_role(map, path)?,
    })
}

/// One `repositories` item at `path`.
fn repository(value: &Value, path: &Path) -> Result<CodeRepository, Error> {
    let map = mapping(value, path)?;
    only_keys(
        map,
        path,
        &[
            "repo_key",
            "repo",
            "host",
            "installation_id",
            "work_branch",
            "required_ci",
        ],
    )?;
    let repo_key = repo_key(map, path)?;
    let repository = owner_and_name(field(map, path, "repo")?, &path.key("repo"))?;
    let branch_path = path.key("work_branch");
    let mut setup = ProjectSetup::new(BranchName(
        string(field(map, path, "work_branch")?, &branch_path)?.to_owned(),
    ))
    .map_err(|error| Error::schema(&branch_path, error.to_string()))?;
    setup.required_ci = required_ci(map, path)?;
    Ok(CodeRepository {
        repo_key,
        host: host(map, path, "host")?,
        repository,
        installation_id: optional_installation(map, path)?,
        setup,
    })
}

/// One `trackers` item at `path`.
fn tracker(value: &Value, path: &Path) -> Result<Tracker, Error> {
    let map = mapping(value, path)?;
    only_keys(
        map,
        path,
        &[
            "tracker_key",
            "kind",
            "repo",
            "field_account",
            "installation_id",
            "role",
            "mapping",
            "target",
        ],
    )?;
    let tracker_key = tracker_key(map, path, "tracker_key")?;
    let locator = owner_and_name(field(map, path, "repo")?, &path.key("repo"))?;
    let field_account = match map.get("field_account") {
        None => None,
        Some(Value::String(account)) if !account.is_empty() => Some(Login(account.clone())),
        Some(_) => {
            return Err(Error::schema(
                &path.key("field_account"),
                "must be a non-empty string",
            ));
        }
    };
    let role = tracker_role(map, path)?;
    let mapping = mapping_name(map, path, None)?;
    let target = optional_target(map, path)?;
    Ok(Tracker {
        tracker_key,
        kind: host(map, path, "kind")?,
        locator,
        field_account,
        installation_id: optional_installation(map, path)?,
        role,
        mapping,
        target,
    })
}
