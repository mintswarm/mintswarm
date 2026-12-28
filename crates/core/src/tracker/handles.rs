//! The handle registry (design #900, §9.2 layer 1): one project's trackers by tracker key,
//! built from its project record, each with its role and, where one was built, its handle.
//!
//! - [`TrackerHandles::tracking`] is the one way to a write-capable tracker. A source tracker's
//!   key gives [`SourceWriteRefused`], whether or not its handle was built, so no write path
//!   that resolves through it can reach a source.
//! - [`TrackerHandles::source`] gives the read-only [`SourceTracker`] of any tracker with a
//!   handle.

use std::collections::BTreeMap;
use std::sync::Arc;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::TrackerKey;
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::tracker::{SourceTracker, SourceWriteRefused};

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

    /// The role of the tracker `key`, when the record names it.
    pub fn role(&self, key: &TrackerKey) -> Option<TrackerRole> {
        self.entries.get(key).map(|entry| entry.role)
    }

    /// The key of the tracker on `host` at `locator`, such as `owner/name`, ignoring ASCII case.
    pub fn key_for(&self, host: Host, locator: &str) -> Option<&TrackerKey> {
        self.entries
            .iter()
            .find(|(_, entry)| entry.kind == host && entry.locator.eq_ignore_ascii_case(locator))
            .map(|(key, _)| key)
    }
}
