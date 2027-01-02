//! The session check: the per-request check of a gRPC call's Bearer session token, which every
//! guarded handler calls first.
//!
//! [`SessionCheck::authenticate`] reads `authorization: Bearer <token>` and hashes the token. In
//! a first [`PgTx`] it finds the session by that hash, checks its session limits
//! ([`Session::validity`]), its identity, which must exist and not be disabled, and the database
//! part of its login provider's per-request admission ([`LoginProviders::admit`]), then rolls
//! back, since it wrote nothing. When only a role read could admit a github session, the role is
//! read after that transaction has ended ([`LoginProviders::admit_remote`]), so no GitHub call
//! holds a connection. Last, when the stored `last_seen` is [`LAST_SEEN_DEBOUNCE`] old or older,
//! a second, short transaction writes it. A missing or malformed header, an unknown session, a
//! session no longer valid, a disabled identity, a provider no longer served and a refused
//! admission are all `UNAUTHENTICATED`, each with a fixed message; a database failure, and a
//! failed role read that leaves the session as it is, are `UNAVAILABLE`.
//!
//! A proxy session is also checked against the value its request presents under its provider's
//! internal `x-mintswarm-proxy-<header>` metadata, which only the listeners set, from a trusted
//! proxy address: a missing value, or one whose login binding is not the session's identity,
//! revokes the session in a short transaction of its own and is `UNAUTHENTICATED`, so the same
//! session token stays refused once the header returns.
//!
//! [`SessionCheck::keep_alive`] runs the same check for what an open stream presented when it
//! opened ([`SessionCheck::presented`]), and writes `last_seen` every time, so the stream counts
//! as activity whatever its session's idle limit.
//!
//! [`SessionCheck::authorise`] adds a [`Right`] the caller must hold, `PERMISSION_DENIED` when
//! it does not.
//!
//! No token reaches a log, a `Debug` output or a `Status`.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use std::collections::BTreeMap;

use mintswarm_domain::auth::{Identity, Session, TokenHash};
use mintswarm_domain::ids::SessionId;
use tonic::Status;
use tonic::metadata::MetadataMap;

use super::providers::{Admission, AdmitError, LoginProviders};
use crate::auth_store::{AuthStoreError, identities, sessions};
use crate::ext::PgTx;

/// How old the stored `last_seen` must be before a request writes it again: 60 seconds, so most
/// requests only read.
pub const LAST_SEEN_DEBOUNCE: Duration = Duration::from_secs(60);

/// The clock the session check, the login RPCs and the token login provider read; tests inject
/// their own.
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// The system clock, read to the whole microsecond, the precision the auth records keep.
pub fn system_clock() -> Clock {
    Arc::new(|| micros(SystemTime::now()))
}

/// `at` with its sub-microsecond part dropped.
fn micros(at: SystemTime) -> SystemTime {
    match at.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(since) => {
            SystemTime::UNIX_EPOCH
                + Duration::from_micros(u64::try_from(since.as_micros()).unwrap_or(u64::MAX))
        }
        Err(_) => at,
    }
}

/// The caller of a guarded RPC: its session, as the check found it, and its identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    /// The caller's session; its `last_seen` is the one the check left stored.
    pub session: Session,
    /// The session's identity, which is not disabled.
    pub identity: Identity,
}

/// A right an RPC requires of its caller.
pub trait Right {
    /// Whether `caller` holds the right.
    fn held_by(&self, caller: &Caller) -> bool;
}

/// What a request presents to the session check: its session token's hash, and the values of
/// the served proxy providers' internal metadata it carries. No value reaches a `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct Presented {
    hash: TokenHash,
    /// Each internal metadata name present, with its value.
    proxies: BTreeMap<String, String>,
}

impl fmt::Debug for Presented {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.proxies.keys().map(String::as_str).collect();
        f.debug_struct("Presented")
            .field("proxies", &names)
            .finish_non_exhaustive()
    }
}

impl Presented {
    /// The session token's hash.
    pub fn hash(&self) -> &TokenHash {
        &self.hash
    }

    /// The value presented under the internal metadata name `name`, if any.
    pub fn proxy_value(&self, name: &str) -> Option<&str> {
        self.proxies.get(name).map(String::as_str)
    }
}

/// Why a request's session is refused; each case has its fixed message.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Refusal {
    NoHeader,
    Malformed,
    Unknown,
    Invalid,
    Disabled,
    NotServed,
    NotAdmitted,
    /// A proxy session's header is missing or names another person; the session is revoked.
    ProxySubject(SessionId),
}

impl Refusal {
    fn status(&self) -> Status {
        Status::unauthenticated(match self {
            Self::NoHeader => "the call carries no session",
            Self::Malformed => "the authorization metadata is not a Bearer session token",
            Self::Unknown => "the session is not known",
            Self::Invalid => "the session is revoked or expired",
            Self::Disabled => "the session's identity is disabled",
            Self::NotServed => "the session's login provider is not served",
            Self::NotAdmitted => "the session's login provider no longer admits it",
            Self::ProxySubject(_) => {
                "the session's proxy header is missing or names another person"
            }
        })
    }
}

/// The `UNAVAILABLE` status of a failed database call; it names no record.
pub(super) fn database_unavailable() -> Status {
    Status::unavailable("the plane's database failed")
}

/// The status of a failed auth store call: `UNAVAILABLE` for a failed transaction, `INTERNAL`
/// for a record the store cannot read and for a link state it does not write.
pub(super) fn store_status(error: &AuthStoreError) -> Status {
    match error {
        AuthStoreError::Tx(_) | AuthStoreError::LockTimeout | AuthStoreError::WatchLog(_) => {
            database_unavailable()
        }
        AuthStoreError::Unwritable { .. } => {
            Status::internal("an auth record state is not writable")
        }
        AuthStoreError::UnknownName { .. }
        | AuthStoreError::Conflict(_)
        | AuthStoreError::Unrepresentable { .. }
        | AuthStoreError::Corrupt { .. } => Status::internal("an auth record is unreadable"),
    }
}

/// When a check writes the session's `last_seen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Touch {
    /// Only when the stored one is [`LAST_SEEN_DEBOUNCE`] old or older.
    Debounced,
    /// Every time.
    Always,
}

/// The session check, over the plane's database and the served login providers.
#[derive(Clone)]
pub struct SessionCheck {
    pool: Pool,
    providers: Arc<LoginProviders>,
    clock: Clock,
}

impl fmt::Debug for SessionCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionCheck")
            .field("providers", &self.providers)
            .finish_non_exhaustive()
    }
}

impl SessionCheck {
    /// The check over `pool`, admitting through `providers` and reading time from `clock`.
    pub fn new(pool: Pool, providers: Arc<LoginProviders>, clock: Clock) -> Self {
        Self {
            pool,
            providers,
            clock,
        }
    }

    /// Whether the plane serves at least one login provider now, from the server config or
    /// from the installation document.
    pub fn serves_providers(&self) -> bool {
        !self.providers.is_empty()
    }

    /// A receiver of whether the plane serves at least one login provider, which changes when
    /// the served set first serves one or stops serving the last.
    pub fn served_changes(&self) -> tokio::sync::watch::Receiver<bool> {
        self.providers.served_changes()
    }

    /// The time on the check's clock.
    pub fn now(&self) -> SystemTime {
        (self.clock)()
    }

    /// The hash of the Bearer session token of `metadata`'s `authorization`.
    ///
    /// # Errors
    ///
    /// `UNAUTHENTICATED` for a missing or malformed header.
    pub fn token_hash(metadata: &MetadataMap) -> Result<TokenHash, Status> {
        bearer_hash(metadata).map_err(|refusal| refusal.status())
    }

    /// What a request with `metadata` presents: the hash of its Bearer session token and the
    /// values of the served proxy providers' internal metadata names.
    ///
    /// # Errors
    ///
    /// `UNAUTHENTICATED` for a missing or malformed `authorization`.
    pub fn presented(&self, metadata: &MetadataMap) -> Result<Presented, Status> {
        let hash = Self::token_hash(metadata)?;
        let proxies = self
            .providers
            .proxy_headers()
            .iter()
            .filter_map(|proxy| {
                let name = proxy.metadata_name();
                let value = metadata.get(name.as_str())?.to_str().ok()?.to_owned();
                Some((name, value))
            })
            .collect();
        Ok(Presented { hash, proxies })
    }

    /// The caller of a request with `metadata`.
    ///
    /// # Errors
    ///
    /// `UNAUTHENTICATED` for a missing, malformed, unknown, invalid or no longer admitted
    /// session, and for a disabled identity; `UNAVAILABLE` when the database fails, or when the
    /// role read that alone could admit the session fails. A proxy session whose header is
    /// missing or names another person is revoked first.
    pub async fn authenticate(&self, metadata: &MetadataMap) -> Result<Caller, Status> {
        let presented = self.presented(metadata)?;
        self.run(&presented, Touch::Debounced).await
    }

    /// The caller of the session `presented` names, checked again for an open stream with what
    /// it presented when it opened, with its `last_seen` written every time.
    ///
    /// # Errors
    ///
    /// As [`SessionCheck::authenticate`], except for the header, which was read before.
    pub async fn keep_alive(&self, presented: &Presented) -> Result<Caller, Status> {
        self.run(presented, Touch::Always).await
    }

    /// The check of the session `presented` names: the database part in one transaction, any
    /// role read after it, and `last_seen` written as `touch` says, in a second transaction. A
    /// proxy refusal revokes the session in a transaction of its own before it answers.
    async fn run(&self, presented: &Presented, touch: Touch) -> Result<Caller, Status> {
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let checked = self.check(&tx, presented, now).await;
        // Nothing was written; a failed rollback closes the connection.
        let _ = tx.rollback().await;
        let (mut caller, admission) = match checked {
            Ok(Ok(checked)) => checked,
            Ok(Err(Refusal::ProxySubject(session))) => {
                self.revoke(&session, now).await?;
                return Err(Refusal::ProxySubject(session).status());
            }
            Ok(Err(refusal)) => return Err(refusal.status()),
            Err(error) => return Err(store_status(&error)),
        };
        if let Admission::NeedsRoleRead { missing } = admission {
            match self.providers.admit_remote(&caller.session, &missing).await {
                Ok(()) => {}
                Err(AdmitError::RoleUnavailable) => {
                    return Err(Status::unavailable(
                        "the session's role on the served repositories could not be read",
                    ));
                }
                Err(AdmitError::Store(error)) => return Err(store_status(&error)),
                Err(AdmitError::NotServed) => return Err(Refusal::NotServed.status()),
                Err(
                    AdmitError::NotAdmitted
                    | AdmitError::NoToken
                    | AdmitError::Token(_)
                    | AdmitError::ProxySubject,
                ) => {
                    return Err(Refusal::NotAdmitted.status());
                }
            }
        }
        let since = now
            .duration_since(caller.session.last_seen)
            .unwrap_or(Duration::ZERO);
        if touch == Touch::Always || since >= LAST_SEEN_DEBOUNCE {
            self.touch(&caller.session, now).await?;
            caller.session.last_seen = now;
        }
        Ok(caller)
    }

    /// Revokes `session` at `now`, in a transaction of its own.
    async fn revoke(&self, session: &SessionId, now: SystemTime) -> Result<(), Status> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        match sessions::revoke(&tx, session, now).await {
            Ok(_) => tx.commit().await.map_err(|_| database_unavailable()),
            Err(error) => {
                let _ = tx.rollback().await;
                Err(store_status(&error))
            }
        }
    }

    /// Writes `session`'s `last_seen` as `now`, in a transaction of its own.
    async fn touch(&self, session: &Session, now: SystemTime) -> Result<(), Status> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        match sessions::touch(&tx, &session.id, now).await {
            Ok(_) => tx.commit().await.map_err(|_| database_unavailable()),
            Err(error) => {
                let _ = tx.rollback().await;
                Err(store_status(&error))
            }
        }
    }

    /// The caller of a request with `metadata`, which must hold `right`.
    ///
    /// # Errors
    ///
    /// As [`SessionCheck::authenticate`], and `PERMISSION_DENIED` when the caller lacks `right`.
    pub async fn authorise(
        &self,
        metadata: &MetadataMap,
        right: &impl Right,
    ) -> Result<Caller, Status> {
        let caller = self.authenticate(metadata).await?;
        if right.held_by(&caller) {
            Ok(caller)
        } else {
            Err(Status::permission_denied(
                "the session lacks the right this call needs",
            ))
        }
    }

    /// The session `presented` names and its identity at `now`, read in `tx`, with what the
    /// database part of its admission found.
    async fn check(
        &self,
        tx: &PgTx,
        presented: &Presented,
        now: SystemTime,
    ) -> Result<Result<(Caller, Admission), Refusal>, AuthStoreError> {
        let Some(session) = sessions::find_by_token_hash(tx, &presented.hash).await? else {
            return Ok(Err(Refusal::Unknown));
        };
        if session.validity(now).is_err() {
            return Ok(Err(Refusal::Invalid));
        }
        let identity = match identities::find(tx, &session.identity).await? {
            Some(identity) if !identity.disabled => identity,
            _ => return Ok(Err(Refusal::Disabled)),
        };
        let admission = match self.providers.admit(tx, &session, presented, now).await {
            Ok(admission) => admission,
            Err(AdmitError::NotServed) => return Ok(Err(Refusal::NotServed)),
            Err(AdmitError::ProxySubject) => return Ok(Err(Refusal::ProxySubject(session.id))),
            Err(
                AdmitError::NoToken
                | AdmitError::Token(_)
                | AdmitError::NotAdmitted
                | AdmitError::RoleUnavailable,
            ) => {
                return Ok(Err(Refusal::NotAdmitted));
            }
            Err(AdmitError::Store(error)) => return Err(error),
        };
        Ok(Ok((Caller { session, identity }, admission)))
    }
}

/// The hash of the Bearer session token of `metadata`'s `authorization`.
fn bearer_hash(metadata: &MetadataMap) -> Result<TokenHash, Refusal> {
    let mut value = metadata
        .get("authorization")
        .ok_or(Refusal::NoHeader)?
        .clone();
    value.set_sensitive(true);
    let text = value.to_str().map_err(|_| Refusal::Malformed)?;
    let (scheme, token) = text.split_once(' ').ok_or(Refusal::Malformed)?;
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || token.contains(|c: char| c.is_ascii_whitespace())
    {
        return Err(Refusal::Malformed);
    }
    Ok(TokenHash::of(token.as_bytes()))
}
