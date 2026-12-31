//! The rules the watch log's stores and the watch service share (design 6.2, 5.6, 5.7, B20):
//! which events a [`Filter`] matches, how ids and [`Cursor`]s are made, parsed and compared,
//! and the [`Retention`] bounds. Everything works on the generated `mintswarm.watch.v1` types.
//!
//! [`normalise`] turns a verified GitHub webhook delivery into a `github.webhook` event, and
//! [`Senders`] classes its sender (design 5.3, 6.3); [`ProjectSenders`] does it per project, by
//! the project the event's repository routes to through the
//! [`ProjectRoutes`](crate::projects::ProjectRoutes), with each project's trust that
//! [`trust_loop`] reads at its settings location's head, again on each new commit. With no
//! authors listed, [`Ingest`] awaits the senders' permissions on the project's tracking tracker
//! first ([`ProjectSenders::look_up`]), and the [`LookedUp`] it gets classes by them. [`Ingest`]
//! drops an event from a repository no project names, and hands a stored push of a routed
//! project to its settings-push hook, which marks the project's loop through [`SettingsMarks`].
//! The same reads fill the project's [`AdmissionSettings`] in a [`ProjectAdmission`], whose
//! lookup is [`AdmissionLookup::NotLoaded`] until then, and until the project's latest probe
//! verdict has passed. A `github_app_authorization`
//! `revoked` delivery to the sign-in App's path ([`Ingest::ingest_from`]) awaits its
//! [`AuthorisationRevoked`] hook, which revokes the sender's GitHub link, and a `member`,
//! `membership`, `organization` or `team` delivery to that path that [`membership_change`] reads
//! awaits its [`MembershipChanged`] hook, which ends the sessions an organisation admitted on a
//! removal and drops RepoRole entries. Before the append, a routed delivery's echo linking hook
//! ([`Ingest::with_echo_links`]) links it to the user action record of the write it echoes, as
//! [`echo_query`] reads it, or flags a created comment via the sign-in App that no record
//! matched.
//!
//! [`merge_refused::event`] turns a merge refusal the keeper posted into a `plane.merge_refused`
//! plane event, which the keeper's evaluation appends through an [`appender`]'s
//! [`PlaneEvents`]. `plane.item_changed` and `plane.pull_changed` ([`ITEM_CHANGED_KIND`],
//! [`PULL_CHANGED_KIND`]) tell that the work-item DAG's own state of an item or a pull request
//! changed: the reconcile handlers append them in their locked transaction, one per row whose
//! version rose or that was inserted. [`directive_pending::event`] turns a runner job an
//! assigner pass raised a `capacity` job for, and that the offer rule accepts, into a
//! `plane.directive_pending` plane event, which the [`Assigner`](crate::assigner::Assigner)
//! appends through the same kind of [`PlaneEvents`] after the pass commits.
//! [`job_changed::event`] turns a job-log row that names a plane job into a `plane.job_changed`
//! plane event, with the row's kind only when it passes a form check. The [`JobLogFollower`] of
//! each instance appends them: it reads the job log after a stored checkpoint and commits the
//! events with the checkpoint's move, so a row gives its event exactly once.
//! [`link_changed::event`] is the `availability.link_changed` event ([`LINK_CHANGED_KIND`]) of
//! an identity whose GitHub link changed: each link write that changes a link appends it in its
//! own transaction, and the watch service shows it only to that identity's sessions.
//! [`role_changed::event`] is the `availability.role_changed` event ([`ROLE_CHANGED_KIND`]) of a
//! repository whose roles may have changed, appended in the transaction that drops its RepoRole
//! entries. [`item_availability::event`] is the `availability.item_changed` event
//! ([`AVAILABILITY_ITEM_CHANGED_KIND`]) of an item whose labels, assignees or state changed,
//! which [`Ingest`] appends after the item's delivery.
//!
//! An id is a UUIDv7 that increases in commit order: a store calls [`next_id`] while it holds
//! its append lock. Byte order is id order, both in Rust (`Uuid`'s `Ord`) and in Postgres (a
//! `uuid` column compares bytewise), so stores keep ids as native `uuid`, never as text. A
//! cursor is `<store_epoch>.<id>`, both UUIDs.
//!
//! A store implements [`WatchLog`]; [`MemoryWatchLog`] is the in-memory one, [`PgWatchLog`] the
//! Postgres one, which several instances can share through its advisory lock, and
//! `mintswarm_core::testing::watch_log` holds the cases every store passes. A store resolves a
//! read's cursor against its epoch and `pruned_through`, the id of the latest pruned event: a
//! cursor of another epoch reads as the store changed, one strictly below `pruned_through` as
//! expired, and any other resumes after its id. A prune removes an id-ordered prefix, so
//! `pruned_through` is an exact boundary. The raw payload is kept apart from the event, read
//! back only on request and pruned with it.
//!
//! [`WatchService`] serves `Subscribe`, `ListWatchEvents`, `GetWatchEvent` and `GetServerInfo`
//! over a store. `GetWatchEvent` reads one event by its id, as the event after the cursor just
//! before it. [`WatchService::with_sessions`] makes every RPC call the session check first while
//! at least one login provider is served at the time of the call, and a `Subscribe` stream
//! opened with a session checks it again at most every [`SESSION_RECHECK_INTERVAL`], ending with
//! `UNAUTHENTICATED` when the check refuses it. A stream opened without a session ends with
//! `UNAUTHENTICATED` when a login provider is first served.
//! `Subscribe` streams wake on a head watch, a `tokio::sync::watch` of the newest stored
//! event's cursor. The head moves only forward: [`Ingest`] advances it after each committed
//! append, and [`follow_head`] after each poll of the store, which picks up what other instances
//! appended. [`serve_grpc`] serves the service on a listener, and [`prune_periodically`] keeps
//! the store within its [`Retention`] on a schedule.

use std::fmt;
use std::time::Duration;

use mintswarm_proto::prost_types;
use mintswarm_proto::watch::v1;
use uuid::{Uuid, Variant};

pub mod directive_pending;
mod echo;
mod filter;
mod github;
mod ingest;
pub mod item_availability;
pub(crate) mod item_events;
pub mod job_changed;
mod job_log_follower;
pub mod link_changed;
mod membership;
mod memory;
pub mod merge_refused;
pub(crate) mod postgres;
pub mod role_changed;
#[cfg(test)]
mod senders_test;
mod service;
mod store;
mod subscribe;
mod trust;

pub use directive_pending::{DIRECTIVE_PENDING_KIND, pending_events};
pub use echo::{ECHO_WINDOW, EchoLink, EchoQuery, EchoRule, echo_query};
pub use filter::Filter;
pub(crate) use github::untrusted_within;
pub use github::{
    APPEND_ALLOWANCE, BODY_LIMIT, LOOKUP_BUDGET, LookedUp, Normalised, ProjectSenders,
    SenderClasses, Senders, StopMark, WEBHOOK_KIND, normalise, untrusted,
};
pub use ingest::{
    APPEND_RETRY_FOR, APPEND_RETRY_INTERVAL, AuthorisationRevoked, ECHO_ATTRIBUTE, EchoDelivery,
    EchoLinks, HandOff, Ingest, IngestError, InstallationChanges, MembershipChanged, UNMATCHED,
    authorisation_revoked, installation_change,
};
pub use item_availability::AVAILABILITY_ITEM_CHANGED_KIND;
pub use item_events::{ITEM_CHANGED_KIND, PULL_CHANGED_KIND};
pub use job_changed::JOB_CHANGED_KIND;
pub use job_log_follower::{JOB_LOG_BATCH, JOB_LOG_TICK, JobLogFollower, JobLogReport};
pub use link_changed::LINK_CHANGED_KIND;
pub use membership::{MembershipChange, membership_change};
pub use memory::MemoryWatchLog;
pub use merge_refused::{MERGE_REFUSED_KIND, PlaneEvent, PlaneEvents, appender};
pub use postgres::{
    LOCK_IDLE_DEFAULT, LOCK_WAIT_DEFAULT, PRUNE_CHUNK_DEFAULT, PgWatchLog, PgWatchLogError,
    WATCH_LOG_LOCK_KEY,
};
pub use role_changed::ROLE_CHANGED_KIND;
pub use service::{
    GRPC_KEEPALIVE, LIST_LIMIT_DEFAULT, LIST_LIMIT_MAX, PROTOCOL_MINOR, PRUNE_INTERVAL,
    WatchService, follow_head, prune_periodically, serve_grpc,
};
pub use store::{AppendOutcome, Gap, Page, Pruned, StoreFailure, WatchLog};
pub use subscribe::{
    HEARTBEAT_DEFAULT_SECONDS, HEARTBEAT_MIN_SECONDS, SESSION_RECHECK_INTERVAL,
    SUBSCRIBE_STREAMS_MAX, SUBSCRIBE_UNREAD_TIMEOUT,
};
pub use trust::{
    AdmissionLookup, AdmissionSettings, BEE_CONFIG_VAR, ComponentLabels, ComponentNames, ItemKinds,
    KEEPER_CONFIG_VAR, KeeperConfigError, LoadTrustError, LocationTrustSource, PERMANENT_RETRY,
    ProjectActions, ProjectAdmission, ReadTrustError, SETTINGS_CHECK, SettingsAdmission,
    SettingsMarks, TRANSIENT_RETRY_MIN, TrackerKinds, TrustError, TrustReport, TrustSource,
    bee_configs, bee_paths, keeper_config, label_components, load_admission, load_error,
    read_admission_components, read_admission_settings, read_error, settings_push, token_error,
    token_read_error, transient_wait, trust_loop,
};

/// A watch request or value that breaks the shared rules.
#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    /// A malformed filter.
    #[error("invalid filter: {0}")]
    Filter(String),
    /// A cursor that does not parse, or holds a nil epoch or an id that is not a UUIDv7.
    #[error("invalid cursor: {0}")]
    Cursor(String),
    /// A zero or unrepresentable retention bound.
    #[error("invalid retention: {0}")]
    Retention(String),
    /// No id can follow the latest one.
    #[error("cannot make an id: {0}")]
    Id(String),
    /// A webhook delivery with an empty delivery id or event name, or a body that is not a JSON
    /// object.
    #[error("invalid webhook delivery: {0}")]
    Payload(String),
}

impl From<WatchError> for tonic::Status {
    fn from(error: WatchError) -> Self {
        match error {
            WatchError::Filter(_)
            | WatchError::Cursor(_)
            | WatchError::Retention(_)
            | WatchError::Payload(_) => tonic::Status::invalid_argument(error.to_string()),
            WatchError::Id(_) => tonic::Status::internal(error.to_string()),
        }
    }
}

/// `error` and its sources, joined by `: `.
pub(crate) fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    text
}

/// Whether `id` is a UUIDv7 with the RFC 4122 variant.
fn is_v7(id: &Uuid) -> bool {
    id.get_version_num() == 7 && id.get_variant() == Variant::RFC4122
}

/// A position in the log, `<store_epoch>.<id>`: a non-nil epoch and a UUIDv7 id. Only the start
/// `Cursor::before` makes need not hold a UUIDv7: a store compares it, and it never leaves the
/// plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cursor {
    epoch: Uuid,
    id: Uuid,
}

impl Cursor {
    /// The cursor of `id` in the store `epoch`.
    pub fn new(epoch: Uuid, id: Uuid) -> Result<Self, WatchError> {
        if epoch.is_nil() {
            return Err(WatchError::Cursor("the store epoch is nil".to_owned()));
        }
        if !is_v7(&id) {
            return Err(WatchError::Cursor(format!("the id {id} is not a UUIDv7")));
        }
        Ok(Self { epoch, id })
    }

    /// The start just before `id` in the store `epoch`: a read after it gives the event `id`
    /// first, when that is stored and the filter takes it. Its id is the 128-bit value of `id`
    /// less one, so no id lies between the two.
    pub(crate) fn before(epoch: Uuid, id: Uuid) -> Self {
        Self {
            epoch,
            id: Uuid::from_u128(id.as_u128().saturating_sub(1)),
        }
    }

    /// Reads `<epoch>.<id>`, each part a hyphenated UUID in either case.
    pub fn parse(text: &str) -> Result<Self, WatchError> {
        let mut parts = text.split('.');
        let (Some(epoch), Some(id), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(WatchError::Cursor(
                "a cursor is two UUIDs joined by one `.`".to_owned(),
            ));
        };
        Self::new(parse_hyphenated(epoch)?, parse_hyphenated(id)?)
    }

    /// The store epoch.
    pub fn epoch(&self) -> Uuid {
        self.epoch
    }

    /// The event's id.
    pub fn id(&self) -> Uuid {
        self.id
    }
}

/// Parses one cursor part, accepting only the 36-character hyphenated form.
fn parse_hyphenated(part: &str) -> Result<Uuid, WatchError> {
    let bytes = part.as_bytes();
    let hyphens = [8, 13, 18, 23].iter().all(|&i| bytes.get(i) == Some(&b'-'));
    if bytes.len() != 36 || !hyphens {
        return Err(WatchError::Cursor(format!(
            "`{part}` is not a hyphenated UUID"
        )));
    }
    Uuid::try_parse(part).map_err(|_| WatchError::Cursor(format!("`{part}` is not a UUID")))
}

impl fmt::Display for Cursor {
    /// Writes `<epoch>.<id>`, lowercase and hyphenated.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.epoch, self.id)
    }
}

/// The 74 bits of a UUIDv7 below its timestamp that are not version or variant: `rand_a`
/// (12 bits, above the variant) and `rand_b` (62 bits).
const RAND_A: u128 = 0xfff << 64;
const RAND_B: u128 = (1 << 62) - 1;

/// The id to append after `latest`: a fresh UUIDv7, or the value just after `latest` when the
/// fresh one does not sort after it (the same millisecond, or the clock stepped back).
///
/// Fails when `latest` is not a UUIDv7, or when no id follows it.
pub fn next_id(latest: Option<Uuid>) -> Result<Uuid, WatchError> {
    let fresh = Uuid::now_v7();
    let Some(latest) = latest else {
        return Ok(fresh);
    };
    if !is_v7(&latest) {
        return Err(WatchError::Id(format!(
            "the latest id {latest} is not a UUIDv7"
        )));
    }
    if fresh > latest {
        return Ok(fresh);
    }
    // The timestamp, rand_a and rand_b as one 122-bit counter, then one more.
    let value = latest.as_u128();
    let counter = ((value >> 80) << 74) | (((value & RAND_A) >> 64) << 62) | (value & RAND_B);
    let next = counter + 1;
    if next >> 122 != 0 {
        return Err(WatchError::Id(format!("no id follows {latest}")));
    }
    let version_and_variant = value & !((0xffff_ffff_ffff << 80) | RAND_A | RAND_B);
    let id = ((next >> 74) << 80) | (((next >> 62) & 0xfff) << 64) | (next & RAND_B);
    Ok(Uuid::from_u128(id | version_and_variant))
}

/// The retention bounds: how old and how many events a store keeps. Both are positive; there
/// is no unlimited form.
#[derive(Debug, Clone, PartialEq)]
pub struct Retention(v1::Retention);

impl Retention {
    /// Bounds of `max_age` and `max_events`; fails for a zero bound, or an age a
    /// `google.protobuf.Duration` cannot hold.
    pub fn new(max_age: Duration, max_events: u64) -> Result<Self, WatchError> {
        if max_age.is_zero() {
            return Err(WatchError::Retention("the age bound is zero".to_owned()));
        }
        if max_events == 0 {
            return Err(WatchError::Retention("the event bound is zero".to_owned()));
        }
        let age = prost_types::Duration::try_from(max_age)
            .map_err(|_| WatchError::Retention(format!("the age bound {max_age:?} is too long")))?;
        Ok(Self(v1::Retention {
            max_age: Some(age),
            max_events,
            oldest_cursor: String::new(),
        }))
    }

    /// The oldest age an event is kept to.
    pub fn max_age(&self) -> Duration {
        self.0
            .max_age
            .and_then(|age| Duration::try_from(age).ok())
            .unwrap_or_default()
    }

    /// The most events kept.
    pub fn max_events(&self) -> u64 {
        self.0.max_events
    }

    /// The bounds as `GetServerInfoResponse` sends them, with the oldest stored event's cursor.
    pub fn to_proto(&self, oldest_cursor: String) -> v1::Retention {
        v1::Retention {
            oldest_cursor,
            ..self.0.clone()
        }
    }
}
