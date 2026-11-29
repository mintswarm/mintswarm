//! `push` from the store over HTTPS, as `fetch` reaches its remote: the URL is given on the
//! command line and never written to the store, and the credential reaches git only through the
//! inline helper, from `MSW_TOKEN` in the child's environment.
//!
//! The expected remote head is a `--force-with-lease`, so a push never overwrites a head it
//! didn't expect. A push the lease rejects is answered with the remote's actual head, and when
//! that head is already the commit pushed (a retry of a push that went through), the push
//! counts as done.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::vcs::{BranchName, PushOutcome, Remote, RemoteHead};

use super::env::{failure, stderr_start};
use super::fetch::{check_remote_name, check_url, credential_command};
use super::read::id_text;
use super::{GitError, GitStore};

/// Push the store's commit `rev` to `refs/heads/<branch>` at `to`, expecting the remote branch
/// to be at `expect`.
pub(super) fn push(
    store: &GitStore,
    branch: &BranchName,
    rev: &RevId,
    expect: RemoteHead,
    to: &Remote,
    cred: &Credential,
) -> Result<PushOutcome, GitError> {
    check_url(&to.url, store.allow_file)?;
    check_remote_name(&to.name)?;
    if !BranchName::is_valid(&branch.0) {
        return Err(GitError::RefName(branch.0.clone()));
    }
    let rev = store.checked_id(rev)?;
    let target = format!("refs/heads/{}", branch.0);
    let lease = match &expect {
        RemoteHead::Absent => format!("--force-with-lease={target}:"),
        RemoteHead::At(id) => format!("--force-with-lease={target}:{}", store.checked_id(id)?),
    };
    let refspec = format!("{rev}:{target}");
    let args = [
        "push",
        "--porcelain",
        "--no-verify",
        "--quiet",
        lease.as_str(),
        to.url.as_str(),
        refspec.as_str(),
    ];
    let output = store.output(credential_command(store, Some(cred), &args), "push")?;
    if output.status.success() {
        return Ok(PushOutcome::Pushed(RevId(rev.to_owned())));
    }
    let porcelain = String::from_utf8_lossy(&output.stdout);
    let rejected = porcelain
        .lines()
        .any(|line| line.starts_with('!') && line.contains(&target));
    if !rejected {
        return Err(failure("push", &output));
    }
    match remote_head(store, to, &target, cred)? {
        RemoteHead::At(head) if head.0 == rev => Ok(PushOutcome::Pushed(head)),
        head => Ok(PushOutcome::Rejected(head)),
    }
}

/// The commit `target` is at on `to`, or absent.
fn remote_head(
    store: &GitStore,
    to: &Remote,
    target: &str,
    cred: &Credential,
) -> Result<RemoteHead, GitError> {
    let args = ["ls-remote", "--quiet", to.url.as_str(), target];
    let output = store.output(credential_command(store, Some(cred), &args), "ls-remote")?;
    if !output.status.success() {
        return Err(GitError::Parse {
            command: "ls-remote".to_owned(),
            detail: stderr_start(&output),
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    match text
        .lines()
        .find(|line| line.ends_with(&format!("\t{target}")))
    {
        None => Ok(RemoteHead::Absent),
        Some(line) => {
            let id = line.split('\t').next().unwrap_or_default();
            Ok(RemoteHead::At(RevId(id_text(
                store,
                id.as_bytes(),
                "ls-remote",
            )?)))
        }
    }
}
