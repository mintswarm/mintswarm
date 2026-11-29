//! `push`: to the fixture's `file://` remote, a new branch, a retried push that went through,
//! a stale expected head and an update.

use std::process::Command;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::vcs::{BranchName, PushOutcome, RemoteHead, Vcs};

use super::Fixture;
use crate::exec::git::GitError;

fn credential() -> Credential {
    Credential {
        token: "unused-by-file-remotes".to_owned(),
        expires_at: "2099-01-01T00:00:00Z".to_owned(),
        permissions: vec!["contents:write".to_owned()],
    }
}

/// Where `branch` is in the fixture's source repository, if it exists.
fn remote_at(fixture: &Fixture, branch: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(&fixture.source)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap().trim().to_owned())
}

fn branch(name: &str) -> BranchName {
    BranchName(name.to_owned())
}

#[test]
fn a_new_branch_is_pushed_and_a_retry_counts_as_done() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("push-new");
    let to = fixture.remote();
    let pushed = store
        .push(
            &branch("mintswarm/new"),
            &fixture.side,
            RemoteHead::Absent,
            &to,
            &credential(),
        )
        .unwrap();
    assert_eq!(pushed, PushOutcome::Pushed(fixture.side.clone()));
    assert_eq!(
        remote_at(&fixture, "mintswarm/new").as_deref(),
        Some(fixture.side.0.as_str())
    );
    // The same push again: the lease fails, but the remote already holds the commit.
    let again = store
        .push(
            &branch("mintswarm/new"),
            &fixture.side,
            RemoteHead::Absent,
            &to,
            &credential(),
        )
        .unwrap();
    assert_eq!(again, PushOutcome::Pushed(fixture.side.clone()));
}

#[test]
fn a_stale_expected_head_is_rejected_with_the_actual_one() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("push-stale");
    let to = fixture.remote();
    let rejected = store
        .push(
            &branch("main"),
            &fixture.side,
            RemoteHead::Absent,
            &to,
            &credential(),
        )
        .unwrap();
    assert_eq!(
        rejected,
        PushOutcome::Rejected(RemoteHead::At(fixture.main.clone()))
    );
    assert_eq!(
        remote_at(&fixture, "main").as_deref(),
        Some(fixture.main.0.as_str())
    );
    let wrong = RemoteHead::At(fixture.merged.clone());
    let rejected = store
        .push(&branch("main"), &fixture.side, wrong, &to, &credential())
        .unwrap();
    assert_eq!(
        rejected,
        PushOutcome::Rejected(RemoteHead::At(fixture.main.clone()))
    );
}

#[test]
fn the_expected_head_allows_an_update() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("push-update");
    let to = fixture.remote();
    let expect = RemoteHead::At(fixture.main.clone());
    let pushed = store
        .push(&branch("main"), &fixture.merged, expect, &to, &credential())
        .unwrap();
    assert_eq!(pushed, PushOutcome::Pushed(fixture.merged.clone()));
    assert_eq!(
        remote_at(&fixture, "main").as_deref(),
        Some(fixture.merged.0.as_str())
    );
}

#[test]
fn bad_branches_and_ids_are_refused_before_git_runs() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("push-bad");
    let to = fixture.remote();
    let bad = store.push(
        &branch("-x"),
        &fixture.side,
        RemoteHead::Absent,
        &to,
        &credential(),
    );
    assert!(matches!(bad, Err(GitError::RefName(_))), "{bad:?}");
    let short = RevId("abc".to_owned());
    let bad = store.push(
        &branch("ok"),
        &short,
        RemoteHead::Absent,
        &to,
        &credential(),
    );
    assert!(bad.is_err());
}
