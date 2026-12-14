//! `mintswarm-runner tool commit`: formats the staged files with the repository's formatters, then
//! commits them as the bee's bot identity; the port of `commit.py`, with its `--hook` mode.
//!
//! ```text
//! commit [-m MSG]... [--config PATH] [--work-branch BRANCH] [--hook] [-- PATHS...]
//! ```
//!
//! Run from anywhere in a work tree. Every git command inherits the process environment, so under
//! a pre-commit hook it works on the index git chose (`GIT_INDEX_FILE`) and, in a linked worktree,
//! the repository git names (`GIT_DIR`). The lookup `env` is the tool's one source for
//! `MSW_APP_CONFIG` and `HOME`, which name the bee's App config, and for `GIT_INDEX_FILE`, which
//! the temporary-index check reads.
//!
//! **Command line.** An unknown argument, a flag without its value, `--config` or
//! `--work-branch` given twice, a `--work-branch` that is not a valid branch name, `--hook` with
//! `-m` or paths, or an empty path is a usage error, and so is a missing `-m`
//! outside a merge (no `git rev-parse --git-path MERGE_HEAD`).
//!
//! **The steps.**
//! 1. Outside `--hook`, the bot identity is resolved first ([`BotIdentity::resolve`]).
//! 2. In `--hook` mode, a temporary index is refused: a commit with paths (`git commit <paths>`,
//!    `--only`) gives the hook an index other than the repository's index or its `.lock`, which
//!    would take the formatted files while the index kept them unformatted.
//! 3. PATHS are staged with `git add -A --`, relative to the job's worktree and read
//!    literally, not as globs.
//! 4. An unmerged path, then a staged path that also has unstaged changes, is refused, naming
//!    each path and committing nothing. The staged set is every path the index adds or modifies
//!    against `HEAD`, or every staged path before the first commit; deletions are not part of it.
//! 5. When the staged set is not empty, the formatters come from `pipeline.gates.format` of the
//!    one document that homes it, checked alone ([`load_formatters`], or [`document_formatters`]
//!    with `--config`): no key outside that subtree is read or checked, and an entry's `gate` is
//!    not matched against `pipeline.gates.run`. At `HEAD`, the record comes from the setup file
//!    at `refs/remotes/origin/<BRANCH>` with `--work-branch BRANCH`, and at `HEAD` without it,
//!    read from the git store, never from the work tree, so a job that changes the setup file is
//!    read as its work branch sets the project up; the document is read at `HEAD` through the
//!    git location reader at the definitions location: `repositories/<repo-key>.yaml` of the
//!    checkout's repository beside a `definitions.yaml`, or else `config.yaml`; with `--config`,
//!    PATH itself is that document. Without `HEAD`, without a setup file at the commit the record
//!    is read at, or without a definitions document or the config file that stands in for it, and for a null document (`~` or `null`), at `HEAD` or given by path,
//!    no formatter runs. An empty document, one with no YAML in it, is refused, at `HEAD` and
//!    given by path alike: only a null document reads as no formatters. Every other failure exits 2 with `unusable config at HEAD: …`, or
//!    `unusable config: …` for PATH, so the hook refuses every commit while it lasts. Among them:
//!    a `--work-branch` with no `refs/remotes/origin/<BRANCH>`; a setup file that cannot be read
//!    or is not a valid project record; a record whose definitions location is not in the tree
//!    of a code repository's work branch; a
//!    `definitions.yaml` without the repository's document; and a document that does not parse,
//!    or whose `pipeline`, `pipeline.gates` or `pipeline.gates.format` entry is malformed, the
//!    error naming its key path. Those with a `paths` glob ([`Glob`]) that matches a staged path
//!    are selected, in declaration order.
//! 6. Only when a formatter is selected, the tool records every non-ignored work-tree path
//!    outside the staged set, runs each selected command with `sh -c` at the top of the work tree,
//!    its stdout on stderr, then puts back every recorded file or link a formatter changed or
//!    deleted (a file's recorded bytes and mode, a link's recorded target, or `git checkout` for a
//!    path that matched the index) and removes every file or link a formatter created, with one
//!    `restored <path>: …` line each, and re-stages the staged set. Files are put back also after
//!    a failing formatter, which stops the run. The created files are removed first, so a file a
//!    formatter put in place of a recorded file's directory does not block it. A directory a
//!    formatter left where an untracked or locally changed path was is never removed, so that path
//!    cannot be put back; a path that matched the index is put back by `git checkout`. A path that
//!    cannot be put back does not stop the others: after them, and after the failing formatter's
//!    line if there is one, one line names every path not put back, and the tool exits 2.
//! 7. In `--hook` mode the tool stops here: git makes the commit. Otherwise it runs
//!    `git commit --no-verify` with the `-m` messages, or with `--no-edit` during a merge, the
//!    bot identity's login and e-mail as author and committer.
//!
//! **Exits.** 0 on success, 1 on a refusal or a failing formatter, 2 on a usage error, a git
//! failure, an unusable config or an unresolvable identity, each with one `commit: ` line on
//! stderr. Paths are handed to and read from git as bytes, NUL-separated.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mintswarm_config::{
    DocumentKind, Formatter, LocationKind, ProjectConfigError, document_formatters, load_formatters,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{BEE_CONFIG_VAR, BotIdentity};
use mintswarm_rules::glob::Glob;
use sha2::{Digest, Sha256};

use super::project_setup::{self, SetupError};
use super::tracker::runtime;
use crate::exec::git::{GitLocationReader, GitStore};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool commit --worktree DIR [-m MSG]... [--config PATH] [--work-branch BRANCH] [--hook] [-- PATHS...]";

/// The environment lookup the tool reads its own variables through.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// Why nothing, or not all, was done.
enum Failure {
    /// A refusal or a failing formatter: exit 1.
    Refused(String),
    /// A usage error, a git failure, an unusable config or identity: exit 2.
    Unusable(String),
}

type Outcome<T> = Result<T, Failure>;

fn unusable<T>(message: impl Into<String>) -> Outcome<T> {
    Err(Failure::Unusable(message.into()))
}

/// Runs the tool on `argv`, the arguments after `tool commit`, in the job's worktree `worktree`,
/// reading its variables through `env`; its lines go to `stderr`. Returns the exit code.
pub fn run(argv: &[OsString], worktree: &Path, env: Env<'_>, stderr: &mut impl Write) -> i32 {
    let (code, message) = match parse(argv).and_then(|args| commit(&args, worktree, env, stderr)) {
        Ok(()) => return 0,
        Err(Failure::Refused(message)) => (1, message),
        Err(Failure::Unusable(message)) => (2, message),
    };
    let _ = writeln!(stderr, "commit: {}", message.replace('\n', "; "));
    code
}

/// The parsed command line.
#[derive(Debug, Default)]
struct Args {
    messages: Vec<OsString>,
    config: Option<PathBuf>,
    work_branch: Option<String>,
    hook: bool,
    paths: Vec<OsString>,
}

fn parse(argv: &[OsString]) -> Outcome<Args> {
    let mut args = Args::default();
    let mut rest = argv.iter();
    while let Some(arg) = rest.next() {
        let flag = arg.to_string_lossy();
        match flag.as_ref() {
            "--" => {
                args.paths = rest.cloned().collect();
                break;
            }
            "-m" | "--config" | "--work-branch" => {
                let Some(value) = rest.next() else {
                    return unusable(format!("{flag} needs a value; {USAGE}"));
                };
                if flag == "-m" {
                    args.messages.push(value.clone());
                } else if flag == "--work-branch" {
                    if args.work_branch.is_some() {
                        return unusable(format!("--work-branch is given twice; {USAGE}"));
                    }
                    let branch = value.to_str().filter(|branch| BranchName::is_valid(branch));
                    let Some(branch) = branch else {
                        return unusable(format!(
                            "--work-branch is not a valid branch name; {USAGE}"
                        ));
                    };
                    args.work_branch = Some(branch.to_owned());
                } else if args.config.is_some() {
                    return unusable(format!("--config is given twice; {USAGE}"));
                } else {
                    args.config = Some(PathBuf::from(value));
                }
            }
            "--hook" => args.hook = true,
            _ => return unusable(format!("unknown argument '{flag}'; {USAGE}")),
        }
    }
    if args.hook && !(args.messages.is_empty() && args.paths.is_empty()) {
        return unusable(format!("--hook takes no -m and no PATHS; {USAGE}"));
    }
    if args.paths.iter().any(|path| path.is_empty()) {
        return unusable(format!("an empty path; {USAGE}"));
    }
    Ok(args)
}

fn commit(args: &Args, cwd: &Path, env: Env<'_>, stderr: &mut impl Write) -> Outcome<()> {
    let identity = if args.hook {
        None
    } else {
        Some(identity(env)?)
    };
    let top = PathBuf::from(OsString::from_vec(trim(git(
        cwd,
        &["rev-parse", "--show-toplevel"],
    )?)));
    if args.hook && temporary_index(&top, env)? {
        return Err(Failure::Refused(
            "cannot format a commit with paths (git commit <paths>); stage the paths and run git \
             commit"
                .into(),
        ));
    }
    let merging = git_path(&top, "MERGE_HEAD")?.exists();
    if !args.hook && args.messages.is_empty() && !merging {
        return unusable(format!("-m is required outside a merge; {USAGE}"));
    }
    if !args.paths.is_empty() {
        let mut add = Command::new("git");
        add.current_dir(cwd)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(["add", "-A", "--"])
            .args(&args.paths);
        output(&mut add, None, "git add")?;
    }
    let unmerged = unmerged_paths(&top)?;
    if !unmerged.is_empty() {
        return Err(Failure::Refused(format!(
            "resolve and stage these unmerged paths first: {}",
            listing(&unmerged)
        )));
    }
    let staged = staged_paths(&top)?;
    let dirty = unstaged_paths(&top)?;
    let partial: BTreeSet<Vec<u8>> = staged.intersection(&dirty).cloned().collect();
    if !partial.is_empty() {
        return Err(Failure::Refused(format!(
            "these staged paths also have unstaged changes; stage them whole or stash the rest: {}",
            listing(&partial)
        )));
    }
    let chosen = if staged.is_empty() {
        Vec::new()
    } else {
        select(
            &formatters(&top, args.config.as_deref(), args.work_branch.as_deref())?,
            &staged,
        )
    };
    if !chosen.is_empty() {
        let shot = snapshot(&top, &staged)?;
        let ran = run_formatters(&top, &chosen, stderr);
        let restored = restore(&top, &staged, &shot);
        if let Ok(restored) = &restored {
            for name in &restored.put_back {
                let _ = writeln!(
                    stderr,
                    "commit: restored {}: a formatter changed, created or deleted it, but it is \
                     not staged",
                    String::from_utf8_lossy(name)
                );
            }
        }
        let unrestored = match restored {
            Ok(restored) if restored.failed.is_empty() => None,
            Ok(restored) => Some(Failure::Unusable(format!(
                "cannot put back these paths a formatter changed, created or deleted: {}",
                listing(&restored.failed)
            ))),
            Err(failure) => Some(failure),
        };
        if let Some(unrestored) = unrestored {
            // the formatter's own failure first, then the paths not put back, which decide
            if let Err(Failure::Refused(message) | Failure::Unusable(message)) = ran {
                let _ = writeln!(stderr, "commit: {message}");
            }
            return Err(unrestored);
        }
        ran?;
        let mut add = Command::new("git");
        add.current_dir(&top)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"]);
        output(&mut add, Some(&nul_join(&staged)), "git add")?;
    }
    let Some(identity) = identity else {
        return Ok(());
    };
    let mut command = Command::new("git");
    command.current_dir(&top).args(["commit", "--no-verify"]);
    if args.messages.is_empty() {
        command.arg("--no-edit");
    }
    for message in &args.messages {
        command.arg("-m").arg(message);
    }
    for (variable, value) in [
        ("GIT_AUTHOR_NAME", &identity.login.0),
        ("GIT_AUTHOR_EMAIL", &identity.email),
        ("GIT_COMMITTER_NAME", &identity.login.0),
        ("GIT_COMMITTER_EMAIL", &identity.email),
    ] {
        command.env(variable, value);
    }
    let _ = stderr.flush();
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => unusable(format!("git commit failed: {status}")),
        Err(err) => unusable(format!("cannot run git: {err}")),
    }
}

/// The bee's bot identity, from the App config `env` names.
fn identity(env: Env<'_>) -> Outcome<BotIdentity> {
    let named = env(BEE_CONFIG_VAR).is_some_and(|value| !value.is_empty());
    let home = env("HOME").filter(|value| !value.is_empty());
    if !named && home.is_none() {
        return unusable(format!(
            "cannot find the App config: neither {BEE_CONFIG_VAR} nor HOME is set"
        ));
    }
    let home = PathBuf::from(home.unwrap_or_default());
    BotIdentity::resolve(env, &home).map_err(|err| {
        let mut text = err.to_string();
        let mut source = std::error::Error::source(&err);
        while let Some(cause) = source {
            text.push_str(&format!(": {cause}"));
            source = cause.source();
        }
        Failure::Unusable(text)
    })
}

/// Whether git runs the hook on a temporary index, as for `git commit <paths>`: a plain commit
/// uses the index and `git commit -a` or `-i` its lock, both of which become the index, while a
/// commit with paths uses a separate lock file and leaves the paths unformatted in the index.
fn temporary_index(top: &Path, env: Env<'_>) -> Outcome<bool> {
    let Some(chosen) = env("GIT_INDEX_FILE").filter(|value| !value.is_empty()) else {
        return Ok(false);
    };
    let mut command = Command::new("git");
    command.current_dir(top).env_remove("GIT_INDEX_FILE").args([
        "rev-parse",
        "--git-path",
        "index",
    ]);
    let index = real(&top.join(OsString::from_vec(trim(output(
        &mut command,
        None,
        "git rev-parse",
    )?))));
    let mut lock = index.clone().into_os_string();
    lock.push(".lock");
    let chosen = real(&top.join(chosen));
    Ok(chosen != index && chosen != Path::new(&lock))
}

/// `path` with its symbolic links resolved, as far as it exists: its directory's real path and
/// its name when only the directory exists, and `path` itself when neither does.
fn real(path: &Path) -> PathBuf {
    if let Ok(found) = fs::canonicalize(path) {
        return found;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => fs::canonicalize(parent)
            .map(|dir| dir.join(name))
            .unwrap_or_else(|_| path.to_owned()),
        _ => path.to_owned(),
    }
}

/// `git rev-parse --git-path NAME`, under `top`.
fn git_path(top: &Path, name: &str) -> Outcome<PathBuf> {
    let found = trim(git(top, &["rev-parse", "--git-path", name])?);
    Ok(top.join(OsString::from_vec(found)))
}

/// The formatters of the config at `config`, or of the project config at `HEAD` without it, its
/// record read at `origin/<work_branch>` when given.
fn formatters(
    top: &Path,
    config: Option<&Path>,
    work_branch: Option<&str>,
) -> Outcome<Vec<Formatter>> {
    let Some(path) = config else {
        return head_formatters(top, work_branch);
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => return unusable(format!("cannot read {}: {err}", path.display())),
    };
    document_formatters(&path.display().to_string(), &bytes)
        .or_else(|error| unusable(format!("unusable config: {error}")))
}

/// The formatters of the checkout's repository, read at `HEAD` from the one document that homes
/// `pipeline.gates.format`, with the project record read from the git store at
/// `refs/remotes/origin/<work_branch>` when given and at `HEAD` otherwise; none without `HEAD`,
/// without a setup file at that commit, or without a definitions document.
fn head_formatters(top: &Path, work_branch: Option<&str>) -> Outcome<Vec<Formatter>> {
    let at_head = |message: String| unusable(format!("unusable config at HEAD: {message}"));
    let checkout = match GitStore::open_checkout(top) {
        Ok(checkout) => checkout,
        Err(error) => return unusable(format!("cannot open the checkout: {error}")),
    };
    let Some(head) = &checkout.head else {
        return Ok(Vec::new());
    };
    let (setup, at) = match work_branch {
        None => (head.clone(), "HEAD".to_owned()),
        Some(branch) => {
            let at = format!("origin/{branch}");
            match checkout.store.branch_commit(&format!("refs/remotes/{at}")) {
                Ok(Some(commit)) => (commit, at),
                Ok(None) => return at_head(format!("no refs/remotes/{at}")),
                Err(error) => return at_head(format!("cannot read refs/remotes/{at}: {error}")),
            }
        }
    };
    let record = match project_setup::record_at(&checkout.store, &setup, &at) {
        Ok(record) => record,
        Err(SetupError::Missing) => return Ok(Vec::new()),
        Err(error) => return at_head(error.to_string()),
    };
    let repository = match project_setup::checkout_repository(&record) {
        Ok(repository) => repository,
        Err(message) => return at_head(message),
    };
    let reader = GitLocationReader::new(&checkout.store, repository);
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(message) => return at_head(message),
    };
    match runtime.block_on(load_formatters(
        &reader,
        &record,
        head,
        &repository.repo_key,
    )) {
        Ok(formatters) => Ok(formatters),
        Err(ProjectConfigError::Missing { document, kind, .. })
            if kind == LocationKind::Definitions
                && document == DocumentKind::Definitions.template() =>
        {
            Ok(Vec::new())
        }
        Err(error) => at_head(error.to_string()),
    }
}

/// The formatters with a `paths` glob that matches one of `staged`, in declaration order.
fn select(formatters: &[Formatter], staged: &BTreeSet<Vec<u8>>) -> Vec<Formatter> {
    let paths: Vec<String> = staged
        .iter()
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect();
    formatters
        .iter()
        .filter(|formatter| {
            formatter.paths.iter().any(|pattern| {
                let glob = Glob::new(pattern);
                paths.iter().any(|path| glob.matches(path))
            })
        })
        .cloned()
        .collect()
}

/// Every path the index adds or modifies against `HEAD`, or every staged path without `HEAD`.
fn staged_paths(top: &Path) -> Outcome<BTreeSet<Vec<u8>>> {
    let listed = git(
        top,
        &[
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--diff-filter=d",
            "--",
        ],
    )?;
    Ok(nul_split(&listed).collect())
}

/// Every path whose work-tree file differs from the index.
fn unstaged_paths(top: &Path) -> Outcome<BTreeSet<Vec<u8>>> {
    let listed = git(
        top,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--",
        ],
    )?;
    Ok(nul_split(&listed).collect())
}

/// Every unmerged path.
fn unmerged_paths(top: &Path) -> Outcome<BTreeSet<Vec<u8>>> {
    let listed = git(top, &["ls-files", "-u", "-z"])?;
    Ok(nul_split(&listed)
        .filter_map(|entry| {
            let tab = entry.iter().position(|&byte| byte == b'\t')?;
            Some(entry[tab + 1..].to_vec())
        })
        .collect())
}

/// What restoring compares a path by.
#[derive(Debug, PartialEq, Eq)]
enum State {
    /// A symbolic link, and its target.
    Link(OsString),
    /// Neither a regular file nor a link.
    Other,
    /// A regular file: its sha256 and whether its owner may execute it.
    File([u8; 32], bool),
}

/// The state of `path`, `None` when it is missing.
fn state(path: &Path) -> Outcome<Option<State>> {
    let failed =
        |err: io::Error| Failure::Unusable(format!("cannot read {}: {err}", path.display()));
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(failed(err)),
    };
    if meta.file_type().is_symlink() {
        return Ok(Some(State::Link(
            fs::read_link(path).map_err(failed)?.into_os_string(),
        )));
    }
    if !meta.is_file() {
        return Ok(Some(State::Other));
    }
    let digest = Sha256::digest(fs::read(path).map_err(failed)?);
    Ok(Some(State::File(
        digest.into(),
        meta.permissions().mode() & 0o100 != 0,
    )))
}

/// What restoring writes back for a path that is untracked or differs from the index.
#[derive(Debug)]
enum Keep {
    /// A regular file's bytes and mode.
    File(Vec<u8>, u32),
    /// A symbolic link's target.
    Link(OsString),
}

/// One recorded path: its state, and what to write back when it is untracked or differs from the
/// index; a path without it is put back from the index.
type Shot = BTreeMap<Vec<u8>, (Option<State>, Option<Keep>)>;

/// The non-ignored work-tree paths, tracked or not.
fn listed_paths(top: &Path) -> Outcome<Vec<Vec<u8>>> {
    let listed = git(top, &["ls-files", "-co", "--exclude-standard", "-z"])?;
    Ok(nul_split(&listed).collect())
}

/// Every non-ignored work-tree path outside `staged`, recorded.
fn snapshot(top: &Path, staged: &BTreeSet<Vec<u8>>) -> Outcome<Shot> {
    let tracked: BTreeSet<Vec<u8>> = nul_split(&git(top, &["ls-files", "-z"])?).collect();
    let dirty = unstaged_paths(top)?;
    let mut shot = Shot::new();
    for name in listed_paths(top)? {
        if staged.contains(&name) || shot.contains_key(&name) {
            continue;
        }
        let path = work_path(top, &name);
        let before = state(&path)?;
        let own = !tracked.contains(&name) || dirty.contains(&name);
        let keep = match &before {
            Some(State::Link(target)) if own => Some(Keep::Link(target.clone())),
            Some(State::File(..)) if own => {
                let failed = |err: io::Error| {
                    Failure::Unusable(format!("cannot read {}: {err}", path.display()))
                };
                let bytes = fs::read(&path).map_err(failed)?;
                let mode = fs::symlink_metadata(&path)
                    .map_err(failed)?
                    .permissions()
                    .mode();
                Some(Keep::File(bytes, mode))
            }
            _ => None,
        };
        shot.insert(name, (before, keep));
    }
    Ok(shot)
}

/// What [`restore`] did: the paths it put back, and those it could not put back.
#[derive(Debug, Default)]
struct Restored {
    put_back: BTreeSet<Vec<u8>>,
    failed: BTreeSet<Vec<u8>>,
}

/// Puts back what the formatters changed outside `staged`: removes the files they created, then
/// puts back the recorded paths, going on past a path it cannot put back; fails only when git
/// cannot list the work tree.
fn restore(top: &Path, staged: &BTreeSet<Vec<u8>>, shot: &Shot) -> Outcome<Restored> {
    let mut done = Restored::default();
    // the files a formatter created go first, so none stands in the way of a recorded path, as a
    // file in place of a recorded file's directory would
    for name in listed_paths(top)? {
        if staged.contains(&name) || shot.contains_key(&name) {
            continue;
        }
        let path = work_path(top, &name);
        let created = fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.file_type().is_symlink() || meta.is_file());
        if !created {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            done.put_back.insert(name);
        } else {
            done.failed.insert(name);
        }
    }
    let mut checkout = BTreeSet::new();
    for (name, (before, keep)) in shot {
        if matches!(before, Some(State::Other)) {
            continue;
        }
        let path = work_path(top, name);
        match state(&path) {
            Ok(now) if now == *before => continue,
            Ok(_) => {}
            Err(_) => {
                done.failed.insert(name.clone());
                continue;
            }
        }
        match keep {
            None if before.is_some() => {
                checkout.insert(name.clone());
            }
            _ => {
                if put_back(&path, keep.as_ref()).is_ok() {
                    done.put_back.insert(name.clone());
                } else {
                    done.failed.insert(name.clone());
                }
            }
        }
    }
    if !checkout.is_empty() {
        let mut command = Command::new("git");
        command
            .current_dir(top)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(["checkout", "--pathspec-from-file=-", "--pathspec-file-nul"]);
        match output(&mut command, Some(&nul_join(&checkout)), "git checkout") {
            Ok(_) => done.put_back.extend(checkout),
            Err(_) => done.failed.extend(checkout),
        }
    }
    Ok(done)
}

/// Writes `keep` back at `path`, removing a file or link a formatter left there, or removes
/// `path` when `keep` is `None`, for a path that did not exist. A directory in the way fails.
fn put_back(path: &Path, keep: Option<&Keep>) -> io::Result<()> {
    let now = fs::symlink_metadata(path);
    if now.as_ref().is_ok_and(|meta| meta.is_dir()) {
        return Err(io::Error::other("a formatter made it a directory"));
    }
    let Some(keep) = keep else {
        return fs::remove_file(path);
    };
    if now.is_ok() {
        fs::remove_file(path)?;
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match keep {
        Keep::Link(target) => std::os::unix::fs::symlink(target, path),
        Keep::File(bytes, mode) => {
            fs::write(path, bytes)?;
            fs::set_permissions(path, fs::Permissions::from_mode(*mode & 0o7777))
        }
    }
}

/// Runs each formatter with `sh -c` at `top`, its stdout on the process's stderr, stopping at the
/// first that fails.
fn run_formatters(top: &Path, chosen: &[Formatter], stderr: &mut impl Write) -> Outcome<()> {
    for formatter in chosen {
        let _ = writeln!(
            stderr,
            "commit: running {}: {}",
            formatter.name, formatter.command
        );
        let _ = stderr.flush();
        let out = io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null());
        let status = Command::new("sh")
            .arg("-c")
            .arg(&formatter.command)
            .current_dir(top)
            .stdin(Stdio::null())
            .stdout(out)
            .status();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                return Err(Failure::Refused(format!(
                    "formatter {} failed: {status}; nothing is committed",
                    formatter.name
                )));
            }
            Err(err) => {
                return Err(Failure::Refused(format!(
                    "formatter {} cannot run: {err}",
                    formatter.name
                )));
            }
        }
    }
    Ok(())
}

/// `git ARGS` in `dir`; its stdout.
fn git(dir: &Path, args: &[&str]) -> Outcome<Vec<u8>> {
    let mut command = Command::new("git");
    command.current_dir(dir).args(args);
    output(&mut command, None, &format!("git {}", args[0]))
}

/// Runs `command`, giving it `input` on stdin; its stdout, or a failure naming `what`.
fn output(command: &mut Command, input: Option<&[u8]>, what: &str) -> Outcome<Vec<u8>> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return unusable(format!("cannot run git: {err}")),
    };
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        // a write error shows as the command's failure
        let _ = stdin.write_all(data);
    }
    match child.wait_with_output() {
        Ok(out) if out.status.success() => Ok(out.stdout),
        Ok(out) => unusable(format!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(err) => unusable(format!("cannot run git: {err}")),
    }
}

/// `bytes` without its trailing newline.
fn trim(mut bytes: Vec<u8>) -> Vec<u8> {
    while bytes
        .last()
        .is_some_and(|&byte| byte == b'\n' || byte == b'\r')
    {
        bytes.pop();
    }
    bytes
}

/// The work-tree file of the git path `name`.
fn work_path(top: &Path, name: &[u8]) -> PathBuf {
    top.join(OsStr::from_bytes(name))
}

/// The non-empty NUL-separated entries of `data`.
fn nul_split(data: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    data.split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(<[u8]>::to_vec)
}

/// `paths`, each followed by a NUL.
fn nul_join(paths: &BTreeSet<Vec<u8>>) -> Vec<u8> {
    paths
        .iter()
        .flat_map(|path| path.iter().copied().chain([0]))
        .collect()
}

/// `paths` as one line, comma-separated.
fn listing(paths: &BTreeSet<Vec<u8>>) -> String {
    paths
        .iter()
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect::<Vec<_>>()
        .join(", ")
}
