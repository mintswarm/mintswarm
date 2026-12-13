//! The keeper's skipped poster: a pull request into the work branch that is not a pipeline pull
//! request ([`super::pipeline_pull`]) gets the keeper check [`LANDING_CHECK`] at `skipped` on
//! its head, so a ruleset that requires the check does not hold it pending for ever. People's
//! pull requests, glossary pull requests and fork pull requests are among them.
//!
//! [`post`] runs on the keeper evaluation's one read of the pull request:
//!
//! - A pull request that is not open, or whose base is not the work branch, is `skipped`, and
//!   nothing is read or written.
//! - The head's check runs are read first. A run named [`LANDING_CHECK`] by a keeper App, the
//!   keeper's own (`settings.bot` without its `[bot]` suffix, ignoring ASCII case) or one
//!   `tracker.actions.merge.apps` lists ([`is_keeper_app`]), is `kept`: a judged landing is never
//!   painted over.
//! - Otherwise the check is `posted` at [`CheckRunState::Skipped`] on the head commit itself,
//!   with the state's fixed title ([`check_title`]) and [`SUMMARY`]; the commit is not checked
//!   against the pull request, so a fork's head takes it as any other.
//! - A failed check run read, or a post that may clear, is `failed` and tried again; a post the
//!   host refuses for good ([`CheckRunPosts::refused_for_good`]) is `failed` and not.
//!
//! Each outcome is one JSON line: `evaluator` (`keeper-skipped`), `pr`, `head`, `outcome` and
//! `detail`.

use mintswarm_config::Action;
use mintswarm_domain::tracker::{CheckRun, PullDetail, Reviews, is_keeper_app};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{CheckRunContent, CheckRunState};
use serde_json::json;

use super::evaluate::Evaluation;
use super::pr::check_title;
use crate::state_sync::Settings;
use crate::tracker::CheckRunPosts;

/// The keeper check the poster writes, and whose keeper run on a head it keeps.
pub const LANDING_CHECK: &str = "mintswarm/landing";

/// The summary of a posted check.
pub const SUMMARY: &str = "No mintswarm pipeline lands this pull request.";

/// Posts [`LANDING_CHECK`] at `skipped` on `pull`'s head, as the module doc describes, against
/// `work_branch`, the branch the keeper evaluates pull requests into.
pub async fn post<T>(
    tracker: &T,
    settings: &Settings,
    pull: &PullDetail,
    work_branch: &BranchName,
) -> Evaluation
where
    T: Reviews + CheckRunPosts,
{
    let line = |outcome: &str, detail: String, retry: bool| Evaluation {
        retry,
        line: json!({
            "evaluator": "keeper-skipped",
            "pr": pull.number.0,
            "head": pull.head.0,
            "outcome": outcome,
            "detail": detail,
        }),
    };
    if pull.state != "open" {
        return line(
            "skipped",
            format!("the pull request is {}", pull.state),
            false,
        );
    }
    if pull.base != *work_branch {
        return line(
            "skipped",
            format!(
                "the base {} is not the work branch {}",
                pull.base.0, work_branch.0
            ),
            false,
        );
    }
    let runs = match tracker.read_check_runs(pull.head.clone()).await {
        Ok(runs) => runs,
        Err(error) => return line("failed", format!("check run read: {error}"), true),
    };
    if let Some(run) = runs.iter().find(|run| is_keeper_landing(run, settings)) {
        return line(
            "kept",
            format!(
                "the head already has {LANDING_CHECK} by {}",
                run.app.as_deref().unwrap_or_default()
            ),
            false,
        );
    }
    let state = CheckRunState::Skipped;
    let title = match check_title(None, state) {
        Ok(title) => title,
        Err(error) => return line("failed", format!("check run title: {error}"), false),
    };
    let content = CheckRunContent::new(title, SUMMARY);
    match tracker
        .post_check_run(pull.head.clone(), LANDING_CHECK, state, &content)
        .await
    {
        Ok(()) => line("posted", format!("{LANDING_CHECK} skipped"), false),
        Err(error) => {
            let retry = !T::refused_for_good(&error);
            line("failed", format!("check run post: {error}"), retry)
        }
    }
}

/// Whether `run` is [`LANDING_CHECK`] by a keeper App: the keeper's own slug, or one of
/// `tracker.actions.merge.apps`.
fn is_keeper_landing(run: &CheckRun, settings: &Settings) -> bool {
    if run.name != LANDING_CHECK {
        return false;
    }
    let bot = settings.bot.0.as_str();
    let own = bot
        .len()
        .checked_sub(5)
        .filter(|&at| bot.is_char_boundary(at) && bot[at..].eq_ignore_ascii_case("[bot]"))
        .map_or(bot, |at| &bot[..at]);
    run.app
        .as_deref()
        .is_some_and(|app| app.eq_ignore_ascii_case(own))
        || is_keeper_app(
            run.app.as_deref(),
            &settings.actions.get(Action::Merge).apps,
        )
}
