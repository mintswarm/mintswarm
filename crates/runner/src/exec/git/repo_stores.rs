//! The runner's stores under `repos/`: one bare store per repository the plane's answer names,
//! built by [`RepoStores::ensure`] at each adoption.
//!
//! - Each code repository gets `repos/<repo-key>.git`, under the repo key the answer gives it.
//! - A location whose remote, read with [`RemoteRepository::parse`] on the runner's git host, is
//!   a code repository's, its host and `owner/name` compared ignoring ASCII case, shares that
//!   repository's store, on any ref.
//! - Any other location gets a location store under the derived key, `owner--name` in lower
//!   case ([`derived_key`]). When that key equals a code repository's repo key, ignoring ASCII
//!   case, the location gives way: it gets no store, the clash is logged, and its reads and
//!   pushes fail with [`RepoStoreError::Clash`].
//! - A location whose remote does not parse on the git host gets no store: it is logged, and
//!   its reads and pushes fail with [`RepoStoreError::Unresolved`].
//!
//! Each store records the repository it holds in the `mintswarm.repository` key of its own
//! config: the folded `host/owner/name`, or the remote's text when it does not parse.
//! [`RepoStores::ensure`] writes it when it creates a store, and into an existing store that has
//! none. A code store also records the code repository's remote, as the answer's text, in
//! `mintswarm.remote`, and its work branch in `mintswarm.work-branch`: [`RepoStores::ensure`]
//! writes both into each code store of the answer, each only when it differs from what is held,
//! and unsets both in every other `repos/<key>.git`, a store left alone under another code
//! repository's key included. A location store never has them, and displaced stores are left
//! as they are. [`held_code_stores`] lists the stores holding that record from the directory
//! alone, so `Register` and `Hello` list the code stores before any answer as after one. An existing store recorded for another repository is handled by one test, so
//! that two repositories never share one store, across answers as well as within one:
//!
//! - opened for a code repository, when the recorded repository is not a code repository of the
//!   current answer, the store gives way: it is renamed aside to `repos/<key>.git.displaced-<n>`,
//!   with the lowest `<n>` free, and the code store is created under the key; when it is one, the
//!   store is left alone and the code repository asking for the key gets no store;
//! - opened for a location, the location gives way and gets no store.
//!
//! Each of these is logged with both repositories. Stores are never deleted, displaced ones
//! included.
//!
//! [`RepoStores::fetch`] fetches a location's ref into its store, to
//! `refs/mintswarm/fetched/<role>/heads/<ref>`, and [`RepoStores::push_change_branch`] pushes a
//! change branch from the store to the location's remote. Both take the credential from the
//! caller, which requests and fences it.

use std::ffi::OsString;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_domain::hosting::RemoteRepository;
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::Location;
use mintswarm_domain::vcs::{BranchName, RefOrId, Remote, Token, Vcs};
use mintswarm_proto::runner::v1::{
    self as wire, LocationRole, ProbeResult, ProjectLocation, ProjectRepository,
};

use super::{BranchPush, GitError, GitHostSettings, GitStore, store_path};

/// The config key of a store's owner record.
const OWNER_KEY: &str = "mintswarm.repository";

/// The config key of a code store's remote, as the answer gives it.
const REMOTE_KEY: &str = "mintswarm.remote";

/// The config key of a code store's work branch.
const WORK_BRANCH_KEY: &str = "mintswarm.work-branch";

/// The suffix of a store renamed aside, before its number.
const DISPLACED: &str = ".displaced-";

/// Why a location has no store, or what went wrong reading or pushing through one.
#[derive(Debug, thiserror::Error)]
pub enum RepoStoreError {
    /// No store serves the location: the answer names no such location or repository.
    #[error("no store serves {0}")]
    NoLocation(String),
    /// The location's remote does not name a repository on the git host.
    #[error(
        "the {role} location's remote `{remote}` does not name a repository on the git host \
         {host}, so it has no store"
    )]
    Unresolved {
        /// The location's role, or the roles, joined with `and`.
        role: String,
        /// The location's remote, or the remotes, each in backticks once the text wraps them.
        remote: String,
        /// The runner's git host.
        host: String,
    },
    /// The location's derived key is held by another repository, so the location has no store.
    #[error(
        "the {role} location's repository {repository} has the store key `{key}`, which is \
         {holder}, so it has no store"
    )]
    Clash {
        /// The location's role.
        role: String,
        /// The store key both repositories would use.
        key: String,
        /// The location's repository.
        repository: String,
        /// What holds the key: a code repository's or another repository's store.
        holder: String,
    },
    /// The repository should have a store, but it could not be opened or created.
    #[error("the store of {what} is unavailable: {reason}")]
    Unavailable {
        /// The repository or location.
        what: String,
        /// Why.
        reason: String,
    },
    /// A git command on the store failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// A code repository's store, as [`RepoStores::code_stores`] lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeStore {
    /// The repository's repo key.
    pub repo_key: RepoKey,
    /// The repository the store records.
    pub repository: String,
    /// The store's directory.
    pub path: PathBuf,
}

/// A code store the runner directory holds, as [`held_code_stores`] lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldCodeStore {
    /// The store's key, its directory `repos/<repo-key>.git`.
    pub repo_key: RepoKey,
    /// The code repository's remote, as the answer that recorded it gave it.
    pub remote: String,
    /// The code repository's work branch.
    pub work_branch: String,
    /// The commit of the store's `refs/heads/<work branch>`, or empty when it has none.
    pub work_branch_head: String,
}

impl HeldCodeStore {
    /// The store as `Hello` lists it.
    pub fn hello_repository(&self) -> wire::HelloRepository {
        wire::HelloRepository {
            repo_key: self.repo_key.to_string(),
            remote: self.remote.clone(),
            work_branch_head: self.work_branch_head.clone(),
        }
    }

    /// The store as `Register` lists it.
    pub fn register_repository(&self) -> wire::Repository {
        wire::Repository {
            repo_key: self.repo_key.to_string(),
            remote: self.remote.clone(),
        }
    }
}

/// One store of the set.
#[derive(Debug)]
struct Held {
    /// The store's key: its directory is `repos/<key>.git`.
    key: RepoKey,
    /// The repository it records.
    repository: String,
    store: GitStore,
}

/// One code repository of the answer.
#[derive(Debug)]
struct Code {
    /// The repo key, as the answer gives it.
    key: String,
    /// The repository, as its owner record holds it.
    identity: String,
    /// The remote, parsed on the git host.
    parsed: Option<RemoteRepository>,
    /// Its store in [`RepoStores::stores`], or why it has none.
    store: Result<usize, String>,
}

/// How a location is served.
#[derive(Debug)]
enum Serving {
    /// Through this store of [`RepoStores::stores`].
    Store(usize),
    /// Not: its key is held by another repository.
    Clash { key: String, holder: String },
    /// Not: its remote does not parse on the git host.
    Unresolved,
    /// Not: its store could not be opened or created.
    Unavailable(String),
}

/// One location of the answer.
#[derive(Debug)]
struct Located {
    role: LocationRole,
    location: ProjectLocation,
    parsed: Option<RemoteRepository>,
    serving: Serving,
}

/// The runner's stores of the repositories one answer names; see the module.
#[derive(Debug)]
pub struct RepoStores {
    host: GitHostSettings,
    stores: Vec<Held>,
    code: Vec<Code>,
    locations: Vec<Located>,
}

/// The derived key of the location repository `owner/name`: `owner--name` in ASCII lower case,
/// or `None` when that is not a repo key.
pub fn derived_key(repository: &str) -> Option<RepoKey> {
    let (owner, name) = repository.split_once('/')?;
    RepoKey::new(format!("{owner}--{name}").to_ascii_lowercase()).ok()
}

/// The name of a location's role: `definitions` or `settings`.
pub fn role_name(role: LocationRole) -> &'static str {
    match role {
        LocationRole::Definitions => "definitions",
        LocationRole::Settings => "settings",
        LocationRole::Unspecified => "unspecified",
    }
}

/// The repository `parsed` names on `host`, folded, or `remote` when it does not parse: what an
/// owner record holds.
fn identity(host: &GitHostSettings, parsed: Option<&RemoteRepository>, remote: &str) -> String {
    match parsed {
        Some(parsed) => format!("{}/{}", host.host, parsed.repository).to_ascii_lowercase(),
        None => remote.to_owned(),
    }
}

/// Writes one `mintswarm-runner: stores:` line to `log`; a log that cannot be written is ignored.
fn note(log: &mut dyn Write, args: fmt::Arguments<'_>) {
    let _ = writeln!(log, "mintswarm-runner: stores: {args}");
}

/// The value of `key` in the local config of `store`, or `None` when it is not set.
fn read_key(store: &GitStore, key: &str) -> Result<Option<String>, GitError> {
    let output = store.output(store.command(["config", "--local", "--get", key]), "config")?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(output.stdout.trim_ascii_end()).into_owned(),
        )),
        Some(1) => Ok(None),
        _ => Err(super::env::failure("config", &output)),
    }
}

/// Sets `key` to `value` in the local config of `store`.
fn write_key(store: &GitStore, key: &str, value: &str) -> Result<(), GitError> {
    store.git(["config", "--local", key, value]).map(drop)
}

/// Unsets `key` in the local config of `store`; a key that is not set is left so.
fn unset_key(store: &GitStore, key: &str) -> Result<(), GitError> {
    let output = store.output(
        store.command(["config", "--local", "--unset-all", key]),
        "config",
    )?;
    match output.status.code() {
        // 5: the key is not set.
        Some(0 | 5) => Ok(()),
        _ => Err(super::env::failure("config", &output)),
    }
}

/// The repository the store at `store` records, or `None` when it has no record.
fn read_record(store: &GitStore) -> Result<Option<String>, GitError> {
    read_key(store, OWNER_KEY)
}

/// Records `repository` as what `store` holds.
fn write_record(store: &GitStore, repository: &str) -> Result<(), GitError> {
    write_key(store, OWNER_KEY, repository)
}

/// Records `repository`'s remote and work branch in its code store `store`, each only when it
/// differs from what is held; a write that fails is logged, and the store is still served.
fn write_code_record(store: &GitStore, repository: &ProjectRepository, log: &mut dyn Write) {
    for (key, value) in [
        (REMOTE_KEY, repository.remote.as_str()),
        (WORK_BRANCH_KEY, repository.work_branch.as_str()),
    ] {
        let written = read_key(store, key).and_then(|held| {
            if held.as_deref() == Some(value) {
                Ok(())
            } else {
                write_key(store, key, value)
            }
        });
        if let Err(error) = written {
            note(
                log,
                format_args!(
                    "the store {} cannot record `{key}` of the code repository `{}`: {error}",
                    store.path().display(),
                    repository.repo_key
                ),
            );
        }
    }
}

/// The keys of the stores `repos/<key>.git` under `runner_dir`, in no order; displaced stores
/// and names that are not a repo key followed by `.git` are skipped. A missing `repos/` holds
/// none, and one that cannot be read is logged and holds none.
fn store_keys(runner_dir: &Path, log: &mut dyn Write) -> Vec<RepoKey> {
    let repos = runner_dir.join(crate::exec::store::REPOS_DIR);
    let entries = match std::fs::read_dir(&repos) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            note(
                log,
                format_args!("cannot read {}: {error}", repos.display()),
            );
            return Vec::new();
        }
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let stem = name.to_str()?.strip_suffix(".git")?;
            RepoKey::new(stem.to_owned()).ok()
        })
        .collect()
}

/// The code stores `runner_dir` holds, each with the remote and work branch it records and the
/// head of its work branch, sorted by repo key: every `repos/<key>.git` holding a
/// `mintswarm.remote` record, which [`RepoStores::ensure`] writes only into the code stores of
/// the latest answer, so a location store of a separate repository is held but never listed.
/// Stores are opened with the `tool.git` probe result `git`. A missing `repos/` lists none
/// without running git, and a store that cannot be opened or read is logged to `log` and
/// skipped.
pub fn held_code_stores(
    runner_dir: &Path,
    git: &ProbeResult,
    log: &mut dyn Write,
) -> Vec<HeldCodeStore> {
    let mut held: Vec<HeldCodeStore> = store_keys(runner_dir, log)
        .into_iter()
        .filter_map(|key| {
            let path = store_path(runner_dir, &key);
            match held_code_store(&path, key, git) {
                Ok(store) => store,
                Err(error) => {
                    note(
                        log,
                        format_args!(
                            "the store {} is not listed: it cannot be read: {error}",
                            path.display()
                        ),
                    );
                    None
                }
            }
        })
        .collect();
    held.sort_by(|a, b| a.repo_key.cmp(&b.repo_key));
    held
}

/// The code store at `path`, keyed `key`, or `None` when it holds no code-store record.
fn held_code_store(
    path: &Path,
    key: RepoKey,
    git: &ProbeResult,
) -> Result<Option<HeldCodeStore>, GitError> {
    let store = GitStore::open(path, git)?;
    let Some(remote) = read_key(&store, REMOTE_KEY)? else {
        return Ok(None);
    };
    let work_branch = read_key(&store, WORK_BRANCH_KEY)?.unwrap_or_default();
    let work_branch_head = if work_branch.is_empty() {
        String::new()
    } else {
        let refname = format!("refs/heads/{work_branch}");
        let output = store.output(
            store.command(["rev-parse", "--verify", "--quiet", refname.as_str()]),
            "rev-parse",
        )?;
        match output.status.code() {
            Some(0) => String::from_utf8_lossy(output.stdout.trim_ascii()).into_owned(),
            Some(1) => String::new(),
            _ => return Err(super::env::failure("rev-parse", &output)),
        }
    };
    Ok(Some(HeldCodeStore {
        repo_key: key,
        remote,
        work_branch,
        work_branch_head,
    }))
}

/// The first free `<path>.displaced-<n>`, from 1.
fn displaced_path(path: &Path) -> PathBuf {
    (1u32..)
        .map(|n| {
            let mut name = OsString::from(path.as_os_str());
            name.push(format!("{DISPLACED}{n}"));
            PathBuf::from(name)
        })
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
        .unwrap_or_else(|| path.to_owned())
}

/// What opening a store for a repository came to.
enum Opened {
    /// The store, recorded for the repository.
    Store(Box<GitStore>),
    /// An existing store recorded for another repository, which is left as it is.
    Recorded(String),
}

/// Opens the store at `path` for `repository`, or creates it, writing its record when it has
/// none. An existing store recorded for another repository is [`Opened::Recorded`].
fn open_or_create(
    path: &Path,
    git: &ProbeResult,
    host: &GitHostSettings,
    repository: &str,
) -> Result<Opened, GitError> {
    let mut store = if std::fs::symlink_metadata(path).is_ok() {
        let store = GitStore::open(path, git)?;
        match read_record(&store)? {
            Some(recorded) if recorded == repository => store,
            Some(recorded) => return Ok(Opened::Recorded(recorded)),
            None => {
                write_record(&store, repository)?;
                store
            }
        }
    } else {
        let store = GitStore::create(path, git)?;
        write_record(&store, repository)?;
        store
    };
    store.set_git_host(host.clone());
    Ok(Opened::Store(Box::new(store)))
}

impl RepoStores {
    /// The stores of `repositories` and of the `definitions` and `settings` locations under
    /// `runner_dir`, opened or created with the `tool.git` probe result `git` and set to reach
    /// `host`; see the module for the rules. Nothing here fails: each repository or location
    /// left without a store is logged to `log` and answers its reads and pushes with the reason.
    pub fn ensure(
        runner_dir: &Path,
        git: &ProbeResult,
        host: &GitHostSettings,
        repositories: &[ProjectRepository],
        definitions: Option<&ProjectLocation>,
        settings: Option<&ProjectLocation>,
        log: &mut dyn Write,
    ) -> RepoStores {
        let mut set = RepoStores {
            host: host.clone(),
            stores: Vec::new(),
            code: Vec::new(),
            locations: Vec::new(),
        };
        let parsed: Vec<Option<RemoteRepository>> = repositories
            .iter()
            .map(|repository| RemoteRepository::parse(&repository.remote, &host.host))
            .collect();
        let identities: Vec<String> = repositories
            .iter()
            .zip(&parsed)
            .map(|(repository, parsed)| identity(host, parsed.as_ref(), &repository.remote))
            .collect();
        for ((repository, parsed), identity) in repositories.iter().zip(parsed).zip(&identities) {
            let store = set.ensure_code(runner_dir, git, repository, identity, &identities, log);
            set.code.push(Code {
                key: repository.repo_key.clone(),
                identity: identity.clone(),
                parsed,
                store,
            });
        }
        for (role, location) in [
            (LocationRole::Definitions, definitions),
            (LocationRole::Settings, settings),
        ] {
            if let Some(location) = location {
                set.ensure_location(runner_dir, git, role, location, log);
            }
        }
        set.clear_code_records(runner_dir, git, log);
        set
    }

    /// Unsets the code-store record of every `repos/<key>.git` under `runner_dir` that is not a
    /// code store of this set, logging each store that loses it.
    fn clear_code_records(&self, runner_dir: &Path, git: &ProbeResult, log: &mut dyn Write) {
        let code = self.code_stores();
        for key in store_keys(runner_dir, log) {
            if code
                .iter()
                .any(|store| store.repo_key.as_str().eq_ignore_ascii_case(key.as_str()))
            {
                continue;
            }
            let path = store_path(runner_dir, &key);
            let cleared = GitStore::open(&path, git).and_then(|store| {
                if read_key(&store, REMOTE_KEY)?.is_none() {
                    return Ok(false);
                }
                unset_key(&store, REMOTE_KEY)?;
                unset_key(&store, WORK_BRANCH_KEY)?;
                Ok(true)
            });
            match cleared {
                Ok(false) => {}
                Ok(true) => note(
                    log,
                    format_args!(
                        "the store {} is no longer a code store: its code-store record is cleared",
                        path.display()
                    ),
                ),
                Err(error) => note(
                    log,
                    format_args!(
                        "the store {} may still be listed as a code store: its code-store record \
                         cannot be cleared: {error}",
                        path.display()
                    ),
                ),
            }
        }
    }

    /// The store of one code repository, `identity` its owner record and `identities` those of
    /// every code repository of the answer; its index in [`RepoStores::stores`] or why it has
    /// none.
    fn ensure_code(
        &mut self,
        runner_dir: &Path,
        git: &ProbeResult,
        repository: &ProjectRepository,
        identity: &str,
        identities: &[String],
        log: &mut dyn Write,
    ) -> Result<usize, String> {
        let key = match RepoKey::new(repository.repo_key.clone()) {
            Ok(key) => key,
            Err(error) => {
                note(
                    log,
                    format_args!("the code repository {identity} is skipped: {error}"),
                );
                return Err(error.to_string());
            }
        };
        if let Some(held) = self.held(&key) {
            let why = format!(
                "its repo key `{key}` is already the store of {}",
                held.repository
            );
            note(
                log,
                format_args!("the code repository {identity} is skipped: {why}"),
            );
            return Err(why);
        }
        let path = store_path(runner_dir, &key);
        let unavailable = |error: GitError, log: &mut dyn Write| {
            note(
                log,
                format_args!(
                    "the store {} of the code repository {identity} is unavailable: {error}",
                    path.display()
                ),
            );
            error.to_string()
        };
        let store = match open_or_create(&path, git, &self.host, identity) {
            Ok(Opened::Store(store)) => *store,
            Ok(Opened::Recorded(recorded)) if identities.contains(&recorded) => {
                let why = format!(
                    "the store {} holds the code repository {recorded}",
                    path.display()
                );
                note(
                    log,
                    format_args!(
                        "the code repository {identity} has no store under its repo key `{key}`: \
                         {why}, which is left alone"
                    ),
                );
                return Err(why);
            }
            Ok(Opened::Recorded(recorded)) => {
                let aside = displaced_path(&path);
                if let Err(source) = std::fs::rename(&path, &aside) {
                    let error = GitError::Io {
                        context: format!("cannot move {} aside", path.display()),
                        source,
                    };
                    return Err(unavailable(error, log));
                }
                note(
                    log,
                    format_args!(
                        "the store {} of {recorded} gives way to the code repository {identity} \
                         and is now {}",
                        path.display(),
                        aside.display()
                    ),
                );
                match open_or_create(&path, git, &self.host, identity) {
                    Ok(Opened::Store(store)) => *store,
                    Ok(Opened::Recorded(recorded)) => {
                        return Err(format!("the store {} holds {recorded}", path.display()));
                    }
                    Err(error) => return Err(unavailable(error, log)),
                }
            }
            Err(error) => return Err(unavailable(error, log)),
        };
        write_code_record(&store, repository, log);
        self.stores.push(Held {
            key,
            repository: identity.to_owned(),
            store,
        });
        Ok(self.stores.len() - 1)
    }

    /// Adds the location of `role` to the set, with the store that serves it or why none does.
    fn ensure_location(
        &mut self,
        runner_dir: &Path,
        git: &ProbeResult,
        role: LocationRole,
        location: &ProjectLocation,
        log: &mut dyn Write,
    ) {
        let name = role_name(role);
        let parsed = RemoteRepository::parse(&location.remote, &self.host.host);
        let serving = match &parsed {
            None => {
                note(
                    log,
                    format_args!(
                        "the {name} location's remote `{}` does not name a repository on the git \
                         host {}, so it has no store",
                        location.remote, self.host.host
                    ),
                );
                Serving::Unresolved
            }
            Some(repository) => self.serve_location(runner_dir, git, name, repository, log),
        };
        self.locations.push(Located {
            role,
            location: location.clone(),
            parsed,
            serving,
        });
    }

    /// How the location of role `name` in `repository` is served.
    fn serve_location(
        &mut self,
        runner_dir: &Path,
        git: &ProbeResult,
        name: &str,
        repository: &RemoteRepository,
        log: &mut dyn Write,
    ) -> Serving {
        let identity = identity(&self.host, Some(repository), "");
        if let Some(code) = self.code.iter().find(|code| {
            code.parsed
                .as_ref()
                .is_some_and(|parsed| parsed.matches(repository.host, &repository.repository))
        }) {
            return match &code.store {
                Ok(index) => Serving::Store(*index),
                Err(why) => Serving::Unavailable(format!(
                    "the code repository `{}` it is on has no store: {why}",
                    code.key
                )),
            };
        }
        let Some(key) = derived_key(&repository.repository) else {
            let why = format!("`{}` gives no store key", repository.repository);
            note(log, format_args!("the {name} location has no store: {why}"));
            return Serving::Unavailable(why);
        };
        if let Some(code) = self
            .code
            .iter()
            .find(|code| code.key.eq_ignore_ascii_case(key.as_str()))
        {
            let holder = format!(
                "the repo key `{}` of the code repository {}",
                code.key, code.identity
            );
            note(
                log,
                format_args!(
                    "the {name} location's repository {identity} has the store key `{key}`, \
                     which is {holder}, so it has no store"
                ),
            );
            return Serving::Clash {
                key: key.to_string(),
                holder,
            };
        }
        if let Some(index) = self
            .stores
            .iter()
            .position(|held| held.key.as_str().eq_ignore_ascii_case(key.as_str()))
        {
            let held = &self.stores[index];
            if held.repository == identity {
                return Serving::Store(index);
            }
            let holder = format!("the store of {}", held.repository);
            note(
                log,
                format_args!(
                    "the {name} location's repository {identity} has the store key `{key}`, \
                     which is {holder}, so it has no store"
                ),
            );
            return Serving::Clash {
                key: key.to_string(),
                holder,
            };
        }
        let path = store_path(runner_dir, &key);
        match open_or_create(&path, git, &self.host, &identity) {
            Ok(Opened::Store(store)) => {
                self.stores.push(Held {
                    key,
                    repository: identity,
                    store: *store,
                });
                Serving::Store(self.stores.len() - 1)
            }
            Ok(Opened::Recorded(recorded)) => {
                let holder = format!("the store {} of {recorded}", path.display());
                note(
                    log,
                    format_args!(
                        "the {name} location's repository {identity} has the store key `{key}`, \
                         which is {holder}, so it has no store"
                    ),
                );
                Serving::Clash {
                    key: key.to_string(),
                    holder,
                }
            }
            Err(error) => {
                note(
                    log,
                    format_args!(
                        "the store {} of the {name} location is unavailable: {error}",
                        path.display()
                    ),
                );
                Serving::Unavailable(error.to_string())
            }
        }
    }

    /// The store keyed `key`, ignoring ASCII case.
    fn held(&self, key: &RepoKey) -> Option<&Held> {
        self.stores
            .iter()
            .find(|held| held.key.as_str().eq_ignore_ascii_case(key.as_str()))
    }

    /// The store of the location `located`, or why it has none.
    fn serve(&self, located: &Located) -> Result<&GitStore, RepoStoreError> {
        let name = role_name(located.role);
        let repository = || {
            located.parsed.as_ref().map_or_else(
                || located.location.remote.clone(),
                |parsed| identity(&self.host, Some(parsed), ""),
            )
        };
        match &located.serving {
            Serving::Store(index) => Ok(&self.stores[*index].store),
            Serving::Clash { key, holder } => Err(RepoStoreError::Clash {
                role: name.to_owned(),
                key: key.clone(),
                repository: repository(),
                holder: holder.clone(),
            }),
            Serving::Unresolved => Err(RepoStoreError::Unresolved {
                role: name.to_owned(),
                remote: located.location.remote.clone(),
                host: self.host.host.to_string(),
            }),
            Serving::Unavailable(reason) => Err(RepoStoreError::Unavailable {
                what: format!("the {name} location"),
                reason: reason.clone(),
            }),
        }
    }

    /// The location of `role` in the answer.
    fn located(&self, role: LocationRole) -> Result<&Located, RepoStoreError> {
        self.locations
            .iter()
            .find(|located| located.role == role)
            .ok_or_else(|| RepoStoreError::NoLocation(format!("the {} location", role_name(role))))
    }

    /// The store that holds the domain location `location`: a code repository's or a location
    /// store, matched by host and `owner/name` ignoring ASCII case, on any ref.
    ///
    /// # Errors
    ///
    /// [`RepoStoreError::Clash`] or [`RepoStoreError::Unavailable`] for a location of the answer
    /// that has no store, [`RepoStoreError::Unresolved`] for one whose ref and path are those of
    /// a location whose remote does not parse, and [`RepoStoreError::NoLocation`] for a location
    /// no answer names.
    pub fn store_for(&self, location: &Location) -> Result<&GitStore, RepoStoreError> {
        let same = |parsed: &Option<RemoteRepository>| {
            parsed
                .as_ref()
                .is_some_and(|parsed| parsed.matches(location.host, &location.repository))
        };
        if let Some(code) = self.code.iter().find(|code| same(&code.parsed)) {
            return match &code.store {
                Ok(index) => Ok(&self.stores[*index].store),
                Err(reason) => Err(RepoStoreError::Unavailable {
                    what: format!("the code repository `{}`", code.key),
                    reason: reason.clone(),
                }),
            };
        }
        if let Some(located) = self.locations.iter().find(|located| same(&located.parsed)) {
            return self.serve(located);
        }
        let unresolved: Vec<&Located> = self
            .locations
            .iter()
            .filter(|located| {
                matches!(located.serving, Serving::Unresolved)
                    && located.location.git_ref == location.git_ref.0
                    && located.location.path == location.path
            })
            .collect();
        match unresolved.as_slice() {
            [] => Err(RepoStoreError::NoLocation(format!(
                "{} on `{}`",
                location.repository, location.git_ref.0
            ))),
            [one] => self.serve(one),
            many => Err(RepoStoreError::Unresolved {
                role: many
                    .iter()
                    .map(|located| role_name(located.role))
                    .collect::<Vec<_>>()
                    .join(" and "),
                remote: many
                    .iter()
                    .map(|located| located.location.remote.as_str())
                    .collect::<Vec<_>>()
                    .join("`, `"),
                host: self.host.host.to_string(),
            }),
        }
    }

    /// The roles of the answer's locations that have a store, in the order definitions,
    /// settings.
    pub fn served_roles(&self) -> Vec<LocationRole> {
        self.locations
            .iter()
            .filter(|located| matches!(located.serving, Serving::Store(_)))
            .map(|located| located.role)
            .collect()
    }

    /// The remote of the location of `role`, named by the role.
    fn remote(located: &Located) -> Remote {
        Remote {
            name: role_name(located.role).to_owned(),
            url: located.location.remote.clone(),
        }
    }

    /// Fetches the ref of the location of `role` into its store, to
    /// `refs/mintswarm/fetched/<role>/heads/<ref>`, with `token`; blocks until git ends, and
    /// gives the commit the ref is at.
    ///
    /// # Errors
    ///
    /// The errors of [`RepoStores::store_for`] for a location with no store, and
    /// [`RepoStoreError::Git`] when the fetch fails.
    pub fn fetch(&self, role: LocationRole, token: Token<'_>) -> Result<RevId, RepoStoreError> {
        let located = self.located(role)?;
        let store = self.serve(located)?;
        let wants = [RefOrId::Ref(format!(
            "refs/heads/{}",
            located.location.git_ref
        ))];
        let report = store.fetch(&Self::remote(located), &wants, Some(token))?;
        report
            .refs
            .into_iter()
            .next()
            .map(|fetched| fetched.id)
            .ok_or_else(|| {
                RepoStoreError::Git(GitError::Parse {
                    command: "fetch".to_owned(),
                    detail: "no fetched ref".to_owned(),
                })
            })
    }

    /// Pushes the commit `rev` of the store of the location of `role` to the change branch
    /// `branch` on the location's remote, with `token`, as [`GitStore::push_branch`] does: with
    /// `--force-with-lease` at `lease` when given, and otherwise only as a fast-forward.
    ///
    /// # Errors
    ///
    /// The errors of [`RepoStores::store_for`] for a location with no store, and
    /// [`RepoStoreError::Git`] when the push fails.
    pub fn push_change_branch(
        &self,
        role: LocationRole,
        branch: &BranchName,
        rev: &RevId,
        lease: Option<&RevId>,
        token: Token<'_>,
    ) -> Result<BranchPush, RepoStoreError> {
        let located = self.located(role)?;
        let store = self.serve(located)?;
        Ok(store.push_branch(branch, rev, lease, &Self::remote(located), token)?)
    }

    /// The code repositories' stores, in the answer's order, each with its repo key.
    pub fn code_stores(&self) -> Vec<CodeStore> {
        self.code
            .iter()
            .filter_map(|code| code.store.as_ref().ok())
            .map(|index| {
                let held = &self.stores[*index];
                CodeStore {
                    repo_key: held.key.clone(),
                    repository: held.repository.clone(),
                    path: held.store.path().to_owned(),
                }
            })
            .collect()
    }
}
