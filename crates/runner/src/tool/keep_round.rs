//! `mintswarm-runner tool keep-round`: keeps one gates or review round's documents under its
//! round number, the port of `landing/keep-round.py`.
//!
//! ```text
//! mintswarm-runner tool keep-round --worktree DIR gates N --head SHA --rounds DIR
//! mintswarm-runner tool keep-round --worktree DIR review N --head SHA --rounds DIR [--no-address]
//! mintswarm-runner tool keep-round --worktree DIR review N --head SHA --rounds DIR --merge-triage
//! ```
//!
//! The gates and review stages overwrite their documents each round, so each round is copied
//! into the job's runner state before the next one starts. N matches `[1-9][0-9]*` and fits a
//! `u32`, the round of a [`RoundRecord`]; an N above `u32::MAX` is refused, where
//! `keep-round.py` accepts any size. The options come after `kind N`, in any order, each once;
//! `--no-address` and `--merge-triage` are accepted for `review` only. The arguments are matched as bytes, and DIR
//! keeps any bytes. The job's files are relative to the job's worktree, the root `--worktree`
//! names.
//!
//! A gates round copies `.mintswarm/job/inputs/gates.json`, which is required, as
//! `gates.input.json`, and whichever of `.mintswarm/job/outputs/gates.ctrf.json` and
//! `.mintswarm/job/outputs/gates.md` exist. Either output older than the input (by its
//! modification time in nanoseconds) is left from an earlier round and refuses the round. With
//! neither output, the round holds only the input and a warning goes to stderr.
//!
//! A review round copies `.mintswarm/job/outputs/review.md`, which is required and must be UTF-8
//! with a title starting `# Review round N:`, and `.mintswarm/job/outputs/address.md` when it
//! exists, whose title must start `# Address round N:`. A document's title is its first line
//! after a leading frontmatter block, or line 1 when it has none. With `--no-address` the address
//! document is ignored entirely.
//!
//! With `--merge-triage`, the review round is a merge triage's: it copies
//! `.mintswarm/job/outputs/merge-triage.md`, which is required and must be UTF-8 with a title
//! starting `# Merge triage round N:`, and no review or address document; `--no-address` beside
//! it is redundant and accepted. Each job file is read without following a symbolic link: a link
//! or a file that is not regular is refused.
//!
//! Where rounds are kept. DIR must be absolute and not a symbolic link (a trailing `/` does not
//! hide one). DIR is resolved as `os.path.realpath` resolves it, and neither the result nor any
//! of its existing ancestors may be, by `(st_dev, st_ino)`, the job's worktree, the worktree
//! root or the main checkout (the parent of the common git directory), so a case variant, a
//! `..` spelling or a symbolic link above DIR is refused too. DIR is created, with mode 0700,
//! only when the round is kept.
//!
//! The head. SHA is the full id of the commit the round judged, and
//! `git rev-parse --verify --quiet --end-of-options SHA^{commit}` must give it back unchanged. A
//! review round's SHA must be `HEAD` or an ancestor of it. A gates round's SHA must be `HEAD`,
//! and the worktree must hold `HEAD`'s content outside `.mintswarm/job/`:
//!
//! - every blob of `HEAD`'s tree is in the worktree with the same mode, from `lstat` (a symbolic
//!   link, or a regular file executable when its owner may execute it), and the same blob id,
//!   hashed here from the file's bytes, read without following a link, or the link's target. The
//!   paths stay bytes from git's tree to the file system, and no attribute, filter, end-of-line
//!   or file-mode setting is consulted;
//! - `HEAD` holds no gitlink;
//! - against a temporary index read from `HEAD`, outside the repository, `git ls-files --others`
//!   lists no path outside `.mintswarm/job/`, with only `.gitignore` files hiding paths, so a
//!   file staged but not committed counts as untracked;
//! - in the repository's own index no entry is marked assume-unchanged or skip-worktree;
//! - every untracked path outside `.mintswarm/job/` that a `.gitignore` hides is hidden by a
//!   `.gitignore` tracked in `HEAD`, as `git check-ignore` names the deciding source, so an
//!   untracked file the file system opens as a `.gitignore`, in any spelling, cannot hide itself
//!   or the paths beside it.
//!
//! Every git command runs through the runner's neutral command builder. Before any of them reads
//! an object, a repository whose config makes it a partial clone is refused, so no missing
//! object is fetched and no configured command runs. These checks close the bypasses named
//! above over a repository the stages can write, and nothing more: they are not a proof that the
//! worktree is `HEAD`.
//!
//! The round is kept in `DIR/<kind>-<N>/` (`gates-N` or `review-N`): the files keep their names
//! and are made mode 0444, and `round.json`, a [`RoundRecord`] written as `keep-round.py` writes
//! it, records the commit and each file's sha256, sorted by name. Everything is written to
//! `DIR/.tmp-<kind>-<N>-<random>/` first, which is renamed onto the final name once that name is
//! checked absent, so a round is kept completely or not at all. A kept round is never changed.
//!
//! Exits 0 when the round is kept, printing `kept <path> at <SHA>: <names>`; 1 when
//! `DIR/<kind>-<N>` already exists, a dangling symbolic link included, changing nothing; 2 on
//! unusable input, a failing git or an I/O failure, leaving nothing at the final path. No other
//! program than git runs.

use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{RoundFile, RoundKind, RoundRecord};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::vcs::Vcs;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::json::{Style, to_file_text, to_json};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::exec::git::{Checkout, GitError, GitStore};

/// The usage line, given with every form refusal.
pub const USAGE: &str = "usage: mintswarm-runner tool keep-round --worktree DIR gates N --head SHA --rounds DIR \
                         | mintswarm-runner tool keep-round --worktree DIR review N --head SHA --rounds DIR \
                         [--no-address] \
                         | mintswarm-runner tool keep-round --worktree DIR review N --head SHA --rounds DIR \
                         --merge-triage";

/// The job directory, relative to the job's worktree, as a path prefix of git's output.
const JOB_PREFIX: &[u8] = b".mintswarm/job/";
/// A gates round's input.
const GATES_INPUT: &str = ".mintswarm/job/inputs/gates.json";
/// The stage outputs' directory.
const OUTPUTS: &str = ".mintswarm/job/outputs";
/// The name the gates input is kept under.
const GATES_INPUT_COPY: &str = "gates.input.json";
/// A gates round's outputs, each kept when it exists.
const GATES_FILES: [&str; 2] = ["gates.ctrf.json", "gates.md"];
/// The review document.
const REVIEW: &str = "review.md";
/// The address document.
const ADDRESS: &str = "address.md";
/// The merge triage document.
const MERGE_TRIAGE: &str = "merge-triage.md";
/// The record of a kept round.
const ROUND_JSON: &str = "round.json";
/// Git's mode of a symbolic link.
const SYMLINK: u32 = 0o120000;
/// Git's mode of a gitlink.
const GITLINK: u32 = 0o160000;
/// At most this many paths are named per problem.
const SHOWN: usize = 10;

/// A request to keep one round, as the command line gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Gates or review.
    pub kind: RoundKind,
    /// The round number, from 1.
    pub round: u32,
    /// The full id of the commit the round judged.
    pub head: String,
    /// Where rounds are kept, as given.
    pub rounds: PathBuf,
    /// For a review round, whether the address document is ignored.
    pub no_address: bool,
    /// For a review round, whether it keeps a merge triage instead of a review.
    pub merge_triage: bool,
}

/// A round that was kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// The round's directory.
    pub path: PathBuf,
    /// The kept files' names, `round.json` aside, sorted.
    pub names: Vec<String>,
    /// Warnings for stderr.
    pub warnings: Vec<String>,
}

/// Why a round was not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The round is already kept at this path; nothing changed. Exit 1.
    AlreadyKept(PathBuf),
    /// Unusable input, a failing git or an I/O failure. Exit 2.
    Unusable(Unusable),
}

impl From<Unusable> for Refusal {
    fn from(unusable: Unusable) -> Self {
        Refusal::Unusable(unusable)
    }
}

/// The name of a round kind, as in `round.json` and the round's directory.
fn kind_name(kind: RoundKind) -> &'static str {
    match kind {
        RoundKind::Gates => "gates",
        RoundKind::Review => "review",
    }
}

impl Request {
    /// The request `argv`, the arguments after `tool keep-round`, gives.
    pub fn parse(argv: &[OsString]) -> Result<Request, Unusable> {
        let usage = || Unusable::new(USAGE);
        let (Some(kind), Some(number)) = (argv.first(), argv.get(1)) else {
            return Err(usage());
        };
        let kind = match kind.as_bytes() {
            b"gates" => RoundKind::Gates,
            b"review" => RoundKind::Review,
            _ => return Err(usage()),
        };
        let digits = number.as_bytes();
        if !matches!(digits.first(), Some(b'1'..=b'9')) || !digits.iter().all(u8::is_ascii_digit) {
            return Err(Unusable::new(format!(
                "N must be a positive integer, got {:?}",
                number.to_string_lossy()
            )));
        }
        let round = number
            .to_str()
            .and_then(|text| text.parse::<u32>().ok())
            .ok_or_else(|| Unusable::new(format!("N must be at most {}", u32::MAX)))?;
        let (mut head, mut rounds, mut no_address, mut merge_triage) = (None, None, false, false);
        let mut rest = argv[2..].iter();
        while let Some(name) = rest.next() {
            match name.as_bytes() {
                b"--no-address" if kind == RoundKind::Review && !no_address => no_address = true,
                b"--merge-triage" if kind == RoundKind::Review && !merge_triage => {
                    merge_triage = true;
                }
                b"--head" if head.is_none() => {
                    head = Some(rest.next().ok_or_else(|| needs_value("--head"))?);
                }
                b"--rounds" if rounds.is_none() => {
                    rounds = Some(rest.next().ok_or_else(|| needs_value("--rounds"))?);
                }
                _ => return Err(usage()),
            }
        }
        let missing: Vec<&str> = [("--head", head.is_none()), ("--rounds", rounds.is_none())]
            .into_iter()
            .filter_map(|(name, missing)| missing.then_some(name))
            .collect();
        let (Some(head), Some(rounds)) = (head, rounds) else {
            return Err(Unusable::new(format!(
                "missing {}; {USAGE}",
                missing.join(", ")
            )));
        };
        let head = head
            .to_str()
            .filter(|text| full_hash(text))
            .ok_or_else(|| {
                Unusable::new(format!(
                    "--head must be a full commit hash, got {:?}",
                    head.to_string_lossy()
                ))
            })?
            .to_owned();
        Ok(Request {
            kind,
            round,
            head,
            rounds: PathBuf::from(rounds),
            no_address,
            merge_triage,
        })
    }

    /// The round's directory name, `<kind>-<N>`.
    fn name(&self) -> String {
        format!("{}-{}", kind_name(self.kind), self.round)
    }
}

/// The refusal of an option given without its value.
fn needs_value(name: &str) -> Unusable {
    Unusable::new(format!("{name} needs a value; {USAGE}"))
}

/// Whether `text` is 40 or 64 lowercase hex digits.
fn full_hash(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Runs the tool on `argv`, the arguments after `tool keep-round` exactly as given, in the
/// job's worktree `worktree`, with the time of the system clock.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    run_at(argv, worktree, SystemTime::now(), stdout, stderr)
}

/// [`run`] with `now` as the time the round is kept at. Failures to write stdout or stderr are
/// ignored.
pub fn run_at(
    argv: &[OsString],
    worktree: &Path,
    now: SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let result = Request::parse(argv)
        .map_err(Refusal::from)
        .and_then(|request| {
            keep_round(&request, worktree, now).map(|kept| (request.head.clone(), kept))
        });
    match result {
        Ok((head, kept)) => {
            for warning in &kept.warnings {
                let _ = writeln!(stderr, "keep-round: warning: {warning}");
            }
            let names = if kept.names.is_empty() {
                "no files".to_owned()
            } else {
                kept.names.join(", ")
            };
            let _ = writeln!(stdout, "kept {} at {head}: {names}", kept.path.display());
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(Refusal::AlreadyKept(path)) => {
            let _ = writeln!(
                stderr,
                "keep-round: {} already exists; a kept round is never changed",
                path.display()
            );
            Ok(Verdict::Hit)
        }
        Err(Refusal::Unusable(unusable)) => {
            let _ = writeln!(stderr, "keep-round: {unusable}");
            Err(unusable)
        }
    }
}

/// Keeps the round `request` names, for the repository whose working tree holds `cwd`, with
/// `now` as its `kept_at`.
pub fn keep_round(request: &Request, cwd: &Path, now: SystemTime) -> Result<Kept, Refusal> {
    match GitStore::checkout_promisor_key(cwd) {
        Ok(None) => {}
        Ok(Some(key)) => {
            return Err(Unusable::new(format!(
                "the repository is a partial clone (`{key}` is set): reading its objects could \
                 fetch them and run a configured command, so no round is kept here"
            ))
            .into());
        }
        Err(error) => return Err(git_failure(&error).into()),
    }
    let checkout = GitStore::open_checkout(cwd).map_err(|error| git_failure(&error))?;
    let rounds = check_rounds_location(&request.rounds, cwd, &checkout)?;
    check_head(request, &checkout)?;
    let final_path = rounds.join(request.name());
    if exists(&final_path) {
        return Err(Refusal::AlreadyKept(final_path));
    }
    let mut warnings = Vec::new();
    let files = match request.kind {
        RoundKind::Gates => gates_files(cwd, &mut warnings)?,
        RoundKind::Review if request.merge_triage => merge_triage_files(cwd, request.round)?,
        RoundKind::Review => review_files(cwd, request.round, request.no_address)?,
    };
    keep(&rounds, request, &files, now)?;
    let mut names: Vec<String> = files.iter().map(|(name, _)| name.to_string()).collect();
    names.sort();
    Ok(Kept {
        path: final_path,
        names,
        warnings,
    })
}

/// The message of a failing git or repository.
pub(crate) fn git_failure(error: &GitError) -> Unusable {
    match error {
        GitError::NotInRepository(_) => Unusable::new("not in a repository"),
        error => Unusable::new(format!("git failed: {error}")),
    }
}

/// Whether anything is at `path`, a dangling symbolic link included.
fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `--rounds DIR`, rebuilt from its components, once it is checked to be absolute, not a
/// symbolic link, and inside neither the job's worktree, the worktree nor the main checkout.
/// `landing-facts assemble` checks its `--rounds` with it too, word for word.
pub(crate) fn check_rounds_location(
    value: &Path,
    cwd: &Path,
    checkout: &Checkout,
) -> Result<PathBuf, Unusable> {
    let shown = value.display();
    if !value.is_absolute() {
        return Err(Unusable::new(format!(
            "--rounds must be an absolute path, got {shown}"
        )));
    }
    let path: PathBuf = value.components().collect();
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(Unusable::new(format!(
            "--rounds {shown} is a symbolic link"
        )));
    }
    let common = checkout.worktree_output(
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        None,
        b"",
    );
    let common = output_text(common, "rev-parse --git-common-dir")?;
    let common = Path::new(OsStr::from_bytes(common.trim_ascii_end()));
    let main = common.parent().unwrap_or(common);
    let mut identities: HashMap<(u64, u64), (&str, &Path)> = HashMap::new();
    for (name, place) in [
        ("the working directory", cwd),
        ("the worktree", checkout.top.as_path()),
        ("the main checkout", main),
    ] {
        let meta = fs::metadata(place).map_err(|error| {
            Unusable::new(format!("cannot stat {name} {}: {error}", place.display()))
        })?;
        identities
            .entry((meta.dev(), meta.ino()))
            .or_insert((name, place));
    }
    let resolved = real_path(&path);
    for candidate in resolved.ancestors() {
        // A missing ancestor is not there yet: one further up decides.
        let Ok(meta) = fs::metadata(candidate) else {
            continue;
        };
        if let Some((name, place)) = identities.get(&(meta.dev(), meta.ino())) {
            return Err(Unusable::new(format!(
                "--rounds {shown} is inside {name} {}; kept rounds live in runner state",
                place.display()
            )));
        }
    }
    Ok(path)
}

/// The most symbolic links [`real_path`] follows by their target, as the kernel's limit.
const MAX_LINKS: u32 = 40;

/// `path`, absolute, resolved as `os.path.realpath` resolves it: component by component, `..`
/// taking the parent, an existing component canonicalised, a dangling symbolic link followed by
/// its target (at most [`MAX_LINKS`] times), and a missing component appended as it is.
fn real_path(path: &Path) -> PathBuf {
    let mut links = 0;
    resolve_onto(PathBuf::from("/"), path, &mut links)
}

/// `path` resolved onto `out`, which is already resolved, counting the links followed by target.
fn resolve_onto(mut out: PathBuf, path: &Path, links: &mut u32) -> PathBuf {
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out = PathBuf::from("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                let next = out.join(name);
                out = match fs::canonicalize(&next) {
                    Ok(resolved) => resolved,
                    Err(_) => match fs::read_link(&next) {
                        Ok(target) if *links < MAX_LINKS => {
                            *links += 1;
                            resolve_onto(out, &target, links)
                        }
                        _ => next,
                    },
                };
            }
        }
    }
    out
}

/// The standard output of a git command that must succeed.
fn output_text(output: Result<Output, GitError>, what: &str) -> Result<Vec<u8>, Unusable> {
    match output {
        Ok(output) if output.status.success() => Ok(output.stdout),
        Ok(_) => Err(Unusable::new(format!("git {what} failed"))),
        Err(error) => Err(git_failure(&error)),
    }
}

/// Checks that the request's head is a commit a round of its kind can have judged.
fn check_head(request: &Request, checkout: &Checkout) -> Result<(), Unusable> {
    let head = &request.head;
    let spec = format!("{head}^{{commit}}");
    let output = checkout
        .worktree_output(
            [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &spec,
            ],
            None,
            b"",
        )
        .map_err(|error| git_failure(&error))?;
    if !output.status.success() || output.stdout.trim_ascii_end() != head.as_bytes() {
        return Err(Unusable::new(format!(
            "--head {head} is not a commit of this repository"
        )));
    }
    match request.kind {
        RoundKind::Review => {
            let output = checkout
                .worktree_output(["merge-base", "--is-ancestor", head, "HEAD"], None, b"")
                .map_err(|error| git_failure(&error))?;
            if !output.status.success() {
                return Err(Unusable::new(format!(
                    "--head {head} is not HEAD or an ancestor of it"
                )));
            }
            Ok(())
        }
        RoundKind::Gates => {
            let current = checkout.head.as_ref().map_or("", |id| id.0.as_str());
            if current != head {
                return Err(Unusable::new(format!(
                    "--head {head} is not HEAD {current}: a gates round is kept at the commit it \
                     ran on"
                )));
            }
            check_worktree(checkout, head)
        }
    }
}

/// Refuses a worktree whose content can differ from `head` outside `.mintswarm/job/`.
fn check_worktree(checkout: &Checkout, head: &str) -> Result<(), Unusable> {
    let scratch = tempfile::Builder::new()
        .prefix("msw-keep-round-")
        .tempdir()
        .map_err(|error| Unusable::new(format!("cannot make a temporary index: {error}")))?;
    let index = scratch.path().join("index");
    records(checkout, &["read-tree", head], Some(&index), b"")?;
    let problems = worktree_problems(checkout, head, &index)?;
    if problems.is_empty() {
        return Ok(());
    }
    Err(Unusable::new(format!(
        "the worktree can differ from HEAD outside .mintswarm/job/, so HEAD is not what the gates \
         ran on: {}",
        problems.join("; ")
    )))
}

/// The NUL-separated records of a git command in the work tree, which must succeed.
fn records(
    checkout: &Checkout,
    args: &[&str],
    index: Option<&Path>,
    input: &[u8],
) -> Result<Vec<Vec<u8>>, Unusable> {
    let out = output_text(checkout.worktree_output(args, index, input), args[0])?;
    Ok(split_records(&out))
}

/// NUL-terminated records.
fn split_records(out: &[u8]) -> Vec<Vec<u8>> {
    let out = out.strip_suffix(b"\0").unwrap_or(out);
    if out.is_empty() {
        return Vec::new();
    }
    out.split(|&byte| byte == 0).map(<[u8]>::to_vec).collect()
}

/// At most [`SHOWN`] of `paths`, sorted and distinct, as text.
fn shown(paths: impl IntoIterator<Item = Vec<u8>>) -> String {
    let paths: BTreeSet<Vec<u8>> = paths.into_iter().collect();
    paths
        .iter()
        .take(SHOWN)
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect::<Vec<_>>()
        .join(", ")
}

/// What makes the worktree differ from `head`; `index` is a fresh index read from it.
fn worktree_problems(
    checkout: &Checkout,
    head: &str,
    index: &Path,
) -> Result<Vec<String>, Unusable> {
    let mut problems = Vec::new();
    let (mut changed, gitlinks) = head_differences(checkout, head)?;
    if !gitlinks.is_empty() {
        problems.push(format!(
            "HEAD holds submodules (gitlinks), whose content is not checked: {}",
            shown(gitlinks)
        ));
    }
    let others = [
        "ls-files",
        "--others",
        "-z",
        "--exclude-per-directory=.gitignore",
    ];
    changed.extend(
        records(checkout, &others, Some(index), b"")?
            .into_iter()
            .filter(|path| !path.starts_with(JOB_PREFIX)),
    );
    if !changed.is_empty() {
        problems.push(format!("changed or untracked paths: {}", shown(changed)));
    }
    // In the repository's own index, assume-unchanged shows as a lower-case tag, skip-worktree
    // as `S` (`s` when both).
    let flagged: Vec<Vec<u8>> = records(checkout, &["ls-files", "-v", "-z"], None, b"")?
        .into_iter()
        .filter(|record| {
            record
                .first()
                .is_some_and(|tag| tag.is_ascii_lowercase() || *tag == b'S')
        })
        .map(|record| record.get(2..).unwrap_or_default().to_vec())
        .collect();
    if !flagged.is_empty() {
        problems.push(format!(
            "index entries marked assume-unchanged or skip-worktree: {}",
            shown(flagged)
        ));
    }
    let ignored = [
        "ls-files",
        "--others",
        "--ignored",
        "-z",
        "--exclude-per-directory=.gitignore",
    ];
    // Not selected by name: on a case-insensitive file system git opens `sub/.GITIGNORE` as
    // `sub/.gitignore`, so every ignored path is checked for the source that hides it.
    let ignored: Vec<Vec<u8>> = records(checkout, &ignored, Some(index), b"")?
        .into_iter()
        .filter(|path| !path.starts_with(JOB_PREFIX))
        .collect();
    if !ignored.is_empty() {
        let tracked: BTreeSet<Vec<u8>> = records(checkout, &["ls-files", "-z"], Some(index), b"")?
            .into_iter()
            .collect();
        let input: Vec<u8> = ignored
            .iter()
            .flat_map(|path| path.iter().copied().chain([0]))
            .collect();
        let output = checkout
            .check_ignore(&input)
            .map_err(|error| git_failure(&error))?;
        let fields = split_records(&output.stdout);
        if !matches!(output.status.code(), Some(0 | 1)) || !fields.len().is_multiple_of(4) {
            return Err(Unusable::new("git check-ignore failed"));
        }
        // With `--non-matching`, a path no pattern decides has an empty source, which no tracked
        // file is.
        let reported: BTreeSet<&[u8]> = fields.chunks(4).map(|group| group[3].as_slice()).collect();
        let hiding: Vec<Vec<u8>> = fields
            .chunks(4)
            .filter(|group| !tracked.contains(&group[0]))
            .map(|group| group[3].clone())
            .chain(
                ignored
                    .iter()
                    .filter(|path| !reported.contains(path.as_slice()))
                    .cloned(),
            )
            .collect();
        if !hiding.is_empty() {
            problems.push(format!(
                "untracked paths hidden by something other than a tracked .gitignore: {}",
                shown(hiding)
            ));
        }
    }
    Ok(problems)
}

/// Paths as git's bytes.
type Paths = Vec<Vec<u8>>;

/// The paths of `head` whose worktree content or mode differs, and its gitlinks.
fn head_differences(checkout: &Checkout, head: &str) -> Result<(Paths, Paths), Unusable> {
    let store = &checkout.store;
    let entries = store
        .list_tree(&RevId(head.to_owned()))
        .map_err(|error| git_failure(&error))?;
    let sha256 = store.object_format() == "sha256";
    let (mut changed, mut gitlinks) = (Vec::new(), Vec::new());
    for entry in entries {
        let path = entry.path.0;
        if entry.mode == GITLINK {
            gitlinks.push(path);
            continue;
        }
        let on_disk = checkout.top.join(OsStr::from_bytes(&path));
        let same = worktree_mode(&on_disk) == Some(entry.mode)
            && worktree_content(&on_disk, entry.mode)
                .is_some_and(|content| blob_id(sha256, &content) == entry.blob.0);
        if !same {
            changed.push(path);
        }
    }
    Ok((changed, gitlinks))
}

/// The mode git would record for the file at `path`, from `lstat`; `None` when it is neither a
/// regular file nor a symbolic link, or is missing.
fn worktree_mode(path: &Path) -> Option<u32> {
    let meta = fs::symlink_metadata(path).ok()?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        Some(SYMLINK)
    } else if kind.is_file() {
        Some(if meta.mode() & 0o100 != 0 {
            0o100755
        } else {
            0o100644
        })
    } else {
        None
    }
}

/// The bytes git would store for `path`: a symbolic link's target, or a file's content read
/// without following a link.
fn worktree_content(path: &Path, mode: u32) -> Option<Vec<u8>> {
    if mode == SYMLINK {
        return fs::read_link(path)
            .ok()
            .map(|target| target.into_os_string().into_vec());
    }
    read_no_follow(path).ok()
}

/// The id git gives a blob holding `content`, in SHA-256 or SHA-1.
fn blob_id(sha256: bool, content: &[u8]) -> String {
    let header = format!("blob {}\0", content.len());
    if sha256 {
        hex(&Sha256::new()
            .chain_update(header)
            .chain_update(content)
            .finalize())
    } else {
        hex(&Sha1::new()
            .chain_update(header)
            .chain_update(content)
            .finalize())
    }
}

/// Lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A file's content, opened without following a symbolic link.
fn read_no_follow(path: &Path) -> std::io::Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags};
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut content = Vec::new();
    File::from(fd).read_to_end(&mut content)?;
    Ok(content)
}

/// A job file, given relative to `cwd` as `rel`: its metadata when it is a regular file, `None`
/// when it is absent; a symbolic link or anything else is unusable.
fn job_file(cwd: &Path, rel: &str) -> Result<Option<fs::Metadata>, Unusable> {
    match fs::symlink_metadata(cwd.join(rel)) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(Unusable::new(format!("{rel} is a symbolic link")))
        }
        Ok(meta) if !meta.is_file() => Err(Unusable::new(format!("{rel} is not a regular file"))),
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Unusable::new(format!("cannot stat {rel}: {error}"))),
    }
}

/// A job file's content.
fn read_job_file(cwd: &Path, rel: &str) -> Result<Vec<u8>, Unusable> {
    read_no_follow(&cwd.join(rel))
        .map_err(|error| Unusable::new(format!("cannot read {rel}: {error}")))
}

/// A file's modification time in nanoseconds.
fn mtime_ns(meta: &fs::Metadata) -> i128 {
    i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
}

/// The files of a gates round, by kept name.
fn gates_files(
    cwd: &Path,
    warnings: &mut Vec<String>,
) -> Result<Vec<(&'static str, Vec<u8>)>, Unusable> {
    let Some(input) = job_file(cwd, GATES_INPUT)? else {
        return Err(Unusable::new(format!(
            "{GATES_INPUT} is missing: no gates round is under way"
        )));
    };
    let started = mtime_ns(&input);
    let mut files = vec![(GATES_INPUT_COPY, read_job_file(cwd, GATES_INPUT)?)];
    for name in GATES_FILES {
        let rel = format!("{OUTPUTS}/{name}");
        let Some(meta) = job_file(cwd, &rel)? else {
            continue;
        };
        if mtime_ns(&meta) < started {
            return Err(Unusable::new(format!(
                "stale {rel}: it is older than {GATES_INPUT}"
            )));
        }
        files.push((name, read_job_file(cwd, &rel)?));
    }
    if files.len() == 1 {
        warnings.push(format!(
            "neither {} exists; keeping a gates round with only its input",
            GATES_FILES.join(" nor ")
        ));
    }
    Ok(files)
}

/// The title of a document, which must be UTF-8: the first line after a leading frontmatter
/// block, or line 1 when there is none.
fn title<'a>(data: &'a [u8], rel: &str) -> Result<&'a str, Unusable> {
    let text = std::str::from_utf8(data)
        .map_err(|error| Unusable::new(format!("{rel} is not UTF-8: {error}")))?;
    let body = mintswarm_rules::frontmatter::split(text).map_or(text, |(_, body)| body);
    Ok(body.split('\n').next().unwrap_or_default())
}

/// The files of review round `round`, by kept name.
fn review_files(
    cwd: &Path,
    round: u32,
    no_address: bool,
) -> Result<Vec<(&'static str, Vec<u8>)>, Unusable> {
    let review = format!("{OUTPUTS}/{REVIEW}");
    if job_file(cwd, &review)?.is_none() {
        return Err(Unusable::new(format!("{review} is missing")));
    }
    let data = read_job_file(cwd, &review)?;
    let expected = format!("# Review round {round}:");
    if !title(&data, &review)?.starts_with(&expected) {
        return Err(Unusable::new(format!(
            "{review} is not titled '{expected}'"
        )));
    }
    let mut files = vec![(REVIEW, data)];
    let address = format!("{OUTPUTS}/{ADDRESS}");
    if !no_address && job_file(cwd, &address)?.is_some() {
        let data = read_job_file(cwd, &address)?;
        let expected = format!("# Address round {round}:");
        if !title(&data, &address)?.starts_with(&expected) {
            return Err(Unusable::new(format!(
                "{address} is not titled '{expected}'; give --no-address when this review round \
                 has no address"
            )));
        }
        files.push((ADDRESS, data));
    }
    Ok(files)
}

/// A merge triage round's file: the triage document, required, with its title checked.
fn merge_triage_files(cwd: &Path, round: u32) -> Result<Vec<(&'static str, Vec<u8>)>, Unusable> {
    let triage = format!("{OUTPUTS}/{MERGE_TRIAGE}");
    if job_file(cwd, &triage)?.is_none() {
        return Err(Unusable::new(format!("{triage} is missing")));
    }
    let data = read_job_file(cwd, &triage)?;
    let expected = format!("# Merge triage round {round}:");
    if !title(&data, &triage)?.starts_with(&expected) {
        return Err(Unusable::new(format!(
            "{triage} is not titled '{expected}'"
        )));
    }
    Ok(vec![(MERGE_TRIAGE, data)])
}

/// Writes `data` to a new file at `path`, synced, and makes it read-only.
fn write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::set_permissions(path, Permissions::from_mode(0o444))
}

/// The bytes of the round's `round.json`.
fn round_json(
    request: &Request,
    files: &[(&str, Vec<u8>)],
    now: SystemTime,
) -> Result<Vec<u8>, Unusable> {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Unusable::new("the clock is before 1970"))?
        .as_secs();
    let mut kept: Vec<RoundFile> = files
        .iter()
        .map(|(name, data)| RoundFile {
            name: (*name).to_owned(),
            sha256: hex(&Sha256::digest(data)),
        })
        .collect();
    kept.sort_by(|a, b| a.name.cmp(&b.name));
    let record = RoundRecord {
        tool: RoundRecord::TOOL.to_owned(),
        version: RoundRecord::VERSION,
        kind: request.kind,
        round: request.round,
        head: RevId(request.head.clone()),
        kept_at: format_utc_seconds(secs),
        files: kept,
    };
    let tree = to_json(&record)
        .map_err(|error| Unusable::new(format!("cannot write {ROUND_JSON}: {error}")))?;
    Ok(to_file_text(&tree, Style::DISK_ASCII).into_bytes())
}

/// Writes the round into a temporary directory in `rounds` and renames it onto its final name.
fn keep(
    rounds: &Path,
    request: &Request,
    files: &[(&str, Vec<u8>)],
    now: SystemTime,
) -> Result<(), Refusal> {
    let final_path = rounds.join(request.name());
    let record = round_json(request, files, now)?;
    let io = |error: std::io::Error| {
        Refusal::Unusable(Unusable::new(format!(
            "cannot keep {}: {error}",
            final_path.display()
        )))
    };
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(rounds)
        .map_err(|error| Unusable::new(format!("cannot create {}: {error}", rounds.display())))?;
    let tmp = tempfile::Builder::new()
        .prefix(&format!(".tmp-{}-", request.name()))
        .tempdir_in(rounds)
        .map_err(|error| {
            Unusable::new(format!(
                "cannot create a temporary directory in {}: {error}",
                rounds.display()
            ))
        })?;
    // On any return before the rename, dropping `tmp` removes it.
    for (name, data) in files {
        write_file(&tmp.path().join(name), data).map_err(io)?;
    }
    write_file(&tmp.path().join(ROUND_JSON), &record).map_err(io)?;
    fs::set_permissions(tmp.path(), Permissions::from_mode(0o755)).map_err(io)?;
    if exists(&final_path) {
        return Err(Refusal::AlreadyKept(final_path));
    }
    if let Err(error) = fs::rename(tmp.path(), &final_path) {
        if exists(&final_path) {
            return Err(Refusal::AlreadyKept(final_path));
        }
        return Err(io(error));
    }
    // Renamed away: nothing is left at the temporary path to remove.
    let _ = tmp.keep();
    Ok(())
}
