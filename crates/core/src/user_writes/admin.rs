//! The admin path of a person's GitHub writes (design #634 §10.2, §12 and §14): the five
//! endpoint admin rows, branch protection, rulesets, repository settings, issue types and issue
//! fields, made with the person's user token, each kept as a user action record in
//! `user_actions`.
//!
//! [`UserWritePath::admin_write`] runs these steps for one write:
//!
//! 1. it refuses a repository that is not `owner/name` with `INVALID_ARGUMENT`
//!    (`REQUEST_INVALID`, field `target`) before anything is read, written or sent;
//! 2. it decides the action's availability again on the repository, as the item path does. A
//!    `confirm` answers [`AdminWritten::Confirm`]; a state other than `act` is refused with
//!    `PERMISSION_DENIED` and an `ActionRefusal` naming the reason and the fallback URL, the
//!    repository's or its organisation's settings page. Neither writes a record or sends a
//!    request;
//! 3. it runs the window step, [`admin_window::perform`], for the action's purpose under
//!    [`AdminScope::GitHub`](mintswarm_domain::auth::AdminScope::GitHub), at the path's time,
//!    and in the same transaction inserts the `started` record, its target `owner/name` and its
//!    `requested_at` that time. Only a window a GitHub fresh sign-in opened holds the action, and
//!    the step re-tests it under the session's row lock, so a window that closed since the
//!    caller's session was read is caught. A step that answers `confirm` rolls back and answers
//!    [`AdminWritten::Confirm`], with no record and no request. Otherwise the transaction resets
//!    `admin_window_at` to that time and commits, before the user token is taken, so the session's
//!    row lock is never held while the token's refresh takes the link's row. A lock that is not
//!    granted in time, or any store failure, answers `UNAVAILABLE` with nothing sent;
//! 4. it takes the user token, makes the write through [`UserWrites::admin_write`], and records
//!    and answers the outcome as the item path does.
//!
//! A write GitHub then refuses has still reset the window: the step runs before the request.

use std::time::Duration;

use mintswarm_domain::auth::{ActionKindName, ActionOutcome, ActionRecord, ActionTarget};
use mintswarm_domain::ids::{ActionId, ProjectId};
use mintswarm_proto::auth::v1::{ActionKind, AvailabilityReason, AvailabilityState};
use tonic::Status;
use uuid::Uuid;

use super::{UserWritePath, Written, not_evaluated, refusal, roll_back};
use crate::admin_window::{self, WindowStep};
use crate::api_write::invalid_request;
use crate::auth_service::Caller;
use crate::auth_store::{AuthStoreError, actions};
use crate::availability::{Target, decide, urls};
use crate::ext::PgTx;
use crate::tracker::github::AdminWrite;
use crate::watch::AdmissionLookup;

/// One admin write a person asks for: the write, on a repository of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminWriteRequest {
    /// The project whose admission settings judge the write.
    pub project: ProjectId,
    /// The repository, `owner/name`; issue types and issue fields go to its owner.
    pub repository: String,
    /// The write.
    pub write: AdminWrite,
}

/// What an admin write answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminWritten {
    /// GitHub took the write.
    Done(Written),
    /// The window does not hold the write: the person confirms with a GitHub fresh sign-in
    /// first. Nothing was recorded or sent.
    Confirm,
}

impl UserWritePath {
    /// Makes `request`'s admin write for `caller`, as the module's docs set out.
    ///
    /// # Errors
    ///
    /// The statuses of the module's docs.
    pub async fn admin_write(
        &self,
        caller: &Caller,
        request: AdminWriteRequest,
    ) -> Result<AdminWritten, Status> {
        let AdminWriteRequest {
            project,
            repository,
            write,
        } = request;
        if !is_repository(&repository) {
            return Err(invalid_request("target"));
        }
        let kind = write.kind();
        let target = Target::Repository {
            repository: repository.clone(),
        };
        let trust = match self.admission.get(&project) {
            AdmissionLookup::Loaded(settings) => {
                Some(settings.actions.for_repository(&repository).clone())
            }
            AdmissionLookup::NotLoaded => None,
        };
        let Some(facts) = self
            .availability
            .facts(caller, &project, &repository, &[kind], trust)
            .await
        else {
            return Err(not_evaluated());
        };
        let Some(availability) = decide(&facts, kind, &target) else {
            return Err(not_evaluated());
        };
        if availability.state == AvailabilityState::Confirm as i32 {
            return Ok(AdminWritten::Confirm);
        }
        let fallback = urls::fallback_url(&facts.git, kind, &target);
        if availability.state != AvailabilityState::Act as i32 {
            let reason = AvailabilityReason::try_from(availability.reason)
                .unwrap_or(AvailabilityReason::Unspecified);
            let url = if availability.url.is_empty() {
                fallback
            } else {
                availability.url
            };
            return Err(refusal(kind, reason, url));
        }
        let Some(github_user) = facts.github_user.clone() else {
            tracing::warn!("an available admin write's facts hold no linked GitHub user");
            return Err(not_evaluated());
        };
        let now = (self.clock)();
        let mut record = ActionRecord {
            id: ActionId(Uuid::now_v7().hyphenated().to_string()),
            identity: caller.identity.id.clone(),
            session: caller.session.id.clone(),
            github_user: github_user.clone(),
            action_kind: ActionKindName(kind.as_str_name().to_owned()),
            target: ActionTarget(repository.clone()),
            requested_at: now,
            outcome: ActionOutcome::Started,
            github_object_id: None,
            echo_delivery_id: None,
            project: Some(project),
            value: None,
            echo_object_id: None,
        };
        match self
            .window_step(caller, &record, kind, facts.admin_window_length)
            .await
        {
            Ok(WindowStep::Reset) => {}
            Ok(WindowStep::Confirm) => return Ok(AdminWritten::Confirm),
            Err(error) => {
                tracing::warn!(error = %error, "an admin write's window step failed");
                return Err(Status::unavailable(
                    "the admin window could not be checked; try again",
                ));
            }
        }
        let token = self.user_token(caller, &mut record).await?;
        let written = self.writes.admin_write(&token, &repository, &write).await;
        self.finish(record, kind, &repository, &github_user, fallback, written)
            .await
            .map(AdminWritten::Done)
    }

    /// The window step of `kind` under a window of `length`, and the `started` record of
    /// `record`, in one transaction: it commits only on [`WindowStep::Reset`], with the window
    /// reset to `record`'s `requested_at`, and rolls back on [`WindowStep::Confirm`] and on any
    /// failure.
    async fn window_step(
        &self,
        caller: &Caller,
        record: &ActionRecord,
        kind: ActionKind,
        length: Duration,
    ) -> Result<WindowStep, AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        let stepped = async {
            let step = admin_window::perform(
                &tx,
                &caller.session.id,
                &admin_window::purpose(kind),
                admin_window::scope(kind),
                length,
                record.requested_at,
            )
            .await?;
            if step == WindowStep::Reset {
                actions::insert(&tx, record).await?;
            }
            Ok::<_, AuthStoreError>(step)
        }
        .await;
        match stepped {
            Ok(WindowStep::Reset) => {
                tx.commit().await.map_err(AuthStoreError::Tx)?;
                Ok(WindowStep::Reset)
            }
            Ok(WindowStep::Confirm) => {
                roll_back(tx).await;
                Ok(WindowStep::Confirm)
            }
            Err(error) => {
                roll_back(tx).await;
                Err(error)
            }
        }
    }
}

/// Whether `repository` is `owner/name`: two non-empty parts and one slash.
fn is_repository(repository: &str) -> bool {
    repository
        .split_once('/')
        .is_some_and(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
}
