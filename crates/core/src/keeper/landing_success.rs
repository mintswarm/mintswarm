//! The keeper's success post: right before it squash-merges a pipeline pull request
//! ([`super::pipeline_pull`]) a person approved, the keeper sets [`LANDING_CHECK`] to `success`
//! on the approved head, so the ruleset that requires it lets the merge through, and sets it back
//! when the merge lands nothing.
//!
//! - [`before`] reads the keeper's own run of [`LANDING_CHECK`] from the head's check runs, the
//!   caller's last read: only the run whose App is the keeper's own slug ([`own_slug`]) counts,
//!   since that is the run [`post_success`] and [`restore`] write. Its `success` is
//!   [`Before::Success`], and no post is made; any other state is kept to be restored.
//! - [`post_success`] posts `success` with the state's fixed title and [`APPROVED_SUMMARY`].
//! - [`restore`] posts the earlier state back, or `action_required` when the head had no keeper
//!   run, since GitHub cannot delete a check run, with the state's fixed title and
//!   [`RESTORED_SUMMARY`]. A restore that still fails logs the `landing_check_restore_failed`
//!   event.
//!
//! Each write is tried once more when its failure may clear, and never when the host refused it
//! for good ([`CheckRunPosts::refused_for_good`]). Through a rate limit's long pause
//! [`post_success`] fails at once, so no merge follows on facts read before the pause, while
//! [`restore`] waits the pause out: a later evaluation takes the `success` it finds for the
//! state to keep, so nothing else would set the run back.
//!
//! [`is_keeper_landing`] is the skipped poster's wider matcher: the keeper's own run or one by
//! any App `tracker.actions.merge.apps` lists.

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{CheckRun, Login, is_keeper_app};
use mintswarm_github::{CheckRunContent, CheckRunState};

use super::pr::state_title;
use super::skipped::LANDING_CHECK;
use crate::tracker::CheckRunPosts;

/// The summary of the keeper's `success` post.
pub const APPROVED_SUMMARY: &str =
    "A person approved this head; the keeper lands it through its pipeline.";

/// The summary of a run the keeper set back after a merge that did not happen.
pub const RESTORED_SUMMARY: &str =
    "The keeper's merge did not happen, so the check is set back to what it was before.";

/// `keeper`'s App slug: the login without a `[bot]` suffix, matched ignoring ASCII case.
pub fn own_slug(keeper: &Login) -> &str {
    let bot = keeper.0.as_str();
    bot.len()
        .checked_sub(5)
        .filter(|&at| bot.is_char_boundary(at) && bot[at..].eq_ignore_ascii_case("[bot]"))
        .map_or(bot, |at| &bot[..at])
}

/// Whether `run` is [`LANDING_CHECK`] by the keeper itself: its App is [`own_slug`] of `keeper`,
/// ignoring ASCII case.
pub fn is_own_landing(run: &CheckRun, keeper: &Login) -> bool {
    run.name == LANDING_CHECK
        && run
            .app
            .as_deref()
            .is_some_and(|app| app.eq_ignore_ascii_case(own_slug(keeper)))
}

/// Whether `run` is [`LANDING_CHECK`] by a keeper App: the keeper's own ([`is_own_landing`]), or
/// one of `apps`, the slugs `tracker.actions.merge.apps` lists.
pub fn is_keeper_landing(run: &CheckRun, keeper: &Login, apps: &[String]) -> bool {
    is_own_landing(run, keeper)
        || (run.name == LANDING_CHECK && is_keeper_app(run.app.as_deref(), apps))
}

/// The keeper's own [`LANDING_CHECK`] on a head before the success post.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Before {
    /// The keeper's run is already `success`: no post is made.
    Success,
    /// The keeper's run is in this state, never [`CheckRunState::Success`]: a run not completed
    /// is [`CheckRunState::InProgress`], and a conclusion no state can post is
    /// [`CheckRunState::ActionRequired`].
    State(CheckRunState),
    /// The head has no keeper run of its own.
    Absent,
}

impl Before {
    /// The state a [`restore`] posts: the earlier state, or `action_required` when there was
    /// none.
    pub fn restored(self) -> CheckRunState {
        match self {
            Before::Success => CheckRunState::Success,
            Before::State(state) => state,
            Before::Absent => CheckRunState::ActionRequired,
        }
    }
}

/// The keeper's own [`LANDING_CHECK`] among `runs`, the first that [`is_own_landing`] matches.
pub fn before(runs: &[CheckRun], keeper: &Login) -> Before {
    let Some(run) = runs.iter().find(|run| is_own_landing(run, keeper)) else {
        return Before::Absent;
    };
    if run.status != "completed" {
        return Before::State(CheckRunState::InProgress);
    }
    match run.conclusion.as_deref() {
        Some("success") => Before::Success,
        Some("failure") => Before::State(CheckRunState::Failure),
        Some("neutral") => Before::State(CheckRunState::Neutral),
        Some("skipped") => Before::State(CheckRunState::Skipped),
        _ => Before::State(CheckRunState::ActionRequired),
    }
}

/// What became of the keeper's [`LANDING_CHECK`] on a head the merge path reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandingCheck {
    /// The keeper's run was already `success`; nothing was posted.
    Kept,
    /// `success` was posted.
    Posted,
    /// `success` was posted, the merge landed nothing, and the run was set back to this state.
    Restored(CheckRunState),
    /// `success` was posted, the merge landed nothing, and setting the run back failed: the head
    /// keeps `success`.
    RestoreFailed,
}

impl LandingCheck {
    /// The fact's name in a JSON line: `kept`, `posted`, `restored` or `restore_failed`.
    pub fn name(self) -> &'static str {
        match self {
            LandingCheck::Kept => "kept",
            LandingCheck::Posted => "posted",
            LandingCheck::Restored(_) => "restored",
            LandingCheck::RestoreFailed => "restore_failed",
        }
    }
}

/// Posts `state` on `sha`, tried once more when the failure may clear.
async fn post_with_retry<T: CheckRunPosts>(
    tracker: &T,
    sha: &RevId,
    state: CheckRunState,
    summary: &str,
) -> Result<(), T::Error> {
    let content = CheckRunContent::new(state_title(state).to_owned(), summary);
    match tracker
        .post_check_run(sha.clone(), LANDING_CHECK, state, &content)
        .await
    {
        Ok(()) => Ok(()),
        Err(error) if T::refused_for_good(&error) => Err(error),
        Err(_) => {
            tracker
                .post_check_run(sha.clone(), LANDING_CHECK, state, &content)
                .await
        }
    }
}

/// Posts [`LANDING_CHECK`] at `success` on `sha`, titled with the state's fixed title and
/// [`APPROVED_SUMMARY`], tried once more when the failure may clear.
///
/// # Errors
///
/// The last post's error; [`CheckRunPosts::refused_for_good`] says whether it can ever land.
pub async fn post_success<T: CheckRunPosts>(tracker: &T, sha: &RevId) -> Result<(), T::Error> {
    post_with_retry(tracker, sha, CheckRunState::Success, APPROVED_SUMMARY).await
}

/// Sets [`LANDING_CHECK`] on `sha` of `pr` back to `before`'s state ([`Before::restored`]),
/// titled with the state's fixed title and [`RESTORED_SUMMARY`], tried once more when the
/// failure may clear, and again after each wait a post was too long paused to be sent in
/// ([`CheckRunPosts::unsent_wait`]): [`LandingCheck::Restored`], or
/// [`LandingCheck::RestoreFailed`] after the `landing_check_restore_failed` warning.
pub async fn restore<T: CheckRunPosts>(
    tracker: &T,
    pr: &PrNumber,
    sha: &RevId,
    before: Before,
) -> LandingCheck {
    let state = before.restored();
    let posted = loop {
        let posted = post_with_retry(tracker, sha, state, RESTORED_SUMMARY).await;
        match posted.as_ref().err().and_then(T::unsent_wait) {
            Some(wait) => tokio::time::sleep(wait).await,
            None => break posted,
        }
    };
    match posted {
        Ok(()) => LandingCheck::Restored(state),
        Err(error) => {
            tracing::warn!(
                target: "keeper",
                event = "landing_check_restore_failed",
                pr = pr.0,
                head = %sha.0,
                %error,
                "mintswarm/landing stays at success on a head the merge did not land"
            );
            LandingCheck::RestoreFailed
        }
    }
}
