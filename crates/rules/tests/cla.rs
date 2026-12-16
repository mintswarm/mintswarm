//! The CLA check: commit attribution, co-author trailers, the sign-off scan with its HTML
//! tokenizer and provenance, the per-identity required version, the incomplete commit list, and
//! the merged signers. Tests check states, roles, versions and record contents, never wording
//! the rule did not write.

#![cfg(test)]

use std::num::NonZeroU64;

use mintswarm_config::{Cla, load_repo_config};
use mintswarm_domain::cla::{
    Account, ClaCheckOutput, ClaCommitSeen, CommitIdentity, ContentEdit, EditHistory, PrComment,
    PrCommit, PrSnapshot,
};
use mintswarm_domain::data_kinds::{
    ClaRole, ClaSignatureRecord, ClaSignatureSource, ClaSigner, ClaSignerState, PullRequestAuthor,
    PullRequestBase, PullRequestData, PullRequestHead, PullRequestSource, PullRequestState,
};
use mintswarm_domain::tracker::Login;
use mintswarm_rules::cla::attribution::{Attribution, Who, attribute};
use mintswarm_rules::cla::sign_off::{HtmlTokenizer, added_by_owner, signed_versions};
use mintswarm_rules::cla::trailers::{Resolution, Trailer, author_emails, co_authors, resolve};
use mintswarm_rules::cla::{CAP_IDENTITY, HEAD_IDENTITY, check, covers, required};

const V1: &str = "I have read the mintswarm CLA 1.0 and agree to its terms.";
const V2: &str = "I have read the mintswarm CLA 2.0 and agree to its terms.";
/// When 1.0 was published.
const P1: &str = "2026-12-01T00:00:00Z";
/// When 2.0 was published.
const P2: &str = "2026-12-10T00:00:00Z";
/// Before 2.0.
const EARLY: &str = "2026-12-05T00:00:00Z";
/// After 2.0.
const LATE: &str = "2026-12-12T00:00:00Z";
/// The check's time.
const NOW: &str = "2026-12-20T00:00:00Z";

const REST: &str = "
components:
  domain: { paths: [\"crates/**\"] }
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// A `contributions.cla` with `versions` (`version`, `line`, `published_at`) and the exempt
/// `logins` and `trailers`.
fn cla_of(versions: &[(&str, &str, &str)], logins: &[&str], trailers: &[&str]) -> Cla {
    let mut text = String::from("contributions:\n  cla:\n    document: CLA.md\n    versions:\n");
    for (version, line, published_at) in versions {
        text.push_str(&format!(
            "      - {{ version: {version:?}, line: {line:?}, published_at: {published_at:?} }}\n"
        ));
    }
    text.push_str(&format!(
        "    exempt:\n      logins: {logins:?}\n      trailers: {trailers:?}\n{REST}"
    ));
    load_repo_config(&text)
        .expect("the test config loads")
        .cla()
        .expect("contributions.cla is set")
        .clone()
}

/// Version 1.0 alone, with the design's exempt trailer and `exempt-person` as exempt login.
fn one() -> Cla {
    cla_of(
        &[("1.0", V1, P1)],
        &["exempt-person"],
        &["noreply@anthropic.com"],
    )
}

/// Versions 1.0 and 2.0.
fn two() -> Cla {
    cla_of(
        &[("1.0", V1, P1), ("2.0", V2, P2)],
        &["exempt-person"],
        &["noreply@anthropic.com"],
    )
}

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("a non-zero id")
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn user(name: &str, number: u64) -> Account {
    Account {
        login: login(name),
        id: id(number),
        user_type: Some("User".to_owned()),
    }
}

fn bot(name: &str, number: u64) -> Account {
    Account {
        login: login(name),
        id: id(number),
        user_type: Some("Bot".to_owned()),
    }
}

/// An identity that resolved to `account`, with an e-mail made from its login.
fn person(account: &Account) -> CommitIdentity {
    CommitIdentity {
        name: Some(account.login.0.clone()),
        email: Some(format!("{}@example.com", account.login.0)),
        account: Some(account.clone()),
    }
}

/// An identity the code host resolved to no account.
fn nobody(name: &str, email: &str) -> CommitIdentity {
    CommitIdentity {
        name: Some(name.to_owned()),
        email: Some(email.to_owned()),
        account: None,
    }
}

fn commit(
    sha: &str,
    author: CommitIdentity,
    committer: CommitIdentity,
    verified: bool,
) -> PrCommit {
    PrCommit {
        sha: sha.to_owned(),
        author,
        committer,
        message: "Change".to_owned(),
        verified,
    }
}

/// A commit `account` authored and committed, verified.
fn own(sha: &str, account: &Account) -> PrCommit {
    commit(sha, person(account), person(account), true)
}

fn with_message(mut commit: PrCommit, message: &str) -> PrCommit {
    commit.message = message.to_owned();
    commit
}

/// A history of a text never edited, created at `created_at`.
fn never_edited(created_at: &str) -> EditHistory {
    EditHistory {
        edits: Vec::new(),
        complete: true,
        includes_created_edit: false,
        last_edited_by: None,
        last_edited_at: None,
        created_at: created_at.to_owned(),
    }
}

fn revision(editor: &str, at: &str, text: &str) -> ContentEdit {
    ContentEdit {
        editor: Some(login(editor)),
        edited_at: at.to_owned(),
        deleted: false,
        text: Some(text.to_owned()),
    }
}

/// A full history of `revisions`, the first the created one, last edited by the last editor.
fn edited(created_at: &str, revisions: Vec<ContentEdit>) -> EditHistory {
    let last = revisions.last().expect("at least one revision");
    EditHistory {
        last_edited_by: last.editor.clone(),
        last_edited_at: Some(last.edited_at.clone()),
        edits: revisions,
        complete: true,
        includes_created_edit: true,
        created_at: created_at.to_owned(),
    }
}

/// A pull request by `author` over `commits`, whose head is the last commit, with `body`.
fn snapshot(author: &Account, commits: Vec<PrCommit>, body: &str) -> PrSnapshot {
    let head = commits
        .last()
        .map(|commit| commit.sha.clone())
        .unwrap_or_else(|| "head".to_owned());
    PrSnapshot {
        pull_request: PullRequestData {
            number: id(7),
            url: "https://github.com/o/r/pull/7".to_owned(),
            title: "Change".to_owned(),
            body: body.to_owned(),
            body_sha256: "body-sha".to_owned(),
            body_edited_at: None,
            author: PullRequestAuthor {
                login: author.login.clone(),
                id: author.id,
                r#type: author
                    .user_type
                    .clone()
                    .unwrap_or_else(|| "User".to_owned()),
            },
            head: PullRequestHead {
                sha: head,
                r#ref: "change".to_owned(),
                repository: Some("fork/r".to_owned()),
            },
            base: PullRequestBase {
                r#ref: "master".to_owned(),
            },
            state: PullRequestState::Open,
            labels: Vec::new(),
            source: PullRequestSource::Fork,
        },
        commits_total: u64::try_from(commits.len()).expect("a small count"),
        commits,
        commits_truncated: false,
        body_history: never_edited("2026-12-11T00:00:00Z"),
        comments: Vec::new(),
        label_events: Vec::new(),
    }
}

fn comment(number: u64, author: &Account, body: &str, history: EditHistory) -> PrComment {
    PrComment {
        id: id(number),
        url: format!("https://github.com/o/r/pull/7#issuecomment-{number}"),
        author: Some(author.clone()),
        body: body.to_owned(),
        sha256: format!("sha-{number}"),
        created_at: history.created_at.clone(),
        history,
    }
}

fn row(account: &Account, version: &str) -> ClaSignatureRecord {
    ClaSignatureRecord {
        login: account.login.clone(),
        user_id: account.id,
        version: version.to_owned(),
        source: ClaSignatureSource::Comment,
        url: format!("https://github.com/o/r/pull/1#{}", account.login.0),
        sha256: "row-sha".to_owned(),
        edited_at: P1.to_owned(),
        recorded_at: P1.to_owned(),
    }
}

/// Every commit first seen at `at`.
fn seen_at(snapshot: &PrSnapshot, at: &str) -> Vec<ClaCommitSeen> {
    snapshot
        .commits
        .iter()
        .map(|commit| ClaCommitSeen {
            sha: commit.sha.clone(),
            first_seen_at: at.to_owned(),
        })
        .collect()
}

fn run(snapshot: &PrSnapshot, cla: &Cla, rows: &[ClaSignatureRecord]) -> ClaCheckOutput {
    check(snapshot, cla, rows, &seen_at(snapshot, EARLY), NOW)
}

fn signer<'o>(outcome: &'o ClaCheckOutput, identity: &str) -> &'o ClaSigner {
    outcome
        .cla_status
        .signers
        .iter()
        .find(|signer| signer.identity == identity)
        .unwrap_or_else(|| panic!("no signer {identity}: {:?}", outcome.cla_status.signers))
}

fn identities(outcome: &ClaCheckOutput) -> Vec<&str> {
    outcome
        .cla_status
        .signers
        .iter()
        .map(|signer| signer.identity.as_str())
        .collect()
}

fn alice() -> Account {
    user("alice", 1)
}

fn bob() -> Account {
    user("bob", 2)
}

fn carol() -> Account {
    user("carol", 3)
}

fn renovate() -> Account {
    bot("renovate[bot]", 50)
}

fn web_flow() -> Account {
    user("web-flow", 19864447)
}

fn found(text: &str, cla: &Cla) -> Vec<String> {
    signed_versions(text, cla)
        .iter()
        .map(|version| version.version().to_owned())
        .collect()
}

// ---- Acceptance criterion 1: commit attribution -------------------------------------------

#[test]
fn attribution_takes_each_branch() {
    let cla = one();
    let exempt_person = user("exempt-person", 60);
    let cases: Vec<(&str, PrCommit, Attribution)> = vec![
        (
            "a person's commit",
            own("c", &bob()),
            Attribution::Author(Who::of(&bob())),
        ),
        (
            "a bot's verified self-committed commit",
            commit("c", person(&renovate()), person(&renovate()), true),
            Attribution::Exempt(Who::of(&renovate())),
        ),
        (
            "an exempt login's verified self-committed commit",
            commit("c", person(&exempt_person), person(&exempt_person), true),
            Attribution::Exempt(Who::of(&exempt_person)),
        ),
        (
            "a verified bot-authored commit a person committed",
            commit("c", person(&renovate()), person(&carol()), true),
            Attribution::Committer(Who::of(&carol())),
        ),
        (
            "a verified bot-authored commit an exempt login committed",
            commit("c", person(&renovate()), person(&exempt_person), true),
            Attribution::Committer(Who::of(&exempt_person)),
        ),
        (
            "a web-flow commit claiming a bot",
            commit("c", person(&renovate()), person(&web_flow()), true),
            Attribution::PrAuthor,
        ),
        (
            "a web-flow commit in another case",
            commit(
                "c",
                person(&renovate()),
                person(&user("Web-Flow", 19864447)),
                true,
            ),
            Attribution::PrAuthor,
        ),
        (
            "an unverified bot-authored self-committed commit",
            commit("c", person(&renovate()), person(&renovate()), false),
            Attribution::PrAuthor,
        ),
        (
            "an unverified bot-authored commit a person committed",
            commit("c", person(&renovate()), person(&carol()), false),
            Attribution::PrAuthor,
        ),
        (
            "an unverified exempt-login commit",
            commit("c", person(&exempt_person), person(&exempt_person), false),
            Attribution::PrAuthor,
        ),
        (
            "a verified bot-authored commit another bot committed",
            commit(
                "c",
                person(&renovate()),
                person(&bot("other[bot]", 51)),
                true,
            ),
            Attribution::PrAuthor,
        ),
        (
            "a verified bot-authored commit with an unresolved committer",
            commit("c", person(&renovate()), nobody("X", "x@example.com"), true),
            Attribution::PrAuthor,
        ),
        (
            "a bot found by its [bot] suffix alone",
            commit(
                "c",
                person(&Account {
                    login: login("helper[BOT]"),
                    id: id(52),
                    user_type: None,
                }),
                person(&carol()),
                false,
            ),
            Attribution::PrAuthor,
        ),
        (
            "an unresolved author",
            commit(
                "c",
                nobody("Eve", "eve@example.com"),
                person(&carol()),
                true,
            ),
            Attribution::Unresolved {
                name: "Eve".to_owned(),
                email: "eve@example.com".to_owned(),
            },
        ),
        (
            "an unresolved author with an exempt trailer's e-mail",
            commit(
                "c",
                nobody("Claude", "noreply@anthropic.com"),
                person(&carol()),
                true,
            ),
            Attribution::Unresolved {
                name: "Claude".to_owned(),
                email: "noreply@anthropic.com".to_owned(),
            },
        ),
    ];
    for (case, commit, expected) in cases {
        assert_eq!(attribute(&commit, &cla), expected, "{case}");
    }
}

#[test]
fn a_bot_commit_it_verified_and_committed_is_exempt() {
    let cla = one();
    let pr = snapshot(
        &alice(),
        vec![commit("c1", person(&renovate()), person(&renovate()), true)],
        "",
    );
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    let renovate = signer(&outcome, "renovate[bot]");
    assert_eq!(renovate.state, ClaSignerState::Exempt);
    assert_eq!(renovate.roles, vec![ClaRole::Author]);
    assert!(renovate.reason.is_some());
    assert!(outcome.cla_status.complete);
}

#[test]
fn a_verified_bot_commit_a_person_committed_is_theirs() {
    let cla = one();
    for committer in [carol(), user("exempt-person", 60)] {
        let pr = snapshot(
            &alice(),
            vec![commit("c1", person(&renovate()), person(&committer), true)],
            "",
        );
        let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
        assert_eq!(
            identities(&outcome),
            vec!["alice", committer.login.0.as_str()]
        );
        let signer = signer(&outcome, &committer.login.0);
        assert_eq!(signer.state, ClaSignerState::Pending);
        assert_eq!(signer.roles, vec![ClaRole::Author]);
        assert_eq!(signer.user_id, Some(committer.id));
        assert!(!outcome.cla_status.complete);
    }
}

#[test]
fn a_spoofed_bot_commit_goes_to_the_pr_author() {
    let cla = one();
    let exempt_person = user("exempt-person", 60);
    let commits = [
        commit("c1", person(&renovate()), person(&web_flow()), true),
        commit("c1", person(&renovate()), person(&renovate()), false),
        commit("c1", person(&exempt_person), person(&exempt_person), false),
        commit(
            "c1",
            person(&renovate()),
            person(&bot("other[bot]", 51)),
            true,
        ),
    ];
    for spoofed in commits {
        let pr = snapshot(&alice(), vec![spoofed], "");
        let outcome = run(&pr, &cla, &[]);
        assert_eq!(identities(&outcome), vec!["alice"]);
        let alice = signer(&outcome, "alice");
        assert_eq!(alice.roles, vec![ClaRole::PrAuthor, ClaRole::Author]);
        assert_eq!(alice.state, ClaSignerState::Pending);
    }
}

#[test]
fn a_spoofed_commit_raises_the_pr_authors_required_version() {
    let cla = two();
    let pr = snapshot(
        &alice(),
        vec![
            own("c1", &alice()),
            commit("c2", person(&renovate()), person(&web_flow()), true),
        ],
        "",
    );
    let seen = vec![
        ClaCommitSeen {
            sha: "c1".to_owned(),
            first_seen_at: EARLY.to_owned(),
        },
        ClaCommitSeen {
            sha: "c2".to_owned(),
            first_seen_at: LATE.to_owned(),
        },
    ];
    let outcome = check(&pr, &cla, &[row(&alice(), "1.0")], &seen, NOW);
    let pending = signer(&outcome, "alice");
    assert_eq!(pending.state, ClaSignerState::Pending);
    assert_eq!(pending.line.as_deref(), Some(V2));
    assert_eq!(pending.required_version, None);

    // Without the spoofed commit, alice's own commit holds her to 1.0.
    let pr = snapshot(&alice(), vec![own("c1", &alice())], "");
    let outcome = check(&pr, &cla, &[row(&alice(), "1.0")], &seen, NOW);
    assert_eq!(signer(&outcome, "alice").state, ClaSignerState::Signed);
}

#[test]
fn an_unverified_bot_commit_on_a_bots_pr_stays_pending() {
    let cla = one();
    let pr = snapshot(
        &renovate(),
        vec![commit(
            "c1",
            person(&renovate()),
            person(&renovate()),
            false,
        )],
        "",
    );
    let outcome = run(&pr, &cla, &[]);
    let renovate = signer(&outcome, "renovate[bot]");
    assert_eq!(renovate.roles, vec![ClaRole::PrAuthor, ClaRole::Author]);
    assert_eq!(renovate.state, ClaSignerState::Pending);
    assert!(!outcome.cla_status.complete);
}

// ---- Acceptance criterion 2: the PR author ------------------------------------------------

#[test]
fn the_pr_author_signs_when_others_wrote_every_commit() {
    let cla = one();
    let pr = snapshot(&alice(), vec![own("c1", &bob()), own("c2", &bob())], "");
    let outcome = run(&pr, &cla, &[row(&bob(), "1.0")]);
    assert_eq!(identities(&outcome), vec!["alice", "bob"]);
    let alice = signer(&outcome, "alice");
    assert_eq!(alice.roles, vec![ClaRole::PrAuthor]);
    assert_eq!(alice.state, ClaSignerState::Pending);
    assert_eq!(alice.line.as_deref(), Some(V1));
    assert_eq!(alice.user_id, Some(id(1)));
    assert_eq!(signer(&outcome, "bob").state, ClaSignerState::Signed);
    assert!(!outcome.cla_status.complete);
}

#[test]
fn a_bot_or_exempt_pr_author_is_exempt() {
    let cla = one();
    for author in [
        renovate(),
        Account {
            login: login("helper[bot]"),
            id: id(53),
            user_type: Some("User".to_owned()),
        },
        user("Exempt-Person", 60),
    ] {
        let pr = snapshot(&author, vec![own("c1", &bob())], "");
        let outcome = run(&pr, &cla, &[row(&bob(), "1.0")]);
        let signer = signer(&outcome, &author.login.0);
        assert_eq!(signer.state, ClaSignerState::Exempt, "{}", author.login.0);
        assert_eq!(signer.roles, vec![ClaRole::PrAuthor]);
        assert!(signer.reason.is_some());
        assert_eq!(signer.line, None);
        assert!(outcome.cla_status.complete);
    }
}

// ---- Acceptance criterion 3: co-author trailers -------------------------------------------

#[test]
fn trailers_are_read_from_the_last_paragraph() {
    let trailer = |name: &str, email: &str| Trailer {
        name: name.to_owned(),
        email: email.to_owned(),
    };
    let cases: Vec<(&str, &str, Vec<Trailer>)> = vec![
        ("one paragraph", "Co-authored-by: A <a@x>", vec![]),
        (
            "the trailer block",
            "Fix\n\nBody\n\nCo-authored-by: A <a@x>\nco-authored-BY: B C <b@x>",
            vec![trailer("A", "a@x"), trailer("B C", "b@x")],
        ),
        (
            "CRLF and other lines in the block",
            "Fix\r\n\r\nSigned-off-by: Z <z@x>\r\nnot a trailer\r\nCo-Authored-By:  D <d@x> \r\n",
            vec![trailer("D", "d@x")],
        ),
        (
            "a trailer outside the last paragraph",
            "Fix\n\nCo-authored-by: A <a@x>\n\nSigned-off-by: Z <z@x>",
            vec![],
        ),
        (
            "a bare address",
            "Fix\n\nCo-authored-by: e@x",
            vec![trailer("", "e@x")],
        ),
    ];
    for (case, message, expected) in cases {
        assert_eq!(co_authors(message), expected, "{case}");
    }
}

#[test]
fn trailers_resolve_in_the_design_order() {
    let cla = one();
    let emails = author_emails(&[own("c1", &bob())]);
    let trailer = |email: &str| Trailer {
        name: "N".to_owned(),
        email: email.to_owned(),
    };
    let cases: Vec<(&str, Resolution)> = vec![
        ("NoReply@Anthropic.com", Resolution::Exempt),
        (
            "123+carol@users.noreply.github.com",
            Resolution::Account(Who {
                login: login("carol"),
                id: Some(id(123)),
            }),
        ),
        (
            "carol@Users.NoReply.GitHub.com",
            Resolution::Account(Who {
                login: login("carol"),
                id: None,
            }),
        ),
        ("BOB@example.com", Resolution::Account(Who::of(&bob()))),
        ("dan@example.com", Resolution::Unresolved),
        ("x+carol@users.noreply.github.com", Resolution::Unresolved),
        ("@users.noreply.github.com", Resolution::Unresolved),
    ];
    for (email, expected) in cases {
        assert_eq!(resolve(&trailer(email), &cla, &emails), expected, "{email}");
    }
}

#[test]
fn trailers_name_their_signers() {
    let cla = one();
    let message = "Change\n\n\
        Co-authored-by: Claude <NoReply@Anthropic.com>\n\
        Co-authored-by: Carol <123+carol@users.noreply.github.com>\n\
        Co-authored-by: Bob B <BOB@example.com>\n\
        Co-authored-by: Dep <5+dependabot[bot]@users.noreply.github.com>\n\
        Co-authored-by: Dan <dan@example.com>";
    let pr = snapshot(
        &alice(),
        vec![
            own("c1", &bob()),
            with_message(own("c2", &alice()), message),
        ],
        "",
    );
    let rows = [row(&alice(), "1.0"), row(&bob(), "1.0")];
    let outcome = run(&pr, &cla, &rows);
    assert_eq!(
        identities(&outcome),
        vec![
            "alice",
            "bob",
            "Claude <NoReply@Anthropic.com>",
            "carol",
            "dependabot[bot]",
            "Dan <dan@example.com>",
        ]
    );
    let bob = signer(&outcome, "bob");
    assert_eq!(bob.roles, vec![ClaRole::Author, ClaRole::CoAuthor]);
    assert_eq!(bob.state, ClaSignerState::Signed);
    let claude = signer(&outcome, "Claude <NoReply@Anthropic.com>");
    assert_eq!(claude.state, ClaSignerState::Exempt);
    assert_eq!(claude.roles, vec![ClaRole::CoAuthor]);
    let carol = signer(&outcome, "carol");
    assert_eq!(carol.user_id, Some(id(123)));
    assert_eq!(carol.login, Some(login("carol")));
    assert_eq!(carol.roles, vec![ClaRole::CoAuthor]);
    assert_eq!(carol.state, ClaSignerState::Pending);
    assert_eq!(
        signer(&outcome, "dependabot[bot]").state,
        ClaSignerState::Pending
    );
    let dan = signer(&outcome, "Dan <dan@example.com>");
    assert_eq!(dan.state, ClaSignerState::Unresolved);
    assert_eq!(dan.login, None);
    assert!(dan.reason.is_some());
    assert!(!outcome.cla_status.complete);
}

#[test]
fn a_login_only_trailer_matches_a_row_by_login() {
    let cla = one();
    let message = "Change\n\nCo-authored-by: Carol <Carol@users.noreply.github.com>";
    let pr = snapshot(
        &alice(),
        vec![with_message(own("c1", &alice()), message)],
        "",
    );
    let carol_row = row(&user("carol", 999), "1.0");
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0"), carol_row]);
    let carol = signer(&outcome, "Carol");
    assert_eq!(carol.user_id, None);
    assert_eq!(carol.state, ClaSignerState::Signed);
    assert!(outcome.cla_status.complete);
}

#[test]
fn a_login_only_trailer_merges_with_the_account() {
    let cla = one();
    let message = "Change\n\nCo-authored-by: Bob <BOB@users.noreply.github.com>";
    let pr = snapshot(
        &alice(),
        vec![
            with_message(own("c1", &alice()), message),
            own("c2", &bob()),
        ],
        "",
    );
    let outcome = run(&pr, &cla, &[]);
    assert_eq!(identities(&outcome), vec!["alice", "BOB"]);
    let bob = signer(&outcome, "BOB");
    assert_eq!(bob.user_id, Some(id(2)));
    assert_eq!(bob.roles, vec![ClaRole::CoAuthor, ClaRole::Author]);
}

#[test]
fn an_exempt_trailer_never_absorbs_an_unresolved_author() {
    let cla = one();
    let message = "Change\n\nCo-authored-by: Claude <noreply@anthropic.com>";
    let pr = snapshot(
        &alice(),
        vec![with_message(
            commit(
                "c1",
                nobody("Claude", "noreply@anthropic.com"),
                person(&alice()),
                true,
            ),
            message,
        )],
        "",
    );
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    let states: Vec<(&str, ClaSignerState)> = outcome
        .cla_status
        .signers
        .iter()
        .map(|signer| (signer.identity.as_str(), signer.state))
        .collect();
    assert_eq!(
        states,
        vec![
            ("alice", ClaSignerState::Signed),
            ("Claude <noreply@anthropic.com>", ClaSignerState::Unresolved),
            ("Claude <noreply@anthropic.com>", ClaSignerState::Exempt),
        ]
    );
    assert!(!outcome.cla_status.complete);
}

#[test]
fn unresolved_identities_merge_by_email() {
    let cla = one();
    let message = "Change\n\nCo-authored-by: Eve E <EVE@example.com>";
    let pr = snapshot(
        &alice(),
        vec![
            commit(
                "c1",
                nobody("Eve", "eve@example.com"),
                person(&alice()),
                true,
            ),
            with_message(own("c2", &alice()), message),
        ],
        "",
    );
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    assert_eq!(identities(&outcome), vec!["alice", "Eve <eve@example.com>"]);
    let eve = signer(&outcome, "Eve <eve@example.com>");
    assert_eq!(eve.roles, vec![ClaRole::Author, ClaRole::CoAuthor]);
    assert_eq!(eve.state, ClaSignerState::Unresolved);
}

#[test]
fn a_required_contribution_outranks_an_exempt_one() {
    let cla = one();
    // A bot's exempt commit, and a trailer naming the same bot.
    let message = "Change\n\nCo-authored-by: R <50+renovate[bot]@users.noreply.github.com>";
    let pr = snapshot(
        &alice(),
        vec![
            commit("c1", person(&renovate()), person(&renovate()), true),
            with_message(own("c2", &alice()), message),
        ],
        "",
    );
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    let renovate = signer(&outcome, "renovate[bot]");
    assert_eq!(renovate.roles, vec![ClaRole::Author, ClaRole::CoAuthor]);
    assert_eq!(renovate.state, ClaSignerState::Pending);
    assert_eq!(renovate.reason, None);
}

// ---- Acceptance criteria 4 and 5: the sign-off line ---------------------------------------

#[test]
fn sign_off_lines_that_count() {
    let cla = two();
    let cases: Vec<(&str, String)> = vec![
        ("the line alone", V1.to_owned()),
        ("surrounding whitespace", format!("   {V1}  ")),
        ("CRLF", format!("Hello\r\n\r\n{V1}\r\n")),
        ("after another line", format!("Thanks.\n{V1}")),
        ("a hard break", format!("{V1}  \nmore text")),
        ("a backslash hard break", format!("Thanks.\\\n{V1}")),
        (
            "after a fence holding an unterminated comment",
            format!("```\n<!-- example\n```\n\n{V1}"),
        ),
        ("only in a fence", format!("Sign:\n\n```\n{V1}\n```")),
        (
            "in a fence with an info word",
            format!("```text\n{V1}\n```"),
        ),
        ("in an unclosed fence at the end", format!("```\n{V1}\n")),
        ("after a closing pre", format!("<pre>\nx\n</pre>\n\n{V1}")),
        ("after a closing ?>", format!("<?x\ny\n?>\n\n{V1}")),
        (
            "its own paragraph after details",
            format!("<details>\n\n{V1}\n\n</details>"),
        ),
        ("under an autolink", format!("<https://example.com>\n{V1}")),
        (
            "after an unclosed quote GitHub prints as text",
            format!("Text <span title=\"\n{V1}"),
        ),
        ("after a closed comment", format!("<!-- note -->\n\n{V1}")),
        (
            "after a closed inline comment",
            format!("a <!-- b --> c\n{V1}"),
        ),
        ("a tight list item", format!("- {V1}")),
        ("a loose list item", format!("- a\n\n- {V1}")),
        ("a nested list item", format!("- a\n  - {V1}")),
        (
            "an attribute value holding >",
            format!("<a href=\"x>y\">z</a>\n{V1}"),
        ),
        ("a footnote", format!("x[^1]\n\n[^1]: {V1}")),
        ("before an unclosed comment", format!("{V1}\n\n<!-- later")),
        ("escaped punctuation", V1.replace("1.0", "1\\.0")),
        ("after an abrupt empty comment", format!("<!-->\n\n{V1}")),
        (
            "after a filtered script",
            format!("<script>x</script>\n\n{V1}"),
        ),
        ("after a lone $$", format!("$$\n{V1}")),
        ("$$ lines after text", format!("Thanks\n$$\n{V1}\n$$")),
        ("$$ lines before text", format!("$$\n{V1}\n$$\nmore")),
        ("$$ lines after a code span", format!("`c` $$\n{V1}\n$$")),
        ("$$ lines before a code span", format!("$$\n{V1}\n$$ `c`")),
        ("$$ lines after inline HTML", format!("<b></b>$$\n{V1}\n$$")),
        (
            "a capitalised geojson fence",
            format!("~~~ GeoJSON\n{V1}\n~~~"),
        ),
        (
            "after plaintext",
            format!("<plaintext>x</plaintext>\n\n{V1}"),
        ),
        // A comment or link title that never closes is no comment or title: CommonMark prints
        // it as text, and the line after it shows.
        (
            "after an inline tag and a comment that never closes",
            format!("a <span\nb=\"c\"><!--\n\n{V1}\n\n-->"),
        ),
        (
            "after a link title that never closes",
            format!("[x]: https://e \"\n{V1}"),
        ),
    ];
    let missed: Vec<(&str, String, Vec<String>)> = cases
        .into_iter()
        .map(|(case, text)| {
            let versions = found(&text, &cla);
            (case, text, versions)
        })
        .filter(|(_, _, versions)| *versions != ["1.0"])
        .collect();
    assert!(missed.is_empty(), "{missed:#?}");
    assert_eq!(
        found(&format!("{V1}\n\n{V2}"), &cla),
        vec!["1.0", "2.0"],
        "both lines"
    );
}

#[test]
fn sign_off_lines_that_do_not_count() {
    let cla = one();
    let cases: Vec<(&str, String)> = vec![
        ("inside a comment", format!("<!-- {V1} -->")),
        ("inside a multi-line comment", format!("<!--\n{V1}\n-->")),
        ("inside an inline comment", format!("a <!--\n{V1}\n-->")),
        ("quoted", format!("> {V1}")),
        ("quoted lazily", format!("> a\n{V1}")),
        ("quoted in a list", format!("- > {V1}")),
        (
            "inside a closed tag",
            format!("Text <span title=\"\n{V1}\n\">x</span>"),
        ),
        (
            "a fence after an unterminated comment",
            format!("<!-- start\n\n```\n{V1}\n```"),
        ),
        (
            "a list fence then a comment",
            format!("- a\n\n    ```\n<!--\n{V1}\n-->"),
        ),
        (
            "a multi-line attribute",
            format!("<div title=\"\n{V1}\n\">"),
        ),
        (
            "an indented multi-line attribute",
            format!(" <div title=\"\n{V1}\n\">"),
        ),
        (
            "an attribute across a blank line",
            format!("<div title=\"\n\n{V1}\n\n\">"),
        ),
        ("a comment in a block", format!("<div><!--\n\n{V1}\n\n-->")),
        (
            "an inline tag ending in a comment",
            format!("a <span\nb=\"c\"><!--\n{V1}\n-->"),
        ),
        (
            "a quoted > before the line",
            format!("Text <span title=\"\nx > y\n{V1}\n\">z</span>"),
        ),
        ("inside pre", format!("<pre>\n\n{V1}\n\n</pre>")),
        ("inside script", format!("<script>\n\n{V1}\n\n</script>")),
        (
            "inside a processing instruction",
            format!("<?x\n\n{V1}\n\n?>"),
        ),
        ("inside a declaration", format!("<!X\n\n{V1}\n\n>")),
        ("inside CDATA", format!("<![CDATA[\n\n{V1}\n\n]]>")),
        (
            "a multi-line link title",
            format!("[x]: https://e \"\n{V1}\n\""),
        ),
        ("a mermaid fence", format!("```mermaid\n{V1}\n```")),
        ("a geojson fence", format!("~~~ geojson\n{V1}\n~~~")),
        (
            "directly under details",
            format!("<details>\n{V1}\n</details>"),
        ),
        ("an indented code block", format!("    {V1}")),
        ("a heading", format!("# {V1}")),
        ("a setext heading", format!("{V1}\n===")),
        ("a table cell", format!("| a |\n| - |\n| {V1} |")),
        ("emphasised", format!("*{V1}*")),
        ("in code", format!("`{V1}`")),
        ("struck", format!("~~{V1}~~")),
        ("a link", format!("[{V1}](https://e)")),
        ("image alt text", format!("![a\n{V1}\nb](x.png)")),
        ("inside a multi-line emphasis", format!("*a\n{V1}\nb*")),
        ("a task item", format!("- [ ] {V1}")),
        ("with inline HTML", format!("<b></b>{V1}")),
        ("a prefix", format!("{V1} and more")),
        ("after unclosed raw text", format!("<style>\n\n{V1}")),
        (
            "a script end inside its comment",
            format!("<script><!--\n\n</script>\n\n{V1}\n\n--></script>"),
        ),
        // Raw HTML that ends outside the data state hides every later line, wherever the
        // browser's state goes after it.
        (
            "a quote in an unquoted value, then an open value",
            format!("<div a=x\">\n\n<div b=\">\n\n{V1}"),
        ),
        (
            "a quote in an attribute name, then an open value",
            format!("<div x\"y>\n\n<div b=\">\n\n{V1}"),
        ),
        (
            "an open value inside a filtered script",
            format!("<script>\n<div b=\">\n</script>\n\n{V1}"),
        ),
        (
            "an open value after an abrupt comment",
            format!("<!-->\n\n<div b=\">\n\n<div x>-->\n\n{V1}"),
        ),
        (
            "an open value around generated markup",
            format!("<div title=\"\n\n[l](http://a)\n\n<div c=\">\n\n{V1}"),
        ),
        (
            "an open value after an unquoted one in one piece",
            format!("<div a=x\" b=\">\n\n{V1}"),
        ),
        (
            "an open value after an abrupt comment in one piece",
            format!("<!--> <div b=\"> -->\n\n{V1}"),
        ),
        ("a math fence", format!("```math\n{V1}\n```")),
        ("display math", format!("$$\n{V1}\n$$")),
        ("display math on one line", format!("$${V1}$$")),
        (
            "an open value inside a closed noscript",
            format!("<noscript>\n<div b=\">\n</noscript>\n\n{V1}"),
        ),
    ];
    let counted: Vec<(&str, String)> = cases
        .into_iter()
        .filter(|(_, text)| !found(text, &cla).is_empty())
        .collect();
    assert!(counted.is_empty(), "{counted:#?}");
}

#[test]
fn the_tokenizer_leaves_its_data_state_only_where_html_hides_text() {
    let in_data = |pieces: &[&str]| {
        let mut tokenizer = HtmlTokenizer::new();
        for piece in pieces {
            tokenizer.feed(piece);
        }
        tokenizer.in_data()
    };
    let data: &[&[&str]] = &[
        &[""],
        &["<a href=\"x>y\">"],
        &["<a href='x>y'>"],
        &["a < b"],
        &["<1>"],
        &["<!-- x -->"],
        &["<!---->"],
        &["<!-- x -", "->"],
        &["<!x>"],
        &["<![CDATA[ x ]]>"],
        &["<?x ?>"],
        &["</>"],
        &["</ x>"],
        &["<script>x</script>"],
        &["<SCRIPT>x</Script >"],
        &["<script><!-- x --></script>"],
        &["<style>a</style>"],
        &["<textarea>", "</textarea>"],
        &["<div", " title=\"a\"", ">"],
        &["<!-->"],
        &["<!--->"],
        &["<!-- x --!>"],
        &["<script>"],
        &["<script>x</scrip>"],
        &["<style>x"],
        &["<div a=x\">"],
        &["<div x\"y>"],
        &["<div =\"a\">"],
        &["<br/>"],
        &["<noscript>"],
        &["<noscript>x</noscrip>"],
        &["<noscript>x</noscript>"],
        &["<plaintext>"],
        &["<plaintext>x</plaintext>"],
        &["<noscript>", "x"],
    ];
    for pieces in data {
        assert!(in_data(pieces), "{pieces:?}");
    }
    let hidden: &[&[&str]] = &[
        &["<b title='"],
        &["<b title=\""],
        &["<b"],
        &["<"],
        &["<!--"],
        &["<!-- x"],
        &["<!-- x --!"],
        &["<!--> <div b=\">"],
        &["<div a=x\" b=\">"],
        &["<div =\"a b=\"c>"],
        &["<!x"],
        &["<?x"],
        &["</b"],
        &["<script><!--</script>"],
    ];
    for pieces in hidden {
        assert!(!in_data(pieces), "{pieces:?}");
    }
}

#[test]
fn a_comment_by_its_author_signs() {
    let cla = one();
    let pr = {
        let mut pr = snapshot(&alice(), vec![own("c1", &bob())], "");
        pr.comments = vec![
            comment(
                11,
                &carol(),
                &format!("Signing for bob:\n\n{V1}"),
                never_edited("2026-12-11T01:00:00Z"),
            ),
            comment(
                12,
                &bob(),
                &format!("Thanks.\n{V1}"),
                never_edited("2026-12-11T02:00:00Z"),
            ),
        ];
        pr
    };
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    let bob = signer(&outcome, "bob");
    assert_eq!(bob.state, ClaSignerState::Signed);
    let signature = bob.signature.as_ref().expect("bob's signature");
    assert_eq!(signature.source, ClaSignatureSource::Comment);
    assert_eq!(signature.edited_at, "2026-12-11T02:00:00Z");
    assert_eq!(outcome.signatures.signatures.len(), 1);
    let record = &outcome.signatures.signatures[0];
    assert_eq!(record.user_id, id(2));
    assert_eq!(record.login, login("bob"));
    assert_eq!(record.version, "1.0");
    assert_eq!(record.source, ClaSignatureSource::Comment);
    assert_eq!(record.comment_id, Some(id(12)));
    assert_eq!(record.url, "https://github.com/o/r/pull/7#issuecomment-12");
    assert_eq!(record.sha256, "sha-12");
    assert_eq!(record.editor_login, login("bob"));
    assert_eq!(record.edited_at, "2026-12-11T02:00:00Z");
    assert!(outcome.cla_status.complete);
}

#[test]
fn the_line_alone_in_a_comment_signs() {
    let cla = one();
    let mut pr = snapshot(&alice(), vec![own("c1", &bob())], "");
    pr.comments = vec![comment(
        12,
        &bob(),
        V1,
        never_edited("2026-12-11T02:00:00Z"),
    )];
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    let record = &outcome.signatures.signatures[0];
    assert_eq!(record.source, ClaSignatureSource::Comment);
    assert_eq!(record.comment_id, Some(id(12)));
    assert_eq!(record.edited_at, "2026-12-11T02:00:00Z");
    assert_eq!(signer(&outcome, "bob").state, ClaSignerState::Signed);
}

#[test]
fn a_comment_by_someone_else_never_signs() {
    let cla = one();
    let mut pr = snapshot(&alice(), vec![own("c1", &bob())], "");
    pr.comments = vec![comment(
        11,
        &carol(),
        V1,
        never_edited("2026-12-11T01:00:00Z"),
    )];
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    assert_eq!(signer(&outcome, "bob").state, ClaSignerState::Pending);
    assert!(outcome.signatures.signatures.is_empty());
}

#[test]
fn an_edited_comment_dates_from_its_last_edit() {
    let cla = one();
    let mut pr = snapshot(&alice(), vec![own("c1", &bob())], "");
    let history = edited(
        "2026-12-11T01:00:00Z",
        vec![
            revision("bob", "2026-12-11T01:00:00Z", "draft"),
            revision("bob", "2026-12-11T03:00:00Z", V1),
        ],
    );
    pr.comments = vec![comment(11, &bob(), V1, history)];
    let outcome = run(&pr, &cla, &[row(&alice(), "1.0")]);
    let record = &outcome.signatures.signatures[0];
    assert_eq!(record.edited_at, "2026-12-11T03:00:00Z");
    assert_eq!(record.editor_login, login("bob"));
}

#[test]
fn a_body_signs_for_the_pr_author_only() {
    let cla = one();
    let mut pr = snapshot(&alice(), vec![own("c1", &bob())], &format!("Fix.\n\n{V1}"));
    pr.body_history = never_edited("2026-12-11T00:00:00Z");
    let outcome = run(&pr, &cla, &[]);
    let alice = signer(&outcome, "alice");
    assert_eq!(alice.state, ClaSignerState::Signed);
    assert_eq!(signer(&outcome, "bob").state, ClaSignerState::Pending);
    let record = &outcome.signatures.signatures[0];
    assert_eq!(record.source, ClaSignatureSource::PrBody);
    assert_eq!(record.comment_id, None);
    assert_eq!(record.url, "https://github.com/o/r/pull/7");
    assert_eq!(record.sha256, "body-sha");
    assert_eq!(record.user_id, id(1));
    assert_eq!(record.edited_at, "2026-12-11T00:00:00Z");
}

/// Whether the body `current` with `history` counts as alice's 1.0 signature.
fn body_counts(current: &str, history: &EditHistory) -> Option<Login> {
    added_by_owner(current, history, &login("alice"), &one(), "1.0")
}

#[test]
fn provenance_follows_the_earliest_revision_holding_the_line() {
    let template = format!("Describe.\n\n<!--\n{V1}\n-->");
    let uncommented = format!("Describe.\n\n{V1}");
    let created = "2026-12-11T00:00:00Z";
    let later = "2026-12-11T05:00:00Z";
    let cases: Vec<(&str, String, EditHistory, Option<&str>)> = vec![
        (
            "never edited",
            V1.to_owned(),
            never_edited(created),
            Some("alice"),
        ),
        (
            "held from the created revision",
            V1.to_owned(),
            edited(
                created,
                vec![
                    revision("alice", created, V1),
                    revision("maintainer", later, &format!("{V1}\n\nmore")),
                ],
            ),
            Some("alice"),
        ),
        (
            "a maintainer's revision adds the line",
            V1.to_owned(),
            edited(
                created,
                vec![
                    revision("alice", created, "Fix."),
                    revision("maintainer", later, V1),
                ],
            ),
            None,
        ),
        (
            "the owner's revision adds the line",
            V1.to_owned(),
            edited(
                created,
                vec![
                    revision("alice", created, "Fix."),
                    revision("Alice", later, V1),
                ],
            ),
            Some("Alice"),
        ),
        (
            "a maintainer uncomments the template's line",
            uncommented.clone(),
            edited(
                created,
                vec![
                    revision("alice", created, &template),
                    revision("maintainer", later, &uncommented),
                ],
            ),
            None,
        ),
        (
            "the owner uncomments the template's line",
            uncommented.clone(),
            edited(
                created,
                vec![
                    revision("alice", created, &template),
                    revision("alice", later, &uncommented),
                ],
            ),
            Some("alice"),
        ),
        (
            "the current text lacks the line",
            "Fix.".to_owned(),
            edited(created, vec![revision("alice", created, V1)]),
            None,
        ),
        (
            "the current text hides the line",
            template.clone(),
            never_edited(created),
            None,
        ),
    ];
    for (case, current, history, expected) in cases {
        assert_eq!(
            body_counts(&current, &history),
            expected.map(login),
            "{case}"
        );
    }
}

#[test]
fn a_partial_history_falls_back_to_the_last_editor() {
    let created = "2026-12-11T00:00:00Z";
    let later = "2026-12-11T05:00:00Z";
    let full = |last: &str| {
        edited(
            created,
            vec![
                revision("alice", created, "Fix."),
                revision(last, later, V1),
            ],
        )
    };
    let no_text = |last: &str| {
        let mut history = full(last);
        history.edits[1].text = None;
        history
    };
    let deleted = |last: &str| {
        let mut history = full(last);
        history.edits[1].deleted = true;
        history
    };
    let incomplete = |last: &str| {
        let mut history = full(last);
        history.complete = false;
        history
    };
    let no_created = |last: &str| {
        let mut history = full(last);
        history.includes_created_edit = false;
        history.edits.remove(0);
        history
    };
    for (case, make) in [
        (
            "a revision without text",
            &no_text as &dyn Fn(&str) -> EditHistory,
        ),
        ("a deleted revision", &deleted),
        ("an incomplete history", &incomplete),
        ("no created revision", &no_created),
    ] {
        assert_eq!(body_counts(V1, &make("maintainer")), None, "{case}");
        assert_eq!(
            body_counts(V1, &make("ALICE")),
            Some(login("alice")),
            "{case}"
        );
    }
    // An unknown last editor of an edited text never counts.
    let mut unknown = incomplete("maintainer");
    unknown.last_edited_by = None;
    assert_eq!(body_counts(V1, &unknown), None);
    let mut unknown = incomplete("alice");
    unknown.last_edited_by = None;
    assert_eq!(body_counts(V1, &unknown), None);
    // Nor does a line a revision present shows another editor added.
    let mut added = incomplete("maintainer");
    added
        .edits
        .push(revision("alice", "2026-12-11T06:00:00Z", V1));
    added.last_edited_by = Some(login("alice"));
    assert_eq!(body_counts(V1, &added), None);
}

#[test]
fn a_maintainer_edited_body_does_not_sign() {
    let cla = one();
    let created = "2026-12-11T00:00:00Z";
    let mut pr = snapshot(&alice(), vec![own("c1", &alice())], V1);
    pr.body_history = edited(
        created,
        vec![
            revision("alice", created, "Fix."),
            revision("maintainer", "2026-12-11T05:00:00Z", V1),
        ],
    );
    let outcome = run(&pr, &cla, &[]);
    assert_eq!(signer(&outcome, "alice").state, ClaSignerState::Pending);
    assert!(outcome.signatures.signatures.is_empty());
}

#[test]
fn the_earliest_source_signs_with_its_newest_covering_version() {
    let cla = two();
    let mut pr = snapshot(&bob(), vec![own("c1", &bob())], &format!("{V1}\n\n{V2}"));
    pr.body_history = never_edited("2026-12-11T03:00:00Z");
    pr.comments = vec![
        comment(12, &bob(), V2, never_edited("2026-12-11T02:00:00Z")),
        comment(11, &bob(), V1, never_edited("2026-12-11T01:00:00Z")),
    ];
    let outcome = run(&pr, &cla, &[]);
    let record = &outcome.signatures.signatures[0];
    assert_eq!(record.comment_id, Some(id(11)));
    assert_eq!(record.version, "1.0");

    // Held to 2.0, the 1.0 comment no longer covers; the 2.0 comment is next.
    let outcome = check(&pr, &cla, &[], &seen_at(&pr, LATE), NOW);
    let record = &outcome.signatures.signatures[0];
    assert_eq!(record.comment_id, Some(id(12)));
    assert_eq!(record.version, "2.0");
}

// ---- Acceptance criterion 6: versions -----------------------------------------------------

#[test]
fn the_required_version_follows_the_first_seen_times() {
    let cla = two();
    assert_eq!(required(&cla, "2026-11-01T00:00:00Z").version(), "1.0");
    assert_eq!(required(&cla, P1).version(), "1.0");
    assert_eq!(required(&cla, EARLY).version(), "1.0");
    assert_eq!(required(&cla, P2).version(), "2.0");
    assert_eq!(required(&cla, LATE).version(), "2.0");
    assert!(covers(&cla, "1.0", "1.0"));
    assert!(covers(&cla, "2.0", "1.0"));
    assert!(!covers(&cla, "1.0", "2.0"));
    assert!(!covers(&cla, "9.9", "1.0"));
}

#[test]
fn an_older_signature_covers_commits_before_the_newer_version() {
    let cla = two();
    let pr = snapshot(&bob(), vec![own("c1", &bob()), own("c2", &bob())], "");
    let outcome = check(&pr, &cla, &[row(&bob(), "1.0")], &seen_at(&pr, EARLY), NOW);
    let bob = signer(&outcome, "bob");
    assert_eq!(bob.state, ClaSignerState::Signed);
    assert_eq!(bob.required_version.as_deref(), Some("1.0"));
    assert_eq!(bob.line.as_deref(), Some(V1));
    assert_eq!(
        bob.signature
            .as_ref()
            .map(|signature| signature.version.as_str()),
        Some("1.0")
    );
    assert_eq!(outcome.cla_status.version, "2.0");
    assert!(outcome.cla_status.complete);
}

#[test]
fn a_commit_after_the_newer_version_needs_it() {
    let cla = two();
    let pr = snapshot(&bob(), vec![own("c1", &bob()), own("c2", &bob())], "");
    let seen = vec![
        ClaCommitSeen {
            sha: "c1".to_owned(),
            first_seen_at: EARLY.to_owned(),
        },
        ClaCommitSeen {
            sha: "c2".to_owned(),
            first_seen_at: LATE.to_owned(),
        },
    ];
    let outcome = check(&pr, &cla, &[row(&bob(), "1.0")], &seen, NOW);
    let pending = signer(&outcome, "bob");
    assert_eq!(pending.state, ClaSignerState::Pending);
    assert_eq!(pending.required_version, None);
    assert_eq!(pending.line.as_deref(), Some(V2));
    assert!(!outcome.cla_status.complete);

    let rows = [row(&bob(), "1.0"), row(&bob(), "2.0")];
    let outcome = check(&pr, &cla, &rows, &seen, NOW);
    let signed = signer(&outcome, "bob");
    assert_eq!(signed.state, ClaSignerState::Signed);
    assert_eq!(
        signed
            .signature
            .as_ref()
            .map(|signature| signature.version.as_str()),
        Some("2.0")
    );
}

#[test]
fn the_newest_covering_row_is_chosen() {
    let cla = two();
    let pr = snapshot(&bob(), vec![own("c1", &bob())], "");
    let rows = [row(&bob(), "2.0"), row(&bob(), "1.0"), row(&bob(), "9.9")];
    let outcome = check(&pr, &cla, &rows, &seen_at(&pr, EARLY), NOW);
    assert_eq!(
        signer(&outcome, "bob")
            .signature
            .as_ref()
            .map(|signature| signature.version.as_str()),
        Some("2.0")
    );
}

#[test]
fn an_unconfigured_version_never_covers() {
    let cla = two();
    let pr = snapshot(&bob(), vec![own("c1", &bob())], "");
    let outcome = check(&pr, &cla, &[row(&bob(), "9.9")], &seen_at(&pr, EARLY), NOW);
    assert_eq!(signer(&outcome, "bob").state, ClaSignerState::Pending);
}

#[test]
fn a_row_of_another_account_never_covers() {
    let cla = one();
    let pr = snapshot(&bob(), vec![own("c1", &bob())], "");
    // Same login, another account id.
    let outcome = run(&pr, &cla, &[row(&user("bob", 99), "1.0")]);
    assert_eq!(signer(&outcome, "bob").state, ClaSignerState::Pending);
}

#[test]
fn an_unseen_commit_is_first_seen_now() {
    let cla = two();
    let pr = snapshot(&bob(), vec![own("c1", &bob()), own("c2", &bob())], "");
    let seen = vec![ClaCommitSeen {
        sha: "c1".to_owned(),
        first_seen_at: EARLY.to_owned(),
    }];
    let outcome = check(&pr, &cla, &[row(&bob(), "1.0")], &seen, NOW);
    assert_eq!(
        outcome.commits.commits,
        vec![ClaCommitSeen {
            sha: "c2".to_owned(),
            first_seen_at: NOW.to_owned(),
        }]
    );
    assert_eq!(signer(&outcome, "bob").state, ClaSignerState::Pending);
    assert_eq!(signer(&outcome, "bob").line.as_deref(), Some(V2));
}

#[test]
fn a_pr_author_without_commits_takes_the_latest_commit() {
    let cla = two();
    let pr = snapshot(&alice(), vec![own("c1", &bob()), own("c2", &bob())], "");
    let seen = vec![
        ClaCommitSeen {
            sha: "c1".to_owned(),
            first_seen_at: EARLY.to_owned(),
        },
        ClaCommitSeen {
            sha: "c2".to_owned(),
            first_seen_at: LATE.to_owned(),
        },
    ];
    let outcome = check(&pr, &cla, &[row(&alice(), "1.0")], &seen, NOW);
    assert_eq!(signer(&outcome, "alice").line.as_deref(), Some(V2));
    assert_eq!(signer(&outcome, "alice").state, ClaSignerState::Pending);
}

// ---- Acceptance criterion 7: the commit cap -----------------------------------------------

/// A pull request by alice with `listed` commits by bob, everyone signed, and the given counts.
fn long(listed: usize, total: u64, truncated: bool, head: &str) -> ClaCheckOutput {
    let cla = one();
    let commits = (0..listed).map(|n| own(&format!("c{n}"), &bob())).collect();
    let mut pr = snapshot(&alice(), commits, "");
    pr.commits_total = total;
    pr.commits_truncated = truncated;
    pr.pull_request.head.sha = head.to_owned();
    run(&pr, &cla, &[row(&alice(), "1.0"), row(&bob(), "1.0")])
}

#[test]
fn more_than_250_commits_leave_the_status_incomplete() {
    let outcome = long(250, 300, true, "c300");
    assert_eq!(identities(&outcome), vec!["alice", "bob", CAP_IDENTITY]);
    let cap = signer(&outcome, CAP_IDENTITY);
    assert_eq!(cap.state, ClaSignerState::Unresolved);
    let reason = cap.reason.as_deref().expect("the cap's reason");
    assert!(reason.contains("250") && reason.contains("300"), "{reason}");
    assert!(!outcome.cla_status.complete);

    // The total alone over the cap gives the same entry.
    let outcome = long(250, 251, false, "c249");
    assert_eq!(identities(&outcome), vec!["alice", "bob", CAP_IDENTITY]);
}

#[test]
fn a_list_that_does_not_reach_the_head_is_incomplete() {
    for outcome in [long(3, 4, false, "c2"), long(3, 3, false, "c9")] {
        assert_eq!(identities(&outcome), vec!["alice", "bob", HEAD_IDENTITY]);
        let entry = signer(&outcome, HEAD_IDENTITY);
        assert_eq!(entry.state, ClaSignerState::Unresolved);
        assert!(entry.reason.is_some());
        assert!(!outcome.cla_status.complete);
    }
    let outcome = long(0, 0, false, "c0");
    assert_eq!(identities(&outcome), vec!["alice", HEAD_IDENTITY]);

    let outcome = long(3, 3, false, "c2");
    assert_eq!(identities(&outcome), vec!["alice", "bob"]);
    assert!(outcome.cla_status.complete);
    assert_eq!(outcome.cla_status.head, "c2");
}
