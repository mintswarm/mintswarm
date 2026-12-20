//! The keeper's success post: right before it squash-merges a pipeline pull request
//! ([`super::pipeline_pull`]) a person approved, the keeper sets [`LANDING_CHECK`] to `success`
//! on the approved head, so the ruleset that requires it lets the merge through, and sets it back
//! when the merge lands nothing.
//!
//! - [`before`] reads the keeper's own run of [`LANDING_CHECK`] from the head's check runs, the
//!   caller's last read: only the run whose App is the keeper's own slug ([`own_slug`]) counts,
//!   since that is the run [`post_success`] and [`restore`] write. Its `success` is
//!   [`Before::Success`], and no post is made; any other state is kept to be restored.
//! - [`post_success`] posts `success` with the state's fixed title, [`APPROVED_SUMMARY`] and an
//!   external id no other post has: the [`SuccessPost`] made once for each merge attempt.
//! - [`restore`] posts the earlier state back, or `action_required` when the head had no keeper
//!   run, since GitHub cannot delete a check run, with the state's fixed title and
//!   [`RESTORED_SUMMARY`]. It writes only over its own attempt's [`SuccessPost`], told by the
//!   external id since every writer shares the App's one run, and leaves a run that holds anything
//!   else by then, another attempt's success post included ([`LandingCheck::Left`]), which logs
//!   the `landing_check_left` event. A restore that still fails logs the
//!   `landing_check_restore_failed` event.
//!
//! An attempt that reads this success post as [`Before::Success`] posts nothing of its own, so a
//! restore cannot tell that it relies on the run, and sets it back.
//!
//! Each write is tried once more when its failure may clear, and never when the host refused it
//! for good ([`CheckRunPosts::refused_for_good`]). Through a rate limit's long pause
//! [`post_success`] fails at once, so no merge follows on facts read before the pause, while
//! [`restore`] waits the pause out: a later evaluation takes the `success` it finds for the
//! state to keep, so nothing else would set the run back. The run is looked up again after each
//! wait ([`CheckRunPosts::replace_check_run`]). It tells its caller of each wait before it starts
//! ([`OnWait`]).
//!
//! [`is_keeper_landing`] is the skipped poster's wider matcher: the keeper's own run or one by
//! any App `tracker.actions.merge.apps` lists.

use std::time::Duration;

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{CheckRun, Login, is_keeper_app};
use mintswarm_github::{CheckRunContent, CheckRunState};

use serde_json::{Value, json};
use uuid::Uuid;

use super::pr::state_title;
use super::skipped::LANDING_CHECK;
use crate::tracker::CheckRunPosts;

/// The summary of the keeper's `success` post.
pub const APPROVED_SUMMARY: &str =
    "A person approved this head; the keeper lands it through its pipeline.";

/// The summary of a run the keeper set back after a merge that did not happen.
pub const RESTORED_SUMMARY: &str =
    "The keeper's merge did not happen, so the check is set back to what it was before.";

/// The event of a wait before the keeper sets the check back, in the log and in
/// [`RestoreWait::line`].
pub const RESTORE_WAITS: &str = "landing_check_restore_waits";

/// The shortest wait between two rounds of a [`restore`].
const MIN_WAIT: Duration = Duration::from_secs(1);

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
    /// `success` was posted, the merge landed nothing, and the run no longer held that post when
    /// it was to be set back: someone else changed it meanwhile, and it was left as it is.
    Left,
}

impl LandingCheck {
    /// The fact's name in a JSON line: `kept`, `posted`, `restored`, `restore_failed` or
    /// `left`.
    pub fn name(self) -> &'static str {
        match self {
            LandingCheck::Kept => "kept",
            LandingCheck::Posted => "posted",
            LandingCheck::Restored(_) => "restored",
            LandingCheck::RestoreFailed => "restore_failed",
            LandingCheck::Left => "left",
        }
    }
}

/// The `success` post of one merge attempt: what [`post_success`] sends, its retry included, and
/// the only content [`restore`] writes over. Its external id is its own, so another attempt's
/// success post differs from it, is written over it, and is never taken for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuccessPost(CheckRunContent);

impl SuccessPost {
    /// A post no other equals: the state's fixed title, [`APPROVED_SUMMARY`] and the external id
    /// `keeper-merge/<uuid>`.
    pub fn unique() -> Self {
        Self(CheckRunContent {
            external_id: Some(format!("keeper-merge/{}", Uuid::now_v7())),
            ..CheckRunContent::new(state_title(CheckRunState::Success), APPROVED_SUMMARY)
        })
    }

    /// The content of the check run.
    pub fn content(&self) -> &CheckRunContent {
        &self.0
    }
}

/// Posts `state` with `content` on `sha`, tried once more when the failure may clear. With an
/// `expected` state and content, each try writes over nothing else. `false` when the run held
/// something else and was left.
async fn post_with_retry<T: CheckRunPosts>(
    tracker: &T,
    sha: &RevId,
    expected: Option<(CheckRunState, &CheckRunContent)>,
    state: CheckRunState,
    content: &CheckRunContent,
) -> Result<bool, T::Error> {
    let post = async || match expected {
        Some(expected) => {
            tracker
                .replace_check_run(sha.clone(), LANDING_CHECK, expected, state, content)
                .await
        }
        None => tracker
            .post_check_run(sha.clone(), LANDING_CHECK, state, content)
            .await
            .map(|()| true),
    };
    match post().await {
        Err(error) if !T::refused_for_good(&error) => post().await,
        posted => posted,
    }
}

/// Posts [`LANDING_CHECK`] at `success` on `sha` with `post`'s content, tried once more when the
/// failure may clear.
///
/// # Errors
///
/// The last post's error; [`CheckRunPosts::refused_for_good`] says whether it can ever land.
pub async fn post_success<T: CheckRunPosts>(
    tracker: &T,
    sha: &RevId,
    post: &SuccessPost,
) -> Result<(), T::Error> {
    post_with_retry(tracker, sha, None, CheckRunState::Success, post.content())
        .await
        .map(|_| ())
}

/// A wait [`restore`] is about to make: a rate limit that names how long it lasts holds back the
/// post that sets [`LANDING_CHECK`] back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreWait {
    /// The pull request.
    pub pr: PrNumber,
    /// The head whose check still reads `success`.
    pub head: RevId,
    /// How long the wait lasts.
    pub wait: Duration,
}

impl RestoreWait {
    /// The wait in whole seconds, rounded up.
    pub fn secs(&self) -> u64 {
        self.wait.as_secs() + u64::from(self.wait.subsec_nanos() > 0)
    }

    /// The wait's JSON line among the keeper's evaluation lines: `evaluator` (`keeper-merge`),
    /// `event` ([`RESTORE_WAITS`]), `pr`, `head` and `wait_secs`.
    pub fn line(&self) -> Value {
        json!({
            "evaluator": "keeper-merge",
            "event": RESTORE_WAITS,
            "pr": self.pr.0,
            "head": self.head.0,
            "wait_secs": self.secs(),
        })
    }
}

/// What a caller does with each [`RestoreWait`] before it starts, so that a wait shows while it
/// lasts: the plane writes its JSON line, and `tool land` a line on stderr.
#[derive(Clone, Copy)]
pub struct OnWait<'a>(pub &'a (dyn Fn(&RestoreWait) + Send + Sync));

impl std::fmt::Debug for OnWait<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OnWait")
    }
}

/// Sets [`LANDING_CHECK`] on `sha` of `pr` back to `before`'s state ([`Before::restored`]),
/// titled with the state's fixed title and [`RESTORED_SUMMARY`], tried once more when the
/// failure may clear: [`LandingCheck::Restored`], or [`LandingCheck::RestoreFailed`] after the
/// `landing_check_restore_failed` warning.
///
/// When the last try ended on a rate limit that names its wait
/// ([`CheckRunPosts::rate_limit_wait`]), it waits that long and starts again, as often as the
/// host asks. Only `post`, the attempt's own success post, is written over, and the run is looked
/// up again after every wait: a run that holds anything else by then, such as the success post of
/// another attempt made during the wait, is left as it is: [`LandingCheck::Left`], after the
/// `landing_check_left` event. Each wait is first
/// logged as the [`RESTORE_WAITS`] warning and given to `on_wait`. A process stopped during a
/// wait leaves the check at `success`, and no later evaluation sets it back.
pub async fn restore<T: CheckRunPosts>(
    tracker: &T,
    pr: &PrNumber,
    sha: &RevId,
    before: Before,
    post: &SuccessPost,
    on_wait: OnWait<'_>,
) -> LandingCheck {
    let state = before.restored();
    let content = CheckRunContent::new(state_title(state), RESTORED_SUMMARY);
    let expected = Some((CheckRunState::Success, post.content()));
    let posted = loop {
        let posted = post_with_retry(tracker, sha, expected, state, &content).await;
        let Some(wait) = posted.as_ref().err().and_then(T::rate_limit_wait) else {
            break posted;
        };
        let waits = RestoreWait {
            pr: pr.clone(),
            head: sha.clone(),
            // A host that names no real wait is not asked again without one.
            wait: wait.max(MIN_WAIT),
        };
        tracing::warn!(
            target: "keeper",
            event = RESTORE_WAITS,
            pr = pr.0,
            head = %sha.0,
            wait_secs = waits.secs(),
            "mintswarm/landing stays at success until a rate limit's wait is over"
        );
        (on_wait.0)(&waits);
        tokio::time::sleep(waits.wait).await;
    };
    match posted {
        Ok(true) => LandingCheck::Restored(state),
        Ok(false) => {
            tracing::warn!(
                target: "keeper",
                event = "landing_check_left",
                pr = pr.0,
                head = %sha.0,
                "someone else changed mintswarm/landing on a head the merge did not land, so it \
                 was not set back"
            );
            LandingCheck::Left
        }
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
