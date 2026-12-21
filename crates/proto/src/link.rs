//! The plane link: the runner's interface to whoever owns its job loop, over
//! the generated `runner/v1` messages (the runner protocol design on #156,
//! §12.2).
//!
//! `LocalPlane` implements it standalone, and the remote link over the
//! `Connect` stream. The semantics are #152 §5's. With `fakes`, the
//! conformance suite in `fakes::conformance` runs the scenario list's link-level cases
//! against any implementation.
//!
//! [`granted`] checks that a granted `Credential` carries its token and
//! expiry.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use mintswarm_domain::ids::Seq;

use crate::check::Rule;
use crate::runner::v1 as wire;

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

/// A wire message its reader cannot use: `field`, a path under the checked
/// message, breaks `rule`, as the receive checks name them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FromWireError {
    /// The path of the field, such as `expires_at`.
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
}

impl fmt::Display for FromWireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.rule)
    }
}

impl std::error::Error for FromWireError {}

/// `credential` as granted, once it is checked to carry its token and its
/// expiry; a credential without either is refused with the missing field.
pub fn granted(credential: wire::Credential) -> Result<wire::Credential, FromWireError> {
    if credential.token.is_none() {
        return Err(FromWireError::new("token", Rule::Missing));
    }
    if credential.expires_at.is_none() {
        return Err(FromWireError::new("expires_at", Rule::Missing));
    }
    Ok(credential)
}
