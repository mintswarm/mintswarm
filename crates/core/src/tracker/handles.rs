//! The handle registry (design #900, §9.2 layer 1): one project's trackers by tracker key,
//! built from its project record, each with its role and, where one was built, its handle.
//!
//! - [`TrackerHandles::tracking`] is the one way to a write-capable tracker. A source tracker's
//!   key gives [`SourceWriteRefused`], whether or not its handle was built, so no write path
//!   that resolves through it can reach a source.
//! - [`TrackerHandles::source`] gives the read-only [`SourceTracker`] of any tracker with a
//!   handle.
//!
//! This module holds the only builders of write-capable trackers and keeper clients:
//! [`github_tracker`], [`keeper_client`] and [`keeper_client_from_config`]. The constructors they
//! call, [`GitHubTracker::new`], [`KeeperClient::new`] and [`KeeperClient::with_tokens`], are
//! `pub(crate)` and take a [`RegistryKey`], whose private field only this module fills, so no
//! other module, and no other crate, can build one. Each builder gives its client its own
//! repository with the project's [`ResolvedSources`], which only
//! [`resolve`](super::sources::resolve) builds, so every text the client writes is neutralised
//! for the project (design #900, §9.2 layer 3).
//!
//! Another crate can name none of the constructors:
//!
//! ```compile_fail
//! let _ = mintswarm_core::tracker::github::GitHubTracker::<mintswarm_github::TokenClient>::new;
//! ```
//!
//! ```compile_fail
//! let _ = mintswarm_core::keeper_client::KeeperClient::new;
//! ```
//!
//! ```compile_fail
//! let _ = mintswarm_core::keeper_client::KeeperClient::with_tokens;
//! ```
//!
//! nor make the key:
//!
//! ```compile_fail
//! let _ = mintswarm_core::tracker::handles::RegistryKey(());
//! ```

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::Arc;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::TrackerKey;
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::tracker::{Login, SourceTracker, SourceWriteRefused};
use mintswarm_github::{ClientError, KeyStoreEnv, KeyStoreError, RetryPolicy, TokenClient};

use crate::keeper_client::{KeeperClient, KeeperError};
use crate::mint::MintSource;
use crate::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use crate::tracker::sources::{LandingRefs, RecordSources, ResolvedSources};

/// The passkey of the write-capable constructors: its private field only this module fills, so
/// only this module's builders can call them.
#[derive(Clone, Copy, Debug)]
pub struct RegistryKey(());

/// The write-capable GitHub tracker for `owner/repo`, with tokens from `tokens` and the
/// `clients`, which must be bound to the same repository, neutralising every text it writes with
/// `sources`. A name that is not `owner/name` is [`ClientError::InvalidName`].
pub fn github_tracker<T: InstallationTokens>(
    owner: &str,
    repo: &str,
    tokens: T,
    clients: GitHubClients,
    sources: &ResolvedSources,
) -> Result<GitHubTracker<T>, ClientError> {
    let landing = LandingRefs::new(owner, repo, sources)?;
    Ok(GitHubTracker::new(
        RegistryKey(()),
        owner,
        repo,
        tokens,
        clients,
        landing,
    ))
}

/// The keeper's client for `owner/repo` on the API at `api_base`, retrying with `retry`, minting
/// with the shared `tokens` as the keeper App `app_id` whose bot login is `bot`, releasing the
/// assignments of `own_logins`, and neutralising every text it writes with `sources`, as
/// [`KeeperClient::with_tokens`] builds it.
#[expect(
    clippy::too_many_arguments,
    reason = "the repository, the API, the shared token client, the App's identity and the \
              sources are each given, as no config is read here"
)]
pub fn keeper_client(
    owner: &str,
    repo: &str,
    api_base: &str,
    retry: RetryPolicy,
    tokens: Arc<TokenClient>,
    app_id: u64,
    bot: Login,
    own_logins: Vec<Login>,
    sources: &ResolvedSources,
) -> Result<KeeperClient, KeeperError> {
    let landing = LandingRefs::new(owner, repo, sources)?;
    KeeperClient::with_tokens(
        RegistryKey(()),
        owner,
        repo,
        api_base,
        retry,
        tokens,
        app_id,
        bot,
        own_logins,
        landing,
    )
}

/// The keeper's client for `owner/repo` on GitHub at `source`, with a token client of its own
/// from the keeper's checked App config, as [`KeeperClient::new`] builds it: `lookup` reads the
/// environment and `key_env` is the key store's. The sources `record` names are resolved with
/// the keeper's token client, reading parents only when there is a source; a failed read is
/// [`KeeperError::Sources`], with nothing written.
pub async fn keeper_client_from_config(
    owner: &str,
    repo: &str,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    record: &RecordSources,
) -> Result<KeeperClient, KeeperError> {
    KeeperClient::new(
        RegistryKey(()),
        owner,
        repo,
        source,
        lookup,
        key_env,
        record,
    )
    .await
}

/// Why [`TrackerHandles::tracking`] gave no write handle.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrackingError {
    /// The key is a source tracker's: mintswarm never writes to it.
    #[error(transparent)]
    Refused(#[from] SourceWriteRefused),
    /// The record names no tracker under the key, or names a tracking tracker whose handle was
    /// not built.
    #[error("no tracker handle under the key `{0}`")]
    Unknown(TrackerKey),
}

/// One tracker of the registry: where it is, its role and its handle, when one was built.
#[derive(Debug)]
struct Entry<T> {
    kind: Host,
    locator: String,
    role: TrackerRole,
    handle: Option<Arc<T>>,
}

/// One project's trackers by tracker key, each with its role and an optional handle.
#[derive(Debug)]
pub struct TrackerHandles<T> {
    entries: BTreeMap<TrackerKey, Entry<T>>,
}

impl<T> TrackerHandles<T> {
    /// The registry of `entries`, each a key, a role and a handle where one was built, all on
    /// GitHub with no locator: [`TrackerHandles::key_for`] matches none of them.
    pub fn new(
        entries: impl IntoIterator<Item = (TrackerKey, TrackerRole, Option<Arc<T>>)>,
    ) -> Self {
        TrackerHandles {
            entries: entries
                .into_iter()
                .map(|(key, role, handle)| {
                    let entry = Entry {
                        kind: Host::Github,
                        locator: String::new(),
                        role,
                        handle,
                    };
                    (key, entry)
                })
                .collect(),
        }
    }

    /// The registry of a project record's `trackers`. `build` gives each tracker's handle;
    /// `None`, for a kind it cannot build or a failed build, keeps the tracker's role with no
    /// handle.
    pub fn from_trackers(
        trackers: &[Tracker],
        mut build: impl FnMut(&Tracker) -> Option<Arc<T>>,
    ) -> Self {
        TrackerHandles {
            entries: trackers
                .iter()
                .map(|tracker| {
                    let entry = Entry {
                        kind: tracker.kind,
                        locator: tracker.locator.clone(),
                        role: tracker.role,
                        handle: build(tracker),
                    };
                    (tracker.tracker_key.clone(), entry)
                })
                .collect(),
        }
    }

    /// The write-capable handle of the tracking tracker `key`. A source tracker's key is
    /// refused with [`SourceWriteRefused`], with or without a handle; a key the record lacks,
    /// or a tracking tracker with no handle, is [`TrackingError::Unknown`].
    pub fn tracking(&self, key: &TrackerKey) -> Result<Arc<T>, TrackingError> {
        let Some(entry) = self.entries.get(key) else {
            return Err(TrackingError::Unknown(key.clone()));
        };
        match entry.role {
            TrackerRole::Source => Err(SourceWriteRefused::new(key.clone()).into()),
            TrackerRole::Tracking => entry
                .handle
                .clone()
                .ok_or_else(|| TrackingError::Unknown(key.clone())),
        }
    }

    /// The read-only handle of the tracker `key`, of either role; `None` when the tracker has no
    /// handle.
    pub fn source(&self, key: &TrackerKey) -> Option<SourceTracker<T>> {
        let handle = self.entries.get(key)?.handle.clone()?;
        Some(SourceTracker::new(handle))
    }

    /// The key of the tracker on `host` at `locator`, such as `owner/name`, ignoring ASCII case.
    pub fn key_for(&self, host: Host, locator: &str) -> Option<&TrackerKey> {
        self.entries
            .iter()
            .find(|(_, entry)| entry.kind == host && entry.locator.eq_ignore_ascii_case(locator))
            .map(|(key, _)| key)
    }
}
