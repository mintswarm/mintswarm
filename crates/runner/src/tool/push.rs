//! `mintswarm-runner [--work-dir RUNNER_DIR] tool push`: pushing a job branch to GitHub as the
//! bee, from the job worktree's repository, with `github/push.sh`'s refusals, and reporting the
//! pushed head and whether it kept the approved shape to the runner daemon.
//!
//! ```text
//! push BRANCH --repo OWNER/NAME --work-branch BRANCH [--force-with-lease=SHA] [--workflows-write]
//! ```
//!
//! In this tool "lease" always means git's `--force-with-lease`, never the glossary's `lease`,
//! the job queue's hold on a job.
//!
//! The push goes to `https://github.com/OWNER/NAME.git` through
//! [`GitStore::push_branch`], never through a named remote, with the neutral git environment,
//! `https` as the only transport, hooks off and the token only in the inline credential helper's
//! environment. The token is a short-lived installation token in `MSW_TOKEN`; the tool never
//! mints one and reads no key store or App key.
//!
//! Before anything reaches the network, the tool refuses:
//! - a missing, empty or non-installation (`ghs_`) `MSW_TOKEN`;
//! - a branch outside `mintswarm/`, the work branch, an invalid branch name, a branch with no
//!   local `refs/heads/BRANCH`, or a missing `refs/remotes/origin/<work branch>` (fetch first);
//! - a bee config ([`BotIdentity`]) without a usable slug or `bot_user_id`;
//! - an empty `origin/<work branch>..BRANCH`, or any commit in it whose author or committer is
//!   not exactly the bot's login and e-mail, each such commit on a `not the bot: ` line;
//! - repository config matching `url.*`, `credential.*`, `http.*` or `remote.<URL>.*` in any
//!   scope the push reads: the repository's file, its worktree file and their includes;
//! - a `--force-with-lease` commit that is not a full id, or not present locally;
//! - a change under `.github/workflows/`, from the merge base of the work branch and BRANCH,
//!   and with a lease, from the lease commit, unless `--workflows-write` confirms that the token
//!   has `workflows: write`.
//!
//! With `--force-with-lease=SHA` the push succeeds only when the branch on GitHub is at SHA;
//! without it the push never forces, so only a fast-forward goes through. `--force`, `-f` and a
//! bare `--force-with-lease` are usage errors.
//!
//! **Exits.** 0 when pushed, printing `pushed BRANCH at <id>`. 1 when the change is refused:
//! the branch, its commits, the config, an empty range or no merge base, a stale lease or a
//! non-fast-forward, or GitHub refusing the update, whose reason git gives is printed with its
//! control characters escaped. 2, with one `push: ` line on stderr, for a usage error, the
//! token, the bee config, a lease commit that is not a full id or not here, a workflows change
//! without `--workflows-write`, and any other failure.
//!
//! **The shape report.** The old head is the `--force-with-lease` commit, or else the branch's
//! head on GitHub read just before the push; a first push has none and reports nothing, and a
//! push that leaves the branch at its old head reports nothing either. After any other push, the tool compares the old head with the pushed one by
//! [`GitStore::shape_kept`], each from its merge base with `origin/<work branch>`, and reports
//! the pair and the result with `ReportPush` on the daemon's job tools socket,
//! `RUNNER_DIR/run/tools.sock`. The daemon passes it to the plane, which records it per pull
//! head. A report that fails, the daemon not running included, writes one
//! `push: shape not reported: ` line on stderr and changes neither the exit nor the `pushed`
//! line.
//!
//! **Differences from `push.sh`.** The repository and the work branch are the explicit `--repo`
//! and `--work-branch`, not `MSW_REPO` and the project setup file. A workflows change is not
//! answered by minting a wider token but by exit 2 until `--workflows-write` is given. A
//! non-empty `info/attributes` in the git directory exits 2, since the adapter's `diff` refuses
//! it. With neither `HOME` nor `MSW_APP_CONFIG` set, the tool exits 2.
//!
//! The module starts no process of its own: every git command runs through [`GitStore`].

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::vcs::{BranchName, DiffOpts, Remote, RemoteHead, RepoPath, Vcs};
use mintswarm_github::{BEE_CONFIG_VAR, BotIdentity};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use mintswarm_proto::runner::local::v1::ReportPushRequest;

use super::job_agent;
use crate::exec::git::{BranchPush, GitError, GitStore};
use crate::runner_dir::TOOLS_SOCKET;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool push --worktree DIR BRANCH --repo OWNER/NAME --work-branch BRANCH [--force-with-lease=SHA] [--workflows-write]";

/// The prefix of every branch the tool pushes.
pub const BRANCH_PREFIX: &str = "mintswarm/";

/// The repository config names that refuse a push: settings that could change where it goes or
/// how it authenticates.
pub const RISKY_CONFIG: &str = r"^(url\.|credential\.|http\.|remote\..*://)";

/// The directory whose changes need `workflows: write`.
pub const WORKFLOWS: &str = ".github/workflows";

/// Reads one environment variable.
pub type Lookup<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// Runs `tool push` with the arguments after it, in the job's worktree `worktree`, with the
/// runner directory `work_dir`, whose daemon the shape is reported to, and `lookup` reading the
/// environment.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    work_dir: &Path,
    lookup: Lookup<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    run_with(argv, worktree, work_dir, lookup, None, stdout, stderr)
}

/// [`run`], pushing to `url` in place of GitHub when given: for in-crate callers that push to a
/// `file://` remote in tests, this module's and the composites', `tool ship` and `tool address`.
/// The binary calls [`run`] only.
pub(crate) fn run_with(
    argv: &[OsString],
    worktree: &Path,
    work_dir: &Path,
    lookup: Lookup<'_>,
    url: Option<&str>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match push(argv, worktree, work_dir, lookup, url, stdout, stderr) {
        Ok(()) => Ok(Verdict::Clean),
        Err(Stop::Refused(message)) => {
            let _ = writeln!(stderr, "push: {message}");
            Ok(Verdict::Hit)
        }
        Err(Stop::Unusable(message)) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "push: {unusable}");
            Err(unusable)
        }
    }
}

/// Why the tool stopped without pushing.
enum Stop {
    /// The change is refused: exit 1.
    Refused(String),
    /// The input cannot be used: exit 2.
    Unusable(String),
}

/// An adapter error as an unusable input.
fn git(error: GitError) -> Stop {
    Stop::Unusable(error.to_string())
}

/// The tool's arguments.
struct Args {
    branch: String,
    repo: String,
    work: String,
    lease: Option<String>,
    workflows_write: bool,
}

/// The arguments, or `None` on a usage error.
fn parse_args(argv: &[OsString]) -> Option<Args> {
    let mut branch = None;
    let mut repo = None;
    let mut work = None;
    let mut lease = None;
    let mut workflows_write = false;
    let mut rest = argv.iter();
    while let Some(arg) = rest.next() {
        let arg = arg.to_str()?;
        let slot = match arg {
            "--repo" => &mut repo,
            "--work-branch" => &mut work,
            "--workflows-write" if !workflows_write => {
                workflows_write = true;
                continue;
            }
            _ => {
                if let Some(value) = arg.strip_prefix("--force-with-lease=") {
                    if lease.replace(value.to_owned()).is_some() {
                        return None;
                    }
                    continue;
                }
                if arg.starts_with('-') || branch.replace(arg.to_owned()).is_some() {
                    return None;
                }
                continue;
            }
        };
        let value = rest.next()?.to_str()?;
        if slot.replace(value.to_owned()).is_some() {
            return None;
        }
    }
    let repo = repo.filter(|repo: &String| valid_repo(repo))?;
    let work = work.filter(|work: &String| BranchName::is_valid(work))?;
    Some(Args {
        branch: branch?,
        repo,
        work,
        lease,
        workflows_write,
    })
}

/// Whether `repo` is `OWNER/NAME`, each of letters, digits, `.`, `_` and `-`, and not `.` or
/// `..`.
fn valid_repo(repo: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    repo.split_once('/')
        .is_some_and(|(owner, name)| part(owner) && part(name))
}

/// The checks, then the push.
fn push(
    argv: &[OsString],
    cwd: &Path,
    work_dir: &Path,
    lookup: Lookup<'_>,
    url: Option<&str>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<(), Stop> {
    let args = parse_args(argv).ok_or_else(|| Stop::Unusable(USAGE.to_owned()))?;
    let token = lookup("MSW_TOKEN")
        .and_then(|token| token.into_string().ok())
        .filter(|token| token.starts_with("ghs_"))
        .ok_or_else(|| {
            Stop::Unusable(
                "MSW_TOKEN holds no installation token: mint one with contents: write first"
                    .to_owned(),
            )
        })?;
    let branch = &args.branch;
    let work = &args.work;
    if branch == work {
        return Err(Stop::Refused(format!("refusing to push {work}")));
    }
    if !branch.starts_with(BRANCH_PREFIX) || !BranchName::is_valid(branch) {
        return Err(Stop::Refused(format!(
            "refusing {branch}: only valid {BRANCH_PREFIX}* branches are pushed as the bot"
        )));
    }
    let mut checkout = GitStore::open_checkout(cwd).map_err(git)?;
    if url.is_some() {
        checkout.store.allow_file_remote();
    }
    let store = &checkout.store;
    let head = store
        .branch_commit(&format!("refs/heads/{branch}"))
        .map_err(git)?
        .ok_or_else(|| Stop::Refused(format!("no local branch {branch}")))?;
    let base = store
        .branch_commit(&format!("refs/remotes/origin/{work}"))
        .map_err(git)?
        .ok_or_else(|| Stop::Refused(format!("no refs/remotes/origin/{work}: fetch first")))?;

    let identity = bot_identity(lookup)?;
    let commits = store.range_identities(&base, &head).map_err(git)?;
    if commits.is_empty() {
        return Err(Stop::Refused(format!(
            "nothing to push: origin/{work}..{branch} is empty"
        )));
    }
    let bot = |name: &str, email: &str| name == identity.login.0 && email == identity.email;
    let mut strangers = 0;
    for commit in &commits {
        if !bot(&commit.author.name, &commit.author.email)
            || !bot(&commit.committer.name, &commit.committer.email)
        {
            strangers += 1;
            let _ = writeln!(
                stderr,
                "not the bot: {} {}|{}|{}|{}",
                commit.id.0,
                escape(&commit.author.name),
                escape(&commit.author.email),
                escape(&commit.committer.name),
                escape(&commit.committer.email)
            );
        }
    }
    if strangers > 0 {
        return Err(Stop::Refused(format!(
            "refusing: every commit in origin/{work}..{branch} must be authored and committed by {} (see the github README, Pitfalls)",
            identity.login.0
        )));
    }

    let risky = store.repository_config_names(RISKY_CONFIG).map_err(git)?;
    if !risky.is_empty() {
        let names: Vec<String> = risky.iter().map(|name| escape(name)).collect();
        return Err(Stop::Refused(format!(
            "refusing: repository config sets {}; remove it first",
            names.join(" ")
        )));
    }

    let lease = match &args.lease {
        None => None,
        Some(sha) => Some(lease_commit(store, sha)?),
    };

    let merge_base = store
        .merge_bases(&base, &head)
        .map_err(git)?
        .into_iter()
        .next()
        .ok_or_else(|| Stop::Refused(format!("{branch} shares no history with origin/{work}")))?;
    let mut touched = workflows_touched(store, &merge_base, &head)?;
    if let Some(lease) = &lease {
        touched = touched || workflows_touched(store, lease, &head)?;
    }
    if touched && !args.workflows_write {
        return Err(Stop::Unusable(format!(
            "the push changes {WORKFLOWS}/, which needs a token with workflows: write: mint one with it and pass --workflows-write"
        )));
    }

    let target = url.map_or_else(
        || format!("https://github.com/{}.git", args.repo),
        str::to_owned,
    );
    let remote = Remote {
        name: "github".to_owned(),
        url: target,
    };
    let cred = Credential {
        token,
        expires_at: String::new(),
        permissions: Vec::new(),
    };
    let branch_name = BranchName(branch.clone());
    let old_head = match &lease {
        Some(lease) => Ok(Some(lease.clone())),
        None => match store.remote_branch_head(&branch_name, &remote, &cred) {
            Ok(RemoteHead::At(id)) => Ok(Some(id)),
            Ok(RemoteHead::Absent) => Ok(None),
            Err(error) => Err(error.to_string()),
        },
    };
    let pushed = store
        .push_branch(
            &BranchName(branch.clone()),
            &head,
            lease.as_ref(),
            &remote,
            &cred,
        )
        .map_err(git)?;
    match pushed {
        BranchPush::Pushed(id) => {
            let _ = writeln!(stdout, "pushed {branch} at {}", id.0);
            let reported = old_head.and_then(|old| match old {
                // A first push has no old head, and a push that left the branch where it was
                // pushed nothing new: neither is reported, so a head's row is never replaced
                // by one that names itself as its previous head.
                None => Ok(()),
                Some(old) if old == id => Ok(()),
                Some(old) => report_shape(
                    work_dir,
                    ReportPushRequest {
                        owner_name: args.repo.clone(),
                        branch: branch.clone(),
                        shape_kept: store.shape_kept(&old, &id, &base),
                        previous_head: old.0,
                        head: id.0,
                    },
                ),
            });
            if let Err(why) = reported {
                let _ = writeln!(stderr, "push: shape not reported: {}", escape(&why));
            }
            Ok(())
        }
        BranchPush::Stale(on_github) => {
            let at = match on_github {
                RemoteHead::Absent => "absent".to_owned(),
                RemoteHead::At(id) => format!("at {}", id.0),
            };
            let why = if lease.is_some() {
                "not at the force-with-lease commit"
            } else {
                "not a fast-forward"
            };
            Err(Stop::Refused(format!(
                "refusing: {branch} on GitHub is {at}, {why}"
            )))
        }
        BranchPush::Refused(reason) => {
            let _ = writeln!(
                stderr,
                "push: GitHub refused the update of {branch}: check the token's permissions (workflows: write for {WORKFLOWS}/) and the repository's rulesets"
            );
            Err(Stop::Refused(format!("git's reason: {}", escape(&reason))))
        }
    }
}

/// Sends `report` with `ReportPush` to the daemon on `work_dir`'s job tools socket; why not,
/// when it fails.
fn report_shape(work_dir: &Path, report: ReportPushRequest) -> Result<(), String> {
    job_agent::call(&work_dir.join(TOOLS_SOCKET), |mut client| async move {
        client
            .report_push(report)
            .await
            .map(|_| ())
            .map_err(|status| format!("ReportPush failed: {}: {}", status.code(), status.message()))
    })
    .map_err(|error| error.to_string())
}

/// The bee's bot identity, from `MSW_APP_CONFIG` or the default path under `HOME`.
fn bot_identity(lookup: Lookup<'_>) -> Result<BotIdentity, Stop> {
    let configured = lookup(BEE_CONFIG_VAR).is_some_and(|value| !value.is_empty());
    let home = match lookup("HOME").filter(|home| !home.is_empty()) {
        Some(home) => PathBuf::from(home),
        None if configured => PathBuf::new(),
        None => {
            return Err(Stop::Unusable(format!(
                "neither HOME nor {BEE_CONFIG_VAR} is set, so the bee config cannot be found"
            )));
        }
    };
    BotIdentity::resolve(lookup, &home).map_err(|error| {
        let mut text = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            text.push_str(&format!(": {cause}"));
            source = cause.source();
        }
        Stop::Unusable(text)
    })
}

/// The force-with-lease commit `sha`, which must be a full id present locally.
fn lease_commit(store: &GitStore, sha: &str) -> Result<RevId, Stop> {
    match store.resolve(sha) {
        Ok(id) => Ok(id),
        Err(GitError::RevisionSyntax(_)) => Err(Stop::Unusable(
            "--force-with-lease needs the full commit id the branch is expected at on GitHub"
                .to_owned(),
        )),
        Err(GitError::NotFound(_)) => Err(Stop::Unusable(format!(
            "the --force-with-lease commit {sha} is not here: fetch the branch's old tip first"
        ))),
        Err(error) => Err(git(error)),
    }
}

/// Whether the change from `from` to `to` touches anything under [`WORKFLOWS`].
fn workflows_touched(store: &GitStore, from: &RevId, to: &RevId) -> Result<bool, Stop> {
    let opts = DiffOpts {
        numstat: false,
        added: false,
        raw: false,
        patch: false,
    };
    let paths = [RepoPath(WORKFLOWS.as_bytes().to_vec())];
    let changes = store.diff(from, to, opts, &paths).map_err(git)?;
    Ok(!changes.files.is_empty())
}

/// `text` with every control character written as a visible escape (`\n`, `\r`, `\t`, or
/// `\u{…}`), so no server text can move the cursor, colour the terminal or forge a line.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests;
