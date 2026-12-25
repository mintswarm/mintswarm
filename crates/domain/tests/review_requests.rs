//! The review request rule: which jobs a pull request opens, how its open ones end with a
//! verdict or withdrawn, the reviewers' names and keys, and the subject's round trip.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::ids::{PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{PullFacts, PullKey, PullState, RequestedReviewer};
use mintswarm_domain::item_dag::review_request::{
    CLOSED, DRAFT, GONE, MERGED, OpenRequest, REMOVED, RequestEnding, ReviewRequestDiff,
    ReviewRequestSubject, Reviewer, Verdict, review_request_diff, review_request_key,
    teams_to_read,
};
use mintswarm_domain::tracker::{Login, Review};
use serde_json::json;

fn key() -> PullKey {
    PullKey::new(ProjectId("p".into()), "Acme/Widgets", PrNumber(7))
}

fn facts(people: &[(&str, bool)], teams: &[&str]) -> PullFacts {
    PullFacts {
        title: "t".into(),
        head_branch: "topic".into(),
        head_sha: "a".repeat(40),
        state: PullState::Open,
        draft: false,
        requested_reviewers: people
            .iter()
            .map(|(login, bot)| RequestedReviewer {
                login: Login((*login).into()),
                bot: *bot,
            })
            .collect(),
        requested_teams: teams.iter().map(|team| (*team).to_owned()).collect(),
        approved_by: Vec::new(),
        changes_requested_by: Vec::new(),
        created_at: None,
        updated_at: None,
        merged_at: None,
        closed_at: None,
    }
}

fn review(id: u64, author: &str, state: &str) -> Review {
    Review {
        id,
        author: Login(author.into()),
        state: state.into(),
        submitted_at: Some("2026-12-24T10:00:00Z".into()),
        commit: None,
        url: format!("https://example.test/review/{id}"),
        author_is_bot: author.ends_with("[bot]"),
        body: format!("review {id}"),
    }
}

fn open(job: u32, reviewer: Reviewer, known: &[u64]) -> OpenRequest<u32> {
    OpenRequest {
        job,
        subject: ReviewRequestSubject {
            reviewer,
            known_reviews: known.to_vec(),
        },
    }
}

fn no_members() -> BTreeMap<String, Vec<Login>> {
    BTreeMap::new()
}

fn members(team: &str, logins: &[&str]) -> BTreeMap<String, Vec<Login>> {
    BTreeMap::from([(
        team.to_owned(),
        logins.iter().map(|login| Login((*login).into())).collect(),
    )])
}

/// The diff of `facts` with `reviews` and the `open` jobs, which leaves no team unread.
fn diff(
    facts: Option<&PullFacts>,
    reviews: &[Review],
    open: Vec<OpenRequest<u32>>,
    members: &BTreeMap<String, Vec<Login>>,
) -> ReviewRequestDiff<u32> {
    let diff = review_request_diff(&key(), facts, reviews, open, members);
    assert!(diff.unread.is_empty(), "{:?}", diff.unread);
    diff
}

/// The verdict a diff's one ending gives, with the review's id.
fn observed(diff: &ReviewRequestDiff<u32>) -> Option<(Verdict, u64)> {
    match diff.endings.as_slice() {
        [(_, RequestEnding::Observed { verdict, review })] => Some((*verdict, review.id)),
        _ => None,
    }
}

#[test]
fn two_people_and_a_team_open_three() {
    let facts = facts(&[("Ada", false), ("grace", false)], &["Core"]);
    let reviews = [
        review(1, "ada", "COMMENTED"),
        review(2, "linus", "APPROVED"),
    ];
    let first = diff(Some(&facts), &reviews, Vec::new(), &no_members());
    let keys: Vec<&str> = first.open.iter().map(|new| new.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "review_request:acme/widgets#7:ada",
            "review_request:acme/widgets#7:grace",
            "review_request:acme/widgets#7:acme/core",
        ]
    );
    assert_eq!(first.open[0].subject.known_reviews, [1]);
    assert!(first.open[1].subject.known_reviews.is_empty());
    assert_eq!(first.open[2].subject.known_reviews, [1, 2]);
    assert!(first.endings.is_empty());
    let opened = first
        .open
        .into_iter()
        .zip(0..)
        .map(|(new, job)| OpenRequest {
            job,
            subject: new.subject,
        })
        .collect();
    let second = diff(Some(&facts), &reviews, opened, &no_members());
    assert!(second.open.is_empty());
    assert!(second.endings.is_empty());
}

#[test]
fn a_bot_opens_nothing() {
    let facts = facts(&[("helper[bot]", true)], &[]);
    let diff = diff(Some(&facts), &[], Vec::new(), &no_members());
    assert!(diff.open.is_empty());
}

#[test]
fn each_verdict_ends_the_job_observed() {
    for (state, verdict, outcome) in [
        ("APPROVED", Verdict::Approved, "approved"),
        (
            "CHANGES_REQUESTED",
            Verdict::ChangesRequested,
            "changes_requested",
        ),
        ("COMMENTED", Verdict::Commented, "commented"),
    ] {
        let facts = facts(&[], &[]);
        let reviews = [review(1, "ada", "COMMENTED"), review(2, "Ada", state)];
        let diff = diff(
            Some(&facts),
            &reviews,
            vec![open(9, Reviewer::person("ada"), &[1])],
            &no_members(),
        );
        assert_eq!(observed(&diff), Some((verdict, 2)), "{state}");
        assert_eq!(verdict.outcome(), outcome);
        assert_eq!(diff.endings[0].0, 9);
    }
}

#[test]
fn the_last_new_review_in_host_order_gives_the_verdict() {
    let facts = facts(&[], &[]);
    let reviews = [
        review(5, "ada", "CHANGES_REQUESTED"),
        review(3, "ada", "APPROVED"),
    ];
    let diff = diff(
        Some(&facts),
        &reviews,
        vec![open(1, Reviewer::person("ada"), &[])],
        &no_members(),
    );
    assert_eq!(observed(&diff), Some((Verdict::Approved, 3)));
}

#[test]
fn a_listed_request_stays_open_after_a_review() {
    let facts = facts(&[("ada", false)], &[]);
    let diff = diff(
        Some(&facts),
        &[review(2, "ada", "APPROVED")],
        vec![open(1, Reviewer::person("ada"), &[])],
        &no_members(),
    );
    assert!(diff.open.is_empty());
    assert!(diff.endings.is_empty());
}

#[test]
fn a_dismissed_and_a_pending_review_give_no_verdict() {
    let facts = facts(&[], &[]);
    let mut pending = review(3, "ada", "PENDING");
    pending.submitted_at = None;
    let mut unsubmitted = review(4, "ada", "APPROVED");
    unsubmitted.submitted_at = None;
    let reviews = [review(2, "ada", "DISMISSED"), pending, unsubmitted];
    let diff = diff(
        Some(&facts),
        &reviews,
        vec![open(1, Reviewer::person("ada"), &[])],
        &no_members(),
    );
    assert_eq!(
        diff.endings,
        [(1, RequestEnding::Withdrawn { reason: REMOVED })]
    );
}

#[test]
fn a_removal_with_only_an_earlier_review_is_withdrawn() {
    let facts = facts(&[], &[]);
    let diff = diff(
        Some(&facts),
        &[review(2, "ada", "APPROVED")],
        vec![open(1, Reviewer::person("ada"), &[2])],
        &no_members(),
    );
    assert_eq!(
        diff.endings,
        [(1, RequestEnding::Withdrawn { reason: REMOVED })]
    );
}

#[test]
fn another_person_s_review_does_not_end_a_person_s_job() {
    let facts = facts(&[], &[]);
    let diff = diff(
        Some(&facts),
        &[review(2, "grace", "APPROVED")],
        vec![open(1, Reviewer::person("ada"), &[])],
        &no_members(),
    );
    assert_eq!(
        diff.endings,
        [(1, RequestEnding::Withdrawn { reason: REMOVED })]
    );
}

#[test]
fn a_re_request_after_an_ended_job_opens_one_with_the_earlier_review_known() {
    let facts = facts(&[("ada", false)], &[]);
    let diff = diff(
        Some(&facts),
        &[review(2, "ada", "APPROVED")],
        Vec::new(),
        &no_members(),
    );
    assert_eq!(diff.open.len(), 1);
    assert_eq!(diff.open[0].subject.known_reviews, [2]);
}

#[test]
fn a_team_member_s_review_ends_the_team_job_and_an_outsider_s_does_not() {
    let facts = facts(&[], &[]);
    let team = Reviewer::team("acme", "core");
    let members = members("acme/core", &["Grace"]);
    let outsider = diff(
        Some(&facts),
        &[review(2, "linus", "APPROVED")],
        vec![open(1, team.clone(), &[])],
        &members,
    );
    assert_eq!(
        outsider.endings,
        [(1, RequestEnding::Withdrawn { reason: REMOVED })]
    );
    let member = diff(
        Some(&facts),
        &[
            review(2, "linus", "APPROVED"),
            review(3, "grace", "CHANGES_REQUESTED"),
        ],
        vec![open(1, team, &[])],
        &members,
    );
    assert_eq!(observed(&member), Some((Verdict::ChangesRequested, 3)));
}

#[test]
fn a_bot_member_s_review_does_not_end_the_team_job() {
    let facts = facts(&[], &[]);
    let diff = diff(
        Some(&facts),
        &[review(2, "helper[bot]", "APPROVED")],
        vec![open(1, Reviewer::team("acme", "core"), &[])],
        &members("acme/core", &["helper[bot]"]),
    );
    assert_eq!(
        diff.endings,
        [(1, RequestEnding::Withdrawn { reason: REMOVED })]
    );
}

#[test]
fn closed_merged_draft_and_gone_withdraw_everything() {
    let mut closed = facts(&[("ada", false)], &["core"]);
    closed.state = PullState::Closed;
    let mut merged = facts(&[("ada", false)], &["core"]);
    merged.state = PullState::Merged;
    let mut draft = facts(&[("ada", false)], &["core"]);
    draft.draft = true;
    for (facts, reason) in [
        (Some(&closed), CLOSED),
        (Some(&merged), MERGED),
        (Some(&draft), DRAFT),
        (None, GONE),
    ] {
        let open = vec![
            open(1, Reviewer::person("ada"), &[]),
            open(2, Reviewer::team("acme", "core"), &[]),
        ];
        assert!(teams_to_read(&key(), facts, &open).is_empty(), "{reason}");
        let diff = diff(facts, &[review(3, "ada", "APPROVED")], open, &no_members());
        assert!(diff.open.is_empty(), "{reason}");
        assert_eq!(
            diff.endings,
            [
                (1, RequestEnding::Withdrawn { reason }),
                (2, RequestEnding::Withdrawn { reason }),
            ]
        );
    }
}

#[test]
fn a_team_whose_members_are_missing_stays_open_and_the_rest_ends() {
    let facts = facts(&[("grace", false)], &["other"]);
    let open = vec![
        open(1, Reviewer::team("acme", "core"), &[]),
        open(2, Reviewer::team("acme", "other"), &[]),
        open(3, Reviewer::person("ada"), &[]),
    ];
    assert_eq!(
        teams_to_read(&key(), Some(&facts), &open),
        [Reviewer::team("acme", "core")]
    );
    let diff = review_request_diff(&key(), Some(&facts), &[], open, &no_members());
    assert_eq!(diff.unread, [Reviewer::team("acme", "core")]);
    assert_eq!(
        diff.endings,
        [(3, RequestEnding::Withdrawn { reason: REMOVED })]
    );
    assert_eq!(diff.open.len(), 1);
}

#[test]
fn a_team_and_a_login_with_the_same_text_get_different_keys() {
    let person = Reviewer::person("core");
    let team = Reviewer::team("acme", "core");
    assert_ne!(
        review_request_key(&key(), &person),
        review_request_key(&key(), &team)
    );
    assert_eq!(team.name(), "acme/core");
    assert_eq!(team.slug(), Some("core"));
    assert_eq!(person.slug(), None);
}

#[test]
fn logins_match_ignoring_case() {
    let facts = facts(&[("ADA", false)], &[]);
    let opened = diff(
        Some(&facts),
        &[],
        vec![open(1, Reviewer::person("ada"), &[])],
        &no_members(),
    );
    assert!(opened.open.is_empty());
    let ended = diff(
        Some(&self::facts(&[], &[])),
        &[review(2, "aDa", "COMMENTED")],
        vec![open(1, Reviewer::person("Ada"), &[])],
        &no_members(),
    );
    assert_eq!(observed(&ended), Some((Verdict::Commented, 2)));
}

#[test]
fn the_subject_round_trips() {
    for reviewer in [Reviewer::person("Ada"), Reviewer::team("Acme", "Core")] {
        let subject = ReviewRequestSubject {
            reviewer,
            known_reviews: vec![4, 2],
        };
        assert_eq!(
            ReviewRequestSubject::from_json(&subject.to_json()),
            Some(subject)
        );
    }
    assert_eq!(
        ReviewRequestSubject::to_json(&ReviewRequestSubject {
            reviewer: Reviewer::team("acme", "core"),
            known_reviews: vec![1],
        }),
        json!({"reviewer": "acme/core", "known_reviews": [1]})
    );
    for bad in [
        json!({}),
        json!({"reviewer": "", "known_reviews": []}),
        json!({"reviewer": "a/b/c", "known_reviews": []}),
        json!({"reviewer": "ada", "known_reviews": ["1"]}),
    ] {
        assert_eq!(ReviewRequestSubject::from_json(&bad), None, "{bad}");
    }
}
