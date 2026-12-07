//! The fake plane's credential answers: held push requests, grants armed for
//! one lease, and the fence check every fenced answer goes through (design
//! §9.5). An unfenced request is minted at once, by its intention.
//!
//! Every rule runs with the plane's mutex held, as the ledger's do.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use super::ledger::{EndReason, SessionKey};
use super::stream::Command;
use super::{Plane, State};
use crate::common::v1::Secret;
use crate::runner::v1::{
    Credential, CredentialDenialReason, CredentialRequest, CredentialResponse, Denied,
    credential_request, credential_response, credential_target,
};

/// The credential side of the plane's state.
#[derive(Debug, Default)]
pub(super) struct Credentials {
    /// The held push requests of each attempt, in arrival order.
    held: HashMap<String, Vec<HeldRequest>>,
    /// The grant armed for each attempt's next push request.
    armed: HashMap<String, ArmedGrant>,
    /// The number of credentials minted, which numbers the next token.
    token_count: u64,
    /// The fault every minted credential carries, when a test sets one.
    pub(super) fault: Option<CredentialFault>,
}

/// A fault [`RunningFakePlane::fault_credentials`](super::RunningFakePlane::fault_credentials)
/// puts in every credential the fake mints, which the runner's receive check refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialFault {
    /// The token is empty.
    EmptyToken,
    /// The credential has no `expires_at`.
    NoExpiry,
}

/// A push request waiting for a grant.
#[derive(Debug)]
struct HeldRequest {
    /// The session it arrived on, which gets the answer.
    key: SessionKey,
    runner_id: String,
    job_id: String,
    request_id: String,
    lease_epoch: u64,
}

/// A grant armed for the attempt's next push request at one lease.
#[derive(Debug)]
struct ArmedGrant {
    runner_id: String,
    job_id: String,
    lease_epoch: u64,
    expires_in: Duration,
}

impl Credentials {
    /// Drops the push requests held for the session `key`, unanswered.
    pub(super) fn drop_session(&mut self, key: &SessionKey) {
        for requests in self.held.values_mut() {
            requests.retain(|request| request.key != *key);
        }
        self.held.retain(|_, requests| !requests.is_empty());
    }

    /// Forgets every held request and armed grant.
    pub(super) fn clear(&mut self) {
        self.held.clear();
        self.armed.clear();
    }

    /// Mints a credential granting `permission`, expiring at `expires_at`.
    fn mint(
        &mut self,
        request_id: &str,
        expires_at: SystemTime,
        permission: &str,
    ) -> CredentialResponse {
        self.token_count = self.token_count.saturating_add(1);
        let mut credential = Credential {
            token: Some(Secret {
                value: format!("fake-credential-{}", self.token_count),
            }),
            expires_at: Some(expires_at.into()),
            permissions: vec![permission.to_owned()],
        };
        match self.fault {
            Some(CredentialFault::EmptyToken) => credential.token = Some(Secret::default()),
            Some(CredentialFault::NoExpiry) => credential.expires_at = None,
            None => {}
        }
        CredentialResponse {
            request_id: request_id.to_owned(),
            result: Some(credential_response::Result::Credential(credential)),
        }
    }
}

/// A refusal of `request_id` for `reason`, explained by `detail`.
fn denied(request_id: &str, reason: CredentialDenialReason, detail: &str) -> CredentialResponse {
    CredentialResponse {
        request_id: request_id.to_owned(),
        result: Some(credential_response::Result::Denied(Denied {
            reason: reason.into(),
            detail: detail.to_owned(),
        })),
    }
}

/// A refusal of `request_id` for a stale fence.
fn stale_fence(request_id: &str) -> CredentialResponse {
    denied(
        request_id,
        CredentialDenialReason::StaleFence,
        "the request's fence is not the attempt's current lease",
    )
}

/// The permission the intention `binding` is granted, as GitHub names it.
fn permission(binding: Option<&credential_request::Binding>) -> &'static str {
    match binding {
        Some(credential_request::Binding::Push(_)) => "contents: write",
        Some(credential_request::Binding::OpenPullRequest(_)) => "pull_requests: write",
        Some(credential_request::Binding::Fetch(_)) | None => "contents: read",
    }
}

/// Whether `(job_id, attempt_id, lease_epoch)` is the runner's current
/// lease: the row exists, matches, is held, and runs past plane now.
pub(super) fn current_lease(
    state: &State,
    runner_id: &str,
    job_id: &str,
    attempt_id: &str,
    lease_epoch: u64,
) -> bool {
    let now = state.clock.now();
    state.ledger.attempts.get(attempt_id).is_some_and(|row| {
        row.runner_id == runner_id
            && row.job_id == job_id
            && row.lease_epoch == lease_epoch
            && row.held()
            && now < row.expires_at
    })
}

/// Sends `response` to the live session `key`, if it is still running.
fn answer(state: &State, key: &SessionKey, response: CredentialResponse) {
    if let Some(session) = state.ledger.live.get(&key.session_id) {
        // A session that ended has nothing left to answer.
        let _ = session.send(Command::Credential(response));
    }
}

impl Plane {
    /// Answers a credential request at once, or holds a fenced push request
    /// until a grant (`Ok(None)`). A memory store target is unknown to a
    /// fake seeded without one; an unfenced request is minted at once.
    pub(super) fn credential(
        &self,
        state: &mut State,
        runner_id: &str,
        key: &SessionKey,
        request: &CredentialRequest,
    ) -> Result<Option<CredentialResponse>, EndReason> {
        state.ledger.check(runner_id, key)?;
        let memory_store = matches!(
            request.target.as_ref().and_then(|t| t.place.as_ref()),
            Some(credential_target::Place::MemoryStore(_))
        );
        if memory_store && self.memory_store.is_none() {
            return Ok(Some(denied(
                &request.request_id,
                CredentialDenialReason::UnknownTarget,
                "the project has no memory store",
            )));
        }
        let now = state.clock.now();
        let permission = permission(request.binding.as_ref());
        let Some(fence) = &request.fence else {
            let expires_at = now + self.access_token_lifetime;
            let credentials = &mut state.ledger.credentials;
            return Ok(Some(credentials.mint(
                &request.request_id,
                expires_at,
                permission,
            )));
        };
        let (job_id, attempt_id, epoch) = (&fence.job_id, &fence.attempt_id, fence.lease_epoch);
        if !current_lease(state, runner_id, job_id, attempt_id, epoch) {
            return Ok(Some(stale_fence(&request.request_id)));
        }
        let credentials = &mut state.ledger.credentials;
        if !matches!(request.binding, Some(credential_request::Binding::Push(_))) {
            let expires_at = now + self.access_token_lifetime;
            return Ok(Some(credentials.mint(
                &request.request_id,
                expires_at,
                permission,
            )));
        }
        match credentials.armed.remove(attempt_id.as_str()) {
            Some(grant)
                if grant.runner_id == runner_id
                    && grant.job_id == *job_id
                    && grant.lease_epoch == epoch =>
            {
                let expires_at = now + grant.expires_in;
                Ok(Some(credentials.mint(
                    &request.request_id,
                    expires_at,
                    "contents: write",
                )))
            }
            // No grant, or one armed for another lease, which is discarded.
            _ => {
                credentials
                    .held
                    .entry(attempt_id.clone())
                    .or_default()
                    .push(HeldRequest {
                        key: key.clone(),
                        runner_id: runner_id.to_owned(),
                        job_id: job_id.clone(),
                        request_id: request.request_id.clone(),
                        lease_epoch: epoch,
                    });
                Ok(None)
            }
        }
    }

    /// Answers the attempt's oldest held push request that is still at its
    /// current lease with a credential expiring `expires_in` after plane now;
    /// a stale one before it is denied, one whose session ended is dropped.
    /// With none answered, arms the grant for the attempt's current lease.
    pub(super) fn grant_push(state: &mut State, attempt_id: &str, expires_in: Duration) {
        let now = state.clock.now();
        let held = state
            .ledger
            .credentials
            .held
            .remove(attempt_id)
            .unwrap_or_default();
        let mut granted = false;
        let mut remaining = Vec::new();
        for request in held {
            if granted {
                remaining.push(request);
                continue;
            }
            if state
                .ledger
                .check(&request.runner_id, &request.key)
                .is_err()
            {
                continue;
            }
            let response = if current_lease(
                state,
                &request.runner_id,
                &request.job_id,
                attempt_id,
                request.lease_epoch,
            ) {
                granted = true;
                state.ledger.credentials.mint(
                    &request.request_id,
                    now + expires_in,
                    "contents: write",
                )
            } else {
                stale_fence(&request.request_id)
            };
            answer(state, &request.key, response);
        }
        let credentials = &mut state.ledger.credentials;
        if !remaining.is_empty() {
            credentials.held.insert(attempt_id.to_owned(), remaining);
        }
        if granted {
            return;
        }
        if let Some(row) = state.ledger.attempts.get(attempt_id)
            && row.held()
            && now < row.expires_at
        {
            credentials.armed.insert(
                attempt_id.to_owned(),
                ArmedGrant {
                    runner_id: row.runner_id.clone(),
                    job_id: row.job_id.clone(),
                    lease_epoch: row.lease_epoch,
                    expires_in,
                },
            );
        }
    }

    /// Denies each held push request of the attempt that is no longer at its
    /// current lease, and discards an armed grant whose lease is gone.
    pub(super) fn recheck_held(state: &mut State, attempt_id: &str) {
        let held = state
            .ledger
            .credentials
            .held
            .remove(attempt_id)
            .unwrap_or_default();
        let mut current = Vec::new();
        for request in held {
            if current_lease(
                state,
                &request.runner_id,
                &request.job_id,
                attempt_id,
                request.lease_epoch,
            ) {
                current.push(request);
            } else {
                answer(state, &request.key, stale_fence(&request.request_id));
            }
        }
        if !current.is_empty() {
            state
                .ledger
                .credentials
                .held
                .insert(attempt_id.to_owned(), current);
        }
        let stale = state
            .ledger
            .credentials
            .armed
            .get(attempt_id)
            .is_some_and(|grant| {
                !current_lease(
                    state,
                    &grant.runner_id,
                    &grant.job_id,
                    attempt_id,
                    grant.lease_epoch,
                )
            });
        if stale {
            state.ledger.credentials.armed.remove(attempt_id);
        }
    }
}
