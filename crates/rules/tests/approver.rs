//! The approver rules: the owner walk over the cases of `assign-approvers.py`'s selftest
//! (`.mintswarm/dogfood/github/selftest.sh`, seeds 71 to 78) and a few more, the approver
//! check, the CODEOWNERS approval-group cover, and the covering set of reviewers.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;

use serde_json::Value;

use mintswarm_domain::approval;
use mintswarm_domain::codeowners;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Login, ParentIssue, RepoRole, is_bot};
use mintswarm_rules::approver::{
    Approver, CoveringSet, IssueOwner, NotApprover, OwnerError, OwnerStep, OwnerWalk, cover,
    covering_set, issue_approver, root_owners,
};

const OWNER_CASES: &str = include_str!("fixtures/issue_owner.json");

/// A seeded issue: its author with the bot flag, and its parent.
struct Seeded {
    author: Option<Login>,
    author_is_bot: bool,
    parent: Option<u64>,
}

fn seeded(fixture: &Value) -> BTreeMap<u64, Seeded> {
    fixture["issues"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(number, entry)| {
            let login = entry["user"]["login"].as_str();
            let flag = entry["author_is_bot"].as_bool().unwrap_or_else(|| {
                login.is_some_and(|login| is_bot(login, entry["user"]["type"].as_str()))
            });
            let seeded = Seeded {
                author: login.map(|login| Login(login.to_owned())),
                author_is_bot: flag,
                parent: entry["parent"].as_u64(),
            };
            (number.parse().unwrap(), seeded)
        })
        .collect()
}

/// The answer a case expects.
fn expected(case: &Value) -> Result<OwnerStep, OwnerError> {
    let start = IssueNumber(case["start"].as_u64().unwrap());
    let number = |key: &str| IssueNumber(case[key].as_u64().unwrap());
    if case["unowned"].as_bool() == Some(true) {
        return Ok(OwnerStep::Unowned);
    }
    match case["error"].as_str() {
        None => Ok(OwnerStep::Owner {
            owner: Login(case["owner"].as_str().unwrap().to_owned()),
            from: number("from"),
        }),
        Some("loop") => Err(OwnerError::Loop {
            issue: start,
            at: number("at"),
        }),
        Some("invalid_login") => Err(OwnerError::InvalidLogin {
            from: number("from"),
            login: Login("not_a_login".to_owned()),
        }),
        Some(other) => panic!("unknown error {other}"),
    }
}

fn walk(issues: &BTreeMap<u64, Seeded>, start: u64) -> Result<OwnerStep, OwnerError> {
    let first = &issues[&start];
    let (mut walk, mut step) = OwnerWalk::start(
        IssueNumber(start),
        first.author.as_ref().unwrap(),
        first.author_is_bot,
    );
    let mut reads = 0;
    while let Ok(OwnerStep::ReadParent(IssueNumber(at))) = step {
        reads += 1;
        assert!(reads < 10, "the walk from #{start} does not end");
        let parent = issues[&at].parent.map(|number| ParentIssue {
            number: IssueNumber(number),
            author: issues[&number].author.clone(),
            author_is_bot: issues[&number].author_is_bot,
        });
        step = walk.parent(parent.as_ref());
    }
    step
}

#[test]
fn the_owner_walk_matches_every_case() {
    let fixture: Value = serde_json::from_str(OWNER_CASES).unwrap();
    let issues = seeded(&fixture);
    for case in fixture["cases"].as_array().unwrap() {
        let start = case["start"].as_u64().unwrap();
        assert_eq!(walk(&issues, start), expected(case), "#{start}");
    }
}

#[test]
fn a_finished_walk_answers_the_same_again() {
    let (mut walk, first) = OwnerWalk::start(IssueNumber(1), &Login("alice".into()), false);
    assert_eq!(walk.parent(None), first);
    let (mut walk, _) = OwnerWalk::start(IssueNumber(1), &Login("ci[bot]".into()), false);
    let ended = walk.parent(None);
    assert_eq!(ended, Ok(OwnerStep::Unowned));
    let person = ParentIssue {
        number: IssueNumber(2),
        author: Some(Login("alice".into())),
        author_is_bot: false,
    };
    assert_eq!(walk.parent(Some(&person)), ended);
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

#[test]
fn only_the_owner_with_write_access_is_the_approver() {
    let owner = IssueOwner::Person(login("Alice"));
    for role in [RepoRole::Write, RepoRole::Maintain, RepoRole::Admin] {
        assert_eq!(issue_approver(&login("alice"), false, &owner, role), Ok(()));
        assert_eq!(issue_approver(&login("ALICE"), false, &owner, role), Ok(()));
    }
    for role in [RepoRole::Triage, RepoRole::Read, RepoRole::NoAccess] {
        assert_eq!(
            issue_approver(&login("alice"), false, &owner, role),
            Err(NotApprover::NoWriteAccess(role))
        );
    }
    assert_eq!(
        issue_approver(&login("bob"), false, &owner, RepoRole::Admin),
        Err(NotApprover::NotOwner)
    );
}

#[test]
fn a_bot_is_never_the_approver() {
    for (sender, flag) in [
        ("alice[bot]", false),
        ("alice[BOT]", false),
        ("alice", true),
    ] {
        let owner = IssueOwner::Person(login(
            sender.trim_end_matches("[bot]").trim_end_matches("[BOT]"),
        ));
        assert_eq!(
            issue_approver(&login(sender), flag, &owner, RepoRole::Admin),
            Err(NotApprover::Bot),
            "{sender}"
        );
        assert_eq!(
            issue_approver(&login(sender), flag, &IssueOwner::Unowned, RepoRole::Admin),
            Err(NotApprover::Bot),
            "{sender} on an unowned issue"
        );
    }
    assert_eq!(
        issue_approver(
            &login("ci[bot]"),
            false,
            &IssueOwner::Person(login("ci[bot]")),
            RepoRole::Admin
        ),
        Err(NotApprover::Bot)
    );
}

#[test]
fn any_person_with_write_access_approves_an_unowned_issue() {
    for role in [RepoRole::Write, RepoRole::Maintain, RepoRole::Admin] {
        for sender in ["alice", "bob"] {
            assert_eq!(
                issue_approver(&login(sender), false, &IssueOwner::Unowned, role),
                Ok(()),
                "{sender} {role:?}"
            );
        }
    }
    for role in [RepoRole::Triage, RepoRole::Read, RepoRole::NoAccess] {
        assert_eq!(
            issue_approver(&login("bob"), false, &IssueOwner::Unowned, role),
            Err(NotApprover::NoWriteAccess(role))
        );
    }
    // An owned issue still takes only its owner.
    assert_eq!(
        issue_approver(
            &login("bob"),
            false,
            &IssueOwner::Person(login("alice")),
            RepoRole::Admin
        ),
        Err(NotApprover::NotOwner)
    );
}

fn root(text: &str) -> Vec<Login> {
    let parsed = codeowners::parse(text);
    assert_eq!(parsed.errors, [], "{text}");
    root_owners(&parsed.rules)
}

fn logins(names: &[&str]) -> Vec<Login> {
    names.iter().map(|name| login(name)).collect()
}

#[test]
fn the_last_catch_all_rule_gives_the_root_owners() {
    assert_eq!(root("* @alice @bob\n"), logins(&["alice", "bob"]));
    assert_eq!(root("** @alice\n"), logins(&["alice"]));
    assert_eq!(root("/** @alice\n"), logins(&["alice"]));
    // The last catch-all wins; narrower rules after it do not matter.
    assert_eq!(
        root("* @alice\n/docs/ @dave\n** @bob @carol\n/crates/ @erin\n"),
        logins(&["bob", "carol"])
    );
}

#[test]
fn teams_e_mails_and_bots_are_not_root_owners() {
    assert_eq!(
        root("* @org/team @alice dev@example.com @ci[bot] @bob\n"),
        logins(&["alice", "bob"])
    );
    assert_eq!(root("* @org/team\n"), Vec::<Login>::new());
    assert_eq!(root("* dev@example.com\n"), Vec::<Login>::new());
    // A team-only catch-all after a person's gives none: the last one decides.
    assert_eq!(root("* @alice\n* @org/team\n"), Vec::<Login>::new());
}

#[test]
fn no_catch_all_rule_gives_no_root_owners() {
    assert_eq!(root(""), Vec::<Login>::new());
    assert_eq!(root("/docs/ @alice\n*.rs @bob\n"), Vec::<Login>::new());
}

#[test]
fn a_root_owner_named_twice_counts_once() {
    assert_eq!(
        root("* @alice @bob @Alice @bob\n"),
        logins(&["alice", "bob"])
    );
}

const CODEOWNERS: &str = "/a/ @alice\n/b/ @bob\n/c/ @ci[bot]\n";

fn groups(paths: &[&str]) -> Vec<approval::ApprovalGroup> {
    let parsed = codeowners::parse(CODEOWNERS);
    assert_eq!(parsed.errors, []);
    approval::groups(&parsed.rules, paths)
}

fn person(name: &str) -> Approver {
    Approver {
        login: login(name),
        is_bot: false,
    }
}

fn roles(entries: &[(&str, RepoRole)]) -> BTreeMap<Login, RepoRole> {
    entries
        .iter()
        .map(|(name, role)| (login(name), *role))
        .collect()
}

#[test]
fn two_groups_are_covered_only_when_each_has_an_approving_owner() {
    let groups = groups(&["a/x.rs", "b/y.rs"]);
    assert_eq!(groups.len(), 2);
    let writers = roles(&[("alice", RepoRole::Write), ("bob", RepoRole::Maintain)]);

    let alone = cover(&groups, &[person("alice")], &writers);
    assert!(!alone.covered);
    assert_eq!((alone.satisfied, alone.open), (vec![0], vec![1]));

    let both = cover(&groups, &[person("alice"), person("bob")], &writers);
    assert!(both.covered);
    assert_eq!(both.open, Vec::<usize>::new());

    let bob_reads = roles(&[("alice", RepoRole::Write), ("bob", RepoRole::Triage)]);
    assert!(!cover(&groups, &[person("alice"), person("bob")], &bob_reads).covered);
    // A login missing from the roles has no access.
    let only_alice = roles(&[("alice", RepoRole::Write)]);
    assert!(!cover(&groups, &[person("alice"), person("bob")], &only_alice).covered);
}

#[test]
fn a_bot_approver_covers_no_group() {
    let groups = groups(&["a/x.rs", "c/z.rs"]);
    let writers = roles(&[("alice", RepoRole::Write), ("ci[bot]", RepoRole::Write)]);
    for is_bot in [false, true] {
        let bot = Approver {
            login: login("ci[bot]"),
            is_bot,
        };
        let cover = cover(&groups, &[person("alice"), bot], &writers);
        assert!(!cover.covered, "flagged: {is_bot}");
        assert_eq!(cover.open, [1]);
    }
}

#[test]
fn no_changed_paths_is_never_covered() {
    let writers = roles(&[("alice", RepoRole::Write)]);
    assert!(!cover(&groups(&[]), &[person("alice")], &writers).covered);
}

/// The groups of `rules`, one CODEOWNERS line each written `/gN/ <owners>`, with one changed
/// path under each, and `unowned` adding a path no rule owns.
fn owned_groups(rules: &[&str], unowned: bool) -> Vec<approval::ApprovalGroup> {
    let text: String = rules
        .iter()
        .enumerate()
        .map(|(at, owners)| format!("/g{at}/ {owners}\n"))
        .collect();
    let parsed = codeowners::parse(&text);
    assert_eq!(parsed.errors, [], "{text}");
    let mut paths: Vec<String> = (0..rules.len()).map(|at| format!("g{at}/f.rs")).collect();
    if unowned {
        paths.push("elsewhere.rs".to_owned());
    }
    approval::groups(&parsed.rules, &paths)
}

fn anyone(_: &Login) -> bool {
    true
}

fn chosen(names: &[&str], uncovered: &[usize]) -> CoveringSet {
    CoveringSet {
        chosen: logins(names),
        uncovered: uncovered.to_vec(),
    }
}

/// Whether `logins`, all with write access, cover every group.
fn covers(groups: &[approval::ApprovalGroup], logins: &[Login]) -> bool {
    let approvers: Vec<Approver> = logins
        .iter()
        .map(|login| Approver {
            login: login.clone(),
            is_bot: false,
        })
        .collect();
    let writers: BTreeMap<Login, RepoRole> = logins
        .iter()
        .map(|login| (login.clone(), RepoRole::Write))
        .collect();
    cover(groups, &approvers, &writers).covered
}

#[test]
fn every_system_on_four_logins_gets_an_irredundant_cover() {
    const NAMES: [&str; 4] = ["a", "b", "c", "d"];
    // Every non-empty set of the four logins, each one group, built once.
    let rules: Vec<String> = (1_u32..16)
        .map(|mask| {
            NAMES
                .iter()
                .enumerate()
                .filter(|(bit, _)| mask & (1 << bit) != 0)
                .map(|(_, name)| format!("@{name}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let rules: Vec<&str> = rules.iter().map(String::as_str).collect();
    let all = owned_groups(&rules, false);
    assert_eq!(all.len(), 15);
    for system in 1_u32..(1 << 15) {
        let groups: Vec<approval::ApprovalGroup> = all
            .iter()
            .enumerate()
            .filter(|(bit, _)| system & (1 << bit) != 0)
            .map(|(_, group)| group.clone())
            .collect();
        let set = covering_set(&groups, anyone);
        assert_eq!(set.uncovered, Vec::<usize>::new(), "system {system:#b}");
        assert!(covers(&groups, &set.chosen), "system {system:#b}: {set:?}");
        // A smaller set never covers more, so dropping any one login is enough to check.
        for dropped in 0..set.chosen.len() {
            let mut fewer = set.chosen.clone();
            fewer.remove(dropped);
            assert!(
                !covers(&groups, &fewer),
                "system {system:#b}: {set:?} without {:?}",
                set.chosen[dropped]
            );
        }
    }
}

#[test]
fn a_login_redundant_after_greedy_picks_is_dropped() {
    // Greedy picks a first, in four groups, then b and c; a is then redundant.
    let groups = owned_groups(
        &["@a @b @x", "@a @b @y", "@a @c @x", "@a @c @y", "@b", "@c"],
        false,
    );
    assert_eq!(covering_set(&groups, anyone), chosen(&["b", "c"], &[]));
}

#[test]
fn a_dropped_pick_no_longer_covers_for_the_next() {
    // Greedy picks a, b, c and d. a and b are each redundant against all the picks, but
    // dropping a leaves b alone on {a, b}, so b stays.
    let groups = owned_groups(
        &["@a @b", "@a @c", "@a @d", "@b @c", "@b @d", "@c", "@d"],
        false,
    );
    assert_eq!(covering_set(&groups, anyone), chosen(&["b", "c", "d"], &[]));
}

#[test]
fn logins_are_compared_without_regard_to_case_and_keep_their_first_spelling() {
    let groups = owned_groups(&["@Alice @bob", "@alice", "@BOB @carol", "@carol"], false);
    assert_eq!(
        covering_set(&groups, anyone),
        chosen(&["Alice", "carol"], &[])
    );
}

#[test]
fn bots_and_logins_not_eligible_are_never_chosen() {
    let groups = owned_groups(&["@ci[bot] @alice", "@bob @carol"], false);
    let not_bob = |login: &Login| !login.0.eq_ignore_ascii_case("bob");
    assert_eq!(
        covering_set(&groups, not_bob),
        chosen(&["alice", "carol"], &[])
    );
    // A group whose users are all left out is uncovered; the others are still covered.
    let groups = owned_groups(&["@ci[bot]", "@bob", "@carol"], false);
    assert_eq!(covering_set(&groups, not_bob), chosen(&["carol"], &[0, 1]));
}

#[test]
fn ties_go_to_the_lowest_login_and_the_choice_is_sorted() {
    let groups = owned_groups(&["@zed @Mia @amy"], false);
    assert_eq!(covering_set(&groups, anyone), chosen(&["amy"], &[]));
    let groups = owned_groups(&["@zed", "@Mia", "@amy"], false);
    assert_eq!(
        covering_set(&groups, anyone),
        chosen(&["amy", "Mia", "zed"], &[])
    );
}

#[test]
fn group_order_does_not_change_the_choice() {
    let forward = owned_groups(&["@a @b", "@b @c", "@c"], false);
    let backward = owned_groups(&["@c", "@b @c", "@a @b"], false);
    assert_eq!(
        covering_set(&forward, anyone).chosen,
        covering_set(&backward, anyone).chosen
    );
    assert_eq!(covering_set(&forward, anyone), chosen(&["b", "c"], &[]));
}

#[test]
fn groups_only_teams_or_e_mail_addresses_own_are_uncovered() {
    let groups = owned_groups(
        &["@octo/core", "dev@example.com", "@alice @octo/core"],
        false,
    );
    assert_eq!(covering_set(&groups, anyone), chosen(&["alice"], &[0, 1]));
}

#[test]
fn the_unowned_group_is_uncovered_only_when_nobody_is_chosen() {
    let groups = owned_groups(&["@alice"], true);
    assert_eq!(groups.len(), 2);
    assert_eq!(covering_set(&groups, anyone), chosen(&["alice"], &[]));
    let nobody = |_: &Login| false;
    assert_eq!(covering_set(&groups, nobody), chosen(&[], &[0, 1]));
    let only_unowned = owned_groups(&[], true);
    assert_eq!(covering_set(&only_unowned, anyone), chosen(&[], &[0]));
    assert_eq!(covering_set(&[], anyone), chosen(&[], &[]));
}
