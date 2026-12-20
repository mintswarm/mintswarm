//! `mintswarm-runner tool landing-facts`, the port of `landing/collect-facts.py`: `fetch` saves a
//! pull request's GitHub pages, and `assemble` builds `.mintswarm/job/inputs/landing/facts.json`
//! from those saved pages, the kept rounds and the session's arguments.
//!
//! ```text
//! mintswarm-runner tool landing-facts --worktree DIR fetch --repo OWNER/NAME --pr N --issue N --head SHA
//!     [--out DIR]
//! mintswarm-runner tool landing-facts --worktree DIR assemble --responses DIR --pr N --issue N --head REF
//!     --base REF --approver LOGIN --approved-at TIME [--approval-url URL] [--approval-id ID]
//!     [--decision PATH] [--kickoff-floor PATH] [--assessment PATH] --rounds DIR
//! ```
//!
//! `fetch` is handed over before anything else, so it is the only command line that leaves the
//! facts file alone; its contract is in its own module. Every other command line, `assemble`, no
//! subcommand or an unknown one, first deletes a stale facts file, and a missing or unknown
//! subcommand is refused with both usage lines.
//!
//! For `assemble`, the rules are [`mintswarm_rules::landing_facts`]'s; this tool does the file
//! and git work. Paths are relative to the job's worktree, the root `--worktree` names. It first
//! deletes a stale facts file, then checks the arguments, which must be UTF-8, with
//! [`Args::parse`](mintswarm_rules::landing_facts::Args::parse). It reads the
//! `--decision`, `--kickoff-floor` and `--assessment` files without following a symbolic link,
//! and resolves `--head` and `--base` with
//! `git rev-parse --verify --quiet --end-of-options REF^{commit}`. It reads the responses
//! directory's `*.json` entries. `--rounds DIR` is checked by `keep-round`'s own check, with its
//! wording: absolute, not a symbolic link, and inside neither the job's worktree, the worktree
//! nor the main checkout by identity. DIR must be a directory, and each round's entries are read.
//!
//! The keeper's checks come from the `tracker.actions.merge` row of the definitions location's
//! config file. The file's path is the one the setup file
//! ([`SETUP_FILE`](mintswarm_config::SETUP_FILE)) at `--base` names, as `config_at` takes it for
//! the other tools; the setup file and the config file are both read at `--base`, never from the
//! worktree, and the config file is loaded by [`load_repo_config`], as the merge guard loads it.
//! Its `apps` and `required_checks` go to [`assemble`], which leaves out the check runs of those
//! Apps whose names the list does not hold. The same config's `tracker.ingest.trusted.authors` are
//! the logins whose steers [`assemble`] marks as trusted beside those of the people whose saved
//! role can write to the repository. A
//! setup file that is missing or unusable at the base,
//! no config file at the base, or one that does not load, is refused.
//!
//! The keeper's config is read only when [`assemble`] meets a counted bot item with the steer
//! marker: from `MSW_KEEPER_CONFIG` when it is set and not empty, else from the keeper's path under
//! `HOME`, by [`AppConfig::load`], and its slug must match `[A-Za-z0-9-]+`. The keeper's login is
//! then `<slug>[bot]`.
//!
//! The facts are written to a temporary file beside the facts file and renamed onto it.
//! `assemble` exits 0 when written, printing one `facts: ` line, and 2 on any unusable input,
//! leaving no facts file, with one `landing-facts: ` line on stderr. No other program than git
//! runs.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_config::{Action, RepoConfig, load_repo_config};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_github::AppConfig;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::io_phrase::{read_phrase, write_phrase};
use mintswarm_rules::landing_facts::{
    Args, Entry, FACTS, Inputs, KeptRounds, Refusal, Responses, RoundEntry, USAGE, assemble,
    facts_text, summary,
};
use mintswarm_rules::py::repr_str;

use super::atomic_write;
use super::changed::failure;
use super::keep_round::{check_rounds_location, git_failure};
use super::plan_floor::remove_stale;
use super::project_setup::{config_file_under, record_at};
use super::push::Lookup;
use crate::exec::git::{Checkout, GitStore};

mod fetch;

pub use fetch::{FETCH_USAGE, RESPONSES};

/// The variable that names the keeper's config.
pub const KEEPER_CONFIG_VAR: &str = "MSW_KEEPER_CONFIG";

/// Runs the tool on `argv`, the arguments after `tool landing-facts` exactly as given, in the
/// job's worktree `worktree`, with the environment `env` and, for `fetch`, GitHub at `api_base`.
/// Failures to write stdout or stderr are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    env: Lookup<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    if let Some((command, rest)) = argv.split_first()
        && command == "fetch"
    {
        return fetch::fetch(rest, worktree, env, api_base, stdout, stderr);
    }
    match facts(argv, worktree, env) {
        Ok(line) => {
            let _ = writeln!(stdout, "{line}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "landing-facts: {unusable}");
            Err(unusable)
        }
    }
}

/// Writes the facts; the line to print.
fn facts(argv: &[OsString], cwd: &Path, env: Lookup<'_>) -> Result<String, Unusable> {
    // a stale facts file goes first, whatever else is wrong with the command line
    if !remove_stale(cwd, FACTS) {
        return Err(Unusable::new(format!("cannot delete the stale {FACTS}")));
    }
    let Some((command, rest)) = argv.split_first() else {
        return Err(both_usages());
    };
    if command.as_os_str() != "assemble" {
        return Err(both_usages());
    }
    let operands = rest
        .iter()
        .map(|operand| {
            operand.to_str().map(str::to_owned).ok_or_else(|| {
                Unusable::new(format!(
                    "the argument {} is not UTF-8 text",
                    repr_str(&operand.to_string_lossy())
                ))
            })
        })
        .collect::<Result<Vec<String>, Unusable>>()?;
    let args = Args::parse(&operands)?;
    let decision = read_option(cwd, args.decision.as_deref())?;
    let kickoff_floor = read_option(cwd, args.kickoff_floor.as_deref())?;
    let assessment = read_option(cwd, args.assessment.as_deref())?;
    let checkout = GitStore::open_checkout(cwd).map_err(|error| git_failure(&error))?;
    let head = resolve(&checkout, &args.head, "--head")?;
    let base = resolve(&checkout, &args.base, "--base")?;
    let responses = read_responses(cwd, &args.responses)?;
    let rounds_dir = check_rounds_location(Path::new(&args.rounds), cwd, &checkout)?;
    let rounds = read_rounds(&rounds_dir, &args.rounds)?;
    let config = base_config(&checkout, &base)?;
    let merge = config.actions().get(Action::Merge);
    let mut inputs = Inputs {
        args: &args,
        head: &head,
        base: &base,
        responses: &responses,
        rounds: &rounds,
        decision: decision.as_deref(),
        kickoff_floor: kickoff_floor.as_deref(),
        assessment: assessment.as_deref(),
        keeper: None,
        keeper_apps: &merge.apps,
        required_checks: &merge.required_checks,
        trusted_authors: &config.trust().authors,
    };
    let record = match assemble(&inputs) {
        Ok(record) => record,
        Err(Refusal::Unusable(unusable)) => return Err(unusable),
        Err(Refusal::NeedsKeeper) => {
            let keeper = keeper_login(env)?;
            inputs.keeper = Some(&keeper);
            match assemble(&inputs) {
                Ok(record) => record,
                Err(Refusal::Unusable(unusable)) => return Err(unusable),
                Err(Refusal::NeedsKeeper) => {
                    return Err(Unusable::new("the keeper's login was not taken"));
                }
            }
        }
    };
    let text = facts_text(&record)?;
    atomic_write::write(&cwd.join(FACTS), text.as_bytes()).map_err(|error| {
        Unusable::new(format!(
            "cannot write {FACTS}: {}",
            write_phrase(error.kind())
        ))
    })?;
    Ok(summary(&record, FACTS))
}

/// The refusal of a missing or unknown subcommand: both usage lines, on one line.
fn both_usages() -> Unusable {
    Unusable::new(format!("{USAGE}; {FETCH_USAGE}"))
}

/// The full commit id `reference` names, `name` being its option.
fn resolve(checkout: &Checkout, reference: &str, name: &str) -> Result<String, Unusable> {
    let spec = format!("{reference}^{{commit}}");
    let output = checkout
        .worktree_output(
            [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                spec.as_str(),
            ],
            None,
            b"",
        )
        .map_err(|error| git_failure(&error))?;
    let commit = String::from_utf8_lossy(output.stdout.trim_ascii()).into_owned();
    let full = matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !output.status.success() || !full {
        return Err(Unusable::new(format!(
            "{name} {} does not resolve to a commit",
            repr_str(reference)
        )));
    }
    Ok(commit)
}

/// The definitions location's config file, at the path the setup file at the commit `base` names
/// and with its bytes at `base`, loaded by [`load_repo_config`].
fn base_config(checkout: &Checkout, base: &str) -> Result<RepoConfig, Unusable> {
    let base = RevId(base.to_owned());
    let at = "the base";
    let record =
        record_at(&checkout.store, &base, at).map_err(|error| Unusable::new(error.at(at)))?;
    let path = config_file_under(&record.definitions().path);
    let bytes = checkout
        .store
        .read_blob(&base, &RepoPath(path.as_bytes().to_vec()))
        .map_err(|error| failure(&error))?
        .ok_or_else(|| Unusable::new(format!("no {path} at the base")))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("{path} at the base: not UTF-8 text")))?;
    load_repo_config(&text).map_err(|error| Unusable::new(format!("{path} at the base: {error}")))
}

/// The bytes of the file at `path` under `cwd`, when given, read without following a symbolic
/// link.
fn read_option(cwd: &Path, path: Option<&str>) -> Result<Option<Vec<u8>>, Unusable> {
    let Some(path) = path else {
        return Ok(None);
    };
    match read_entry(&cwd.join(path)) {
        Entry::Bytes(bytes) => Ok(Some(bytes)),
        Entry::Symlink => Err(Unusable::new(format!("{path} is a symbolic link"))),
        Entry::Other => Err(Unusable::new(format!(
            "cannot read {path}: not a regular file"
        ))),
        Entry::Unreadable(why) => Err(Unusable::new(format!("cannot read {path}: {why}"))),
    }
}

/// The entry at `path`, without following a symbolic link.
fn read_entry(path: &Path) -> Entry {
    match fs::symlink_metadata(path) {
        Err(error) => Entry::Unreadable(read_phrase(error.kind()).to_owned()),
        Ok(meta) if meta.file_type().is_symlink() => Entry::Symlink,
        Ok(meta) if !meta.is_file() => Entry::Other,
        Ok(_) => match fs::read(path) {
            Ok(bytes) => Entry::Bytes(bytes),
            Err(error) => Entry::Unreadable(read_phrase(error.kind()).to_owned()),
        },
    }
}

/// The names and paths of the entries of `dir`.
fn list(dir: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    fs::read_dir(dir)?
        .map(|entry| {
            entry.map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    entry.path(),
                )
            })
        })
        .collect()
}

/// The saved pages: the `*.json` entries of the responses directory `dir` under `cwd`.
fn read_responses(cwd: &Path, dir: &str) -> Result<Responses, Unusable> {
    let entries = list(&cwd.join(dir)).map_err(|error| {
        Unusable::new(format!(
            "cannot list the responses {dir}: {}",
            read_phrase(error.kind())
        ))
    })?;
    Ok(Responses {
        dir: dir.to_owned(),
        entries: entries
            .into_iter()
            .filter(|(name, _)| name.ends_with(".json"))
            .map(|(name, path)| (name, read_entry(&path)))
            .collect(),
    })
}

/// The kept rounds under `path`, a directory and not a symbolic link, `shown` as given.
fn read_rounds(path: &Path, shown: &str) -> Result<KeptRounds, Unusable> {
    let is_dir = fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir());
    if !is_dir {
        return Err(Unusable::new(format!(
            "{shown} is not a directory of kept rounds"
        )));
    }
    let entries = list(path).map_err(|error| {
        Unusable::new(format!(
            "cannot list {shown}: {}",
            read_phrase(error.kind())
        ))
    })?;
    let mut rounds = BTreeMap::new();
    for (name, entry_path) in entries {
        let is_dir = fs::symlink_metadata(&entry_path).is_ok_and(|meta| meta.file_type().is_dir());
        let entry = if name.starts_with('.') || !is_dir {
            RoundEntry::NotDir
        } else {
            match list(&entry_path) {
                Ok(files) => RoundEntry::Dir(
                    files
                        .into_iter()
                        .map(|(file, file_path)| (file, read_entry(&file_path)))
                        .collect(),
                ),
                Err(error) => RoundEntry::Unlistable(read_phrase(error.kind()).to_owned()),
            }
        };
        rounds.insert(name, entry);
    }
    Ok(KeptRounds {
        dir: shown.to_owned(),
        entries: rounds,
    })
}

/// The keeper's bot login, `<slug>[bot]`, from its config.
fn keeper_login(env: Lookup<'_>) -> Result<String, Unusable> {
    let path = match env(KEEPER_CONFIG_VAR).filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            let home = env("HOME").filter(|value| !value.is_empty()).ok_or_else(|| {
                Unusable::new(format!(
                    "cannot find the keeper's config: neither {KEEPER_CONFIG_VAR} nor HOME is set"
                ))
            })?;
            AppConfig::keeper_path(Path::new(&home))
        }
    };
    let config = AppConfig::load(&path).map_err(|error| {
        Unusable::new(format!(
            "cannot read the keeper's config {}: {error} (see \
             .mintswarm/dogfood/github/README.md, Roles)",
            path.display()
        ))
    })?;
    let slug = &config.slug;
    let usable = !slug.is_empty()
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if !usable {
        return Err(Unusable::new(format!(
            "the keeper's config {} has no usable slug ({}; see \
             .mintswarm/dogfood/github/README.md, Roles)",
            path.display(),
            repr_str(slug)
        )));
    }
    Ok(config.bot_login().0)
}
