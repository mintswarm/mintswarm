//! `push`: to the fixture's `file://` remote, a new branch, a retried push that went through,
//! a stale expected head and an update; `push_branch` without a lease, a refusal by the remote
//! and a planted redirect; and the checkout reads behind `tool push`'s refusals.

use std::process::Command;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::vcs::{BranchName, Identity, PushOutcome, RemoteHead, Vcs};

use super::{Fixture, fixture_git, script, text};
use crate::exec::git::{BranchPush, GitError};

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

#[test]
fn push_branch_without_a_lease_refuses_a_non_fast_forward() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("branch-nff");
    let pushed = store
        .push_branch(
            &branch("main"),
            &fixture.side,
            None,
            &fixture.remote(),
            &credential(),
        )
        .unwrap();
    assert_eq!(
        pushed,
        BranchPush::Stale(RemoteHead::At(fixture.main.clone()))
    );
    assert_eq!(
        remote_at(&fixture, "main").as_deref(),
        Some(fixture.main.0.as_str())
    );
}

#[test]
fn push_branch_without_a_lease_fast_forwards_and_a_retry_counts_as_done() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("branch-ff");
    for _ in 0..2 {
        let pushed = store
            .push_branch(
                &branch("main"),
                &fixture.merged,
                None,
                &fixture.remote(),
                &credential(),
            )
            .unwrap();
        assert_eq!(pushed, BranchPush::Pushed(fixture.merged.clone()));
        assert_eq!(
            remote_at(&fixture, "main").as_deref(),
            Some(fixture.merged.0.as_str())
        );
    }
}

#[test]
fn push_branch_with_a_lease_replaces_only_the_expected_head() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("branch-lease");
    let push = |lease: &RevId| {
        store
            .push_branch(
                &branch("main"),
                &fixture.side,
                Some(lease),
                &fixture.remote(),
                &credential(),
            )
            .unwrap()
    };
    assert_eq!(
        push(&fixture.base),
        BranchPush::Stale(RemoteHead::At(fixture.main.clone()))
    );
    assert_eq!(
        push(&fixture.main),
        BranchPush::Pushed(fixture.side.clone())
    );
    assert_eq!(
        remote_at(&fixture, "main").as_deref(),
        Some(fixture.side.0.as_str())
    );
}

#[test]
fn push_branch_reports_a_remote_refusal() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("branch-refused");
    let hooks = fixture.source.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    script(&hooks.join("pre-receive"), "exit 1");
    let pushed = store
        .push_branch(
            &branch("mintswarm/refused"),
            &fixture.side,
            None,
            &fixture.remote(),
            &credential(),
        )
        .unwrap();
    assert!(matches!(pushed, BranchPush::Refused(_)), "{pushed:?}");
    assert_eq!(remote_at(&fixture, "mintswarm/refused"), None);
}

#[test]
fn a_planted_pushurl_redirect_fails_without_running_ssh() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("branch-redirect");
    let to = fixture.remote();
    let marker = fixture.dir.path().join("ssh-ran");
    let ssh = fixture.dir.path().join("ssh.sh");
    script(&ssh, &format!("touch '{}'", marker.display()));
    fixture_git(
        store.path(),
        &["config", "core.sshCommand", ssh.to_str().unwrap()],
    );
    for redirect in ["ssh://git@ssh.invalid/x.git", "git@ssh.invalid:x.git"] {
        fixture_git(
            store.path(),
            &["config", &format!("remote.{}.pushurl", to.url), redirect],
        );
        let pushed = store.push_branch(
            &branch("mintswarm/redirect"),
            &fixture.side,
            None,
            &to,
            &credential(),
        );
        assert!(pushed.is_err(), "{redirect}: {pushed:?}");
        assert!(!marker.exists(), "{redirect}: ssh ran");
        assert_eq!(remote_at(&fixture, "mintswarm/redirect"), None);
    }
}

#[test]
fn branch_commit_reads_only_branch_refs() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("branch-commit");
    fixture_git(
        store.path(),
        &["update-ref", "refs/heads/mintswarm/x", &fixture.side.0],
    );
    assert_eq!(
        store.branch_commit("refs/heads/mintswarm/x").unwrap(),
        Some(fixture.side.clone())
    );
    assert_eq!(store.branch_commit("refs/heads/absent").unwrap(), None);
    assert_eq!(
        store.branch_commit("refs/remotes/origin/main").unwrap(),
        None
    );
    for bad in ["refs/tags/v1", "HEAD", "refs/heads/a..b", "refs/heads/"] {
        assert!(
            matches!(store.branch_commit(bad), Err(GitError::RefName(_))),
            "{bad}"
        );
    }
}

#[test]
fn repository_config_names_skip_the_command_scope_and_read_includes() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("config-names");
    let pattern = "^(url\\.|credential\\.|http\\.|remote\\..*://)";
    assert_eq!(
        store.repository_config_names(pattern).unwrap(),
        Vec::<String>::new()
    );
    let included = fixture.dir.path().join("included.config");
    std::fs::write(&included, "[http]\n\tproxy = http://proxy.invalid\n").unwrap();
    fixture_git(
        store.path(),
        &["config", "include.path", included.to_str().unwrap()],
    );
    fixture_git(
        store.path(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    fixture_git(
        store.path(),
        &[
            "config",
            "--worktree",
            "url.https://elsewhere.invalid/.insteadOf",
            "https://github.com/",
        ],
    );
    let names = store.repository_config_names(pattern).unwrap();
    assert!(names.contains(&"http.proxy".to_owned()), "{names:?}");
    assert!(
        names.contains(&"url.https://elsewhere.invalid/.insteadof".to_owned()),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|name| name.starts_with("credential.")),
        "{names:?}"
    );
}

#[test]
fn range_identities_read_author_and_committer_raw() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("identities");
    let mailmap = fixture.dir.path().join("mailmap");
    std::fs::write(
        &mailmap,
        "Grace Hopper <grace@example.com> <ada@example.com>\n",
    )
    .unwrap();
    fixture_git(
        store.path(),
        &["config", "mailmap.file", mailmap.to_str().unwrap()],
    );
    // Without the adapter's options, git maps the identity.
    let mapped = fixture_git(
        store.path(),
        &["log", "--format=%aN", "-1", fixture.side.0.as_str()],
    );
    assert_eq!(text(&mapped), "Grace Hopper");
    let commits = store
        .range_identities(&fixture.base, &fixture.merged)
        .unwrap();
    let ids: Vec<&RevId> = commits.iter().map(|c| &c.id).collect();
    assert_eq!(ids.len(), 3, "{ids:?}");
    for wanted in [&fixture.main, &fixture.side, &fixture.merged] {
        assert!(ids.contains(&wanted), "{ids:?}");
    }
    let ada = Identity {
        name: "Ada Lovelace".to_owned(),
        email: "ada@example.com".to_owned(),
    };
    for commit in &commits {
        assert_eq!(commit.author, ada);
        assert_eq!(commit.committer, ada);
    }
    assert!(
        store
            .range_identities(&fixture.merged, &fixture.merged)
            .unwrap()
            .is_empty()
    );
}
