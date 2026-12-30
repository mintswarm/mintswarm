//! `mintswarm-runner tool fact --worktree DIR end --run ID --outcome PATH`: the writer of a stage
//! run's stage-run, phase, turn and tool-call spans, harvested from its Claude Code subagent
//! transcript, `docs/architecture/metrics.md` "Run harvest".
//!
//! `--run` is the subagent's agent id (ASCII letters, digits, `-` and `_`), and `--outcome` the
//! stage's `<name>.result.json`, the `StageResult` `save-output` wrote. In order, the tool:
//!
//! 1. finds exactly one `projects/*/*/subagents/agent-<id>.jsonl` under `CLAUDE_CONFIG_DIR`
//!    when it is set and not empty, otherwise under `$HOME/.claude`, and reads the
//!    `agent-<id>.meta.json` beside it when present, for its `agentType` and `model`;
//! 2. walks the journal with [`mintswarm_proto::otlp::journal::read`], newest day first, and
//!    stops at the first day file holding a `stage_run_started` fact whose `mintswarm.run.id` is
//!    the id, taking that file's last match. Each skipped part it meets is one `fact end: <path>:
//!    skipped <reason>` line on stderr;
//! 3. reads the outcome as a `StageResult` with [`read_record`], which ignores a key that names
//!    no field, so a record an older saver wrote still reads;
//! 4. reads `metrics.activity` from `.mintswarm/config.yaml` in the job's worktree, the
//!    `--worktree` the tool requires and PATH resolves against, through
//!    [`load_repo_config`], as the project rules above the defaults of
//!    [`default_activity_rules`]; without that file there are no project rules;
//! 5. without a started record, takes the item from `<outcome dir>/../inputs/issue.md`, its
//!    `- **Issue:** #N`, `- **Kind:** K` and `- **Components:** A, B` lines, and the tracker
//!    host and repository from `git -C <worktree> remote get-url origin`, in https or ssh form;
//! 6. builds the spans with [`run_facts::build`], by the rules its docs give, as `live` from
//!    `tool` with the outcome and no label, and encodes every one with [`otlp::encode_line`]
//!    before writing any. Without a started record the stage comes from the agent type, which
//!    [`run_facts::stage_of`] reads as `msw-<stage>` or, for a per-job agent,
//!    `msw-job-<job>--<stage>`;
//! 7. appends each line through [`journal::append`], prints the run span's id with a newline and
//!    exits 0.
//!
//! Running it twice for one run writes lines with the same trace and span ids; deduplication on
//! read absorbs the repeat. Wrong arguments, no transcript or more than one, an outcome that does
//! not decode, a config that cannot be read, a missing fallback value, spans that cannot be built
//! or encoded and a journal that cannot be resolved, read or written are each one `fact end: `
//! line on stderr and exit 2. A failed write may leave the lines before it in the journal; a
//! rerun writes them again with the same ids.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use mintswarm_config::load_repo_config;
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Item, LogFact, kinds};
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_rules::activity::Rules;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::output::harvest::harvest;
use mintswarm_rules::output::read_record;
use mintswarm_rules::run_facts::{self, RunInputs};

use crate::activity::default_activity_rules;
use crate::journal::{self, JournalError};

/// The usage line.
pub const USAGE: &str =
    "usage: mintswarm-runner tool fact --worktree DIR end --run ID --outcome PATH";

/// The repository config, relative to the job's worktree.
pub const CONFIG: &str = ".mintswarm/config.yaml";

/// What `tool fact end` reads from its environment.
#[derive(Debug)]
pub struct Context {
    /// The journal directory [`journal::directory`] resolved.
    pub journal: Result<PathBuf, JournalError>,
    /// `HOME`.
    pub home: Option<OsString>,
    /// `CLAUDE_CONFIG_DIR`.
    pub claude_config_dir: Option<OsString>,
}

/// Runs the tool on `argv`, the arguments after `tool fact end`, for the job whose checkout is
/// `worktree`. `origin` writes the lines and `clock` is read under the journal's lock for each.
/// Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    context: &Context,
    worktree: &Path,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match end(argv, context, worktree, origin, clock, stderr) {
        Ok(id) => {
            let _ = writeln!(stdout, "{id}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "fact end: {unusable}");
            Err(unusable)
        }
    }
}

/// The parsed arguments.
struct Args {
    run: String,
    outcome: PathBuf,
}

fn parse_args(argv: &[OsString]) -> Result<Args, Unusable> {
    let usage = || Unusable::new(USAGE);
    let mut run = None;
    let mut outcome = None;
    let mut rest = argv.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or_else(usage)?;
        let slot = match flag.to_str() {
            Some("--run") => &mut run,
            Some("--outcome") => &mut outcome,
            _ => return Err(usage()),
        };
        if slot.replace(value.clone()).is_some() {
            return Err(usage());
        }
    }
    let (Some(run), Some(outcome)) = (run, outcome) else {
        return Err(usage());
    };
    let run = run
        .into_string()
        .ok()
        .filter(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or_else(|| Unusable::new("--run: an agent id is ASCII letters, digits, - and _"))?;
    Ok(Args {
        run,
        outcome: PathBuf::from(outcome),
    })
}

/// The run span id a run prints.
fn end(
    argv: &[OsString],
    context: &Context,
    worktree: &Path,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stderr: &mut impl Write,
) -> Result<String, Unusable> {
    let mut args = parse_args(argv)?;
    args.outcome = worktree.join(&args.outcome);
    let dir = match &context.journal {
        Ok(dir) => dir.clone(),
        Err(e) => return Err(Unusable::new(e.to_string())),
    };
    let transcript_path = find_transcript(context, &args.run)?;
    let transcript = fs::read_to_string(&transcript_path)
        .map_err(|e| Unusable::new(format!("{}: {e}", transcript_path.display())))?;
    let Meta {
        agent_type,
        model: meta_model,
        ..
    } = read_meta(&transcript_path.with_extension("meta.json"));
    let started = find_started(&dir, &args.run, stderr)?;
    let outcome_text = fs::read_to_string(&args.outcome)
        .map_err(|e| Unusable::new(format!("{}: {e}", args.outcome.display())))?;
    let outcome = read_record(&outcome_text).map_err(|e| {
        Unusable::new(format!(
            "{}: not a stage outcome: {e}",
            args.outcome.display()
        ))
    })?;
    let rules = activity_rules(worktree)?;
    let fallback_item = match started {
        Some(_) => None,
        None => Some(fallback_item(&args.outcome, worktree)?),
    };
    let inputs = RunInputs {
        run_id: args.run,
        started,
        fallback_item,
        agent_type,
        meta_model,
        outcome: Some(outcome),
        reconstructed: false,
        label: None,
        rules: &rules,
    };
    let facts = run_facts::build(&harvest(&transcript), &inputs)
        .map_err(|e| Unusable::new(format!("cannot build the spans: {e}")))?;
    let lines = facts
        .iter()
        .map(|fact| otlp::encode_line(fact, origin))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| Unusable::new(format!("cannot encode a span: {e}")))?;
    for line in &lines {
        journal::append(&dir, line, &clock).map_err(|e| Unusable::new(e.to_string()))?;
    }
    Ok(facts
        .first()
        .map(|fact| fact.span_id().to_string())
        .unwrap_or_default())
}

/// The directories under `dir`, sorted, or none when it cannot be listed.
pub(super) fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    out.sort();
    out
}

/// The transcript root: `CLAUDE_CONFIG_DIR` when it is set and not empty, otherwise
/// `$HOME/.claude`.
pub(super) fn transcript_root(context: &Context) -> Result<PathBuf, Unusable> {
    match (&context.claude_config_dir, &context.home) {
        (Some(dir), _) if !dir.is_empty() => Ok(PathBuf::from(dir)),
        (_, Some(home)) if !home.is_empty() => Ok(Path::new(home).join(".claude")),
        _ => Err(Unusable::new(
            "no transcript directory: neither CLAUDE_CONFIG_DIR nor HOME is set",
        )),
    }
}

/// The one transcript of agent `id`.
fn find_transcript(context: &Context, id: &str) -> Result<PathBuf, Unusable> {
    let root = transcript_root(context)?;
    let name = format!("agent-{id}.jsonl");
    let found: Vec<PathBuf> = subdirectories(&root.join("projects"))
        .iter()
        .flat_map(|project| subdirectories(project))
        .map(|session| session.join("subagents").join(&name))
        .filter(|path| path.is_file())
        .collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(Unusable::new(format!(
            "no transcript {name} under {}",
            root.join("projects").display()
        ))),
        _ => Err(Unusable::new(format!(
            "{} transcripts {name} under {}",
            found.len(),
            root.join("projects").display()
        ))),
    }
}

/// What a subagent's `meta.json` says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Meta {
    /// `agentType`.
    pub(super) agent_type: Option<String>,
    /// `model`.
    pub(super) model: Option<String>,
    /// `description`, the dispatch description.
    pub(super) description: Option<String>,
}

/// `agentType`, `model` and `description` of a `meta.json`, each `None` when absent, empty or
/// unreadable.
pub(super) fn read_meta(path: &Path) -> Meta {
    let value: serde_json::Value = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let field = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Meta {
        agent_type: field("agentType"),
        model: field("model"),
        description: field("description"),
    }
}

/// The run's started record: the last in the newest day file that holds one.
fn find_started(
    dir: &Path,
    id: &str,
    stderr: &mut impl Write,
) -> Result<Option<LogFact<kinds::StageRunStarted>>, Unusable> {
    let days = otlp::journal::read(dir).map_err(|e| Unusable::new(e.to_string()))?;
    for day in days {
        let day = day.map_err(|e| Unusable::new(e.to_string()))?;
        for skipped in &day.skipped {
            let _ = writeln!(
                stderr,
                "fact end: {}: skipped {}",
                skipped.path.display(),
                skipped.reason
            );
        }
        let last = day
            .into_facts()
            .into_iter()
            .rev()
            .find_map(|fact| match fact {
                Fact::StageRunStarted(log) if log.attributes.run.id == id => Some(log),
                _ => None,
            });
        if last.is_some() {
            return Ok(last);
        }
    }
    Ok(None)
}

/// The defaults below the project's `metrics.activity.rules`.
pub(super) fn activity_rules(cwd: &Path) -> Result<Rules, Unusable> {
    let defaults = default_activity_rules()
        .map_err(|e| Unusable::new(format!("the default activity rules: {e}")))?;
    let path = cwd.join(CONFIG);
    let project = match fs::read_to_string(&path) {
        Ok(text) => load_repo_config(&text)
            .map_err(|e| Unusable::new(format!("{}: {e}", path.display())))?
            .activity_rules()
            .to_vec(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(Unusable::new(format!("{}: {e}", path.display()))),
    };
    Ok(Rules::new(&defaults, &project))
}

/// The value of the `- **<label>:** ` line of `document`.
fn bullet<'a>(document: &'a str, label: &str) -> Option<&'a str> {
    let prefix = format!("- **{label}:** ");
    document
        .lines()
        .find_map(|line| line.trim_end().strip_prefix(prefix.as_str()))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The item from the job's issue document and the repository's `origin`.
fn fallback_item(outcome: &Path, cwd: &Path) -> Result<Item, Unusable> {
    let missing = |what: &str| Unusable::new(format!("no started record, and {what}"));
    let issue = outcome
        .parent()
        .unwrap_or(Path::new("."))
        .join("../inputs/issue.md");
    let document = fs::read_to_string(&issue)
        .map_err(|e| missing(&format!("{} cannot be read: {e}", issue.display())))?;
    let number: u64 = bullet(&document, "Issue")
        .and_then(|value| value.strip_prefix('#'))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| missing(&format!("{} names no issue number", issue.display())))?;
    let kind: IssueType = bullet(&document, "Kind")
        .and_then(|value| serde_json::from_value(serde_json::Value::from(value)).ok())
        .ok_or_else(|| missing(&format!("{} names no issue kind", issue.display())))?;
    let components: Vec<String> = bullet(&document, "Components")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["remote", "get-url", "origin"])
        .output()
        .map_err(|e| missing(&format!("git cannot run: {e}")))?;
    let url = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let (host, owner, repository) = output
        .status
        .success()
        .then(|| remote_repository(&url))
        .flatten()
        .ok_or_else(|| missing("the origin remote names no repository"))?;
    let key = ItemKey::new(&host, &owner, &repository, number)
        .map_err(|e| missing(&format!("no item key: {e}")))?;
    Ok(Item::new(key, kind, components))
}

/// The host, owner and repository of a remote URL: `https://[user@]host/owner/repo[.git]`,
/// `ssh://[user@]host[:port]/owner/repo[.git]` or `[user@]host:owner/repo[.git]`.
pub fn remote_repository(url: &str) -> Option<(String, String, String)> {
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("ssh://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = host.split_once(':').map_or(host, |(h, _)| h);
        (host, path)
    } else {
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (
            authority.rsplit_once('@').map_or(authority, |(_, h)| h),
            path,
        )
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repository) = path.split_once('/')?;
    if host.is_empty() || owner.is_empty() || repository.is_empty() || repository.contains('/') {
        return None;
    }
    Some((host.to_owned(), owner.to_owned(), repository.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_forms() {
        let expected = Some((
            "github.com".to_owned(),
            "mintswarm".to_owned(),
            "mintswarm".to_owned(),
        ));
        for url in [
            "https://github.com/mintswarm/mintswarm.git",
            "https://github.com/mintswarm/mintswarm",
            "https://token@github.com/mintswarm/mintswarm/",
            "ssh://git@github.com:22/mintswarm/mintswarm.git",
            "git@github.com:mintswarm/mintswarm.git",
            "github.com:mintswarm/mintswarm",
        ] {
            assert_eq!(remote_repository(url), expected, "{url}");
        }
        for url in [
            "/srv/git/repo",
            "https://github.com/mintswarm",
            "https://github.com/a/b/c",
            "",
        ] {
            assert_eq!(remote_repository(url), None, "{url}");
        }
    }

    #[test]
    fn issue_bullets() {
        let document = "# Title\n\n- **Issue:** #534\n- **Kind:** implementation\n\
                        - **Components:** api, domain\n";
        assert_eq!(bullet(document, "Issue"), Some("#534"));
        assert_eq!(bullet(document, "Components"), Some("api, domain"));
        assert_eq!(bullet(document, "Labels"), None);
    }

    #[test]
    fn arguments() {
        let parse = |argv: &[&str]| {
            let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
            parse_args(&argv).map(|a| (a.run, a.outcome))
        };
        assert!(parse(&["--run", "abc", "--outcome", "x.json"]).is_ok());
        assert!(parse(&["--outcome", "x.json", "--run", "a-b_c"]).is_ok());
        for bad in [
            &[][..],
            &["--run", "abc"],
            &["--run", "abc", "--outcome"],
            &["--run", "abc", "--run", "d", "--outcome", "x"],
            &["--run", "a/b", "--outcome", "x"],
            &["--run", "", "--outcome", "x"],
            &["--bogus", "1", "--run", "a", "--outcome", "x"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
