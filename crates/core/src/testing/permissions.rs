//! A scripted [`PermissionSource`] for tests: each login's permission as the test sets it,
//! unknown for any other, with a count of the lookups made and an optional delay before each
//! answer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::Tracker;
use mintswarm_domain::tracker::{Login, RepoRole};

use crate::trust_permissions::{PermissionLookup, PermissionSource};

/// The permissions a test scripts, by login in ASCII lower case, whatever the project and
/// tracker. A clone shares the script and the count.
#[derive(Debug, Clone, Default)]
pub struct FakePermissions {
    roles: Arc<Mutex<HashMap<String, Option<RepoRole>>>>,
    calls: Arc<AtomicUsize>,
    delay: Option<Duration>,
}

impl FakePermissions {
    /// A source that answers unknown for everyone.
    pub fn new() -> Self {
        Self::default()
    }

    /// The source answering `role` for `login`, `None` for unknown.
    #[must_use]
    pub fn with(self, login: &str, role: Option<RepoRole>) -> Self {
        self.roles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(login.to_ascii_lowercase(), role);
        self
    }

    /// The source waiting `delay` before each answer.
    #[must_use]
    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// How many lookups were made.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// The source as a shared [`PermissionSource`].
    pub fn shared(&self) -> Arc<dyn PermissionSource> {
        Arc::new(self.clone())
    }
}

impl PermissionSource for FakePermissions {
    fn permission<'a>(
        &'a self,
        _project: &'a ProjectId,
        _tracker: &'a Tracker,
        login: &'a Login,
    ) -> PermissionLookup<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            self.roles
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&login.0.to_ascii_lowercase())
                .copied()
                .flatten()
        })
    }
}
