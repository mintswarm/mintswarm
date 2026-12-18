//! The approver reads through the in-memory tracker: the owner walk over the ported
//! `assign-approvers.py` cases, the approver check, the owner assignment for every owner wait
//! (to the root code owners at a base for an unowned issue), the CODEOWNERS approval-group
//! cover at a pinned base, and the reviewers chosen for a pull request there.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use mintswarm_core::approvals::approver::{
    ApproverError, LeftOut, Uncovered, assign_owner, choose_reviewers, issue_approver, issue_owner,
    owner_reason, pr_cover, root_owners,
};
use mintswarm_core::testing::tracker::{FakeTracker, FakeTrackerError};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{
    AssignmentReason, ChangedFile, Issue, Issues, Link, LinkKind, Login, PullDetail, RepoRole,
    is_bot,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_rules::approver::{Approver, IssueOwner, NotApprover, OwnerError};
use serde_json::Value;

/// The owner cases the rules crate's walk is tested on, shared so both crates check the same,
/// through the rules crate's `test-fixtures` export.
const OWNER_CASES: &str = mintswarm_rules::test_fixtures::ISSUE_OWNER;
const BOT: &str = "mintswarm-dev-keeper[bot]";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn issue(number: u64, author: &str, author_is_bot: bool) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".into(),
        labels: vec!["mintswarm".into()],
        issue_type: None,
        type_name: None,
        author: login(author),
        author_is_bot,
        url: format!("https://github.com/acme/widgets/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// The fake seeded with every fixture issue that names an author, and the parent links between
/// them, with bot flags from [`is_bot`] unless the fixture sets one.
fn seeded(fixture: &Value) -> FakeTracker {
    let fake = FakeTracker::new(login(BOT));
    let issues = fixture["issues"].as_object().unwrap();
    let seedable = |number: &str| issues[number]["user"]["login"].is_string();
    for (number, entry) in issues {
        if !seedable(number) {
            continue;
        }
        let author = entry["user"]["login"].as_str().unwrap();
        let flag = entry["author_is_bot"]
            .as_bool()
            .unwrap_or_else(|| is_bot(author, entry["user"]["type"].as_str()));
        let number: u64 = number.parse().unwrap();
        fake.add_issue(issue(number, author, flag));
        if let Some(parent) = entry["parent"].as_u64()
            && seedable(&parent.to_string())
        {
            fake.set_links(
                &IssueNumber(number),
                vec![Link {
                    kind: LinkKind::Parent,
                    number: parent,
                }],
            );
        }
    }
    fake
}

async fn owner_of(
    fake: &FakeTracker,
    number: u64,
) -> Result<IssueOwner, ApproverError<FakeTrackerError>> {
    let read = fake.read_issue(IssueNumber(number), None).await.unwrap();
    issue_owner(fake, &read.issue).await
}

#[tokio::test]
async fn the_owner_is_found_for_every_case_the_fake_can_hold() {
    let fixture: Value = serde_json::from_str(OWNER_CASES).unwrap();
    let fake = seeded(&fixture);
    for case in fixture["cases"].as_array().unwrap() {
        if case["fake"] == false {
            continue;
        }
        let start = case["start"].as_u64().unwrap();
        let got = owner_of(&fake, start).await;
        let number = |key: &str| IssueNumber(case[key].as_u64().unwrap());
        if case["unowned"] == true {
            assert_eq!(got.unwrap(), IssueOwner::Unowned, "#{start}");
            continue;
        }
        match case["error"].as_str() {
            None => assert_eq!(
                got.unwrap(),
                IssueOwner::Person(login(case["owner"].as_str().unwrap())),
                "#{start}"
            ),
            Some(kind) => {
                let expected = match kind {
                    "loop" => OwnerError::Loop {
                        issue: IssueNumber(start),
                        at: number("at"),
                    },
                    "invalid_login" => OwnerError::InvalidLogin {
                        from: number("from"),
                        login: login("not_a_login"),
                    },
                    other => panic!("unknown error {other}"),
                };
                assert!(
                    matches!(&got, Err(ApproverError::Owner(error)) if *error == expected),
                    "#{start}: {got:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_parent_read_failure_is_the_trackers_error() {
    let fake = FakeTracker::new(login(BOT));
    fake.add_issue(issue(1, BOT, true));
    fake.set_links(
        &IssueNumber(1),
        vec![Link {
            kind: LinkKind::Parent,
            number: 2,
        }],
    );
    let got = owner_of(&fake, 1).await;
    assert!(matches!(got, Err(ApproverError::Tracker(_))), "{got:?}");
}

#[tokio::test]
async fn the_approver_is_the_owner_with_write_access_and_no_bot() {
    let fake = FakeTracker::new(login(BOT));
    let filed = issue(71, "alice", false);
    fake.add_issue(filed.clone());
    fake.set_role(login("alice"), RepoRole::Write);
    fake.set_role(login("triager"), RepoRole::Triage);
    fake.set_role(login("reader"), RepoRole::Read);
    fake.set_role(login(BOT), RepoRole::Admin);

    let answer = |sender: &'static str, is_bot: bool| {
        let fake = &fake;
        let filed = &filed;
        async move {
            issue_approver(fake, filed, &login(sender), is_bot)
                .await
                .unwrap()
        }
    };
    assert_eq!(answer("alice", false).await, Ok(()));
    assert_eq!(answer("bob", false).await, Err(NotApprover::NotOwner));
    assert_eq!(answer("alice", true).await, Err(NotApprover::Bot));
    assert_eq!(answer(BOT, false).await, Err(NotApprover::Bot));

    for (number, name, role) in [
        (72, "triager", RepoRole::Triage),
        (73, "reader", RepoRole::Read),
    ] {
        let owned = issue(number, name, false);
        fake.add_issue(owned.clone());
        assert_eq!(
            issue_approver(&fake, &owned, &login(name), false)
                .await
                .unwrap(),
            Err(NotApprover::NoWriteAccess(role)),
            "{name}"
        );
    }
}

/// Every assignment reason that waits on the issue's owner.
const OWNER_REASONS: [AssignmentReason; 6] = [
    AssignmentReason::Plan,
    AssignmentReason::Design,
    AssignmentReason::Decomposition,
    AssignmentReason::NeedsInput,
    AssignmentReason::ExternalSteps,
    AssignmentReason::Escalation,
];

/// A fake holding a person-filed issue (81, by alice), and a bot-filed one (82) whose parent
/// (83) is bot-filed too and whose grandparent (84) carol filed.
fn owned_chain() -> FakeTracker {
    let fake = FakeTracker::new(login(BOT));
    fake.add_issue(issue(81, "alice", false));
    fake.add_issue(issue(82, BOT, true));
    fake.add_issue(issue(83, BOT, true));
    fake.add_issue(issue(84, "carol", false));
    for (child, parent) in [(82, 83), (83, 84)] {
        fake.set_links(
            &IssueNumber(child),
            vec![Link {
                kind: LinkKind::Parent,
                number: parent,
            }],
        );
    }
    fake
}

#[tokio::test]
async fn every_owner_reason_assigns_exactly_the_issue_owner() {
    for reason in OWNER_REASONS {
        for number in [81, 82] {
            let fake = owned_chain();
            let filed = fake
                .read_issue(IssueNumber(number), None)
                .await
                .unwrap()
                .issue;
            let IssueOwner::Person(owner) = issue_owner(&fake, &filed).await.unwrap() else {
                panic!("#{number} has an owner");
            };
            let assigned = assign_owner(&fake, &filed, None, None, reason)
                .await
                .unwrap();
            assert_eq!(assigned, vec![owner.clone()], "#{number} {reason:?}");
            assert_eq!(
                fake.assignees(&IssueNumber(number)),
                vec![owner],
                "#{number} {reason:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_given_owner_is_assigned_without_reading_the_parent_chain() {
    let fake = owned_chain();
    let filed = fake.read_issue(IssueNumber(82), None).await.unwrap().issue;
    let assigned = assign_owner(
        &fake,
        &filed,
        Some(IssueOwner::Person(login("carol"))),
        None,
        AssignmentReason::Plan,
    )
    .await
    .unwrap();
    assert_eq!(assigned, vec![login("carol")]);
    assert_eq!(fake.parent_reads(), 0);
    assert_eq!(fake.assignees(&IssueNumber(82)), vec![login("carol")]);
}

const ROOT_BASE: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// A fake holding a bot-filed root issue (90), with `codeowners` at [`ROOT_BASE`] when given.
fn unowned(codeowners: Option<&str>) -> FakeTracker {
    let fake = FakeTracker::new(login(BOT));
    fake.add_issue(issue(90, BOT, true));
    if let Some(text) = codeowners {
        fake.put_file(&RevId(ROOT_BASE.into()), ".github/CODEOWNERS", text);
    }
    fake
}

#[tokio::test]
async fn a_bot_filed_root_issue_is_unowned() {
    let fake = unowned(None);
    assert_eq!(owner_of(&fake, 90).await.unwrap(), IssueOwner::Unowned);
}

#[tokio::test]
async fn an_unowned_issue_is_assigned_its_root_code_owners_at_the_base() {
    for reason in OWNER_REASONS {
        let fake = unowned(Some("* @alice @org/team @bob\n/docs/ @dave\n"));
        let filed = fake.read_issue(IssueNumber(90), None).await.unwrap().issue;
        let assigned = assign_owner(&fake, &filed, None, Some(RevId(ROOT_BASE.into())), reason)
            .await
            .unwrap();
        assert_eq!(assigned, vec![login("alice"), login("bob")], "{reason:?}");
        assert_eq!(
            fake.assignees(&IssueNumber(90)),
            vec![login("alice"), login("bob")],
            "{reason:?}"
        );
    }
}

#[tokio::test]
async fn the_root_code_owners_are_read_at_the_base() {
    let fake = unowned(Some("/docs/ @dave\n** @carol\n"));
    assert_eq!(
        root_owners(&fake, RevId(ROOT_BASE.into())).await.unwrap(),
        vec![login("carol")]
    );
    assert_eq!(
        root_owners(&fake, RevId(BASE.into())).await.unwrap(),
        Vec::<Login>::new(),
        "no file at another commit"
    );
}

#[tokio::test]
async fn an_unowned_issue_with_no_base_or_no_root_code_owners_assigns_no_one() {
    for (codeowners, base) in [
        (Some("* @alice\n"), None),
        (None, Some(RevId(ROOT_BASE.into()))),
        (
            Some("* @org/team\n/docs/ @dave\n"),
            Some(RevId(ROOT_BASE.into())),
        ),
    ] {
        let fake = unowned(codeowners);
        let filed = fake.read_issue(IssueNumber(90), None).await.unwrap().issue;
        for reason in OWNER_REASONS {
            let got = assign_owner(&fake, &filed, None, base.clone(), reason).await;
            assert!(
                matches!(got, Err(ApproverError::NoAssignee { ref issue }) if *issue == IssueNumber(90)),
                "{codeowners:?} {reason:?}: {got:?}"
            );
        }
        assert!(fake.assignees(&IssueNumber(90)).is_empty());
        assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    }
}

#[tokio::test]
async fn any_person_with_write_access_approves_an_unowned_issue() {
    let fake = unowned(None);
    let filed = fake.read_issue(IssueNumber(90), None).await.unwrap().issue;
    fake.set_role(login("alice"), RepoRole::Write);
    fake.set_role(login("bob"), RepoRole::Admin);
    fake.set_role(login("reader"), RepoRole::Read);
    fake.set_role(login(BOT), RepoRole::Admin);
    for (sender, is_bot, answer) in [
        ("alice", false, Ok(())),
        ("bob", false, Ok(())),
        (
            "reader",
            false,
            Err(NotApprover::NoWriteAccess(RepoRole::Read)),
        ),
        (
            "stranger",
            false,
            Err(NotApprover::NoWriteAccess(RepoRole::NoAccess)),
        ),
        ("alice", true, Err(NotApprover::Bot)),
        (BOT, false, Err(NotApprover::Bot)),
    ] {
        assert_eq!(
            issue_approver(&fake, &filed, &login(sender), is_bot)
                .await
                .unwrap(),
            answer,
            "{sender} {is_bot}"
        );
    }
}

#[test]
fn only_pr_and_merge_are_not_owner_reasons() {
    for reason in OWNER_REASONS {
        assert!(owner_reason(reason), "{reason:?}");
    }
    for reason in [AssignmentReason::Pr, AssignmentReason::Merge] {
        assert!(!owner_reason(reason), "{reason:?}");
    }
}

const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const PR: PrNumber = PrNumber(400);

fn pull() -> PullDetail {
    PullDetail {
        number: PR,
        url: "https://github.com/acme/widgets/pull/400".into(),
        title: "feat(domain): approvers".into(),
        state: "open".into(),
        draft: false,
        base: BranchName("master".into()),
        branch: BranchName("mintswarm/560-approvers".into()),
        head: RevId("89abcdef0123456789abcdef0123456789abcdef".into()),
        head_repo: Some("acme/widgets".into()),
        labels: Vec::new(),
        mergeable: Some(true),
        mergeable_state: Some("clean".into()),
        merged: false,
        merge_commit: None,
        changed_files: 2,
        author: None,
        body: String::new(),
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    }
}

fn changed(path: &str, previous: Option<&str>) -> ChangedFile {
    ChangedFile {
        path: path.to_owned(),
        previous_path: previous.map(str::to_owned),
        status: if previous.is_some() {
            "renamed"
        } else {
            "modified"
        }
        .into(),
    }
}

/// A fake with the CODEOWNERS file at the base, `files` changed by the pull request, and
/// alice and the bot writers while bob only triages.
fn with_pull(files: Vec<ChangedFile>) -> FakeTracker {
    let fake = FakeTracker::new(login(BOT));
    fake.add_pull(pull());
    fake.put_file(
        &RevId(BASE.into()),
        ".github/CODEOWNERS",
        "/a/ @alice\n/b/ @bob\n/c/ @ci[bot]\n",
    );
    fake.set_changed_files(&PR, files);
    fake.set_role(login("alice"), RepoRole::Write);
    fake.set_role(login("bob"), RepoRole::Triage);
    fake.set_role(login("ci[bot]"), RepoRole::Write);
    fake
}

fn person(name: &str) -> Approver {
    Approver {
        login: login(name),
        is_bot: false,
    }
}

async fn covered(fake: &FakeTracker, approvers: &[Approver]) -> bool {
    pr_cover(fake, PR, RevId(BASE.into()), approvers)
        .await
        .unwrap()
        .cover
        .covered
}

#[tokio::test]
async fn two_groups_are_covered_only_when_each_has_an_approving_owner() {
    // The rename's previous path falls in the `/b/` group.
    let fake = with_pull(vec![
        changed("a/x.rs", None),
        changed("a/moved.rs", Some("b/y.rs")),
    ]);
    let read = pr_cover(&fake, PR, RevId(BASE.into()), &[person("alice")])
        .await
        .unwrap();
    assert_eq!(read.groups.len(), 2);
    assert_eq!(read.line_errors, []);
    assert_eq!(read.cover.open, [1]);
    assert!(!read.cover.covered);

    // bob only triages, so his approval does not count.
    assert!(!covered(&fake, &[person("alice"), person("bob")]).await);
    fake.set_role(login("bob"), RepoRole::Write);
    assert!(covered(&fake, &[person("alice"), person("bob")]).await);
}

#[tokio::test]
async fn a_bot_approver_covers_no_group() {
    let fake = with_pull(vec![changed("a/x.rs", None), changed("c/z.rs", None)]);
    for is_bot in [false, true] {
        let bot = Approver {
            login: login("ci[bot]"),
            is_bot,
        };
        assert!(!covered(&fake, &[person("alice"), bot]).await, "{is_bot}");
    }
}

#[tokio::test]
async fn no_changed_paths_is_never_covered() {
    let fake = with_pull(Vec::new());
    assert!(!covered(&fake, &[person("alice")]).await);
}

/// A fake with `codeowners` at the base, `files` changed, and `roles` for the logins named.
fn reviewing(codeowners: &str, files: &[&str], roles: &[(&str, RepoRole)]) -> FakeTracker {
    let fake = FakeTracker::new(login(BOT));
    fake.add_pull(pull());
    fake.put_file(&RevId(BASE.into()), ".github/CODEOWNERS", codeowners);
    fake.set_changed_files(&PR, files.iter().map(|path| changed(path, None)).collect());
    for (name, role) in roles {
        fake.set_role(login(name), *role);
    }
    fake
}

fn logins(names: &[&str]) -> Vec<Login> {
    names.iter().map(|name| login(name)).collect()
}

#[tokio::test]
async fn the_reviewers_are_a_covering_set_of_the_groups_a_rename_included() {
    let fake = with_pull(vec![
        changed("a/x.rs", None),
        changed("a/moved.rs", Some("b/y.rs")),
    ]);
    fake.set_role(login("bob"), RepoRole::Write);
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!(chosen.groups.len(), 2);
    assert_eq!(chosen.chosen, logins(&["alice", "bob"]));
    assert_eq!(chosen.left_out, []);
    assert_eq!(chosen.uncovered, []);
    assert_eq!(chosen.line_errors, []);
}

#[tokio::test]
async fn the_author_is_left_out_and_another_owner_of_the_group_chosen() {
    let fake = reviewing(
        "/a/ @alice @bob\n/b/ @Alice\n/c/ @carol\n",
        &["a/x.rs", "b/y.rs", "c/z.rs"],
        &[("bob", RepoRole::Write), ("carol", RepoRole::Write)],
    );
    let author = login("ALICE");
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), Some(&author))
        .await
        .unwrap();
    assert_eq!(chosen.chosen, logins(&["bob", "carol"]));
    assert_eq!(chosen.left_out, [(login("alice"), LeftOut::Author)]);
    // The group only the author owns has nobody to ask.
    assert_eq!(chosen.uncovered, [(1, Uncovered::NoReviewer)]);
    // The author's role is never read; each other owner's once.
    assert_eq!(fake.permission_reads(), 2);
}

#[tokio::test]
async fn owners_without_write_access_and_bots_are_left_out() {
    let fake = reviewing(
        "/a/ @reader @alice\n/b/ @reader @ci[bot]\n",
        &["a/x.rs", "b/y.rs"],
        &[
            ("alice", RepoRole::Write),
            ("reader", RepoRole::Read),
            ("ci[bot]", RepoRole::Admin),
        ],
    );
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!(chosen.chosen, logins(&["alice"]));
    assert_eq!(
        chosen.left_out,
        [
            (login("reader"), LeftOut::NoWriteAccess(RepoRole::Read)),
            (login("ci[bot]"), LeftOut::Bot),
        ]
    );
    assert_eq!(chosen.uncovered, [(1, Uncovered::NoReviewer)]);
}

#[tokio::test]
async fn a_group_a_team_or_e_mail_owns_is_left_to_github() {
    let fake = reviewing(
        "/a/ @alice\n/b/ @octo/core\n/c/ dev@example.com @reader\n",
        &["a/x.rs", "b/y.rs", "c/z.rs"],
        &[("alice", RepoRole::Write), ("reader", RepoRole::Triage)],
    );
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!(chosen.chosen, logins(&["alice"]));
    assert_eq!(
        chosen.uncovered,
        [(1, Uncovered::LeftToGitHub), (2, Uncovered::LeftToGitHub)]
    );
}

#[tokio::test]
async fn unowned_paths_beside_owned_ones_need_no_reviewer_of_their_own() {
    let fake = reviewing(
        "/a/ @alice\n",
        &["a/x.rs", "elsewhere.rs"],
        &[("alice", RepoRole::Write)],
    );
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!(chosen.groups.len(), 2);
    assert_eq!(chosen.chosen, logins(&["alice"]));
    assert_eq!(chosen.uncovered, []);
}

#[tokio::test]
async fn with_nobody_left_every_group_is_uncovered() {
    let fake = reviewing(
        "/a/ @reader\n",
        &["a/x.rs", "elsewhere.rs"],
        &[("reader", RepoRole::Read)],
    );
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!(chosen.chosen, []);
    assert_eq!(
        chosen.uncovered,
        [(0, Uncovered::NoReviewer), (1, Uncovered::NoReviewer)]
    );
}

#[tokio::test]
async fn no_changed_paths_or_no_codeowners_choose_nobody() {
    let fake = reviewing("/a/ @alice\n", &[], &[("alice", RepoRole::Write)]);
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!((chosen.groups.len(), chosen.chosen.len()), (0, 0));

    let fake = FakeTracker::new(login(BOT));
    fake.add_pull(pull());
    fake.set_changed_files(&PR, vec![changed("a/x.rs", None)]);
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!(chosen.chosen, []);
    assert_eq!(chosen.uncovered, [(0, Uncovered::NoReviewer)]);
}

#[tokio::test]
async fn an_invalid_codeowners_line_is_reported_and_owns_nothing() {
    let fake = reviewing(
        "/a/ @alice\n!/b/ @bob\n",
        &["a/x.rs"],
        &[("alice", RepoRole::Write)],
    );
    let chosen = choose_reviewers(&fake, PR, RevId(BASE.into()), None)
        .await
        .unwrap();
    assert_eq!(chosen.chosen, logins(&["alice"]));
    assert_eq!(chosen.line_errors.len(), 1);
    assert_eq!(chosen.line_errors[0].line, 2);
}
