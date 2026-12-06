//! `mintswarm-runner [--work-dir DIR] tool corpus sync --project-setup FILE [--rebuild] [--full]`:
//! one incremental or full pass of the GitHub source into the corpus of the work directory DIR,
//! the runner directory, design #848 §7.1 and §15, under the dogfood session only. It works on
//! no job's checkout, so it refuses `--worktree`.
//!
//! FILE resolves against the current directory. Before anything is written, it checks, in
//! this order:
//!
//! 1. the arguments;
//! 2. that DIR is a directory whose every entry a runner owns (`runner_dir::is_owned`), so
//!    `runner.yaml`, the store's and the corpus's entries are accepted, and nothing else;
//! 3. that the corpus there, if any, was not filled from the plane: a GitHub sync never
//!    rebuilds a daemon's corpus, with `--rebuild` or without;
//! 4. that the embedder `runner.yaml` configures opens;
//! 5. `MSW_TOKEN`, never minted;
//! 6. the project setup FILE, whose every tracker of kind `github`, tracking and source, is
//!    synced in setup order; a tracker of any other kind is named on one stderr line and left
//!    out, and a setup with no `github` tracker is refused;
//! 7. the keeper's and the bee's logins, from their App configs.
//!
//! It then runs the pass against the corpus as it stands, or against an empty one when there is no
//! corpus, its schema version is another, or `--rebuild` is given. The pass is a full one when
//! `--full` is given, when `meta.full_pass_at` is missing, unreadable or more than 24 hours before
//! the local clock, or when `meta.trackers`, compared by key, locator (ASCII case-insensitively)
//! and role in order, is not the synced tracker list; otherwise it is incremental. An empty corpus
//! has neither, so its pass is a full one. Only then does it open the writer (rebuilding the file
//! with `--rebuild`), check that `meta.seq` is still the number the pass counted from, apply each
//! change in its own transaction and end the pass, writing the `authors` cache, `meta.trackers`
//! and, after a full pass, `meta.full_pass_at`. It prints one line naming each synced tracker with
//! its locator, the pass, the number of changes and the new `meta.seq`, exit 0. Every refusal and
//! failure is one `corpus sync: ` line on stderr and exit 2; a failed GitHub read leaves the corpus
//! as it was, and a failed change leaves the changes before it applied, which a rerun does not
//! apply again.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_domain::corpus::FactoryLogins;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::project::Tracker;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::Login;
use mintswarm_github::AppConfig;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::Context;
use crate::corpus::source::github::GitHubSource;
use crate::corpus::source::{CorpusSource, EmptyCorpus, StoredView};
use crate::corpus::store::{CorpusError, CorpusReader, CorpusWriter, SourceKind, stored_source};
use crate::corpus::trackers::SyncedTracker;
use crate::runner_dir;
use crate::tool::project_setup::record_from;
use crate::tool::tracker::{app_login, read_token};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner [--work-dir DIR] tool corpus sync --project-setup FILE [--rebuild] [--full]";

/// How old the last full pass may be before a sync makes another, in seconds.
const FULL_PASS_TTL: u64 = 24 * 60 * 60;

/// The arguments.
struct Args {
    project_setup: PathBuf,
    rebuild: bool,
    full: bool,
}

/// Runs `tool corpus sync` with the arguments after it.
pub fn run(
    argv: &[OsString],
    context: &Context<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match sync(argv, context, stderr) {
        Ok(line) => {
            let _ = writeln!(stdout, "{line}");
            Ok(Verdict::Clean)
        }
        Err(message) => {
            let _ = writeln!(stderr, "corpus sync: {message}");
            Err(Unusable::new(message))
        }
    }
}

/// `error` and its sources, each after a `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// The arguments, or the usage.
fn parse(argv: &[OsString], cwd: &Path) -> Result<Args, String> {
    let (mut project_setup, mut rebuild, mut full) = (None, false, false);
    let mut rest = argv.iter();
    while let Some(arg) = rest.next() {
        let slot = match arg.to_str() {
            Some("--project-setup") => &mut project_setup,
            Some("--rebuild") if !rebuild => {
                rebuild = true;
                continue;
            }
            Some("--full") if !full => {
                full = true;
                continue;
            }
            _ => return Err(USAGE.to_owned()),
        };
        match (slot.is_none(), rest.next()) {
            (true, Some(value)) if !value.is_empty() => *slot = Some(cwd.join(value)),
            _ => return Err(USAGE.to_owned()),
        }
    }
    match project_setup {
        Some(project_setup) => Ok(Args {
            project_setup,
            rebuild,
            full,
        }),
        None => Err(USAGE.to_owned()),
    }
}

/// Refuses a runner directory that is not one, or holds an entry a runner does not own.
fn check_dir(dir: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        format!(
            "cannot list the runner directory {}: {error}",
            dir.display()
        )
    })?;
    for entry in entries {
        let name = entry
            .map_err(|error| {
                format!(
                    "cannot list the runner directory {}: {error}",
                    dir.display()
                )
            })?
            .file_name();
        if !runner_dir::is_owned(&name) {
            return Err(format!(
                "the runner directory {} holds {}, which a runner does not own",
                dir.display(),
                name.to_string_lossy()
            ));
        }
    }
    Ok(())
}

/// Whether a sync without `--full` makes a full pass at `now`: when `full_pass_at` is missing,
/// unreadable or more than 24 hours before `now`, or when `stored`, the trackers `meta.trackers`
/// holds, is not `synced` by key, locator (ASCII case-insensitively) and role.
fn full_pass_due(
    full_pass_at: Option<&str>,
    now: u64,
    stored: &[SyncedTracker],
    synced: &[Tracker],
) -> bool {
    let stale = full_pass_at
        .and_then(parse_utc_seconds)
        .is_none_or(|at| now.saturating_sub(at) > FULL_PASS_TTL);
    let same = stored.len() == synced.len()
        && stored.iter().zip(synced).all(|(stored, synced)| {
            stored.tracker_key == synced.tracker_key
                && stored.locator.eq_ignore_ascii_case(&synced.locator)
                && stored.role == synced.role
        });
    stale || !same
}

/// The sync, returning the line to print.
fn sync(
    argv: &[OsString],
    context: &Context<'_>,
    stderr: &mut impl Write,
) -> Result<String, String> {
    if context.worktree.is_some() {
        return Err(format!(
            "sync works on the work directory, not a job's checkout, and takes no --worktree; {USAGE}"
        ));
    }
    let args = parse(argv, &context.cwd)?;
    let dir = &context.work_dir;
    check_dir(dir)?;
    let source_kind = stored_source(dir).map_err(|error| chain(&error))?;
    if source_kind.as_deref() == Some(SourceKind::Plane.as_str()) {
        return Err(format!(
            "the corpus in {} is filled from the plane, and a GitHub sync never replaces it",
            dir.display()
        ));
    }
    let mut embedder = (context.embedder)(dir)?;
    let token = read_token(context.env)?;
    let shown = args.project_setup.display().to_string();
    let record = record_from(&args.project_setup, &shown).map_err(|error| match error {
        crate::tool::project_setup::SetupError::Missing => format!("there is no {shown}"),
        other => other.to_string(),
    })?;
    let (trackers, others): (Vec<Tracker>, Vec<Tracker>) = record
        .trackers()
        .iter()
        .cloned()
        .partition(|tracker| tracker.kind == Host::Github);
    if trackers.is_empty() {
        return Err(format!("{shown} lists no tracker on github"));
    }
    if !others.is_empty() {
        let names: Vec<&str> = others
            .iter()
            .map(|other| other.tracker_key.as_str())
            .collect();
        let _ = writeln!(stderr, "corpus sync: left out: {}", names.join(", "));
    }
    let keeper = app_login(
        context.env,
        "keeper",
        "MSW_KEEPER_CONFIG",
        AppConfig::keeper_path,
    )?;
    let bee = app_login(
        context.env,
        "bee",
        "MSW_APP_CONFIG",
        AppConfig::default_path,
    )?;
    let factory = FactoryLogins {
        keeper: Some(Login(keeper)),
        bee: Some(Login(bee)),
    };
    let source = GitHubSource::new(
        context.api_base,
        token,
        &trackers,
        record.settings(),
        factory,
    )
    .map_err(|error| chain(&error))?;
    let github = source_kind.as_deref() == Some(SourceKind::GitHub.as_str());
    let view: Box<dyn StoredView> = if args.rebuild || !github {
        Box::new(EmptyCorpus)
    } else {
        match CorpusReader::open(dir) {
            Ok(reader) => Box::new(reader),
            Err(CorpusError::Missing { .. } | CorpusError::SchemaMismatch { .. }) => {
                Box::new(EmptyCorpus)
            }
            Err(error) => return Err(chain(&error)),
        }
    };
    let full = args.full
        || full_pass_due(
            view.full_pass_at()
                .map_err(|error| chain(&error))?
                .as_deref(),
            context.now,
            &view.trackers().map_err(|error| chain(&error))?,
            &trackers,
        );
    let mut source = if full { source.full_pass() } else { source };
    let seq = view.seq().map_err(|error| chain(&error))?;
    let pass = source
        .changes(seq, view.as_ref())
        .map_err(|error| chain(&error))?;
    drop(view);
    let open = if args.rebuild {
        CorpusWriter::open_rebuilt
    } else {
        CorpusWriter::open
    };
    let mut writer = open(dir, SourceKind::GitHub).map_err(|error| chain(&error))?;
    let now = writer.seq().map_err(|error| chain(&error))?;
    if now != pass.from_seq {
        return Err(format!(
            "another writer moved meta.seq from {} to {now} during the pass; nothing was applied",
            pass.from_seq
        ));
    }
    for change in &pass.changes {
        writer
            .apply(change, embedder.as_mut())
            .map_err(|error| format!("change {}: {}", change.seq(), chain(&error)))?;
    }
    writer
        .finish_pass(
            &pass.head.trackers,
            &pass.head.authors,
            pass.head.full_pass_at.as_deref(),
        )
        .map_err(|error| chain(&error))?;
    let seq = writer.seq().map_err(|error| chain(&error))?;
    let synced: Vec<String> = trackers
        .iter()
        .map(|tracker| format!("{} ({})", tracker.tracker_key, tracker.locator))
        .collect();
    Ok(format!(
        "synced {} in a {} pass: {} changes, meta.seq {seq}",
        synced.join(", "),
        if full { "full" } else { "incremental" },
        pass.changes.len()
    ))
}
