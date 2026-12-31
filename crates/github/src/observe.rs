//! The request observer: a hook called once per request attempt, by the retry layer for each
//! attempt it sends and by [`StatusPageClient::read`](crate::status_page::StatusPageClient::read)
//! for its one GET, with the request's [`Operation`], its [`Outcome`] and the time it took, and on
//! a rate-limited outcome the limit's [`RateResource`].
//!
//! [`install`] sets one observer for the whole process; [`scope`] runs a future with an observer
//! of its own, consulted before the installed one. A scope does not follow tasks spawned inside
//! it. With neither set, nothing is observed. The observer sits beside the
//! [`Meter`](crate::Meter), which keeps counting the quota as it did.
//!
//! Every label value the observer is given is one of these enums' fixed names.

use std::future::Future;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

tokio::task_local! {
    static SCOPED: Arc<dyn RequestObserver>;
}

/// The process-wide observer [`install`] set, if any.
static INSTALLED: RwLock<Option<Arc<dyn RequestObserver>>> = RwLock::new(None);

/// The class of a request by what it reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    /// GitHub's REST API.
    Rest,
    /// GitHub's GraphQL API.
    Graphql,
    /// GitHub's public status page.
    StatusPage,
}

impl Operation {
    /// Every operation class, in this order.
    pub const ALL: [Self; 3] = [Self::Rest, Self::Graphql, Self::StatusPage];

    /// The class's label value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::Graphql => "graphql",
            Self::StatusPage => "status_page",
        }
    }
}

/// How one request attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// A reply that is not an error or a rate limit, a 304 included.
    Success,
    /// A 4xx that is not a rate limit.
    ClientError,
    /// A 5xx that is not a rate limit.
    ServerError,
    /// A rate limit: a 429, a 403 for a rate limit, or a GraphQL `RATE_LIMITED` error.
    RateLimited,
    /// No reply: no connection, a timeout, a broken connection or an unreadable body.
    TransportError,
}

impl Outcome {
    /// Every outcome, in this order.
    pub const ALL: [Self; 5] = [
        Self::Success,
        Self::ClientError,
        Self::ServerError,
        Self::RateLimited,
        Self::TransportError,
    ];

    /// The outcome's label value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::ClientError => "client_error",
            Self::ServerError => "server_error",
            Self::RateLimited => "rate_limited",
            Self::TransportError => "transport_error",
        }
    }
}

/// A GitHub rate limit's resource, as its `x-ratelimit-resource` header names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RateResource {
    /// `core`: the REST API.
    Core,
    /// `search`.
    Search,
    /// `graphql`: the GraphQL API.
    Graphql,
    /// `integration_manifest`.
    IntegrationManifest,
    /// `source_import`.
    SourceImport,
    /// `code_scanning_upload`.
    CodeScanningUpload,
    /// `actions_runner_registration`.
    ActionsRunnerRegistration,
    /// `scim`.
    Scim,
    /// `dependency_snapshots`.
    DependencySnapshots,
    /// `audit_log`.
    AuditLog,
    /// `audit_log_streaming`.
    AuditLogStreaming,
    /// `code_search`.
    CodeSearch,
    /// Any name not listed here.
    Other,
}

impl RateResource {
    /// Every resource, in this order.
    pub const ALL: [Self; 13] = [
        Self::Core,
        Self::Search,
        Self::Graphql,
        Self::IntegrationManifest,
        Self::SourceImport,
        Self::CodeScanningUpload,
        Self::ActionsRunnerRegistration,
        Self::Scim,
        Self::DependencySnapshots,
        Self::AuditLog,
        Self::AuditLogStreaming,
        Self::CodeSearch,
        Self::Other,
    ];

    /// The resource's label value: GitHub's name for it, or `other`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Search => "search",
            Self::Graphql => "graphql",
            Self::IntegrationManifest => "integration_manifest",
            Self::SourceImport => "source_import",
            Self::CodeScanningUpload => "code_scanning_upload",
            Self::ActionsRunnerRegistration => "actions_runner_registration",
            Self::Scim => "scim",
            Self::DependencySnapshots => "dependency_snapshots",
            Self::AuditLog => "audit_log",
            Self::AuditLogStreaming => "audit_log_streaming",
            Self::CodeSearch => "code_search",
            Self::Other => "other",
        }
    }

    /// The resource a reply's `x-ratelimit-resource` `header` names: with no header, the
    /// request's own API's, [`Graphql`](Self::Graphql) for a GraphQL request and
    /// [`Core`](Self::Core) otherwise; a name not listed is [`Other`](Self::Other).
    pub fn of(header: Option<&str>, graphql: bool) -> Self {
        let Some(name) = header else {
            return if graphql { Self::Graphql } else { Self::Core };
        };
        let name = name.trim();
        Self::ALL
            .into_iter()
            .find(|resource| *resource != Self::Other && resource.as_str() == name)
            .unwrap_or(Self::Other)
    }
}

/// One observed request attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observed {
    /// What the request reached.
    pub operation: Operation,
    /// How it ended.
    pub outcome: Outcome,
    /// How long it took, from just before it was sent to its reply, or to its failure.
    pub elapsed: Duration,
    /// The limit's resource, on a [`RateLimited`](Outcome::RateLimited) outcome only.
    pub resource: Option<RateResource>,
}

/// Called once per request attempt; see the module documentation.
pub trait RequestObserver: Send + Sync {
    /// Takes note of one attempt.
    fn observe(&self, observed: &Observed);
}

/// Makes `observer` the process-wide observer, replacing any installed before.
pub fn install(observer: Arc<dyn RequestObserver>) {
    *INSTALLED.write().unwrap_or_else(PoisonError::into_inner) = Some(observer);
}

/// Runs `work` with every request it sends on its own task observed by `observer`, and not by the
/// installed one. A scope inside another observes on its own observer only.
pub async fn scope<F: Future>(observer: Arc<dyn RequestObserver>, work: F) -> F::Output {
    SCOPED.scope(observer, work).await
}

/// Gives `observed` to the scope's observer, or else to the installed one; nothing when neither
/// is set.
pub(crate) fn notify(observed: &Observed) {
    if SCOPED
        .try_with(|observer| observer.observe(observed))
        .is_ok()
    {
        return;
    }
    let installed = INSTALLED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(observer) = installed {
        observer.observe(observed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use super::{
        Observed, Operation, Outcome, RateResource, RequestObserver, install, notify, scope,
    };

    #[derive(Default)]
    struct Recording(Mutex<Vec<Observed>>);

    impl RequestObserver for Recording {
        fn observe(&self, observed: &Observed) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(*observed);
        }
    }

    impl Recording {
        /// The observations equal to `observed`: other tests in this binary send requests
        /// outside any scope, which the installed observer sees too.
        fn count(&self, observed: &Observed) -> usize {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|seen| *seen == observed)
                .count()
        }
    }

    #[test]
    fn a_missing_header_falls_back_to_the_requests_api() {
        assert_eq!(RateResource::of(None, false), RateResource::Core);
        assert_eq!(RateResource::of(None, true), RateResource::Graphql);
    }

    #[test]
    fn a_known_name_is_its_resource() {
        assert_eq!(
            RateResource::of(Some("search"), false),
            RateResource::Search
        );
        assert_eq!(
            RateResource::of(Some("code_scanning_upload"), true),
            RateResource::CodeScanningUpload
        );
        for resource in RateResource::ALL {
            if resource != RateResource::Other {
                assert_eq!(RateResource::of(Some(resource.as_str()), false), resource);
            }
        }
    }

    #[test]
    fn an_unknown_name_is_other() {
        assert_eq!(
            RateResource::of(Some("something_new"), false),
            RateResource::Other
        );
        // `other` is the label of names not listed, not a name GitHub sends.
        assert_eq!(RateResource::of(Some("other"), true), RateResource::Other);
    }

    #[tokio::test]
    async fn a_scope_takes_precedence_over_the_installed_observer() {
        let installed = Arc::new(Recording::default());
        install(installed.clone());
        let scoped = Arc::new(Recording::default());
        let observed = Observed {
            operation: Operation::Rest,
            outcome: Outcome::Success,
            // A time no other test's attempt takes.
            elapsed: Duration::from_nanos(123_456_789),
            resource: None,
        };
        scope(scoped.clone(), async { notify(&observed) }).await;
        assert_eq!(scoped.count(&observed), 1);
        assert_eq!(installed.count(&observed), 0);
        notify(&observed);
        assert_eq!(installed.count(&observed), 1);
        assert_eq!(scoped.count(&observed), 1);
    }
}
