//! The runner's clone of the memory store: a trusted bare store at `<runner>/memory/store.git`,
//! fetched with a `fetch` credential on `memory_store` that the daemon's session requests, and
//! read at a revision through the memory module.
//!
//! One fetch runs at a time. The lock is taken before the credential request and released only
//! when git has returned, even when the caller drops the fetch while git runs, so every head a
//! job is pinned to comes from a finished fetch. Reads and recall work on a full revision, which
//! never changes, and take no lock.
//!
//! The clone also holds the save lock, which serialises the saves' commit and bundle step
//! ([`super::save`]), and lends the save its git store and log.
//!
//! The clone writes one line to its log for each recall, with the query and the sha256 of every
//! memory returned, one for each file under `memories/` it skips, with the path and a fixed
//! class, and one for each save that pushed its branch, with the path, the file's sha256, the
//! branch and the pull request's number, or the failure that left no pull request open. No line
//! names a token or a memory's content.

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::memory::{Memory, Scope};
use mintswarm_domain::vcs::{RefOrId, Remote, Token, Vcs};
use mintswarm_proto::runner::v1::credential_request::Binding;
use mintswarm_proto::runner::v1::credential_target::Place;
use mintswarm_proto::runner::v1::{
    CredentialRequest, CredentialTarget, FetchBinding, MemoryStoreLocation, MemoryStoreTarget,
    ProbeResult,
};
use mintswarm_rules::memory::{MEMORIES_ROOT, MemoryParseError, parse, scope_path_matches};

use super::recall;
#[cfg(test)]
use super::save::SaveHook;
use crate::corpus::stored::sha256_hex;
use crate::daemon::session::{CredentialError, Session};
use crate::exec::git::{GitError, GitHostSettings, GitStore};
use crate::exec::store::MEMORY_DIR;

/// The clone's directory under [`MEMORY_DIR`].
const CLONE_DIR: &str = "store.git";

/// The remote name the fetched branch is kept under.
const REMOTE_NAME: &str = "memory";

/// The git modes of the regular files a memory is read from.
const FILE_MODES: [u32; 2] = [0o100_644, 0o100_755];

/// One memory read at a revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredMemory {
    /// Its path in the memory store.
    pub path: String,
    /// The sha256 of the file's bytes, in lower-case hexadecimal.
    pub sha256: String,
    /// The file's full text.
    pub text: String,
    /// The memory the file holds.
    pub memory: Memory,
}

/// What went wrong in the memory store's clone.
#[derive(Debug, thiserror::Error)]
pub enum StoreCloneError {
    /// The session has no facts from the plane yet.
    #[error("the session with the plane has no facts yet")]
    NotConnected,
    /// The plane's facts name no memory store.
    #[error("the project has no memory store")]
    NoMemoryStore,
    /// The fetch credential was not given.
    #[error("no fetch credential for the memory store")]
    Credential(#[source] CredentialError),
    /// The memory store's branch is not on the remote: the fetch found no such ref.
    #[error(
        "the memory store branch `{branch}` is not on the remote; run `project setup memories`"
    )]
    BranchMissing {
        /// The branch the plane's facts name.
        branch: String,
        /// The fetch's failure.
        #[source]
        source: GitError,
    },
    /// A git operation on the clone failed.
    #[error("the memory store's clone failed")]
    Git(#[source] GitError),
    /// The task that ran git did not finish.
    #[error("the memory store's fetch task did not finish: {0}")]
    Join(String),
}

/// The runner's clone of the memory store.
pub struct StoreClone {
    git: Arc<GitStore>,
    log: Mutex<Box<dyn Write + Send>>,
    fetching: Arc<tokio::sync::Mutex<()>>,
    saving: Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    save_hook: Mutex<Option<SaveHook>>,
}

impl std::fmt::Debug for StoreClone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreClone")
            .field("git", &self.git)
            .finish_non_exhaustive()
    }
}

impl StoreClone {
    /// The clone at `<runner_dir>/memory/store.git`, created empty when it is absent, fetching
    /// from and pushing to the git host `host` names with its trusted root, logging to `log`.
    /// Each of the store's [`GitStore::warnings`] is raised as a `tracing` warning.
    ///
    /// # Errors
    ///
    /// [`StoreCloneError::Git`] when the store cannot be created or is not fit to be trusted.
    pub fn open(
        runner_dir: &Path,
        git: &ProbeResult,
        host: &GitHostSettings,
        log: impl Write + Send + 'static,
    ) -> Result<StoreClone, StoreCloneError> {
        let path = runner_dir.join(MEMORY_DIR).join(CLONE_DIR);
        let mut store = if path.exists() {
            GitStore::open(&path, git)
        } else {
            GitStore::create(&path, git)
        }
        .map_err(StoreCloneError::Git)?;
        for warning in store.warnings() {
            tracing::warn!(store = %path.display(), "{warning}");
        }
        store.set_git_host(host.clone());
        Ok(StoreClone {
            git: Arc::new(store),
            log: Mutex::new(Box::new(log)),
            fetching: Arc::new(tokio::sync::Mutex::new(())),
            saving: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            save_hook: Mutex::new(None),
        })
    }

    /// The clone's git store, shared with the save's blocking tasks.
    pub(crate) fn git(&self) -> Arc<GitStore> {
        Arc::clone(&self.git)
    }

    /// The save lock, held over a save's commit and bundle step until its git ends.
    pub(crate) async fn save_lock(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.saving).lock_owned().await
    }

    /// Pauses the next save's commit and bundle task as `hook` says.
    #[cfg(test)]
    pub(crate) fn set_save_hook(&self, hook: SaveHook) {
        *self
            .save_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// The save hook set for the next save, taken.
    #[cfg(test)]
    pub(crate) fn take_save_hook(&self) -> Option<SaveHook> {
        self.save_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// The memory store's location the session's facts name.
    ///
    /// # Errors
    ///
    /// [`StoreCloneError::NotConnected`] before the session has facts, and
    /// [`StoreCloneError::NoMemoryStore`] when they name no memory store.
    pub(crate) fn location(
        &self,
        session: &Session,
    ) -> Result<MemoryStoreLocation, StoreCloneError> {
        let facts = session.facts().ok_or(StoreCloneError::NotConnected)?;
        facts
            .memory_store
            .clone()
            .ok_or(StoreCloneError::NoMemoryStore)
    }

    /// The remote the clone fetches from and the save pushes to, at `location`.
    pub(crate) fn remote(location: &MemoryStoreLocation) -> Remote {
        Remote {
            name: REMOTE_NAME.to_owned(),
            url: location.remote.clone(),
        }
    }

    /// The clone's git store, while no fetch has shared it.
    #[cfg(test)]
    pub(crate) fn git_mut(&mut self) -> &mut GitStore {
        Arc::get_mut(&mut self.git).expect("no fetch shares the store yet")
    }

    /// Fetches the memory store's branch, at the location the session's facts name, with a
    /// fetch credential the session requests; returns the commit the branch is at.
    ///
    /// One fetch runs at a time: a dropped fetch keeps the next one waiting until its git ends.
    ///
    /// # Errors
    ///
    /// [`StoreCloneError::NotConnected`] before the session has facts,
    /// [`StoreCloneError::NoMemoryStore`] when they name no memory store,
    /// [`StoreCloneError::Credential`] when the plane gives no credential,
    /// [`StoreCloneError::BranchMissing`] when the remote has no such branch, and
    /// [`StoreCloneError::Git`] or [`StoreCloneError::Join`] when the fetch fails otherwise.
    pub async fn fetch(&self, session: &Session) -> Result<RevId, StoreCloneError> {
        let guard = Arc::clone(&self.fetching).lock_owned().await;
        let location = self.location(session)?;
        let credential = session
            .credential(&memory_store_request(Binding::Fetch(FetchBinding {})))
            .await
            .map_err(StoreCloneError::Credential)?;
        let git = Arc::clone(&self.git);
        let remote = Self::remote(&location);
        let wants = [RefOrId::Ref(format!("refs/heads/{}", location.branch))];
        let branch = location.branch;
        let token = credential
            .token
            .map(|secret| secret.value)
            .unwrap_or_default();
        let fetched = tokio::task::spawn_blocking(move || {
            let report = git.fetch(&remote, &wants, Some(Token::new(&token)));
            // Released only once git has returned, whether or not the caller still waits.
            drop(guard);
            report
        })
        .await
        .map_err(|error| StoreCloneError::Join(error.to_string()))?
        .map_err(|source| {
            if source.is_missing_remote_ref() {
                StoreCloneError::BranchMissing { branch, source }
            } else {
                StoreCloneError::Git(source)
            }
        })?;
        fetched
            .refs
            .into_iter()
            .next()
            .map(|fetched| fetched.id)
            .ok_or_else(|| {
                StoreCloneError::Git(GitError::Parse {
                    command: "fetch".to_owned(),
                    detail: "no fetched ref".to_owned(),
                })
            })
    }

    /// The memory store branch's head as a revision, after a [`StoreClone::fetch`]: the
    /// revision a job is pinned to.
    ///
    /// # Errors
    ///
    /// As [`StoreClone::fetch`].
    pub async fn head(&self, session: &Session) -> Result<RevId, StoreCloneError> {
        self.fetch(session).await
    }

    /// The memories at the full revision `rev`: every regular file under `memories/` that
    /// parses as a memory and lies at its scope's path. Every other entry there, a symlink or a
    /// submodule included, is skipped and logged with its path and a fixed class, never with
    /// text from the file.
    ///
    /// # Errors
    ///
    /// [`StoreCloneError::Git`] when `rev` is not a commit in the clone or git fails.
    pub fn read_at(&self, rev: &RevId) -> Result<Vec<StoredMemory>, StoreCloneError> {
        let entries = self.git.list_tree(rev).map_err(StoreCloneError::Git)?;
        let mut memories = Vec::new();
        for entry in entries {
            if !entry.path.0.starts_with(MEMORIES_ROOT.as_bytes()) {
                continue;
            }
            if !FILE_MODES.contains(&entry.mode) {
                self.skipped(
                    &String::from_utf8_lossy(&entry.path.0),
                    "not a regular file",
                );
                continue;
            }
            let Ok(path) = String::from_utf8(entry.path.0.clone()) else {
                self.skipped(&String::from_utf8_lossy(&entry.path.0), "path is not UTF-8");
                continue;
            };
            let Some(bytes) = self
                .git
                .read_blob(rev, &entry.path)
                .map_err(StoreCloneError::Git)?
            else {
                continue;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                self.skipped(&path, "not UTF-8");
                continue;
            };
            let memory = match parse(&text) {
                Ok(memory) => memory,
                Err(error) => {
                    self.skipped(&path, &parse_class(&error));
                    continue;
                }
            };
            if !scope_path_matches(&memory.scope, &path) {
                self.skipped(&path, "path is not its scope's path");
                continue;
            }
            memories.push(StoredMemory {
                sha256: sha256_hex(&text),
                path,
                text,
                memory,
            });
        }
        Ok(memories)
    }

    /// The memories at `rev` in `scopes`, or in every scope when `scopes` is empty, that match
    /// `query`, ranked as [`recall::rank`] ranks them, at most `limit`. The recall is logged with
    /// its query and the sha256 of every memory returned.
    ///
    /// # Errors
    ///
    /// As [`StoreClone::read_at`].
    pub fn recall(
        &self,
        rev: &RevId,
        query: &str,
        scopes: &[Scope],
        limit: usize,
    ) -> Result<Vec<StoredMemory>, StoreCloneError> {
        let memories = self.read_at(rev)?;
        let found: Vec<StoredMemory> = recall::rank(&memories, query, scopes, limit)
            .into_iter()
            .cloned()
            .collect();
        let hashes: Vec<&str> = found.iter().map(|stored| stored.sha256.as_str()).collect();
        self.log(format_args!(
            "recall at {} query {query:?} returned {}: {}",
            rev.0,
            found.len(),
            hashes.join(",")
        ));
        Ok(found)
    }

    /// Logs a skipped file.
    fn skipped(&self, path: &str, class: &str) {
        self.log(format_args!("skipped memory {path:?}: {class}"));
    }

    /// Writes one log line.
    pub(crate) fn log(&self, line: std::fmt::Arguments<'_>) {
        let mut log = self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A log that cannot be written leaves the clone working.
        let _ = writeln!(log, "mintswarm-runner: {line}");
        let _ = log.flush();
    }
}

/// The class a skip line gives a file that does not parse: fixed words, with at most a key name
/// of the memory layout's own, and never text from the file.
fn parse_class(error: &MemoryParseError) -> String {
    match error {
        MemoryParseError::NoOpening => "does not open with a `---` line".to_owned(),
        MemoryParseError::NoClosing => "front matter has no closing `---` line".to_owned(),
        MemoryParseError::Yaml(_) => "front matter is not valid YAML".to_owned(),
        MemoryParseError::NotMapping => "front matter is not a mapping".to_owned(),
        MemoryParseError::UnknownKey(_) => "front matter has an unknown key".to_owned(),
        MemoryParseError::Missing(key) => format!("front matter has no `{key}`"),
        MemoryParseError::Invalid { key, .. } => format!("`{key}` has the wrong shape"),
    }
}

/// A credential request for the memory store with the intention `binding`, under no fence; the
/// session numbers it.
pub(crate) fn memory_store_request(binding: Binding) -> CredentialRequest {
    CredentialRequest {
        request_id: String::new(),
        target: Some(CredentialTarget {
            place: Some(Place::MemoryStore(MemoryStoreTarget {})),
        }),
        fence: None,
        binding: Some(binding),
    }
}
