//! The write path of a person's GitHub writes (design #634 §11.1, B2, B3, B8, G3, W8): the
//! writes a person starts, made with their user token, each kept as a user action record in
//! `user_actions`. [`UserWritePath::write`] makes the non-admin writes on an item, a pull request
//! or a comment. [`UserWritePath::admin_write`] makes the admin writes of the five endpoint admin
//! rows on a repository, behind the admin window's window step, which only a window a GitHub
//! fresh sign-in opened passes; its docs give its steps. Both record and answer a write's outcome
//! through the same step 5 below.
//!
//! [`UserWritePath::write`] runs these steps for one write:
//!
//! 0. it checks that the target fits the write, and refuses a mismatch with `INVALID_ARGUMENT`
//!    (`REQUEST_INVALID`, field `target`) before anything is read, written or sent;
//! 1. it decides the action's availability again from the plane's own facts, never from the
//!    client's copy: the caller's link, role, the project's `tracker.actions` from its loaded
//!    admission settings, and the envoy's grants. Facts it cannot read, or an availability it
//!    cannot decide, answer `UNAVAILABLE`; a state other than `act` answers `PERMISSION_DENIED`
//!    with an `ErrorInfo` of reason `ACTION_REFUSED` and an `ActionRefusal` naming the reason and
//!    the fallback URL. Neither writes a record or sends a request;
//! 2. it records the write `started`, in a transaction of its own, with a UUIDv7 id, the
//!    caller's identity and session, the link's GitHub user, the action's value name, the
//!    target as `owner/name#N`, or `owner/name#N/comments/ID` for a comment, the request's
//!    project, and the value its echo names ([`UserWrite::value`]), which echo linking matches
//!    on;
//! 3. it takes the caller's user token, refreshed on demand; a refusal records the write
//!    `failed` and is answered as it is;
//! 4. it makes the write through [`UserWrites`], with the person's linked login as the author
//!    its probes match;
//! 5. it records the outcome in a second transaction, never writing the echo columns, which are
//!    the echo linker's: `done` with the GitHub object id, answering
//!    the action id; `refused` for GitHub's 403 or 404, dropping the person's cached role on the
//!    repository in that transaction and then the envoy's cached grants on it, answering the
//!    refusal with reason `github_refused`; `failed` for a 401, with the broken-link transition
//!    in the same transaction, answering the refusal with reason `link_broken`; `failed` for a
//!    rate limit, answering `UNAVAILABLE` with a `google.rpc.RetryInfo` of its wait; and `failed`
//!    for anything else, answering `UNAVAILABLE` when it may clear and `FAILED_PRECONDITION`
//!    otherwise.
//!
//! Nothing is retried in the background. The path writes no decision record and plans no job:
//! a decision is left to the webhook delivery that echoes the write. A store failure after
//! GitHub's success leaves the record `started` and still answers the action id, since GitHub's
//! answer stands. No error, log or record carries a token.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::Pool;
use mintswarm_domain::auth::{ActionKindName, ActionOutcome, ActionRecord, ActionTarget};
use mintswarm_domain::ids::{ActionId, GitHubUserId, ProjectId};
use mintswarm_github::Token;
use mintswarm_proto::auth::v1::{ActionKind, ActionRefusal, AvailabilityReason, AvailabilityState};
use mintswarm_proto::prost_types::Any;
use prost::{Message, Name};
use tonic::{Code, Status};
use tonic_types::{ErrorDetails, StatusExt as _};
use uuid::Uuid;

use crate::api_write::invalid_request;
use crate::auth_service::{Caller, Clock, mark_link_broken};
use crate::auth_store::{AuthStoreError, actions, repo_roles};
use crate::availability::grants::AppGrants;
use crate::availability::load::{Availability, UserTokenSource};
use crate::availability::{Target, decide, urls};
use crate::ext::PgTx;
use crate::observe::ERROR_DOMAIN;
use crate::tracker::github::{UserWrite, UserWriteError, UserWrites};
use crate::watch::{AdmissionLookup, ProjectAdmission};

mod admin;

pub use admin::{AdminWriteRequest, AdminWritten};

/// The `ErrorInfo` reason of a refused write.
pub const ACTION_REFUSED: &str = "ACTION_REFUSED";

/// The type URL prefix of a `google.protobuf.Any` detail.
const TYPE_URL_PREFIX: &str = "type.googleapis.com/";

/// One write a person asks for: the write, on its target in a project's repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserWriteRequest {
    /// The project whose `tracker.actions` judge the write.
    pub project: ProjectId,
    /// What the write goes to, built by the caller from the plane's own store.
    pub target: Target,
    /// The write.
    pub write: UserWrite,
}

/// A write GitHub took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    /// The id of the write's user action record.
    pub action: ActionId,
    /// The GitHub object id the write returned; `None` for labels and fields.
    pub object_id: Option<String>,
}

/// The write path: availability, the user action record, the user token and the write.
pub struct UserWritePath {
    pool: Pool,
    availability: Arc<Availability>,
    tokens: Arc<dyn UserTokenSource>,
    grants: Option<AppGrants>,
    admission: ProjectAdmission,
    writes: UserWrites,
    clock: Clock,
}

impl fmt::Debug for UserWritePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserWritePath")
            .field("availability", &self.availability)
            .field("grants", &self.grants)
            .field("writes", &self.writes)
            .finish_non_exhaustive()
    }
}

impl UserWritePath {
    /// The path on `pool`, deciding availability with `availability` and the trust rows of
    /// `admission`, taking user tokens from `tokens`, dropping the envoy's cached `grants` on a
    /// refusal when the plane serves them, writing through `writes` and timing its records by
    /// `clock`.
    pub fn new(
        pool: Pool,
        availability: Arc<Availability>,
        tokens: Arc<dyn UserTokenSource>,
        grants: Option<AppGrants>,
        admission: ProjectAdmission,
        writes: UserWrites,
        clock: Clock,
    ) -> Self {
        Self {
            pool,
            availability,
            tokens,
            grants,
            admission,
            writes,
            clock,
        }
    }

    /// Makes `request`'s write for `caller`, as the module's docs set out, and gives its action
    /// id and the GitHub object id it returned.
    ///
    /// # Errors
    ///
    /// The statuses of the module's docs.
    pub async fn write(
        &self,
        caller: &Caller,
        request: UserWriteRequest,
    ) -> Result<Written, Status> {
        let UserWriteRequest {
            project,
            target,
            write,
        } = request;
        if write.check(&target).is_err() {
            return Err(invalid_request("target"));
        }
        let kind = write.kind();
        let trust = match self.admission.get(&project) {
            AdmissionLookup::Loaded(settings) => {
                Some(settings.actions.for_repository(target.repository()).clone())
            }
            AdmissionLookup::NotLoaded => None,
        };
        let Some(facts) = self
            .availability
            .facts(caller, &project, target.repository(), &[kind], trust)
            .await
        else {
            return Err(not_evaluated());
        };
        let Some(availability) = decide(&facts, kind, &target) else {
            return Err(not_evaluated());
        };
        if availability.state != AvailabilityState::Act as i32 {
            let reason = AvailabilityReason::try_from(availability.reason)
                .unwrap_or(AvailabilityReason::Unspecified);
            let url = if availability.url.is_empty() {
                urls::fallback_url(&facts.git, kind, &target)
            } else {
                availability.url
            };
            return Err(refusal(kind, reason, url));
        }
        let (Some(login), Some(github_user)) = (facts.login.clone(), facts.github_user.clone())
        else {
            tracing::warn!("an available write's facts hold no linked login");
            return Err(not_evaluated());
        };
        let fallback = urls::fallback_url(&facts.git, kind, &target);
        let mut record = ActionRecord {
            id: ActionId(Uuid::now_v7().hyphenated().to_string()),
            identity: caller.identity.id.clone(),
            session: caller.session.id.clone(),
            github_user: github_user.clone(),
            action_kind: ActionKindName(kind.as_str_name().to_owned()),
            target: ActionTarget(target_name(&target)),
            requested_at: (self.clock)(),
            outcome: ActionOutcome::Started,
            github_object_id: None,
            echo_delivery_id: None,
            project: Some(project),
            value: write.value(),
            echo_object_id: None,
        };
        if let Err(error) = self.started(&record).await {
            tracing::warn!(error = %error, "a user write's started record failed");
            return Err(Status::unavailable("the database is unreachable"));
        }
        let token = self.user_token(caller, &mut record).await?;
        let written = self.writes.write(&token, &login, &target, &write).await;
        self.finish(
            record,
            kind,
            target.repository(),
            &github_user,
            fallback,
            written,
        )
        .await
    }

    /// Takes `caller`'s user token, refreshed on demand. A refusal records `record` `failed` and
    /// is answered as it is.
    async fn user_token(
        &self,
        caller: &Caller,
        record: &mut ActionRecord,
    ) -> Result<Token, Status> {
        match self.tokens.user_token(caller).await {
            Ok(token) => Ok(token),
            Err(status) => {
                record.outcome = ActionOutcome::Failed;
                self.log_outcome(self.outcome(record).await);
                Err(status)
            }
        }
    }

    /// Records and answers the outcome of `record`'s write of `kind` on `repository`, by the
    /// person whose GitHub user is `github_user`, which GitHub answered with `written`: `done`
    /// with the object id; `refused` for a 403 or a 404, with the role and grants drop and the
    /// refusal of reason `github_refused` and `fallback`; `failed` for a 401, with the broken-link
    /// transition; and `failed` for a rate limit or any other failure.
    async fn finish(
        &self,
        mut record: ActionRecord,
        kind: ActionKind,
        repository: &str,
        github_user: &GitHubUserId,
        fallback: String,
        written: Result<Option<String>, UserWriteError>,
    ) -> Result<Written, Status> {
        match written {
            Ok(object_id) => {
                record.outcome = ActionOutcome::Done;
                record.github_object_id.clone_from(&object_id);
                self.log_outcome(self.outcome(&record).await);
                Ok(Written {
                    action: record.id,
                    object_id,
                })
            }
            Err(UserWriteError::Refused { detail }) => {
                tracing::info!(
                    action = kind.as_str_name(),
                    detail,
                    "GitHub refused a user write"
                );
                record.outcome = ActionOutcome::Refused;
                self.refused(&record, repository, github_user).await;
                Err(refusal(kind, AvailabilityReason::GithubRefused, fallback))
            }
            Err(UserWriteError::Unauthorised { detail }) => {
                tracing::info!(
                    action = kind.as_str_name(),
                    detail,
                    "GitHub did not take a user token"
                );
                record.outcome = ActionOutcome::Failed;
                match self.unauthorised(&record).await {
                    Ok(()) => Err(refusal(kind, AvailabilityReason::LinkBroken, fallback)),
                    Err(error) => {
                        tracing::warn!(error = %error, "a user write's broken link was not recorded");
                        Err(Status::unavailable(
                            "GitHub did not take the user token, and the link could not be \
                             marked broken; try again",
                        ))
                    }
                }
            }
            Err(UserWriteError::RateLimited { wait }) => {
                record.outcome = ActionOutcome::Failed;
                self.log_outcome(self.outcome(&record).await);
                Err(rate_limited(wait))
            }
            Err(UserWriteError::Failed {
                detail,
                may_clear,
                may_have_landed,
            }) => {
                tracing::warn!(
                    action = kind.as_str_name(),
                    detail,
                    may_have_landed,
                    "a user write failed"
                );
                record.outcome = ActionOutcome::Failed;
                self.log_outcome(self.outcome(&record).await);
                let message = if may_have_landed {
                    "the GitHub write failed and may have been made"
                } else {
                    "the GitHub write failed"
                };
                Err(Status::new(
                    if may_clear {
                        Code::Unavailable
                    } else {
                        Code::FailedPrecondition
                    },
                    message,
                ))
            }
            Err(UserWriteError::Invalid(_)) => {
                // The target was checked before anything was read; this is never reached.
                record.outcome = ActionOutcome::Failed;
                self.log_outcome(self.outcome(&record).await);
                Err(invalid_request("target"))
            }
        }
    }

    /// Inserts `record`, `started`, in a transaction of its own.
    async fn started(&self, record: &ActionRecord) -> Result<(), AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        match actions::insert(&tx, record).await {
            Ok(()) => tx.commit().await.map_err(AuthStoreError::Tx),
            Err(error) => {
                roll_back(tx).await;
                Err(error)
            }
        }
    }

    /// Sets `record`'s outcome and object id, in a transaction of its own.
    async fn outcome(&self, record: &ActionRecord) -> Result<(), AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        match actions::update(&tx, record).await {
            Ok(_) => tx.commit().await.map_err(AuthStoreError::Tx),
            Err(error) => {
                roll_back(tx).await;
                Err(error)
            }
        }
    }

    /// Records `record` refused and drops `user`'s cached role on `repository` in one
    /// transaction, then the envoy's cached grants on it. The role is dropped whether or not the
    /// plane serves the grants and whether or not their drop succeeds; a failed transaction drops
    /// it again on its own. Every failure is logged: GitHub's refusal is answered all the same.
    async fn refused(&self, record: &ActionRecord, repository: &str, user: &GitHubUserId) {
        let recorded = async {
            let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
            let wrote = async {
                actions::update(&tx, record).await?;
                repo_roles::invalidate(&tx, repository, user).await?;
                Ok::<_, AuthStoreError>(())
            }
            .await;
            match wrote {
                Ok(()) => tx.commit().await.map_err(AuthStoreError::Tx),
                Err(error) => {
                    roll_back(tx).await;
                    Err(error)
                }
            }
        }
        .await;
        if let Err(error) = recorded {
            tracing::warn!(error = %error, "a refused user write's record and role drop failed");
            if let Err(error) = self.drop_role(repository, user).await {
                tracing::warn!(error = %error, "a refused user write's role drop failed");
            }
        }
        if let Some(grants) = &self.grants
            && let Err(error) = grants.refused(repository, user).await
        {
            tracing::warn!(error = %error, "a refused user write's grants drop failed");
        }
    }

    /// Drops `user`'s cached role on `repository`, in a transaction of its own.
    async fn drop_role(&self, repository: &str, user: &GitHubUserId) -> Result<(), AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        match repo_roles::invalidate(&tx, repository, user).await {
            Ok(_) => tx.commit().await.map_err(AuthStoreError::Tx),
            Err(error) => {
                roll_back(tx).await;
                Err(error)
            }
        }
    }

    /// Records `record` failed and breaks the caller's link in one transaction, which appends
    /// the identity's `availability.link_changed` when it changes the link.
    async fn unauthorised(&self, record: &ActionRecord) -> Result<(), AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        let wrote = async {
            actions::update(&tx, record).await?;
            mark_link_broken(&tx, &record.identity, (self.clock)()).await?;
            Ok::<_, AuthStoreError>(())
        }
        .await;
        match wrote {
            Ok(()) => tx.commit().await.map_err(AuthStoreError::Tx),
            Err(error) => {
                roll_back(tx).await;
                Err(error)
            }
        }
    }

    /// Logs an outcome record that failed; the answer stands.
    fn log_outcome(&self, recorded: Result<(), AuthStoreError>) {
        if let Err(error) = recorded {
            tracing::warn!(error = %error, "a user write's outcome was not recorded");
        }
    }
}

/// The record's target: `owner/name#N`, `owner/name#N/comments/ID` for a comment, or
/// `owner/name` for a repository.
fn target_name(target: &Target) -> String {
    let repository = target.repository();
    match target {
        Target::Comment {
            number, comment, ..
        } => format!("{repository}#{number}/comments/{comment}"),
        Target::Item { number, .. } | Target::Pull { number, .. } => {
            format!("{repository}#{number}")
        }
        Target::Repository { .. } => repository.to_owned(),
    }
}

/// `UNAVAILABLE`: the write's availability could not be evaluated.
fn not_evaluated() -> Status {
    Status::unavailable("the write's availability could not be evaluated; try again")
}

/// `PERMISSION_DENIED` with an `ErrorInfo` of reason [`ACTION_REFUSED`] in [`ERROR_DOMAIN`] and
/// an `ActionRefusal` of `action`, `reason` and `url`.
pub fn refusal(action: ActionKind, reason: AvailabilityReason, url: String) -> Status {
    refusal_with(
        action,
        reason,
        url,
        "the write is refused; perform it on GitHub",
        HashMap::new(),
    )
}

/// The status of [`refusal`] with `message` and the `ErrorInfo` `metadata`: `PERMISSION_DENIED`
/// with an `ErrorInfo` of reason [`ACTION_REFUSED`] in [`ERROR_DOMAIN`] and an `ActionRefusal`
/// of `action`, `reason` and `url`. A refused plane administration action has no GitHub page, so
/// it passes an empty `url` and a message of its own.
pub fn refusal_with(
    action: ActionKind,
    reason: AvailabilityReason,
    url: String,
    message: &str,
    metadata: HashMap<String, String>,
) -> Status {
    let info = tonic_types::pb::ErrorInfo {
        reason: ACTION_REFUSED.to_owned(),
        domain: ERROR_DOMAIN.to_owned(),
        metadata,
    };
    let detail = ActionRefusal {
        action: action as i32,
        reason: reason as i32,
        url,
    };
    let status = tonic_types::pb::Status {
        code: Code::PermissionDenied.into(),
        message: message.to_owned(),
        details: vec![
            Any {
                type_url: format!("{TYPE_URL_PREFIX}google.rpc.ErrorInfo"),
                value: info.encode_to_vec(),
            },
            Any {
                type_url: format!("{TYPE_URL_PREFIX}{}", ActionRefusal::full_name()),
                value: detail.encode_to_vec(),
            },
        ],
    };
    Status::with_details(
        Code::PermissionDenied,
        message,
        status.encode_to_vec().into(),
    )
}

/// `UNAVAILABLE` with a `google.rpc.RetryInfo` of `wait`.
fn rate_limited(wait: Duration) -> Status {
    Status::with_error_details(
        Code::Unavailable,
        "GitHub rate-limited the write; try again after the retry delay",
        ErrorDetails::with_retry_info(Some(wait)),
    )
}

/// Rolls `tx` back, logging a failure.
async fn roll_back(tx: PgTx) {
    if let Err(error) = tx.rollback().await {
        tracing::warn!(error = %error, "a user write's transaction did not roll back");
    }
}
