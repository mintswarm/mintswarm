//! `push` from the store over HTTPS, as `fetch` reaches its remote, and the checkout reads behind
//! `tool push`'s refusals: a branch's commit, the raw identities of a range, and the repository
//! config names. The URL is given on the command line and never written to the store, and the
//! credential reaches git only through the inline helper, from `MSW_TOKEN` in the child's
//! environment.
//!
//! [`Vcs::push`](mintswarm_domain::vcs::Vcs::push) expects the remote head with a
//! `--force-with-lease`, so a push never overwrites a head it didn't expect. A push the lease
//! rejects is answered with the remote's actual head, and when that head is already the commit
//! pushed (a retry of a push that went through), the push counts as done.
//!
//! [`GitStore::push_branch`] either uses a `--force-with-lease` at a given commit or never
//! forces, and tells a stale lease or a non-fast-forward apart from an update the remote itself
//! refused.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::vcs::{BranchName, Identity, PushOutcome, Remote, RemoteHead};

use super::env::{failure, stderr_start, success};
use super::fetch::{check_remote_name, check_url, credential_command};
use super::read::{commit, id_text};
use super::{GitError, GitStore};

/// What [`GitStore::push_branch`] came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchPush {
    /// The remote branch is at the commit, now or already.
    Pushed(RevId),
    /// The update was rejected before the remote's checks: the branch is not at the
    /// force-with-lease commit, or the update is not a fast-forward. Holds where it is.
    Stale(RemoteHead),
    /// The remote refused the update: its porcelain summary, after the line's last tab.
    Refused(String),
}

/// One commit of a range, with its author and committer exactly as recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitIdentities {
    /// The commit.
    pub id: RevId,
    /// Its author, without `.mailmap`.
    pub author: Identity,
    /// Its committer, without `.mailmap`.
    pub committer: Identity,
}

/// What the push core came to.
enum Pushed {
    /// The push went through.
    Done(RevId),
    /// The target was rejected, with its porcelain line.
    Rejected(String),
}

/// Push the store's commit `rev` to `refs/heads/<branch>` at `to`, with `--force-with-lease`
/// at `lease` when given (an empty lease expects no branch), and with no lease and no force
/// when not.
fn push_core(
    store: &GitStore,
    branch: &BranchName,
    rev: &RevId,
    lease: Option<&RemoteHead>,
    to: &Remote,
    cred: &Credential,
) -> Result<Pushed, GitError> {
    check_url(&to.url, store.allow_file)?;
    check_remote_name(&to.name)?;
    if !BranchName::is_valid(&branch.0) {
        return Err(GitError::RefName(branch.0.clone()));
    }
    let rev = store.checked_id(rev)?;
    let target = target(branch);
    let lease = match lease {
        None => None,
        Some(RemoteHead::Absent) => Some(format!("--force-with-lease={target}:")),
        Some(RemoteHead::At(id)) => Some(format!(
            "--force-with-lease={target}:{}",
            store.checked_id(id)?
        )),
    };
    let refspec = format!("{rev}:{target}");
    let mut args = vec!["push", "--porcelain", "--no-verify", "--quiet"];
    args.extend(lease.as_deref());
    args.extend([to.url.as_str(), refspec.as_str()]);
    let output = store.output(credential_command(store, Some(cred), &args), "push")?;
    if output.status.success() {
        return Ok(Pushed::Done(RevId(rev.to_owned())));
    }
    let porcelain = String::from_utf8_lossy(&output.stdout);
    match porcelain
        .lines()
        .find(|line| line.starts_with('!') && line.contains(&target))
    {
        Some(line) => Ok(Pushed::Rejected(line.to_owned())),
        None => Err(failure("push", &output)),
    }
}

/// The ref `branch` names.
fn target(branch: &BranchName) -> String {
    format!("refs/heads/{}", branch.0)
}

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
    match push_core(store, branch, rev, Some(&expect), to, cred)? {
        Pushed::Done(id) => Ok(PushOutcome::Pushed(id)),
        Pushed::Rejected(_) => match remote_head(store, to, &target(branch), cred)? {
            RemoteHead::At(head) if head.0 == rev.0 => Ok(PushOutcome::Pushed(head)),
            head => Ok(PushOutcome::Rejected(head)),
        },
    }
}

impl GitStore {
    /// Push the commit `rev` to `refs/heads/<branch>` at `to`: with `--force-with-lease` at the
    /// commit `lease` when given, and otherwise with no lease and no force, so only a
    /// fast-forward goes through.
    ///
    /// A `[remote rejected]` line is [`BranchPush::Refused`], without reading the remote head.
    /// Any other rejection reads the head: [`BranchPush::Pushed`] when it is already `rev`,
    /// otherwise [`BranchPush::Stale`].
    pub fn push_branch(
        &self,
        branch: &BranchName,
        rev: &RevId,
        lease: Option<&RevId>,
        to: &Remote,
        cred: &Credential,
    ) -> Result<BranchPush, GitError> {
        let lease = lease.map(|id| RemoteHead::At(id.clone()));
        match push_core(self, branch, rev, lease.as_ref(), to, cred)? {
            Pushed::Done(id) => Ok(BranchPush::Pushed(id)),
            Pushed::Rejected(line) => {
                let summary = line.rsplit('\t').next().unwrap_or_default();
                if summary.starts_with("[remote rejected]") {
                    return Ok(BranchPush::Refused(summary.to_owned()));
                }
                match remote_head(self, to, &target(branch), cred)? {
                    RemoteHead::At(head) if head.0 == rev.0 => Ok(BranchPush::Pushed(head)),
                    head => Ok(BranchPush::Stale(head)),
                }
            }
        }
    }

    /// The commit `refname` is at, or `None` when it names none. Only a `refs/heads/` or
    /// `refs/remotes/` name whose rest is a valid branch name is read; any other is
    /// [`GitError::RefName`].
    pub fn branch_commit(&self, refname: &str) -> Result<Option<RevId>, GitError> {
        let rest = refname
            .strip_prefix("refs/heads/")
            .or_else(|| refname.strip_prefix("refs/remotes/"));
        if !rest.is_some_and(BranchName::is_valid) {
            return Err(GitError::RefName(refname.to_owned()));
        }
        let spec = format!("{refname}^{{commit}}");
        let output = self.output(
            self.command(["rev-parse", "--verify", "--quiet", spec.as_str()]),
            "rev-parse",
        )?;
        match output.status.code() {
            Some(0) => Ok(Some(RevId(id_text(
                self,
                output.stdout.trim_ascii_end(),
                "rev-parse",
            )?))),
            Some(1) => Ok(None),
            _ => Err(failure("rev-parse", &output)),
        }
    }

    /// The commits reachable from `to` and not from `from`, each with its author and committer
    /// as recorded, neither mapped by `.mailmap` nor re-read from a signature. Output whose
    /// count differs from `rev-list --count` is refused.
    pub fn range_identities(
        &self,
        from: &RevId,
        to: &RevId,
    ) -> Result<Vec<CommitIdentities>, GitError> {
        let range = format!("{}..{}", commit(self, from)?, commit(self, to)?);
        let count = success(
            "rev-list",
            self.output(
                self.command(["rev-list", "--count", range.as_str(), "--"]),
                "rev-list",
            )?,
        )?;
        let count: usize = String::from_utf8_lossy(&count)
            .trim()
            .parse()
            .map_err(|_| parse("rev-list", "the count is not a number".to_owned()))?;
        let out = success(
            "log",
            self.output(
                self.command([
                    "log",
                    "--no-color",
                    "--no-mailmap",
                    "--no-show-signature",
                    "--format=%H%x00%an%x00%ae%x00%cn%x00%ce",
                    range.as_str(),
                    "--",
                ]),
                "log",
            )?,
        )?;
        let text = String::from_utf8_lossy(&out);
        let commits = text
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                let fields: Vec<&str> = line.split('\0').collect();
                let [id, an, ae, cn, ce] = fields.as_slice() else {
                    return Err(parse("log", format!("line {line:?}")));
                };
                let identity = |name: &str, email: &str| Identity {
                    name: name.to_owned(),
                    email: email.to_owned(),
                };
                Ok(CommitIdentities {
                    id: RevId(id_text(self, id.as_bytes(), "log")?),
                    author: identity(an, ae),
                    committer: identity(cn, ce),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if commits.len() != count {
            return Err(parse(
                "log",
                format!("{} commits where rev-list counts {count}", commits.len()),
            ));
        }
        Ok(commits)
    }

    /// The names of the config settings matching the regular expression `pattern` in every
    /// scope but `command`: the repository's own file, its worktree file and the files they
    /// include, but not the neutral environment's own `-c` settings. None is an empty list.
    pub fn repository_config_names(&self, pattern: &str) -> Result<Vec<String>, GitError> {
        let output = self.output(
            self.command([
                "config",
                "--show-scope",
                "--name-only",
                "--get-regexp",
                pattern,
            ]),
            "config",
        )?;
        if output.status.code() == Some(1) && output.stdout.is_empty() {
            return Ok(Vec::new());
        }
        let out = success("config", output)?;
        let text = String::from_utf8_lossy(&out);
        text.lines()
            .filter(|line| !line.is_empty())
            .filter_map(|line| match line.split_once('\t') {
                Some(("command", _)) => None,
                Some((_, name)) => Some(Ok(name.to_owned())),
                None => Some(Err(parse("config", format!("line {line:?}")))),
            })
            .collect()
    }
}

/// A [`GitError::Parse`] of `command`.
fn parse(command: &str, detail: String) -> GitError {
    GitError::Parse {
        command: command.to_owned(),
        detail,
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
