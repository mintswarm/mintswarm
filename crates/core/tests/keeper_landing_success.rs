//! The keeper's success post against the fake tracker: which earlier state [`before`] reads from
//! a head's check runs, how [`post_success`] and [`restore`] retry, and what someone else posted
//! during a restore's wait staying in place. Cases check states, posts
//! and outcome classes, never wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::sync::Mutex;
use std::time::Duration;

use mintswarm_core::keeper::landing_success::{
    Before, LandingCheck, OnWait, RestoreWait, SuccessPost, before, is_keeper_landing, own_slug,
    post_success, restore,
};
use mintswarm_core::keeper::skipped::LANDING_CHECK;
use mintswarm_core::testing::tracker::{FakeTracker, FakeTrackerError};
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{CheckRun, Login};
use mintswarm_github::{CheckRunContent, CheckRunState};

const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const KEEPER_APP: &str = "mintswarm-dev-keeper";
const OTHER_KEEPER_APP: &str = "mintswarm-keeper";

fn keeper() -> Login {
    Login(KEEPER.to_owned())
}

fn head() -> RevId {
    RevId("c".repeat(40))
}

fn landing(app: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
    CheckRun {
        id: 1,
        name: LANDING_CHECK.to_owned(),
        status: status.to_owned(),
        conclusion: conclusion.map(str::to_owned),
        app: Some(app.to_owned()),
        suite: Some(3),
    }
}

fn done(app: &str, conclusion: &str) -> CheckRun {
    landing(app, "completed", Some(conclusion))
}

#[test]
fn the_own_slug_drops_the_bot_suffix() {
    assert_eq!(own_slug(&keeper()), KEEPER_APP);
    assert_eq!(own_slug(&Login("Keeper[BOT]".to_owned())), "Keeper");
    assert_eq!(own_slug(&Login("keeper".to_owned())), "keeper");
}

#[test]
fn before_reads_each_state_of_the_keepers_own_run() {
    let cases = [
        ("success", Before::Success),
        ("failure", Before::State(CheckRunState::Failure)),
        (
            "action_required",
            Before::State(CheckRunState::ActionRequired),
        ),
        ("neutral", Before::State(CheckRunState::Neutral)),
        ("skipped", Before::State(CheckRunState::Skipped)),
        ("cancelled", Before::State(CheckRunState::ActionRequired)),
        ("timed_out", Before::State(CheckRunState::ActionRequired)),
        ("stale", Before::State(CheckRunState::ActionRequired)),
    ];
    for (conclusion, expected) in cases {
        assert_eq!(
            before(&[done(KEEPER_APP, conclusion)], &keeper()),
            expected,
            "{conclusion}"
        );
    }
    assert_eq!(
        before(&[landing(KEEPER_APP, "in_progress", None)], &keeper()),
        Before::State(CheckRunState::InProgress)
    );
    assert_eq!(
        before(&[landing(KEEPER_APP, "queued", None)], &keeper()),
        Before::State(CheckRunState::InProgress)
    );
}

#[test]
fn before_counts_only_the_keepers_own_run() {
    // No run at all, a foreign App's run and another check's run are absent.
    assert_eq!(before(&[], &keeper()), Before::Absent);
    assert_eq!(
        before(&[done("someone-else", "success")], &keeper()),
        Before::Absent
    );
    let mut gates = done(KEEPER_APP, "success");
    gates.name = "gates".to_owned();
    assert_eq!(before(&[gates], &keeper()), Before::Absent);

    // A merge.apps App's success beside the keeper's own failure: the keeper's own counts.
    let both = [
        done(OTHER_KEEPER_APP, "success"),
        done(KEEPER_APP, "failure"),
    ];
    assert_eq!(
        before(&both, &keeper()),
        Before::State(CheckRunState::Failure)
    );
    // The merge.apps App's success alone is not the keeper's run.
    assert_eq!(
        before(&[done(OTHER_KEEPER_APP, "success")], &keeper()),
        Before::Absent
    );
    // The keeper's own success is kept.
    assert_eq!(
        before(&[done(KEEPER_APP, "success")], &keeper()),
        Before::Success
    );
}

#[test]
fn the_skipped_posters_matcher_takes_every_keeper_app() {
    let apps = vec![KEEPER_APP.to_owned(), OTHER_KEEPER_APP.to_owned()];
    assert!(is_keeper_landing(
        &done(KEEPER_APP, "success"),
        &keeper(),
        &[]
    ));
    assert!(is_keeper_landing(
        &done(OTHER_KEEPER_APP, "success"),
        &keeper(),
        &apps
    ));
    assert!(!is_keeper_landing(
        &done(OTHER_KEEPER_APP, "success"),
        &keeper(),
        &[]
    ));
    let mut gates = done(OTHER_KEEPER_APP, "success");
    gates.name = "gates".to_owned();
    assert!(!is_keeper_landing(&gates, &keeper(), &apps));
}

#[tokio::test]
async fn the_success_post_is_tried_once_more_on_a_failure_that_may_clear() {
    let fake = FakeTracker::new(keeper());
    fake.script_check_posts(vec![Some(false), None]);
    post_success(&fake, &head(), &SuccessPost::unique())
        .await
        .unwrap();
    let posts = fake.posted_check_runs();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].state, CheckRunState::Success);
    assert_eq!(posts[0].name, LANDING_CHECK);
    assert_eq!(posts[0].sha, head());

    // Two failures that may clear: the second's error.
    let fake = FakeTracker::new(keeper());
    fake.script_check_posts(vec![Some(false), Some(false), None]);
    let error = post_success(&fake, &head(), &SuccessPost::unique())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        FakeTrackerError::CheckPostFailed { for_good: false }
    ));
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn the_success_post_is_not_tried_again_when_refused_for_good() {
    let fake = FakeTracker::new(keeper());
    fake.script_check_posts(vec![Some(true), None]);
    let error = post_success(&fake, &head(), &SuccessPost::unique())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        FakeTrackerError::CheckPostFailed { for_good: true }
    ));
    assert!(fake.posted_check_runs().is_empty());
    // The unused scripted answer accepts the next post: only one was tried.
    post_success(&fake, &head(), &SuccessPost::unique())
        .await
        .unwrap();
    assert_eq!(fake.posted_check_runs().len(), 1);
}

#[tokio::test]
async fn the_restore_sets_the_earlier_state_or_action_required() {
    let cases = [
        (
            Before::State(CheckRunState::Failure),
            CheckRunState::Failure,
        ),
        (
            Before::State(CheckRunState::InProgress),
            CheckRunState::InProgress,
        ),
        (Before::Absent, CheckRunState::ActionRequired),
    ];
    for (earlier, expected) in cases {
        let fake = FakeTracker::new(keeper());
        let landing = restore(
            &fake,
            &PrNumber(1),
            &head(),
            earlier,
            &SuccessPost::unique(),
            OnWait(&|_| {}),
        )
        .await;
        assert_eq!(landing, LandingCheck::Restored(expected), "{earlier:?}");
        let posts = fake.posted_check_runs();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].state, expected);
    }
}

#[tokio::test]
async fn the_restore_is_tried_once_more_and_reports_a_failure() {
    let fake = FakeTracker::new(keeper());
    fake.script_check_posts(vec![Some(false), None]);
    let landing = restore(
        &fake,
        &PrNumber(1),
        &head(),
        Before::Absent,
        &SuccessPost::unique(),
        OnWait(&|_| {}),
    )
    .await;
    assert_eq!(
        landing,
        LandingCheck::Restored(CheckRunState::ActionRequired)
    );
    assert_eq!(fake.posted_check_runs().len(), 1);

    let fake = FakeTracker::new(keeper());
    fake.script_check_posts(vec![Some(false), Some(false)]);
    let landing = restore(
        &fake,
        &PrNumber(1),
        &head(),
        Before::Absent,
        &SuccessPost::unique(),
        OnWait(&|_| {}),
    )
    .await;
    assert_eq!(landing, LandingCheck::RestoreFailed);
    assert_eq!(landing.name(), "restore_failed");
    assert!(fake.posted_check_runs().is_empty());

    // Refused for good: one try only.
    let fake = FakeTracker::new(keeper());
    fake.script_check_posts(vec![Some(true), None]);
    let landing = restore(
        &fake,
        &PrNumber(1),
        &head(),
        Before::Absent,
        &SuccessPost::unique(),
        OnWait(&|_| {}),
    )
    .await;
    assert_eq!(landing, LandingCheck::RestoreFailed);
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_long_pause_fails_the_success_post_at_once_and_delays_the_restore() {
    const PAUSE: Duration = Duration::from_secs(600);
    let fake = FakeTracker::new(keeper());
    fake.pause_check_posts(PAUSE);
    let start = tokio::time::Instant::now();
    let error = post_success(&fake, &head(), &SuccessPost::unique())
        .await
        .unwrap_err();
    assert!(
        matches!(error, FakeTrackerError::CheckPostPaused { .. }),
        "{error:?}"
    );
    assert_eq!(start.elapsed(), Duration::ZERO);

    // Nothing later sets the run back, so the restore waits the pause out, also when its first
    // try failed another way.
    for script in [vec![], vec![Some(false)]] {
        let fake = FakeTracker::new(keeper());
        fake.script_check_posts(script);
        fake.pause_check_posts(PAUSE);
        let start = tokio::time::Instant::now();
        // Each wait told, with the time that had passed and the posts made by then.
        let told = Mutex::new(Vec::new());
        let on_wait = |wait: &RestoreWait| {
            let posts = fake.posted_check_runs().len();
            told.lock()
                .unwrap()
                .push((wait.clone(), start.elapsed(), posts));
        };
        let landing = restore(
            &fake,
            &PrNumber(1),
            &head(),
            Before::Absent,
            &SuccessPost::unique(),
            OnWait(&on_wait),
        )
        .await;
        assert_eq!(
            landing,
            LandingCheck::Restored(CheckRunState::ActionRequired)
        );
        assert!(start.elapsed() >= PAUSE);
        let wait = RestoreWait {
            pr: PrNumber(1),
            head: head(),
            wait: PAUSE,
        };
        assert_eq!(wait.line()["wait_secs"], 600);
        assert_eq!(*told.lock().unwrap(), [(wait, Duration::ZERO, 0)]);
        assert_eq!(fake.posted_check_runs().len(), 1);
    }
}

/// A restore to `failure` after a success post that landed, its writes paused, with `during` run
/// when it tells of its wait: its result, and the fake.
async fn restore_through_a_pause(
    during: impl Fn(&FakeTracker) + Sync,
) -> (LandingCheck, FakeTracker) {
    let fake = FakeTracker::new(keeper());
    let post = SuccessPost::unique();
    post_success(&fake, &head(), &post).await.unwrap();
    fake.pause_check_posts(Duration::from_secs(600));
    let waits = Mutex::new(0);
    let on_wait = |_: &RestoreWait| {
        *waits.lock().unwrap() += 1;
        during(&fake);
    };
    let landing = restore(
        &fake,
        &PrNumber(1),
        &head(),
        Before::State(CheckRunState::Failure),
        &post,
        OnWait(&on_wait),
    )
    .await;
    assert_eq!(*waits.lock().unwrap(), 1);
    (landing, fake)
}

#[tokio::test(start_paused = true)]
async fn a_check_someone_else_posts_during_the_wait_stays_in_place() {
    for state in [CheckRunState::Success, CheckRunState::Failure] {
        let theirs = CheckRunContent::new("Landing: yes", "Judged by someone else.");
        let (landing, fake) = restore_through_a_pause(|fake| {
            fake.put_check_run(&head(), LANDING_CHECK, state, theirs.clone());
        })
        .await;
        // The keeper's success and theirs, the newest, unchanged.
        let posts = fake.posted_check_runs();
        assert_eq!(posts.len(), 2, "{posts:?}");
        assert_eq!(posts[1].state, state);
        assert_eq!(posts[1].content, theirs);
        assert_eq!(landing, LandingCheck::Left);
        assert_eq!(landing.name(), "left");
    }
}

#[tokio::test(start_paused = true)]
async fn the_keepers_own_success_is_set_back_after_the_wait() {
    let (landing, fake) = restore_through_a_pause(|_| {}).await;
    assert_eq!(landing, LandingCheck::Restored(CheckRunState::Failure));
    let states: Vec<_> = fake.posted_check_runs().iter().map(|p| p.state).collect();
    assert_eq!(states, [CheckRunState::Success, CheckRunState::Failure]);
}

#[tokio::test(start_paused = true)]
async fn another_attempts_success_post_during_the_wait_stays_in_place() {
    const PAUSE: Duration = Duration::from_secs(600);
    let fake = FakeTracker::new(keeper());
    let (own, rival) = (SuccessPost::unique(), SuccessPost::unique());
    post_success(&fake, &head(), &own).await.unwrap();
    fake.pause_check_posts(PAUSE);
    // The rival is another process, which the pause does not hold back.
    let on_wait = |_: &RestoreWait| fake.script_check_posts(vec![None]);
    let pr = PrNumber(1);
    let sha = head();
    let earlier = Before::State(CheckRunState::Failure);
    let (landing, posted) = tokio::join!(
        restore(&fake, &pr, &sha, earlier, &own, OnWait(&on_wait)),
        async {
            tokio::time::sleep(PAUSE / 2).await;
            post_success(&fake, &sha, &rival).await
        }
    );
    posted.unwrap();
    assert_eq!(landing, LandingCheck::Left);
    let posts = fake.posted_check_runs();
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert_eq!(posts[1].state, CheckRunState::Success);
    assert_eq!(&posts[1].content, rival.content());
}

#[tokio::test]
async fn both_tries_of_a_success_post_send_the_same_content() {
    let post = SuccessPost::unique();
    assert_ne!(post, SuccessPost::unique());
    let fake = FakeTracker::new(keeper());
    fake.script_check_posts(vec![Some(false), None]);
    post_success(&fake, &head(), &post).await.unwrap();
    assert_eq!(&fake.posted_check_runs()[0].content, post.content());
}
