//! Installation tokens, each narrowed to one repository and the permissions asked for, each at
//! read or write level, kept in memory and minted again five minutes before they expire.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use serde::Deserialize;
use tokio::sync::Mutex;

use mintswarm_domain::ids::InstallationId;
use mintswarm_domain::retry::{Exhausted, RetryPolicy};
use mintswarm_proto::runner::v1::credential_request::Binding;

use crate::config::{AppConfig, ConfigError};
use crate::jwt::{JwtError, app_jwt, sign_jwt};
use crate::key_store::{KeyStoreEnv, KeyStoreError, Tools, read_key};
use crate::rest::Rest;
use crate::secret::{SecretBytes, Token};

/// GitHub's REST API.
pub const GITHUB_API: &str = "https://api.github.com";
/// A cached token is minted again once fewer than this many seconds remain before it expires.
pub const REFRESH_MARGIN_SECS: u64 = 300;
/// How long connecting to GitHub may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a whole request to GitHub may take. [`DEFAULT_TOTAL`] is derived from it, four of
/// these plus the waits between them; a test in `rest.rs` fails when the two drift apart.
///
/// [`DEFAULT_TOTAL`]: mintswarm_domain::retry::DEFAULT_TOTAL
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The source of the current Unix time, in seconds.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> u64 + Send + Sync>);

impl Clock {
    /// The system clock.
    pub fn system() -> Self {
        Self(Arc::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs())
        }))
    }

    /// A clock that asks `now`.
    pub fn from_fn(now: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    /// The current Unix time, in seconds.
    pub fn now(&self) -> u64 {
        (self.0)()
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Clock")
    }
}

/// The level of access a permission is asked for at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Access {
    /// Read access.
    Read,
    /// Write access, which on GitHub includes read access.
    Write,
}

impl Access {
    fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// Whether the plane found that a push changes `.github/workflows/`, which decides whether
/// [`Permissions::for_binding`] grants the push `workflows: write`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workflows {
    /// The push changes `.github/workflows/`.
    Changed,
    /// The push leaves `.github/workflows/` as it was, or the plane did not look.
    Unchanged,
}

/// The permissions an installation token is narrowed to, each by name at read or write level.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Permissions(BTreeMap<String, Access>);

impl Permissions {
    /// Read access to each of `names`, for example `contents` or `issues`.
    pub fn read<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self::at(names, Access::Read)
    }

    /// Write access to each of `names`, for example `issues`. It grants nothing else: a write
    /// that also needs `metadata` asks for it with [`Permissions::and`].
    pub fn write<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self::at(names, Access::Write)
    }

    /// Both sets; a name in both is asked for at the higher level, write over read.
    #[must_use]
    pub fn and(mut self, other: Self) -> Self {
        for (name, access) in other.0 {
            let level = self.0.entry(name).or_insert(access);
            *level = (*level).max(access);
        }
        self
    }

    /// What a squash merge of a pull request asks for: writing contents and pull requests, and
    /// reading the repository's metadata.
    pub fn merge() -> Self {
        Self::write(["contents", "pull_requests"]).and(Self::read(["metadata"]))
    }

    /// What the keeper asks for on each write it decides other than a merge, the decision-write
    /// set: writing issues and pull requests, and reading the repository's metadata. State
    /// values, statuses, records, assignees and notes are written with it; a merge asks for
    /// [`Permissions::merge`].
    pub fn decision_write() -> Self {
        Self::write(["issues", "pull_requests"]).and(Self::read(["metadata"]))
    }

    /// What a credential intention is granted on its repository, as GitHub names it: reading
    /// contents to fetch, writing contents to push, and writing pull requests to open one. GitHub
    /// adds `metadata: read` itself. A push also gets `workflows: write` only when the plane finds
    /// that the push changes `.github/workflows/`, which `workflows` says; a fetch and an open
    /// pull request ignore it.
    pub fn for_binding(binding: &Binding, workflows: Workflows) -> Self {
        match (binding, workflows) {
            (Binding::Fetch(_), _) => Self::read(["contents"]),
            (Binding::Push(_), Workflows::Changed) => Self::write(["contents", "workflows"]),
            (Binding::Push(_), Workflows::Unchanged) => Self::write(["contents"]),
            (Binding::OpenPullRequest(_), _) => Self::write(["pull_requests"]),
        }
    }

    /// The set a JSON object gives: each name once, at `"read"` or `"write"`, for example
    /// `{"contents":"write","issues":"read"}`. Anything else is refused, a repeated name among
    /// it, and no error echoes the input beyond the offending name. The names themselves are
    /// checked where the set is used, by [`TokenClient::token`].
    pub fn from_json(text: &str) -> Result<Self, PermissionsError> {
        let Entries(entries) = serde_json::from_str(text).map_err(|_| PermissionsError::NotJson)?;
        let entries = entries.ok_or(PermissionsError::NotObject)?;
        if entries.is_empty() {
            return Err(PermissionsError::Empty);
        }
        let mut permissions = BTreeMap::new();
        for (name, level) in entries {
            let access = match level.as_str() {
                Some("read") => Access::Read,
                Some("write") => Access::Write,
                _ => return Err(PermissionsError::BadLevel { name }),
            };
            if permissions.contains_key(&name) {
                return Err(PermissionsError::DuplicateName { name });
            }
            permissions.insert(name, access);
        }
        Ok(Self(permissions))
    }

    /// The first name, in name order, that `limit` lacks or holds at a lower level than this
    /// set asks for it; `None` when the set lies within `limit`.
    pub fn outside(&self, limit: &Permissions) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, access)| limit.0.get(*name).is_none_or(|held| held < *access))
            .map(|(name, _)| name.as_str())
    }

    /// Whether no permission is asked for.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the set asks for something and every permission in it at read level only.
    pub fn is_read_only(&self) -> bool {
        !self.is_empty() && self.0.values().all(|access| *access == Access::Read)
    }

    fn at<'a>(names: impl IntoIterator<Item = &'a str>, access: Access) -> Self {
        Self(
            names
                .into_iter()
                .map(|name| (name.to_owned(), access))
                .collect(),
        )
    }

    fn body(&self) -> serde_json::Map<String, serde_json::Value> {
        self.0
            .iter()
            .map(|(name, access)| (name.clone(), serde_json::Value::from(access.as_str())))
            .collect()
    }
}

/// The `permissions()` of every client the plane's installation tokens serve, the keeper's
/// token client in the control plane: the reads, the record and comment writes, the issue
/// fields and statuses, the merge, pull request and review writes, the check runs, the labels,
/// the settings-branch write of #630's settings-change flow, the team member read of the
/// review request jobs, the project probe's repository, label and issue-type reads, and the
/// keeper's release tag write.
const PLANE_CLIENTS: [fn() -> Permissions; 16] = [
    crate::reads::GitHubReads::permissions,
    crate::reads::GitHubReads::team_permissions,
    crate::reads::GitHubReads::project_permissions,
    crate::reads::GitHubReads::issue_type_permissions,
    crate::repo::GitHubRepoReads::permissions,
    crate::comments::CommentClient::permissions,
    crate::writes::IssueWrites::permissions,
    crate::fields::FieldClient::permissions,
    crate::status::StatusClient::permissions,
    crate::merges::MergeClient::permissions,
    crate::pull_writes::PullWrites::permissions,
    crate::reviews::ReviewWrites::permissions,
    crate::check_runs::CheckRunWrites::permissions,
    crate::labels::LabelWrites::permissions,
    crate::admin::SettingsWrites::permissions,
    crate::git_data::GitDataWrites::permissions,
];

/// The plane permission set: the union of the permissions of every client the plane's
/// installation tokens serve, which the keeper's token client in the control plane is limited
/// to with [`TokenClient::with_limit`]. It never holds `administration`.
pub fn plane_installation_permissions() -> Permissions {
    PLANE_CLIENTS
        .iter()
        .fold(Permissions::default(), |union, permissions| {
            union.and(permissions())
        })
}

/// Why a JSON text is not a permission set, for [`Permissions::from_json`]. No variant carries
/// the input beyond the name it is about.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PermissionsError {
    /// The text is not JSON.
    #[error("the permissions are not JSON")]
    NotJson,
    /// The text is JSON, but not an object.
    #[error("the permissions are not a JSON object")]
    NotObject,
    /// The object names no permission; GitHub would grant the installation's full permissions.
    #[error("the permissions name no permission")]
    Empty,
    /// A permission's level is not the string `read` or `write`.
    #[error("the permission '{name}' is not \"read\" or \"write\"")]
    BadLevel {
        /// The permission's name.
        name: String,
    },
    /// A permission is named more than once.
    #[error("the permission '{name}' is named more than once")]
    DuplicateName {
        /// The permission's name.
        name: String,
    },
}

/// A JSON value read for [`Permissions::from_json`]: an object's entries in their order, a
/// repeated name kept, or `None` for any other value.
struct Entries(Option<Vec<(String, serde_json::Value)>>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(EntriesVisitor)
    }
}

struct EntriesVisitor;

impl<'de> serde::de::Visitor<'de> for EntriesVisitor {
    type Value = Entries;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry::<String, serde_json::Value>()? {
            entries.push(entry);
        }
        Ok(Entries(Some(entries)))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Entries, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(Entries(None))
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Entries, E> {
        Ok(Entries(None))
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Entries, E> {
        Ok(Entries(None))
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Entries, E> {
        Ok(Entries(None))
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Entries, E> {
        Ok(Entries(None))
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Entries, E> {
        Ok(Entries(None))
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Entries, E> {
        Ok(Entries(None))
    }
}

/// One repository a project record names as a source tracker, as `owner/name`, and whether
/// every record that names it as a source also names it as a code repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRepository {
    /// The repository, as `owner/name`.
    pub repository: String,
    /// Whether the records naming it as a source also name it as a code repository.
    pub also_code: bool,
}

/// The token sources a [`TokenClient`] is built with: the source-tracker repositories of the
/// project records, or the read-only exemption of a caller that holds no records. Every
/// constructor takes one, and every token is checked against it before the cache or any request.
#[derive(Clone)]
pub struct Sources(Arc<SourceSet>);

/// What a [`Sources`] holds.
enum SourceSet {
    /// The source repositories, by lowercased `owner/name`, each with whether it is also a code
    /// repository.
    Records(BTreeMap<String, bool>),
    /// No records, for the reason given: every write is refused.
    ReadOnly(&'static str),
}

impl Sources {
    /// The repositories the project records name as sources. A token for one of them may ask only
    /// for `issues: read` and `metadata: read`; for one the records also name as a code
    /// repository, for anything but `issues: write`. Other repositories pass unchanged.
    /// Repeated repositories fold, compared ASCII case-insensitively, and a repository stays a
    /// code repository only when every entry for it says so.
    pub fn from_records(repositories: impl IntoIterator<Item = SourceRepository>) -> Self {
        let mut set = BTreeMap::new();
        for source in repositories {
            let also_code = set
                .entry(source.repository.to_ascii_lowercase())
                .or_insert(source.also_code);
            *also_code = *also_code && source.also_code;
        }
        Self(Arc::new(SourceSet::Records(set)))
    }

    /// The read-only exemption of a caller that holds no project records, with the `reason` it
    /// holds none: every token asking for a write permission, on any repository, is refused.
    pub fn read_only_without_records(reason: &'static str) -> Self {
        Self(Arc::new(SourceSet::ReadOnly(reason)))
    }

    /// Refuses `permissions` on `owner/repo` when these sources do not allow them.
    fn check(&self, owner: &str, repo: &str, permissions: &Permissions) -> Result<(), TokenError> {
        match &*self.0 {
            SourceSet::ReadOnly(reason) => match permissions
                .0
                .iter()
                .find(|(_, access)| **access == Access::Write)
            {
                Some((name, _)) => Err(TokenError::ReadOnly {
                    name: name.clone(),
                    reason,
                }),
                None => Ok(()),
            },
            SourceSet::Records(set) => {
                let repository = format!("{owner}/{repo}");
                let Some(also_code) = set.get(&repository.to_ascii_lowercase()) else {
                    return Ok(());
                };
                let refused = if *also_code {
                    permissions
                        .0
                        .iter()
                        .find(|(name, access)| *name == "issues" && **access == Access::Write)
                } else {
                    permissions.0.iter().find(|(name, access)| {
                        !(matches!(name.as_str(), "issues" | "metadata")
                            && **access == Access::Read)
                    })
                };
                match refused {
                    Some((name, _)) => Err(TokenError::SourceRead {
                        repository,
                        name: name.clone(),
                    }),
                    None => Ok(()),
                }
            }
        }
    }
}

impl fmt::Debug for Sources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            SourceSet::Records(set) => f.debug_tuple("Sources::Records").field(set).finish(),
            SourceSet::ReadOnly(reason) => {
                f.debug_tuple("Sources::ReadOnly").field(reason).finish()
            }
        }
    }
}

/// Why a token could not be had. No variant carries a response body or a credential.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    /// No permission was asked for; GitHub would grant the installation's full permissions.
    #[error("an installation token needs at least one permission")]
    NoPermissions,
    /// A permission, owner or repository name is not valid.
    #[error("invalid {what}: '{value}'")]
    InvalidName {
        /// What the name is.
        what: &'static str,
        /// The name.
        value: String,
    },
    /// A permission asked for lies outside the client's limit, set with
    /// [`TokenClient::with_limit`]; it is refused before any request.
    #[error("the permission '{name}' is outside the client's limit")]
    OutsideLimit {
        /// The permission's name.
        name: String,
    },
    /// A permission asked for on a source tracker's repository goes beyond what its token
    /// sources allow: `issues: read` and `metadata: read`, or anything but `issues: write` on a
    /// source that is also a code repository. It is refused before any request.
    #[error("the permission '{name}' is refused on the source repository '{repository}'")]
    SourceRead {
        /// The repository, as `owner/name`.
        repository: String,
        /// The permission's name.
        name: String,
    },
    /// A permission was asked for at write by a client with the read-only exemption, which
    /// holds no project records; it is refused before any request.
    #[error("the permission '{name}' is asked at write by a read-only client ({reason})")]
    ReadOnly {
        /// The permission's name.
        name: String,
        /// Why the client holds no records.
        reason: &'static str,
    },
    /// The App configuration could not be used.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The App's key could not be read.
    #[error(transparent)]
    KeyStore(#[from] KeyStoreError),
    /// The JWT could not be signed.
    #[error(transparent)]
    Jwt(#[from] JwtError),
    /// The HTTP client could not be built.
    #[error("cannot build the HTTP client")]
    Client,
    /// The request kept failing transiently until its retries ran out.
    #[error(transparent)]
    Exhausted(#[from] Exhausted),
    /// GitHub answered with an error status.
    #[error("{endpoint}: GitHub answered {status}")]
    Status {
        /// The method and path.
        endpoint: String,
        /// The status.
        status: StatusCode,
    },
    /// GitHub's answer is not what was expected.
    #[error("{endpoint}: unexpected response ({what})")]
    Response {
        /// The method and path.
        endpoint: String,
        /// What is wrong with it.
        what: &'static str,
    },
}

/// A cached token's key. A token minted through the repository's installation lookup and one
/// minted for a given installation never share an entry, whatever their repository.
#[derive(Clone, PartialEq, Eq, Hash)]
enum CacheKey {
    /// Minted through `GET /repos/{owner}/{repo}/installation`, by [`TokenClient::token`].
    Lookup {
        owner: String,
        repo: String,
        permissions: Permissions,
    },
    /// Minted for the installation given, by [`TokenClient::token_for_installation`].
    Installation {
        installation: u64,
        owner: String,
        repo: String,
        permissions: Permissions,
    },
}

/// One slot per key: the path, the installation where one is given, the owner, the repository
/// and the permission set. The map's lock is held only to find a
/// slot; a slot's own lock is held while its token is minted, so a slow mint delays only the
/// callers that want the same token.
#[derive(Default)]
struct Cache(HashMap<CacheKey, Arc<Mutex<Option<Token>>>>);

impl fmt::Debug for Cache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A slot that is locked is being minted, and counts as empty.
        let tokens = self
            .0
            .values()
            .filter(|slot| slot.try_lock().is_ok_and(|token| token.is_some()))
            .count();
        f.debug_struct("Cache").field("tokens", &tokens).finish()
    }
}

/// Where the App's identity and private key come from.
enum KeySource {
    /// An App configuration, whose key is read from the key store it names at each mint.
    Store(Box<StoreKey>),
    /// An App configuration already loaded, whose key is read from the key store it names at
    /// each mint; the file it came from is never read again.
    Loaded(Box<LoadedKey>),
    /// The App id and its PEM private key, held only in memory.
    Memory { app_id: u64, key: SecretBytes },
}

/// The App configuration at `app_config_path`, whose key is read with `tools` in `env`.
struct StoreKey {
    app_config_path: PathBuf,
    tools: Tools,
    env: KeyStoreEnv,
}

/// An App configuration loaded by the caller, whose key is read with `tools` in `env`.
struct LoadedKey {
    config: AppConfig,
    tools: Tools,
    env: KeyStoreEnv,
}

/// Mints installation tokens as one App: the App configured at an `app_config_path`, whose key
/// is read from a key store ([`TokenClient::new`]), or the App whose id and private key are
/// held in memory ([`TokenClient::with_app_key`]). A client may be limited to a permission set
/// with [`TokenClient::with_limit`]; one built without is unlimited. Every client carries its
/// [`Sources`], which refuse a token for a source tracker's repository beyond `issues: read` and
/// `metadata: read`, or any write when the client holds no project records.
pub struct TokenClient {
    rest: Rest,
    api_base: String,
    key: KeySource,
    clock: Clock,
    cache: Mutex<Cache>,
    limit: Option<Permissions>,
    sources: Sources,
}

impl fmt::Debug for TokenClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cache = match self.cache.try_lock() {
            Ok(cache) => format!("{:?}", *cache),
            Err(_) => String::from("locked"),
        };
        let mut out = f.debug_struct("TokenClient");
        out.field("api_base", &self.api_base);
        match &self.key {
            KeySource::Store(store) => out.field("app_config_path", &store.app_config_path),
            KeySource::Loaded(loaded) => out.field("app_id", &loaded.config.app_id),
            KeySource::Memory { app_id, .. } => out.field("app_id", app_id),
        };
        out.field("clock", &self.clock)
            .field("limit", &self.limit)
            .field("sources", &self.sources)
            .field("cache", &cache)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Installation {
    id: u64,
    /// The permissions the installation was granted, each name with its level as GitHub gives
    /// it.
    #[serde(default)]
    permissions: Option<BTreeMap<String, String>>,
}

/// The App's installation on one repository, as `GET /repos/{owner}/{repo}/installation`
/// answers, with the permissions it was granted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoInstallation {
    /// The installation's id.
    pub id: InstallationId,
    /// The permissions the installation was granted, by name, each at its level as GitHub gives
    /// it, such as `issues` at `write`; any level is kept.
    pub permissions: BTreeMap<String, String>,
}

impl RepoInstallation {
    /// The level the installation holds permission `name` at, such as `read` or `write`, or
    /// `None` when it holds none.
    pub fn level(&self, name: &str) -> Option<&str> {
        self.permissions.get(name).map(String::as_str)
    }
}

#[derive(Deserialize)]
struct AccessToken {
    token: String,
    expires_at: String,
    /// The repositories the token is for; GitHub lists them when the request names them.
    #[serde(default)]
    repositories: Option<Vec<GrantedRepository>>,
    /// The permissions the token grants, each name with its level as GitHub gives it; any
    /// level is kept, `admin` among them.
    #[serde(default)]
    permissions: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct GrantedRepository {
    full_name: String,
}

impl TokenClient {
    /// A client for the API at `api_base` (normally [`GITHUB_API`]), reading the App's
    /// configuration from `app_config_path` and its key with `tools` in `env`, retrying with
    /// the default [`RetryPolicy`]. Every token is checked against `sources` before any request.
    pub fn new(
        api_base: impl Into<String>,
        app_config_path: PathBuf,
        tools: Tools,
        env: KeyStoreEnv,
        clock: Clock,
        sources: Sources,
    ) -> Result<Self, TokenError> {
        let api_base = api_base.into().trim_end_matches('/').to_owned();
        Ok(Self {
            rest: Rest::new(&api_base, RetryPolicy::default()).map_err(|_| TokenError::Client)?,
            api_base,
            key: KeySource::Store(Box::new(StoreKey {
                app_config_path,
                tools,
                env,
            })),
            clock,
            cache: Mutex::new(Cache::default()),
            limit: None,
            sources,
        })
    }

    /// A client for the API at `api_base` (normally [`GITHUB_API`]) acting as the App `config`
    /// describes, which the caller has loaded and checked, reading its key with `tools` in `env`
    /// and retrying with the default [`RetryPolicy`]. The file `config` came from is never read
    /// again, so the configuration checked is the one used. Every token is checked against
    /// `sources` before any request.
    pub fn with_app_config(
        api_base: impl Into<String>,
        config: AppConfig,
        tools: Tools,
        env: KeyStoreEnv,
        clock: Clock,
        sources: Sources,
    ) -> Result<Self, TokenError> {
        let api_base = api_base.into().trim_end_matches('/').to_owned();
        Ok(Self {
            rest: Rest::new(&api_base, RetryPolicy::default()).map_err(|_| TokenError::Client)?,
            api_base,
            key: KeySource::Loaded(Box::new(LoadedKey { config, tools, env })),
            clock,
            cache: Mutex::new(Cache::default()),
            limit: None,
            sources,
        })
    }

    /// A client for the API at `api_base` (normally [`GITHUB_API`]) acting as the App
    /// `app_id`, whose PEM private key `key` it holds only in memory, retrying with the default
    /// [`RetryPolicy`]. Its App JWTs are issued by the App id. The key is parsed at each mint,
    /// so a key that is not an RSA private key in PEM fails there as [`TokenError::Jwt`]. Every
    /// token is checked against `sources` before any request.
    pub fn with_app_key(
        api_base: impl Into<String>,
        app_id: u64,
        key: SecretBytes,
        clock: Clock,
        sources: Sources,
    ) -> Result<Self, TokenError> {
        let api_base = api_base.into().trim_end_matches('/').to_owned();
        Ok(Self {
            rest: Rest::new(&api_base, RetryPolicy::default()).map_err(|_| TokenError::Client)?,
            api_base,
            key: KeySource::Memory { app_id, key },
            clock,
            cache: Mutex::new(Cache::default()),
            limit: None,
            sources,
        })
    }

    /// The client retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The client limited to `limit`: a token asking for any permission `limit` lacks, or holds
    /// at a lower level, is refused as [`TokenError::OutsideLimit`] before the cache or any
    /// request. The control plane limits the keeper's client to
    /// [`plane_installation_permissions`].
    #[must_use]
    pub fn with_limit(mut self, limit: Permissions) -> Self {
        self.limit = Some(limit);
        self
    }

    /// An installation token for `owner/repo` with `permissions` only, each at its level: the
    /// cached one while more than [`REFRESH_MARGIN_SECS`] remain, otherwise a new one. A set
    /// outside the client's limit is refused as [`TokenError::OutsideLimit`], and one its
    /// [`Sources`] do not allow as [`TokenError::SourceRead`] or [`TokenError::ReadOnly`], before
    /// any request.
    pub async fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        validate(owner, repo, permissions)?;
        self.within_limit(permissions)?;
        self.sources.check(owner, repo, permissions)?;
        let key = CacheKey::Lookup {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            permissions: permissions.clone(),
        };
        self.cached(
            key,
            || {
                tracing::debug!(owner, repo, "using the cached installation token");
            },
            |now| async move {
                tracing::debug!(owner, repo, ?permissions, "minting an installation token");
                let jwt = self.app_jwt(now).await?;
                let installation = self.lookup(&jwt, owner, repo).await?;
                self.access_token(&jwt, installation, owner, repo, permissions, None)
                    .await
            },
        )
        .await
    }

    /// The id of the App's installation on `owner/repo`, from
    /// `GET /repos/{owner}/{repo}/installation` with a freshly signed App JWT: the id
    /// [`TokenClient::token_for_installation`] takes. It mints no token and leaves the token cache
    /// alone. An invalid owner or repository name is refused as [`TokenError::InvalidName`]
    /// before any request.
    pub async fn installation(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<InstallationId, TokenError> {
        validate_names(owner, repo)?;
        let jwt = self.app_jwt(self.clock.now()).await?;
        let id = self.lookup(&jwt, owner, repo).await?;
        let endpoint = || format!("GET /repos/{owner}/{repo}/installation");
        i64::try_from(id)
            .map(InstallationId)
            .map_err(|_| TokenError::Response {
                endpoint: endpoint(),
                what: "the installation id is out of range",
            })
    }

    /// The App's installation on `owner/repo` with the permissions it was granted, from one
    /// `GET /repos/{owner}/{repo}/installation` with a freshly signed App JWT (R14). It mints no
    /// token and leaves the token cache alone. An invalid owner or repository name is refused as
    /// [`TokenError::InvalidName`] before any request, and a reply without `permissions` is
    /// [`TokenError::Response`].
    pub async fn installation_permissions(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<RepoInstallation, TokenError> {
        validate_names(owner, repo)?;
        let jwt = self.app_jwt(self.clock.now()).await?;
        let installation = self.read_installation(&jwt, owner, repo).await?;
        let endpoint = || format!("GET /repos/{owner}/{repo}/installation");
        let id = i64::try_from(installation.id)
            .map(InstallationId)
            .map_err(|_| TokenError::Response {
                endpoint: endpoint(),
                what: "the installation id is out of range",
            })?;
        let permissions = installation
            .permissions
            .ok_or_else(|| TokenError::Response {
                endpoint: endpoint(),
                what: "the installation lists no permissions",
            })?;
        Ok(RepoInstallation { id, permissions })
    }

    /// The installation id `GET /repos/{owner}/{repo}/installation` answers, asked for with
    /// `jwt`.
    async fn lookup(&self, jwt: &Token, owner: &str, repo: &str) -> Result<u64, TokenError> {
        Ok(self.read_installation(jwt, owner, repo).await?.id)
    }

    /// `GET /repos/{owner}/{repo}/installation`'s answer, asked for with `jwt`.
    async fn read_installation(
        &self,
        jwt: &Token,
        owner: &str,
        repo: &str,
    ) -> Result<Installation, TokenError> {
        let path = format!("/repos/{owner}/{repo}/installation");
        self.call(&path, jwt, None).await
    }

    /// An installation token from the installation `installation`, for `owner/repo` with
    /// `permissions` only, each at its level: the cached one while more than
    /// [`REFRESH_MARGIN_SECS`] remain, otherwise a new one, minted with no repository lookup.
    ///
    /// The installation fixes the account, so only `repo` goes into the request; GitHub's reply
    /// must then name exactly one repository, whose `full_name` is `owner/repo` up to ASCII case
    /// (GitHub's names are case-insensitive), or the token is refused as
    /// [`TokenError::Response`] and neither logged as minted nor cached. A token cached here is
    /// never returned by [`TokenClient::token`], nor for another installation. An id that is not
    /// positive is refused as [`TokenError::InvalidName`], a set outside the client's limit as
    /// [`TokenError::OutsideLimit`], and one its [`Sources`] do not allow as
    /// [`TokenError::SourceRead`] or [`TokenError::ReadOnly`], before any request.
    pub async fn token_for_installation(
        &self,
        installation: &InstallationId,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        let id = u64::try_from(installation.0)
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| TokenError::InvalidName {
                what: "installation id",
                value: installation.0.to_string(),
            })?;
        validate(owner, repo, permissions)?;
        self.within_limit(permissions)?;
        self.sources.check(owner, repo, permissions)?;
        let key = CacheKey::Installation {
            installation: id,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            permissions: permissions.clone(),
        };
        self.cached(
            key,
            || {
                tracing::debug!(
                    owner,
                    repo,
                    installation = id,
                    "using the cached installation token"
                );
            },
            |now| async move {
                tracing::debug!(
                    owner,
                    repo,
                    installation = id,
                    ?permissions,
                    "minting an installation token"
                );
                let jwt = self.app_jwt(now).await?;
                let full_name = format!("{owner}/{repo}");
                self.access_token(&jwt, id, owner, repo, permissions, Some(&full_name))
                    .await
            },
        )
        .await
    }

    /// Refuses `permissions` when the client has a limit it lies outside.
    fn within_limit(&self, permissions: &Permissions) -> Result<(), TokenError> {
        match self
            .limit
            .as_ref()
            .and_then(|limit| permissions.outside(limit))
        {
            Some(name) => Err(TokenError::OutsideLimit {
                name: name.to_owned(),
            }),
            None => Ok(()),
        }
    }

    /// The token in `key`'s slot while more than [`REFRESH_MARGIN_SECS`] remain, after calling
    /// `on_cached`, otherwise the one `mint` makes at the current time, kept in the slot. A mint
    /// that fails leaves the slot as it was.
    async fn cached<F, Fut>(
        &self,
        key: CacheKey,
        on_cached: impl FnOnce(),
        mint: F,
    ) -> Result<Token, TokenError>
    where
        F: FnOnce(u64) -> Fut,
        Fut: Future<Output = Result<Token, TokenError>>,
    {
        let slot = Arc::clone(self.cache.lock().await.0.entry(key).or_default());
        let mut slot = slot.lock().await;
        let now = self.clock.now();
        if let Some(token) = slot.as_ref()
            && token.expires_at() >= now + REFRESH_MARGIN_SECS
        {
            on_cached();
            return Ok(token.clone());
        }
        let token = mint(now).await?;
        *slot = Some(token.clone());
        Ok(token)
    }

    /// The App JWT at `now`, signed with the key the client's key source gives.
    async fn app_jwt(&self, now: u64) -> Result<Token, TokenError> {
        Ok(match &self.key {
            KeySource::Store(source) => {
                let config = AppConfig::load(&source.app_config_path)?;
                store_jwt(&config, &source.tools, &source.env, now).await?
            }
            KeySource::Loaded(loaded) => {
                store_jwt(&loaded.config, &loaded.tools, &loaded.env, now).await?
            }
            KeySource::Memory { app_id, key } => sign_jwt(&app_id.to_string(), key, now)?,
        })
    }

    /// A token from the installation `installation` for `repo` with `permissions`, asked for
    /// with `jwt`. When `expected_full_name` is given, the reply must name exactly that one
    /// repository, checked before the token is logged as minted or returned. The token lists the
    /// permissions the reply grants, none when it names none. No error or log line echoes the
    /// token or the reply's names.
    async fn access_token(
        &self,
        jwt: &Token,
        installation: u64,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
        expected_full_name: Option<&str>,
    ) -> Result<Token, TokenError> {
        let path = format!("/app/installations/{installation}/access_tokens");
        let body = serde_json::json!({
            "repositories": [repo],
            "permissions": permissions.body(),
        });
        let response: AccessToken = self.call(&path, jwt, Some(&body)).await?;
        let endpoint = || format!("POST {path}");
        if !response.token.starts_with("ghs_") || response.token.len() <= 4 {
            return Err(TokenError::Response {
                endpoint: endpoint(),
                what: "not an installation token",
            });
        }
        let expires_at = parse_utc(&response.expires_at).ok_or_else(|| TokenError::Response {
            endpoint: endpoint(),
            what: "expires_at is not YYYY-MM-DDTHH:MM:SSZ",
        })?;
        if let Some(expected) = expected_full_name {
            let named = match response.repositories.as_deref() {
                Some([only]) => only.full_name.eq_ignore_ascii_case(expected),
                _ => false,
            };
            if !named {
                return Err(TokenError::Response {
                    endpoint: endpoint(),
                    what: "the token is not for the named repository",
                });
            }
        }
        tracing::debug!(
            owner,
            repo,
            installation,
            expires_at,
            "minted an installation token"
        );
        let granted = response
            .permissions
            .unwrap_or_default()
            .into_iter()
            .map(|(name, level)| format!("{name}: {level}"));
        Ok(Token::new(response.token, expires_at).with_permissions(granted))
    }

    /// A GET of `path`, or a POST of `body` to it, with `jwt`, answered as JSON.
    async fn call<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        jwt: &Token,
        body: Option<&serde_json::Value>,
    ) -> Result<T, TokenError> {
        let reply = match body {
            None => self.rest.get(path, jwt, None).await?,
            // Minting mints a new token each time; a repeat after a first that landed costs one
            // more token, which simply goes unused, and changes nothing else.
            Some(body) => self.rest.post_idempotent(path, jwt, body).await?,
        };
        if !reply.status.is_success() {
            return Err(TokenError::Status {
                endpoint: reply.endpoint,
                status: reply.status,
            });
        }
        serde_json::from_slice(&reply.body).map_err(|_| TokenError::Response {
            endpoint: reply.endpoint,
            what: "not the expected JSON",
        })
    }
}

/// Refuses an empty permission set and an invalid permission, owner or repository name.
fn validate(owner: &str, repo: &str, permissions: &Permissions) -> Result<(), TokenError> {
    if permissions.is_empty() {
        return Err(TokenError::NoPermissions);
    }
    for name in permissions.0.keys() {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
            return Err(TokenError::InvalidName {
                what: "permission",
                value: name.clone(),
            });
        }
    }
    validate_names(owner, repo)
}

/// Refuses an invalid owner or repository name.
fn validate_names(owner: &str, repo: &str) -> Result<(), TokenError> {
    for (what, value) in [("owner", owner), ("repository", repo)] {
        if !crate::config::valid_name(value) {
            return Err(TokenError::InvalidName {
                what,
                value: value.to_owned(),
            });
        }
    }
    Ok(())
}

/// The App JWT for `config`, signed with the key read from the key store it names.
async fn store_jwt(
    config: &AppConfig,
    tools: &Tools,
    env: &KeyStoreEnv,
    now: u64,
) -> Result<Token, TokenError> {
    let store = config.key_store()?;
    let key = read_key(
        store,
        &config.keychain_service,
        &config.client_id,
        tools,
        env,
    )
    .await?;
    Ok(app_jwt(config, &key, now)?)
}

/// Parses `YYYY-MM-DDTHH:MM:SSZ` into a Unix time.
pub(crate) fn parse_utc(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    if !text.is_ascii()
        || b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u64> {
        let digits = &text[range];
        if digits.bytes().all(|c| c.is_ascii_digit()) {
            digits.parse().ok()
        } else {
            None
        }
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if year < 1970
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

/// An HTTP `Date` header in IMF-fixdate form (`Wed, 26 Nov 2026 10:00:00 GMT`) as
/// `YYYY-MM-DDTHH:MM:SSZ`; `None` for any other form, a weekday that does not match the date, a
/// zone other than `GMT` or a field out of range.
pub(crate) fn http_date_to_rfc3339(text: &str) -> Option<String> {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let b = text.as_bytes();
    if !text.is_ascii()
        || b.len() != 29
        || &text[3..5] != ", "
        || b[7] != b' '
        || b[11] != b' '
        || b[16] != b' '
        || b[19] != b':'
        || b[22] != b':'
        || &text[25..] != " GMT"
    {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u64> {
        let digits = &text[range];
        if digits.bytes().all(|c| c.is_ascii_digit()) {
            digits.parse().ok()
        } else {
            None
        }
    };
    let weekday = WEEKDAYS.iter().position(|name| *name == &text[0..3])?;
    let month = MONTHS.iter().position(|name| *name == &text[8..11])? as u64 + 1;
    let (day, year) = (number(5..7)?, number(12..16)?);
    let (hour, minute, second) = (number(17..19)?, number(20..22)?, number(23..25)?);
    if year < 1970
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    // 1970-01-01 was a Thursday.
    if (days_from_civil(year, month, day) + 4) % 7 != weekday as u64 {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to a date on or after it (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: u64, month: u64, day: u64) -> u64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::{
        PLANE_CLIENTS, Permissions, PermissionsError, http_date_to_rfc3339, parse_utc,
        plane_installation_permissions,
    };

    #[test]
    fn the_plane_set_is_the_union_of_its_clients() {
        assert_eq!(
            plane_installation_permissions(),
            Permissions::write(["checks", "contents", "issues", "pull_requests"]).and(
                Permissions::read(["issue_types", "members", "metadata", "statuses"])
            )
        );
    }

    #[test]
    fn every_plane_client_lies_within_the_plane_set() {
        let plane = plane_installation_permissions();
        for (index, permissions) in PLANE_CLIENTS.iter().enumerate() {
            assert_eq!(permissions().outside(&plane), None, "client {index}");
        }
    }

    #[test]
    fn administration_lies_outside_the_plane_set_at_either_level() {
        let plane = plane_installation_permissions();
        for permissions in [
            Permissions::read(["administration"]),
            Permissions::write(["administration"]),
        ] {
            assert_eq!(permissions.outside(&plane), Some("administration"));
        }
    }

    #[test]
    fn outside_names_a_missing_or_lower_permission() {
        let limit = Permissions::write(["issues"]).and(Permissions::read(["metadata"]));
        assert_eq!(
            Permissions::read(["issues", "metadata"]).outside(&limit),
            None
        );
        assert_eq!(limit.outside(&limit), None);
        assert_eq!(
            Permissions::write(["metadata"]).outside(&limit),
            Some("metadata")
        );
        assert_eq!(
            Permissions::read(["contents", "issues"]).outside(&limit),
            Some("contents")
        );
    }

    #[test]
    fn parses_utc_times() {
        assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(parse_utc("2024-02-29T12:34:56Z"), Some(1_709_210_096));
        assert_eq!(parse_utc("2027-01-15T08:00:00Z"), Some(1_800_000_000));
    }

    #[test]
    fn refuses_other_times() {
        for bad in [
            "",
            "2027-01-15 08:00:00Z",
            "2027-01-15T08:00:00+00:00",
            "2027-01-15T08:00:00.000Z",
            "2027-13-01T00:00:00Z",
            "2023-02-29T00:00:00Z",
            "2027-01-15T24:00:00Z",
            "1969-12-31T23:59:59Z",
            "2027-0a-15T08:00:00Z",
            "+027-01-15T08:00:00Z",
        ] {
            assert_eq!(parse_utc(bad), None, "{bad}");
        }
    }

    #[test]
    fn converts_http_dates_to_utc_times() {
        for (date, utc) in [
            ("Thu, 01 Jan 1970 00:00:00 GMT", "1970-01-01T00:00:00Z"),
            ("Thu, 29 Feb 2024 12:34:56 GMT", "2024-02-29T12:34:56Z"),
            ("Fri, 15 Jan 2027 08:00:00 GMT", "2027-01-15T08:00:00Z"),
            ("Thu, 26 Nov 2026 10:00:00 GMT", "2026-11-26T10:00:00Z"),
        ] {
            let converted = http_date_to_rfc3339(date);
            assert_eq!(converted.as_deref(), Some(utc), "{date}");
            assert!(parse_utc(utc).is_some(), "{utc}");
        }
        assert_eq!(
            http_date_to_rfc3339("Fri, 15 Jan 2027 08:00:00 GMT").and_then(|utc| parse_utc(&utc)),
            Some(1_800_000_000)
        );
    }

    #[test]
    fn refuses_other_http_dates() {
        for bad in [
            "",
            // The wrong weekday.
            "Wed, 15 Jan 2027 08:00:00 GMT",
            // Another zone.
            "Fri, 15 Jan 2027 08:00:00 UTC",
            "Fri, 15 Jan 2027 08:00:00 +0000",
            // The obsolete RFC 850 and asctime forms.
            "Friday, 15-Jan-27 08:00:00 GMT",
            "Fri Jan 15 08:00:00 2027",
            // Fields out of range or malformed.
            "Thu, 29 Feb 2023 00:00:00 GMT",
            "Fri, 00 Jan 2027 08:00:00 GMT",
            "Fri, 15 Foo 2027 08:00:00 GMT",
            "Fri, 15 Jan 2027 24:00:00 GMT",
            "Fri, 15 Jan 2027 08:60:00 GMT",
            "Fri, 15 Jan 2027 08:00:60 GMT",
            "Wed, 31 Dec 1969 23:59:59 GMT",
            "Fri, 15 Jan 2027 8:00:00 GMT",
            "Fri, 1a Jan 2027 08:00:00 GMT",
            "fri, 15 Jan 2027 08:00:00 GMT",
        ] {
            assert_eq!(http_date_to_rfc3339(bad), None, "{bad}");
        }
    }

    #[test]
    fn permissions_are_sorted_with_their_levels_and_write_wins() {
        let permissions = Permissions::read(["issues", "contents", "issues"]);
        let body = serde_json::Value::Object(permissions.body());
        assert_eq!(
            body,
            serde_json::json!({"contents": "read", "issues": "read"})
        );
        assert!(Permissions::read([]).is_empty());
        assert!(Permissions::write([]).is_empty());

        let body = |permissions: Permissions| serde_json::Value::Object(permissions.body());
        assert_eq!(
            body(Permissions::write(["issues"]).and(Permissions::read(["metadata"]))),
            serde_json::json!({"issues": "write", "metadata": "read"})
        );
        // A name asked for at both levels is asked for at write, in either order.
        let expected = serde_json::json!({"contents": "read", "issues": "write"});
        assert_eq!(
            body(Permissions::read(["issues", "contents"]).and(Permissions::write(["issues"]))),
            expected
        );
        assert_eq!(
            body(Permissions::write(["issues"]).and(Permissions::read(["issues", "contents"]))),
            expected
        );
        assert_ne!(
            Permissions::read(["issues"]),
            Permissions::write(["issues"])
        );
    }

    #[test]
    fn the_decision_write_set_writes_issues_and_pull_requests_and_reads_metadata() {
        assert_eq!(
            serde_json::Value::Object(Permissions::decision_write().body()),
            serde_json::json!({"issues": "write", "metadata": "read", "pull_requests": "write"})
        );
        assert_ne!(Permissions::decision_write(), Permissions::merge());
        assert!(!Permissions::decision_write().is_read_only());
    }

    #[test]
    fn a_set_is_read_only_when_it_asks_for_something_and_every_entry_at_read() {
        assert!(Permissions::read(["issues", "metadata"]).is_read_only());
        assert!(!Permissions::read([]).is_read_only());
        assert!(!Permissions::write(["issues"]).is_read_only());
        assert!(
            !Permissions::read(["metadata"])
                .and(Permissions::write(["issues"]))
                .is_read_only()
        );
    }

    #[test]
    fn permissions_from_json_round_trip_into_the_request_body() {
        let permissions =
            Permissions::from_json(r#"{"issues":"read","contents":"write"}"#).unwrap();
        assert_eq!(
            serde_json::Value::Object(permissions.body()),
            serde_json::json!({"contents": "write", "issues": "read"})
        );
        assert_eq!(
            permissions,
            Permissions::write(["contents"]).and(Permissions::read(["issues"]))
        );
        // Whitespace around the object is JSON too.
        assert_eq!(
            Permissions::from_json(" {\"metadata\": \"read\"}\n").unwrap(),
            Permissions::read(["metadata"])
        );
    }

    #[test]
    fn permissions_from_json_refuse_everything_else() {
        let name = |name: &str| name.to_owned();
        for (text, expected) in [
            ("", PermissionsError::NotJson),
            ("contents=write", PermissionsError::NotJson),
            (r#"{"contents":"write""#, PermissionsError::NotJson),
            (r#"{"contents":"write"} {}"#, PermissionsError::NotJson),
            ("[]", PermissionsError::NotObject),
            (r#"[{"contents":"write"}]"#, PermissionsError::NotObject),
            (r#""contents""#, PermissionsError::NotObject),
            ("null", PermissionsError::NotObject),
            ("true", PermissionsError::NotObject),
            ("7", PermissionsError::NotObject),
            ("-7", PermissionsError::NotObject),
            ("7.5", PermissionsError::NotObject),
            ("{}", PermissionsError::Empty),
            (
                r#"{"contents":"admin"}"#,
                PermissionsError::BadLevel {
                    name: name("contents"),
                },
            ),
            (
                r#"{"contents":"WRITE"}"#,
                PermissionsError::BadLevel {
                    name: name("contents"),
                },
            ),
            (
                r#"{"contents":1}"#,
                PermissionsError::BadLevel {
                    name: name("contents"),
                },
            ),
            (
                r#"{"contents":null}"#,
                PermissionsError::BadLevel {
                    name: name("contents"),
                },
            ),
            (
                r#"{"contents":["write"]}"#,
                PermissionsError::BadLevel {
                    name: name("contents"),
                },
            ),
            (
                r#"{"contents":"write","contents":"read"}"#,
                PermissionsError::DuplicateName {
                    name: name("contents"),
                },
            ),
            (
                r#"{"issues":"read","contents":"write","issues":"read"}"#,
                PermissionsError::DuplicateName {
                    name: name("issues"),
                },
            ),
        ] {
            assert_eq!(Permissions::from_json(text), Err(expected), "{text}");
        }
    }

    #[test]
    fn permissions_errors_echo_no_more_than_the_name() {
        let secret = "s3cr3t-value-never-echoed";
        for text in [
            format!(r#"{{"contents":"{secret}"}}"#),
            secret.to_owned(),
            format!(r#"["{secret}"]"#),
        ] {
            let error = Permissions::from_json(&text).unwrap_err();
            assert!(!error.to_string().contains(secret), "{error}");
        }
    }
}
