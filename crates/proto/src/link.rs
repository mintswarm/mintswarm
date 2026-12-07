//! The plane link: the runner's interface to whoever owns its job loop, over
//! the generated `runner/v1` messages (the runner protocol design on #156,
//! §12.2).
//!
//! `LocalPlane` implements it standalone, and the remote link over the
//! `Connect` stream. The semantics are #152 §5's. With `fakes`, the
//! conformance suite in `fakes::conformance` runs the scenario list's link-level cases
//! against any implementation.
//!
//! The conversions between the credential messages, the granted `Credential`
//! and the memory store's location and their `mintswarm_domain::plane` types
//! live here too, one to one; a granted `Credential` converts from the wire
//! only.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use mintswarm_domain::ids::{AttemptId, JobId, LeaseEpoch, RepoKey, RevId, Seq};
use mintswarm_domain::plane::{
    Credential, CredentialBinding, CredentialFence, CredentialRequest, CredentialTarget, Fence,
    MemoryStoreLocation,
};
use mintswarm_domain::vcs::BranchName;

use crate::check::Rule;
use crate::runner::v1 as wire;
use wire::{credential_request, credential_target};

/// The runner's interface to whoever owns its job loop.
///
/// Every call is made by the runner; the futures are `Send`, so a link can be
/// driven from any task.
pub trait PlaneLink: Send + Sync {
    /// What a failed call gives. A rejected `Hello` is an error of this type
    /// that carries the plane's [`wire::HelloRejected`].
    type Error: std::error::Error + Send + Sync + 'static;

    /// Opens a session with `hello`, which carries the runner's outbox state
    /// and held attempts.
    ///
    /// Returns the plane's acceptance, with the acknowledged `seq`, the
    /// session's timings and the directives not yet receipted. A rejected
    /// `Hello`, such as `upgrade_required`, is an error carrying
    /// [`wire::HelloRejected`].
    fn hello(
        &self,
        hello: wire::Hello,
    ) -> impl Future<Output = Result<wire::HelloAccepted, Self::Error>> + Send;

    /// Asks for up to `slots` of the runner's assigned jobs, each under a
    /// lease.
    ///
    /// Returns at most `slots` assignments, and an empty list when the plane
    /// answers `no_work` or refuses the claim.
    fn claim(
        &self,
        slots: u32,
    ) -> impl Future<Output = Result<Vec<wire::Assignment>, Self::Error>> + Send;

    /// Sends the runner's periodic state, which renews the lease of every
    /// attempt `hb.held` lists, and returns the directives due for the runner.
    fn heartbeat(
        &self,
        hb: wire::Heartbeat,
    ) -> impl Future<Output = Result<Vec<wire::Directive>, Self::Error>> + Send;

    /// Reports any runner event, a directive receipt and a suspension
    /// included, through the outbox, which assigns its `seq`.
    fn report(&self, ev: wire::RunnerEvent)
    -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Reports a record: `ev` carries the `RecordPut` body, and `bytes` are
    /// the record's canonical JSON. The outbox assigns `ev`'s `seq`.
    fn put_record(
        &self,
        ev: wire::RunnerEvent,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Asks for a credential for the target and intention `req` states,
    /// fenced by an attempt's lease when it carries a fence. A denied request
    /// is an error.
    fn credential(
        &self,
        req: wire::CredentialRequest,
    ) -> impl Future<Output = Result<wire::Credential, Self::Error>> + Send;

    /// The highest outbox `seq` the plane has acknowledged, cumulatively.
    fn acked(&self) -> impl Future<Output = Result<Seq, Self::Error>> + Send;

    /// A handle the link notifies when the plane issues a directive, so the
    /// runner calls [`heartbeat`](Self::heartbeat) at once instead of waiting
    /// for the next interval. `LocalPlane` never fires it: its directives
    /// wait for the next heartbeat.
    fn directive_notify(&self) -> Arc<tokio::sync::Notify>;
}

/// A wire message that has no domain value: `field`, a path under the
/// converted message, breaks `rule`, as the receive checks name them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FromWireError {
    /// The path of the field, such as `target.place`.
    pub field: String,
    /// The rule the field breaks.
    pub rule: Rule,
}

impl FromWireError {
    fn new(field: &str, rule: Rule) -> Self {
        FromWireError {
            field: field.to_owned(),
            rule,
        }
    }

    /// The same error under the field `parent`.
    fn under(self, parent: &str) -> Self {
        FromWireError {
            field: format!("{parent}.{}", self.field),
            rule: self.rule,
        }
    }
}

impl fmt::Display for FromWireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.rule)
    }
}

impl std::error::Error for FromWireError {}

impl TryFrom<&wire::CredentialTarget> for CredentialTarget {
    type Error = FromWireError;

    fn try_from(m: &wire::CredentialTarget) -> Result<Self, FromWireError> {
        match &m.place {
            None => Err(FromWireError::new("place", Rule::Missing)),
            Some(credential_target::Place::RepoKey(key)) => RepoKey::new(key.as_str())
                .map(CredentialTarget::Repo)
                .map_err(|_| FromWireError::new("place.repo_key", Rule::InvalidRepoKey)),
            Some(credential_target::Place::MemoryStore(_)) => Ok(CredentialTarget::MemoryStore),
        }
    }
}

impl From<&CredentialTarget> for wire::CredentialTarget {
    fn from(target: &CredentialTarget) -> Self {
        let place = match target {
            CredentialTarget::Repo(key) => credential_target::Place::RepoKey(key.as_str().into()),
            CredentialTarget::MemoryStore => {
                credential_target::Place::MemoryStore(wire::MemoryStoreTarget {})
            }
        };
        wire::CredentialTarget { place: Some(place) }
    }
}

impl From<&wire::CredentialFence> for CredentialFence {
    fn from(m: &wire::CredentialFence) -> Self {
        CredentialFence {
            job: JobId(m.job_id.clone()),
            fence: Fence {
                attempt: AttemptId(m.attempt_id.clone()),
                lease_epoch: LeaseEpoch(m.lease_epoch),
            },
        }
    }
}

impl From<&CredentialFence> for wire::CredentialFence {
    fn from(fence: &CredentialFence) -> Self {
        wire::CredentialFence {
            job_id: fence.job.0.clone(),
            attempt_id: fence.fence.attempt.0.clone(),
            lease_epoch: fence.fence.lease_epoch.0,
        }
    }
}

impl From<&credential_request::Binding> for CredentialBinding {
    fn from(m: &credential_request::Binding) -> Self {
        use credential_request::Binding;
        match m {
            Binding::Fetch(_) => CredentialBinding::Fetch,
            Binding::Push(push) => CredentialBinding::Push {
                branch: push.branch.clone(),
                commit: RevId(push.commit.clone()),
                expected_remote_head: push.expected_remote_head.clone().map(RevId),
                changes_bundle_sha256: push.changes_bundle_sha256.clone(),
            },
            Binding::OpenPullRequest(open) => CredentialBinding::OpenPullRequest {
                head_branch: open.head_branch.clone(),
                base_branch: open.base_branch.clone(),
                head_commit: RevId(open.head_commit.clone()),
            },
        }
    }
}

impl From<&CredentialBinding> for credential_request::Binding {
    fn from(binding: &CredentialBinding) -> Self {
        use credential_request::Binding;
        match binding {
            CredentialBinding::Fetch => Binding::Fetch(wire::FetchBinding {}),
            CredentialBinding::Push {
                branch,
                commit,
                expected_remote_head,
                changes_bundle_sha256,
            } => Binding::Push(wire::PushBinding {
                branch: branch.clone(),
                commit: commit.0.clone(),
                expected_remote_head: expected_remote_head.as_ref().map(|head| head.0.clone()),
                changes_bundle_sha256: changes_bundle_sha256.clone(),
            }),
            CredentialBinding::OpenPullRequest {
                head_branch,
                base_branch,
                head_commit,
            } => Binding::OpenPullRequest(wire::OpenPullRequestBinding {
                head_branch: head_branch.clone(),
                base_branch: base_branch.clone(),
                head_commit: head_commit.0.clone(),
            }),
        }
    }
}

impl TryFrom<&wire::CredentialRequest> for CredentialRequest {
    type Error = FromWireError;

    /// The domain request `m` states; its `request_id` belongs to the stream
    /// and is not kept.
    fn try_from(m: &wire::CredentialRequest) -> Result<Self, FromWireError> {
        let target = m
            .target
            .as_ref()
            .ok_or_else(|| FromWireError::new("target", Rule::Missing))?;
        let target = CredentialTarget::try_from(target).map_err(|e| e.under("target"))?;
        let binding = m
            .binding
            .as_ref()
            .ok_or_else(|| FromWireError::new("binding", Rule::Missing))?;
        Ok(CredentialRequest {
            target,
            fence: m.fence.as_ref().map(CredentialFence::from),
            binding: binding.into(),
        })
    }
}

/// The wire request for `req`, numbered `request_id` within its stream.
#[must_use]
pub fn credential_request(request_id: &str, req: &CredentialRequest) -> wire::CredentialRequest {
    wire::CredentialRequest {
        request_id: request_id.to_owned(),
        target: Some((&req.target).into()),
        fence: req.fence.as_ref().map(Into::into),
        binding: Some((&req.binding).into()),
    }
}

impl TryFrom<&wire::Credential> for Credential {
    type Error = FromWireError;

    /// The domain credential `m` grants, its expiry in RFC 3339.
    fn try_from(m: &wire::Credential) -> Result<Self, FromWireError> {
        let token = m
            .token
            .as_ref()
            .ok_or_else(|| FromWireError::new("token", Rule::Missing))?;
        let expires_at = m
            .expires_at
            .as_ref()
            .ok_or_else(|| FromWireError::new("expires_at", Rule::Missing))?;
        Ok(Credential {
            token: token.value.clone(),
            expires_at: expires_at.to_string(),
            permissions: m.permissions.clone(),
        })
    }
}

impl From<&wire::MemoryStoreLocation> for MemoryStoreLocation {
    fn from(m: &wire::MemoryStoreLocation) -> Self {
        MemoryStoreLocation {
            remote: m.remote.clone(),
            branch: BranchName(m.branch.clone()),
        }
    }
}

impl From<&MemoryStoreLocation> for wire::MemoryStoreLocation {
    fn from(location: &MemoryStoreLocation) -> Self {
        wire::MemoryStoreLocation {
            remote: location.remote.clone(),
            branch: location.branch.0.clone(),
        }
    }
}
