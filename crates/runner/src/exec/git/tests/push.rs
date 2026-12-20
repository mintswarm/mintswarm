//! `push`: to the fixture's `file://` remote, a new branch, a retried push that went through,
//! a stale expected head and an update; `push_branch` without a lease, a refusal by the remote
//! and a planted redirect; and the checkout reads behind `tool push`'s refusals.

use std::process::Command;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::vcs::{BranchName, Identity, PushOutcome, RemoteHead, Token, Vcs};

use super::{Fixture, fixture_git, script, text};
use crate::exec::git::{BranchPush, GitError};

fn credential() -> Credential {
    Credential {
        token: "unused-by-file-remotes".to_owned(),
        expires_at: "2099-01-01T00:00:00Z".to_owned(),
        permissions: vec!["contents:write".to_owned()],
    }
}

/// The token of [`credential`], for `Vcs::push`.
fn token() -> Token<'static> {
    Token::new("unused-by-file-remotes")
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
            token(),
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
            token(),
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
            token(),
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
        .push(&branch("main"), &fixture.side, wrong, &to, token())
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
        .push(&branch("main"), &fixture.merged, expect, &to, token())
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
        token(),
    );
    assert!(matches!(bad, Err(GitError::RefName(_))), "{bad:?}");
    let short = RevId("abc".to_owned());
    let bad = store.push(&branch("ok"), &short, RemoteHead::Absent, &to, token());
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

/// Whether `refs/heads/<branch>` exists in `store`.
fn has_branch(store: &crate::exec::git::GitStore, branch: &str) -> bool {
    store
        .branch_commit(&format!("refs/heads/{branch}"))
        .unwrap()
        .is_some()
}

/// The lowercase sha256 of `bytes`.
fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn the_changes_bundle_sha256_is_the_hash_of_a_raw_single_threaded_bundle() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("bundle-hash");
    let name = "mintswarm-memory-change/0123456789ab";
    let refname = format!("refs/heads/{name}");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("own.bundle");

    for commit in [&fixture.side, &fixture.merged] {
        let hash = store
            .changes_bundle_sha256(&fixture.base, commit, &branch(name))
            .unwrap();
        assert_eq!(hash.len(), 64, "{hash}");
        assert!(
            hash.bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "{hash}"
        );
        assert!(!has_branch(&store, name), "the ref is deleted");

        // The test's own bundle of the same range under the same ref, with raw arguments.
        let raw = |args: &[&str]| {
            let output = store.raw_git(args);
            assert!(output.status.success(), "{args:?}: {output:?}");
            output.stdout
        };
        raw(&["update-ref", &refname, &commit.0]);
        let exclude = format!("^{}", fixture.base.0);
        raw(&[
            "-c",
            "pack.threads=1",
            "bundle",
            "create",
            "--quiet",
            file.to_str().unwrap(),
            &refname,
            &exclude,
        ]);
        raw(&["update-ref", "-d", &refname]);
        assert_eq!(hash, sha256(&std::fs::read(&file).unwrap()));

        // The bundle verifies, names the commit under the ref and needs the base.
        raw(&["bundle", "verify", "--quiet", file.to_str().unwrap()]);
        let heads = text(&raw(&["bundle", "list-heads", file.to_str().unwrap()]));
        assert_eq!(heads, format!("{} {refname}", commit.0));
        let bundle = std::fs::read(&file).unwrap();
        let header = String::from_utf8_lossy(&bundle[..bundle.len().min(400)]).into_owned();
        assert!(
            header.contains(&format!("-{}", fixture.base.0)),
            "the base is a prerequisite: {header}"
        );

        // A second call gives the same hash.
        let again = store
            .changes_bundle_sha256(&fixture.base, commit, &branch(name))
            .unwrap();
        assert_eq!(again, hash);
    }
}

#[test]
fn a_failed_changes_bundle_leaves_no_ref_and_bad_input_is_refused() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("bundle-failed");
    let name = "mintswarm-memory-change/failed";
    // A leftover ref is overwritten.
    let leftover = store.raw_git(["update-ref", &format!("refs/heads/{name}"), &fixture.main.0]);
    assert!(leftover.status.success());
    // An empty range is a bundle git refuses to write.
    let empty = store.changes_bundle_sha256(&fixture.side, &fixture.side, &branch(name));
    assert!(matches!(empty, Err(GitError::Git { .. })), "{empty:?}");
    assert!(
        !has_branch(&store, name),
        "the ref is deleted after a failure"
    );

    let bad_branch = store.changes_bundle_sha256(&fixture.base, &fixture.side, &branch("a..b"));
    assert!(
        matches!(bad_branch, Err(GitError::RefName(_))),
        "{bad_branch:?}"
    );
    let short = RevId("abc".to_owned());
    let bad_id = store.changes_bundle_sha256(&short, &fixture.side, &branch(name));
    assert!(
        matches!(bad_id, Err(GitError::RevisionSyntax(_))),
        "{bad_id:?}"
    );
}
