//! `squash::commit_list` rebuilds the code host's default squash message: the commit list, or a
//! single commit's body, then the `Co-authored-by` trailers of every author and every message,
//! each once.

use mintswarm_domain::cla::{CommitIdentity, PrCommit};
use mintswarm_domain::squash::commit_list;

const BEE: &str = "mintswarm-dev-bee[bot]";
const BEE_EMAIL: &str = "359856778+mintswarm-dev-bee[bot]@users.noreply.github.com";

fn identity(name: Option<&str>, email: Option<&str>) -> CommitIdentity {
    CommitIdentity {
        name: name.map(str::to_owned),
        email: email.map(str::to_owned),
        account: None,
    }
}

fn commit(name: Option<&str>, email: Option<&str>, message: &str) -> PrCommit {
    PrCommit {
        sha: "0".repeat(40),
        author: identity(name, email),
        committer: identity(Some("GitHub"), Some("noreply@github.com")),
        message: message.to_owned(),
        verified: false,
    }
}

fn bee(message: &str) -> PrCommit {
    commit(Some(BEE), Some(BEE_EMAIL), message)
}

/// The eleven subject-only commits of master's `cab2a0c5` give its body exactly.
#[test]
fn several_commits_give_the_list_a_separator_and_the_trailers() {
    let subjects = [
        "feat(domain): one component label resolver over tracker.components, its template and per-name labels",
        "feat(domain): tracker.components takes per-name labels, and the repository config gives its component labels",
        "feat(domain,agents): add_label names a component, whose label tracker.components builds",
        "feat(domain): pr-labels and the children renderer build component labels through tracker.components",
        "feat(core): the plane reads and writes component labels through tracker.components, naming only declared components",
        "feat(core): the board names items' components through the repository config's mapping, with no imposed prefix",
        "feat(runner): tool issue, tool fact item and tool intake-trust read component labels through tracker.components",
        "feat(agents): new-job writes the Components line from the components tool intake-trust names",
        "docs(agents): the analyse stage and the dogfood READMEs name component labels through tracker.components",
        "docs(core,docs): tracker.components takes any label template and per-name labels",
        "fix(domain,core): pr-labels checks component labels once, and a board test holds the last good components",
    ];
    let commits: Vec<_> = subjects.iter().map(|subject| bee(subject)).collect();
    let list = subjects
        .iter()
        .map(|subject| format!("* {subject}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let expected = format!("{list}\n\n---------\n\nCo-authored-by: {BEE} <{BEE_EMAIL}>");
    assert_eq!(commit_list(&commits), expected);
}

/// The one commit of master's `74552636` gives its body exactly: its text after the subject,
/// then its author's trailer after a blank line.
#[test]
fn one_commit_gives_its_body_and_its_author() {
    let commits = [commit(
        Some("Sergei Fedorov"),
        Some("sergei.a.fedorov@gmail.com"),
        "docs(agents): glossary: add telemetry sink\n\nSource: https://github.com/mintswarm/mintswarm/issues/2604#issuecomment-8229265828\n",
    )];
    assert_eq!(
        commit_list(&commits),
        "Source: https://github.com/mintswarm/mintswarm/issues/2604#issuecomment-8229265828\n\nCo-authored-by: Sergei Fedorov <sergei.a.fedorov@gmail.com>"
    );
}

/// An author who also names themself in a trailer of their own message gives one trailer, and
/// the trailer line leaves the commit's text.
#[test]
fn an_author_repeated_in_its_own_trailer_gives_one_trailer() {
    let commits = [
        bee(&format!(
            "feat(core): one\n\nCo-authored-by: {BEE} <{BEE_EMAIL}>\nCo-authored-by: Ann <ann@example.com>"
        )),
        bee("fix(core): two"),
    ];
    assert_eq!(
        commit_list(&commits),
        format!(
            "* feat(core): one\n\n* fix(core): two\n\n---------\n\nCo-authored-by: {BEE} <{BEE_EMAIL}>\nCo-authored-by: Ann <ann@example.com>"
        )
    );
}

/// Trailers that differ only in ASCII case are one trailer, the first one seen kept.
#[test]
fn trailer_case_is_ignored_when_duplicates_are_removed() {
    let commits = [
        commit(Some("Ann"), Some("Ann@Example.com"), "feat(core): one"),
        commit(
            Some("Bob"),
            Some("bob@example.com"),
            "fix(core): two\n\nco-authored-by: ann <ann@example.com>",
        ),
    ];
    assert_eq!(
        commit_list(&commits),
        "* feat(core): one\n\n* fix(core): two\n\n---------\n\nCo-authored-by: Ann <Ann@Example.com>\nCo-authored-by: Bob <bob@example.com>"
    );
}

/// An author with no e-mail, or no name, gives no trailer; with no trailer and a subject-only
/// commit the message is empty.
#[test]
fn an_author_without_an_email_gives_no_trailer() {
    assert_eq!(
        commit_list(&[commit(Some("Ann"), None, "feat(core): one\n\nWhy.")]),
        "Why."
    );
    assert_eq!(
        commit_list(&[commit(None, Some("ann@example.com"), "feat(core): one")]),
        ""
    );
}

/// A single subject-only commit leaves only the trailers.
#[test]
fn an_empty_body_leaves_only_the_trailers() {
    assert_eq!(
        commit_list(&[bee("feat(core): one")]),
        format!("Co-authored-by: {BEE} <{BEE_EMAIL}>")
    );
}

#[test]
fn no_commits_give_an_empty_message() {
    assert_eq!(commit_list(&[]), "");
}
