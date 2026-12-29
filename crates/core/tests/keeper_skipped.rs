//! The pipeline pull request rule and the keeper's skipped poster against the fake tracker: a
//! pull request into the work branch that no pipeline lands gets `mintswarm/landing` at
//! `skipped` on its head, unless a keeper App's run of it is there. Cases check the posts, the
//! outcomes and the retry flag, never wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{
    AWAITING_MERGE, Action, ActionTable, ActionTrust, People, StateOption, StateSettings,
    StatusMode, Trust,
};
use mintswarm_core::keeper::evaluate::{Evaluation, evaluate};
use mintswarm_core::keeper::landing_success::OnWait;
use mintswarm_core::keeper::pipeline_pull::is_pipeline_pull;
use mintswarm_core::keeper::skipped::LANDING_CHECK;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{CheckRun, Login, PullDetail};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::CheckRunState;

const REPO: &str = "mintswarm/mintswarm";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const KEEPER_APP: &str = "mintswarm-dev-keeper";
const SECOND_KEEPER_APP: &str = "mintswarm-keeper";
const BEE: &str = "mintswarm-dev-bee[bot]";
const PERSON: &str = "zmij";
const PR: u64 = 900;

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn head() -> RevId {
    RevId("b".repeat(40))
}

fn master() -> BranchName {
    BranchName("master".to_owned())
}

/// An open pull request `PR` into `master` from `branch` by `author`, its mergeability known.
fn pull(branch: &str, author: Option<&str>) -> PullDetail {
    PullDetail {
        number: PrNumber(PR),
        url: format!("https://github.com/{REPO}/pull/{PR}"),
        title: "feat(core): a change".to_owned(),
        state: "open".to_owned(),
        draft: false,
        base: master(),
        branch: BranchName(branch.to_owned()),
        head: head(),
        head_repo: Some(REPO.to_owned()),
        labels: Vec::new(),
        mergeable: Some(true),
        mergeable_state: Some("clean".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: author.map(login),
        body: String::new(),
        created_at: "2026-12-01T09:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    }
}

fn person_pull() -> PullDetail {
    pull("feature/a-change", Some(PERSON))
}

fn landing(app: &str, conclusion: &str) -> CheckRun {
    CheckRun {
        id: 1,
        name: LANDING_CHECK.to_owned(),
        status: "completed".to_owned(),
        conclusion: Some(conclusion.to_owned()),
        app: Some(app.to_owned()),
        suite: Some(1),
    }
}

fn settings() -> Settings {
    Settings {
        repository: REPO.to_owned(),
        bot: login(KEEPER),
        peer_logins: Vec::new(),
        trust: Trust::default().into(),
        state: StateSettings {
            source: FieldSource::Field {
                name: "msw-state".to_owned(),
            },
            status: StatusMode::Off,
            options: [AWAITING_MERGE, "implementing"]
                .into_iter()
                .map(|name| StateOption {
                    name: name.to_owned(),
                    status: None,
                })
                .collect(),
        },
        actions: ActionTable::default().with(
            Action::Merge,
            ActionTrust {
                people: People::None,
                apps: vec![SECOND_KEEPER_APP.to_owned()],
                required_checks: Vec::new(),
            },
        ),
        commands_since: None,
        sources: Default::default(),
    }
}

fn fake_with(pull: PullDetail) -> FakeTracker {
    let fake = FakeTracker::new(login(KEEPER)).with_own_logins(vec![login(KEEPER)]);
    fake.add_pull(pull);
    fake
}

async fn run_with(fake: &FakeTracker, bees: &[Login]) -> Evaluation {
    evaluate(
        fake,
        &settings(),
        PrNumber(PR),
        &master(),
        &["gates".to_owned()],
        bees,
        None,
        Duration::ZERO,
        OnWait(&|_| {}),
    )
    .await
}

async fn run(fake: &FakeTracker) -> Evaluation {
    run_with(fake, &[login(BEE)]).await
}

/// Asserts that `fake` holds exactly one `skipped` post of `mintswarm/landing`, on `sha`.
fn assert_posted_on(fake: &FakeTracker, sha: &RevId) {
    let posted = fake.posted_check_runs();
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(posted[0].sha, *sha);
    assert_eq!(posted[0].name, LANDING_CHECK);
    assert_eq!(posted[0].state, CheckRunState::Skipped);
}

#[test]
fn the_rule_holds_only_for_a_mintswarm_head_by_the_bee() {
    let bees = [login(BEE)];
    let cases = [
        (pull("mintswarm/7-a-change", Some(BEE)), true),
        (
            pull("mintswarm/7-a-change", Some("mintswarm-dev-bee")),
            true,
        ),
        (
            pull("mintswarm/7-a-change", Some("MintSwarm-Dev-Bee[BOT]")),
            true,
        ),
        (pull("mintswarm/7-a-change", Some(PERSON)), false),
        (pull("mintswarm-glossary/7-a-term", Some(BEE)), false),
        (pull("feature/a-change", Some(BEE)), false),
        (pull("mintswarm/7-a-change", None), false),
    ];
    for (pull, expected) in cases {
        assert_eq!(
            is_pipeline_pull(&pull, &bees),
            expected,
            "{} by {:?}",
            pull.branch.0,
            pull.author
        );
    }
    assert!(!is_pipeline_pull(
        &pull("mintswarm/7-a-change", Some(BEE)),
        &[]
    ));
}

#[tokio::test]
async fn a_persons_pull_request_into_the_work_branch_gets_skipped_on_its_head() {
    let fake = fake_with(person_pull());
    let evaluation = run(&fake).await;
    assert!(!evaluation.retry, "{evaluation:?}");
    assert_eq!(evaluation.line["evaluator"], "keeper-skipped");
    assert_eq!(evaluation.line["outcome"], "posted");
    assert_eq!(evaluation.line["head"], head().0);
    assert_posted_on(&fake, &head());
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

#[tokio::test]
async fn a_draft_gets_skipped_too() {
    let fake = fake_with(PullDetail {
        draft: true,
        ..person_pull()
    });
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "posted", "{evaluation:?}");
    assert_posted_on(&fake, &head());
}

#[tokio::test]
async fn a_fork_pull_request_gets_skipped_on_its_head_commit() {
    let fork_head = RevId("c".repeat(40));
    let fake = fake_with(PullDetail {
        head: fork_head.clone(),
        head_repo: Some("someone/mintswarm".to_owned()),
        ..person_pull()
    });
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "posted", "{evaluation:?}");
    assert_posted_on(&fake, &fork_head);
}

#[tokio::test]
async fn a_bees_pipeline_pull_request_and_one_into_another_branch_get_no_post() {
    for bee in [BEE, "mintswarm-dev-bee"] {
        let fake = fake_with(pull("mintswarm/7-a-change", Some(bee)));
        let evaluation = run(&fake).await;
        assert_eq!(
            evaluation.line["evaluator"], "keeper-merge",
            "{evaluation:?}"
        );
        assert!(fake.posted_check_runs().is_empty());
    }
    let fake = fake_with(PullDetail {
        base: BranchName("release".to_owned()),
        ..person_pull()
    });
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["evaluator"], "keeper-skipped");
    assert_eq!(evaluation.line["outcome"], "skipped", "{evaluation:?}");
    assert!(!evaluation.retry);
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn a_closed_pull_request_gets_no_post() {
    let fake = fake_with(PullDetail {
        state: "closed".to_owned(),
        ..person_pull()
    });
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "skipped", "{evaluation:?}");
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn a_head_with_a_keeper_landing_keeps_it() {
    for app in [KEEPER_APP, SECOND_KEEPER_APP] {
        let fake = fake_with(person_pull());
        fake.set_check_runs(&head(), vec![landing(app, "success")]);
        let evaluation = run(&fake).await;
        assert!(!evaluation.retry, "{evaluation:?}");
        assert_eq!(evaluation.line["outcome"], "kept", "{app}: {evaluation:?}");
        assert!(fake.posted_check_runs().is_empty(), "{app}");
    }
}

#[tokio::test]
async fn a_head_with_another_apps_landing_gets_the_post() {
    let fake = fake_with(person_pull());
    fake.set_check_runs(&head(), vec![landing("github-actions", "success")]);
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "posted", "{evaluation:?}");
    assert_posted_on(&fake, &head());
}

#[tokio::test]
async fn a_failed_check_read_and_a_transient_post_failure_retry() {
    let fake = fake_with(person_pull());
    fake.fail_check_reads(&head());
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "failed", "{evaluation:?}");
    assert!(evaluation.retry);
    assert!(fake.posted_check_runs().is_empty());

    let fake = fake_with(person_pull());
    fake.fail_check_posts(false);
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "failed", "{evaluation:?}");
    assert!(evaluation.retry);
}

#[tokio::test]
async fn a_post_refused_for_good_is_not_retried() {
    let fake = fake_with(person_pull());
    fake.fail_check_posts(true);
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "failed", "{evaluation:?}");
    assert!(!evaluation.retry);
}

#[tokio::test]
async fn without_bee_logins_the_poster_is_off() {
    let fake = fake_with(person_pull());
    let evaluation = run_with(&fake, &[]).await;
    assert_eq!(
        evaluation.line["evaluator"], "keeper-merge",
        "{evaluation:?}"
    );
    assert_eq!(evaluation.line["outcome"], "skipped");
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn an_unlinked_head_is_skipped_after_one_read_with_mergeability_unknown() {
    let fake = fake_with(PullDetail {
        mergeable: None,
        mergeable_state: None,
        ..pull("mintswarm/no-issue", Some(BEE))
    });
    let evaluation = run(&fake).await;
    assert_eq!(
        evaluation.line["evaluator"], "keeper-merge",
        "{evaluation:?}"
    );
    assert_eq!(evaluation.line["outcome"], "skipped");
    assert_eq!(fake.pull_reads(), 1);
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn a_missing_pull_request_is_skipped_and_a_post_needs_one_read() {
    let fake = FakeTracker::new(login(KEEPER));
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "skipped", "{evaluation:?}");
    assert!(!evaluation.retry);

    let fake = fake_with(PullDetail {
        mergeable: None,
        ..person_pull()
    });
    run(&fake).await;
    assert_eq!(fake.pull_reads(), 1);
    assert_posted_on(&fake, &head());
}
