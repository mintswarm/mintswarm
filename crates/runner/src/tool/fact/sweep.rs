//! `mintswarm-runner tool fact --worktree DIR sweep --repo OWNER/NAME --base COMMIT [--since
//! DATE]`: the fact sweep, which writes a reconstructed stage run for each eligible Claude Code
//! subagent run with no end in the fact journal, `docs/architecture/metrics.md` "Fact sweep".
//!
//! `DATE` is `YYYY-MM-DD`, read as UTC midnight, or an RFC 3339 time. In order, the tool:
//!
//! 1. reads the journal once with [`mintswarm_proto::otlp::journal::read`] into an index: per
//!    run id the started record `tool fact end` would take (the newest day file's last), and the
//!    set of run ids that already have a `stage_run` span. Each skipped part is one `fact sweep:
//!    <path>: skipped <reason>` line on stderr;
//! 2. lists every `projects/*/*/subagents/agent-<id>.jsonl` under the transcript root
//!    (`CLAUDE_CONFIG_DIR` when set and not empty, otherwise `$HOME/.claude`), the id taken from
//!    the file name, and skips an id that is no agent id (ASCII letters, digits, `-` and `_`);
//! 3. **ended runs:** skips, silently, a run whose id has a `stage_run` span;
//! 4. **`--since`:** drops a file whose modification time is before `--since` before reading it,
//!    then harvests the rest and drops one whose last timestamp is before `--since`;
//! 5. **eligibility:** keeps a transcript only when its last timestamp is at least 60 minutes
//!    before the clock, or the harvest's `final_reply` holds: its last `assistant` or `user`
//!    record is an assistant record with `stop_reason` `end_turn` and no `tool_use` block.
//!    Nothing in the parent session makes a run eligible: a background dispatch's `tool_result`
//!    arrives at launch, while the agent still runs;
//! 6. **started runs:** builds a run that has a started record as `reconstructed` from
//!    `transcript`, with no outcome, so outcome `unknown` and the gap `outcome_unknown`;
//! 7. **runs without a started record** are considered only from a project directory whose name
//!    is a worktree path of the repository, as `git -C <worktree> worktree list --porcelain`
//!    gives it, with every character that is not an ASCII letter or digit replaced by `-`. Their
//!    dispatch label is read from `meta.json`'s `description`, otherwise from the parent session
//!    `projects/<p>/<session>.jsonl`, read once per session: the `input.description` of the
//!    `Agent` or `Task` `tool_use` whose `tool_result` record carries `toolUseResult.agentId`
//!    equal to the id. Either is read as `<stage>:<issue>` at the description's start, with an
//!    optional `#` before the number and an optional `msw-` before the stage. Without a label,
//!    the stage comes from the agent type ([`run_facts::agent_stage_name`]) and the issue from
//!    the first `.mintswarm/worktrees/<name>` path in the first user record whose name holds
//!    `-<N>-` or ends in `-<N>`, and the label is marked inferred;
//! 8. reads, for each distinct issue of those runs, the item once through [`item::base_config`]
//!    at `--base` and [`item::read`] with `MSW_TOKEN`;
//! 9. builds every run's spans with [`run_facts::build`], encodes them all with
//!    [`otlp::encode_line`], then appends them through [`journal::append`], each run's phase,
//!    turn and tool-call spans first and its `stage_run` span last, and prints `<run id> closed
//!    <run span id>` for a started run and `<run id> reconstructed <run span id>` for one without
//!    a started record.
//!
//! The `stage_run` span is what marks a run as ended, so it is written last: an append that
//! fails partway leaves the run unended, and the next sweep writes its spans again with the same
//! ids, which deduplication on read absorbs.
//!
//! **Skips.** A run without a started record from a foreign project directory, and one with no
//! label and an agent type that names no stage (an `Explore` or `general-purpose` subagent),
//! write nothing and print nothing. A run with a stage signal that cannot be built prints one
//! `fact sweep: <id>: skipped <reason>` line on stderr and is retried by a later sweep: a stage
//! outside the catalogue, no issue, an issue that cannot be read (a missing token among them),
//! spans that cannot be built or encoded, and a second transcript of one id.
//!
//! **Exits.** 0 once every run is written or skipped, so a second sweep over the same
//! transcripts sees its own spans as ends and writes nothing. 2, with one `fact sweep: ` line on
//! stderr, for wrong arguments, a journal that cannot be resolved, read or written, a config that
//! cannot be read, no config at `--base`, a worktree list that cannot be read and a missing
//! transcript root.
//!
//! [`super::backfill`], the fact backfill, reuses the discovery, labelling, journal index,
//! tracker reads and span building here.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_config::RepoConfig;
use mintswarm_domain::facts::catalogue::ProvenanceKind;
use mintswarm_domain::facts::catalogue::Stage;
use mintswarm_domain::facts::ids::FactId;
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanFact, kinds};
use mintswarm_domain::time::days_from_civil;
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_proto::runner::v1::StageResult;
use mintswarm_rules::activity::Rules;
use mintswarm_rules::exit::{Outcome, Unusable};
use mintswarm_rules::output::harvest::{Harvest, harvest, parse_timestamp};
use mintswarm_rules::run_facts::{self, Label, RunInputs};
use serde_json::Value;

use super::end::{self, Meta};
use super::item;
use super::root::Tracker;
use super::{Flags, Stopped, now_nanos};
use crate::journal;
use crate::tool::tracker::{read_token, reads, runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool fact --worktree DIR sweep --repo OWNER/NAME \
                         --base COMMIT [--since DATE]";

/// How old a transcript's last record must be, in nanoseconds, for a run without a final reply
/// to be swept: 60 minutes.
pub const QUIET_NANOS: u64 = 60 * 60 * 1_000_000_000;

/// The prefix of the sweep's lines.
const PREFIX: &str = "fact sweep";

/// The tools a session dispatches a subagent with.
const DISPATCH_TOOLS: [&str; 2] = ["Agent", "Task"];

/// Runs `tool fact sweep` on `argv`, the arguments after `sweep`, for the checkout `tracker`
/// names. `clock` is the time eligibility is judged at, and is read under the journal's lock for
/// each line. Failures to write either stream are ignored.
pub fn sweep(
    argv: &[OsString],
    context: &end::Context,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let result = run(argv, context, tracker, origin, &clock, stderr);
    super::finish(PREFIX, result, stdout, stderr)
}

/// What the journal already holds.
#[derive(Default)]
pub(super) struct Index {
    /// Per run id, the started record `tool fact end` would take.
    pub(super) started: HashMap<String, LogFact<kinds::StageRunStarted>>,
    /// The run ids with a `stage_run` span.
    pub(super) ended: BTreeSet<String>,
    /// Per run id, the `stage_run` span the ledger fold would keep: a live copy over a
    /// reconstructed one, otherwise the later write.
    pub(super) runs: HashMap<String, SpanFact<kinds::StageRun>>,
    /// Per fact id, the `confidence_scored` the ledger fold would keep, by the same rule.
    pub(super) scores: HashMap<FactId, LogFact<kinds::ConfidenceScored>>,
}

/// One run to write.
pub(super) struct Candidate {
    pub(super) id: String,
    pub(super) harvest: Harvest,
    pub(super) meta: Meta,
    pub(super) started: Option<LogFact<kinds::StageRunStarted>>,
    /// The issue and label of a run without a started record.
    pub(super) labelled: Option<(u64, Label)>,
}

/// One transcript found under the root.
pub(super) struct Transcript {
    pub(super) id: String,
    pub(super) path: PathBuf,
    /// The project directory's name.
    pub(super) project: String,
    /// The parent session's transcript.
    pub(super) session: PathBuf,
}

fn run(
    argv: &[OsString],
    context: &end::Context,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
    stderr: &mut impl Write,
) -> Result<Vec<String>, Stopped> {
    let flags = Flags::parse(argv, &["--repo", "--base"], &["--since"], &[], USAGE)?;
    let (owner, repo) =
        split_repo(flags.required("--repo")).map_err(|e| Unusable::new(format!("{e}; {USAGE}")))?;
    let since = flags
        .get("--since")
        .map(|text| parse_since(text, USAGE))
        .transpose()?;
    let dir = context
        .journal
        .as_ref()
        .map_err(|e| Unusable::new(e.to_string()))?
        .clone();
    let root = end::transcript_root(context)?;
    let projects = root.join("projects");
    if !projects.is_dir() {
        return Err(
            Unusable::new(format!("no transcript directory {}", projects.display())).into(),
        );
    }
    let rules = end::activity_rules(tracker.worktree)?;
    let config =
        item::base_config(tracker.worktree, flags.required("--base")).map_err(Unusable::new)?;
    let index = read_index(&dir, PREFIX, stderr)?;
    let worktrees = worktree_projects(tracker.worktree)?;
    let now = now_nanos(clock())?;

    let mut parents: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut candidates = Vec::new();
    for transcript in transcripts(&projects) {
        if index.ended.contains(&transcript.id) {
            continue;
        }
        if !seen.insert(transcript.id.clone()) {
            skip(
                stderr,
                PREFIX,
                &transcript.id,
                "more than one transcript of this id",
            );
            candidates.retain(|c: &Candidate| c.id != transcript.id);
            continue;
        }
        if let Some(since) = since
            && modified_before(&transcript.path, since)
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(&transcript.path) else {
            skip(
                stderr,
                PREFIX,
                &transcript.id,
                "the transcript cannot be read",
            );
            continue;
        };
        let harvested = harvest(&text);
        if let (Some(since), Some(last)) = (since, harvested.last)
            && last < since
        {
            continue;
        }
        let old = harvested
            .last
            .is_some_and(|last| now.saturating_sub(last) >= QUIET_NANOS);
        if !old && !harvested.final_reply {
            continue;
        }
        let meta = end::read_meta(&transcript.path.with_extension("meta.json"));
        if let Some(started) = index.started.get(&transcript.id) {
            candidates.push(Candidate {
                id: transcript.id,
                harvest: harvested,
                meta,
                started: Some(started.clone()),
                labelled: None,
            });
            continue;
        }
        if !worktrees.contains(&transcript.project) {
            continue;
        }
        let Some(labelled) = label(
            &transcript,
            &meta,
            worktree_issue(&text),
            &mut parents,
            PREFIX,
            stderr,
        ) else {
            continue;
        };
        candidates.push(Candidate {
            id: transcript.id,
            harvest: harvested,
            meta,
            started: None,
            labelled: Some(labelled),
        });
    }

    let issues: BTreeSet<u64> = candidates
        .iter()
        .filter_map(|c| c.labelled.map(|(issue, _)| issue))
        .collect();
    let items = read_items(&issues, &config, tracker, owner, repo);
    let mut written = Vec::new();
    let mut lines = Vec::new();
    for candidate in candidates {
        let fallback_item = match &candidate.labelled {
            None => None,
            Some((issue, _)) => match items.get(issue) {
                Some(Ok(item)) => Some(item.clone()),
                Some(Err(reason)) => {
                    skip(stderr, PREFIX, &candidate.id, reason);
                    continue;
                }
                None => continue,
            },
        };
        match encode(&candidate, fallback_item, None, &rules, origin) {
            Ok((span, encoded)) => {
                let verb = if candidate.started.is_some() {
                    "closed"
                } else {
                    "reconstructed"
                };
                written.push(format!("{} {verb} {span}", candidate.id));
                lines.extend(encoded);
            }
            Err(reason) => skip(stderr, PREFIX, &candidate.id, &reason),
        }
    }
    for line in &lines {
        journal::append(&dir, line, clock).map_err(|e| Unusable::new(e.to_string()))?;
    }
    Ok(written)
}

/// Builds and encodes `candidate`'s spans with `outcome`: its run span id and its lines, the
/// `stage_run` span's last.
pub(super) fn encode(
    candidate: &Candidate,
    fallback_item: Option<Item>,
    outcome: Option<StageResult>,
    rules: &Rules,
    origin: &Origin,
) -> Result<(String, Vec<String>), String> {
    let facts = build(candidate, fallback_item, outcome, rules)?;
    let lines = encode_facts(&facts, origin)?;
    let span = facts
        .first()
        .map(|fact| fact.span_id().to_string())
        .unwrap_or_default();
    Ok((span, lines))
}

/// Builds `candidate`'s spans with `outcome`, reconstructed from its transcript, its
/// `stage_run` span first.
pub(super) fn build(
    candidate: &Candidate,
    fallback_item: Option<Item>,
    outcome: Option<StageResult>,
    rules: &Rules,
) -> Result<Vec<Fact>, String> {
    let inputs = RunInputs {
        run_id: candidate.id.clone(),
        started: candidate.started.clone(),
        fallback_item,
        agent_type: candidate.meta.agent_type.clone(),
        meta_model: candidate.meta.model.clone(),
        outcome,
        reconstructed: true,
        label: candidate.labelled.map(|(_, label)| label),
        rules,
    };
    run_facts::build(&candidate.harvest, &inputs)
        .map_err(|e| format!("cannot build the spans: {e}"))
}

/// The lines of a run's `facts`, as [`build`] gives them, with its `stage_run` span's last.
pub(super) fn encode_facts(facts: &[Fact], origin: &Origin) -> Result<Vec<String>, String> {
    let mut lines = facts
        .iter()
        .map(|fact| otlp::encode_line(fact, origin))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot encode a span: {e}"))?;
    // The stage-run span, first as built, marks the run as ended: write it after its children.
    if !lines.is_empty() {
        lines.rotate_left(1);
    }
    Ok(lines)
}

/// One `<prefix>: <id>: skipped <reason>` line.
pub(super) fn skip(stderr: &mut impl Write, prefix: &str, id: &str, reason: &str) {
    let _ = writeln!(stderr, "{prefix}: {id}: skipped {reason}");
}

/// The issue and label of a run without a started record, as the module doc's step 7 reads
/// them, `prompt_issue` being what [`worktree_issue`] reads from its transcript; `None`, with a
/// skip line when it has a stage signal, for a run that cannot be labelled. `parents` caches
/// each parent session's dispatch descriptions.
pub(super) fn label(
    transcript: &Transcript,
    meta: &Meta,
    prompt_issue: Option<u64>,
    parents: &mut HashMap<PathBuf, HashMap<String, String>>,
    prefix: &str,
    stderr: &mut impl Write,
) -> Option<(u64, Label)> {
    let parent = parents
        .entry(transcript.session.clone())
        .or_insert_with(|| dispatch_descriptions(&transcript.session));
    let found = [
        meta.description.as_deref(),
        parent.get(&transcript.id).map(String::as_str),
    ]
    .into_iter()
    .flatten()
    .find_map(parse_label);
    let (stage_name, issue, inferred) = match found {
        Some((stage, issue)) => (stage.to_owned(), Some(issue), false),
        None => {
            let stage = meta
                .agent_type
                .as_deref()
                .and_then(run_facts::agent_stage_name)?;
            (stage.to_owned(), prompt_issue, true)
        }
    };
    let Ok(stage) = serde_json::from_value::<Stage>(Value::from(stage_name.as_str())) else {
        skip(
            stderr,
            prefix,
            &transcript.id,
            &format!("the stage {stage_name:?} is outside the catalogue"),
        );
        return None;
    };
    let Some(issue) = issue else {
        skip(
            stderr,
            prefix,
            &transcript.id,
            "no issue in the label or the first prompt",
        );
        return None;
    };
    Some((issue, Label { stage, inferred }))
}

/// `--since` as Unix nanoseconds: `YYYY-MM-DD` at UTC midnight, or RFC 3339.
pub(super) fn parse_since(text: &str, usage: &str) -> Result<u64, Unusable> {
    let date = || {
        let b = text.as_bytes();
        if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let number = |range: std::ops::Range<usize>| -> Option<u64> {
            let part = text.get(range)?;
            part.bytes()
                .all(|c| c.is_ascii_digit())
                .then(|| part.parse().ok())
                .flatten()
        };
        days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?)?
            .checked_mul(86_400 * 1_000_000_000)
    };
    date().or_else(|| parse_timestamp(text)).ok_or_else(|| {
        Unusable::new(format!(
            "--since must be YYYY-MM-DD or an RFC 3339 time: {text:?}; {usage}"
        ))
    })
}

/// Whether `path` was last modified before `since`, in Unix nanoseconds; a time that cannot be
/// read is not.
pub(super) fn modified_before(path: &Path, since: u64) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since_epoch| u64::try_from(since_epoch.as_nanos()).ok())
        .is_some_and(|modified| modified < since)
}

/// The journal's started records, ended runs, kept runs and kept scores, as [`Index`] describes
/// them; each skipped part is one `<prefix>: <path>: skipped <reason>` line.
pub(super) fn read_index(
    dir: &Path,
    prefix: &str,
    stderr: &mut impl Write,
) -> Result<Index, Unusable> {
    let mut index = Index::default();
    let mut days = Vec::new();
    for day in otlp::journal::read(dir).map_err(|e| Unusable::new(e.to_string()))? {
        let day = day.map_err(|e| Unusable::new(e.to_string()))?;
        for skipped in &day.skipped {
            let _ = writeln!(
                stderr,
                "{prefix}: {}: skipped {}",
                skipped.path.display(),
                skipped.reason
            );
        }
        let facts = day.into_facts();
        let mut last: HashMap<String, LogFact<kinds::StageRunStarted>> = HashMap::new();
        for fact in &facts {
            match fact {
                Fact::StageRunStarted(log) => {
                    last.insert(log.attributes.run.id.clone(), log.clone());
                }
                Fact::StageRun(span) => {
                    index.ended.insert(span.attributes.run.id.clone());
                }
                _ => {}
            }
        }
        // Days come newest first: a newer day's record is kept over an older one's.
        for (id, log) in last {
            index.started.entry(id).or_insert(log);
        }
        days.push(facts);
    }
    // The fold reads in write order: oldest day first.
    for fact in days.into_iter().rev().flatten() {
        match fact {
            Fact::StageRun(span) => {
                let id = span.attributes.run.id.clone();
                keep(&mut index.runs, id, span, |s| s.attributes.provenance.kind);
            }
            Fact::ConfidenceScored(log) => {
                let Some(id) = Fact::ConfidenceScored(log.clone()).fact_id() else {
                    continue;
                };
                keep(&mut index.scores, id, log, |l| l.attributes.provenance.kind);
            }
            _ => {}
        }
    }
    Ok(index)
}

/// Keeps `later` under `key` as the ledger fold would: unless it is reconstructed and the copy
/// held is live.
fn keep<K: std::hash::Hash + Eq, T>(
    held: &mut HashMap<K, T>,
    key: K,
    later: T,
    kind: impl Fn(&T) -> ProvenanceKind,
) {
    let kept_live = held
        .get(&key)
        .is_some_and(|earlier| kind(earlier) == ProvenanceKind::Live);
    if !(kept_live && kind(&later) == ProvenanceKind::Reconstructed) {
        held.insert(key, later);
    }
}

/// The project directory names of the repository's worktrees.
pub(super) fn worktree_projects(worktree: &Path) -> Result<BTreeSet<String>, Unusable> {
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .map_err(|e| Unusable::new(format!("git cannot run: {e}")))?;
    if !output.status.success() {
        return Err(Unusable::new(format!(
            "{}: the worktrees cannot be listed",
            worktree.display()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(project_name)
        .collect())
}

/// The project directory name of a path: every character that is not an ASCII letter or digit
/// replaced by `-`.
pub fn project_name(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Every `projects/*/*/subagents/agent-<id>.jsonl` under `projects`, in path order.
pub(super) fn transcripts(projects: &Path) -> Vec<Transcript> {
    let mut out = Vec::new();
    for project in end::subdirectories(projects) {
        let Some(project_name) = project.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        for session in end::subdirectories(&project) {
            let Ok(entries) = fs::read_dir(session.join("subagents")) else {
                continue;
            };
            let mut found: Vec<(String, PathBuf)> = entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    let id = name.strip_prefix("agent-")?.strip_suffix(".jsonl")?;
                    let valid = !id.is_empty()
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
                    (valid && entry.path().is_file()).then(|| (id.to_owned(), entry.path()))
                })
                .collect();
            found.sort();
            let session_file = session.with_extension("jsonl");
            out.extend(found.into_iter().map(|(id, path)| Transcript {
                id,
                path,
                project: project_name.to_owned(),
                session: session_file.clone(),
            }));
        }
    }
    out
}

/// The JSON objects of a JSON-lines text; a line that is not one is skipped.
fn records(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(Value::is_object)
}

/// The blocks of a record's `message.content`, when it is an array.
fn content_blocks(record: &Value) -> &[Value] {
    record
        .pointer("/message/content")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The dispatch description of each subagent a parent session launched, by agent id: the
/// `input.description` of the `Agent` or `Task` `tool_use` whose `tool_result` record carries
/// that `toolUseResult.agentId`. An unreadable session gives none.
pub(super) fn dispatch_descriptions(session: &Path) -> HashMap<String, String> {
    let Ok(text) = fs::read_to_string(session) else {
        return HashMap::new();
    };
    let mut asked: HashMap<String, String> = HashMap::new();
    let mut out = HashMap::new();
    for record in records(&text) {
        for block in content_blocks(&record) {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use")
                    if block
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| DISPATCH_TOOLS.contains(&name)) =>
                {
                    if let (Some(id), Some(description)) = (
                        block.get("id").and_then(Value::as_str),
                        block.pointer("/input/description").and_then(Value::as_str),
                    ) {
                        asked.insert(id.to_owned(), description.to_owned());
                    }
                }
                Some("tool_result") => {
                    let agent = record
                        .pointer("/toolUseResult/agentId")
                        .and_then(Value::as_str);
                    let description = block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .and_then(|id| asked.get(id));
                    if let (Some(agent), Some(description)) = (agent, description) {
                        out.entry(agent.to_owned())
                            .or_insert_with(|| description.clone());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// The stage name and issue of a dispatch label at the start of `description`:
/// `[msw-]<stage>:[#]<issue>`, the stage ASCII lower-case letters, digits and `-`, the issue a
/// positive number not followed by a letter or digit.
pub fn parse_label(description: &str) -> Option<(&str, u64)> {
    let (stage, rest) = description.split_once(':')?;
    let stage = stage.strip_prefix("msw-").unwrap_or(stage);
    let token = !stage.is_empty()
        && stage.starts_with(|c: char| c.is_ascii_lowercase())
        && stage
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !token {
        return None;
    }
    let rest = rest.strip_prefix('#').unwrap_or(rest);
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if rest[end..].starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return None;
    }
    let issue: u64 = rest[..end].parse().ok().filter(|n| *n > 0)?;
    Some((stage, issue))
}

/// The issue of the first `.mintswarm/worktrees/<name>` path in the transcript's first user
/// record whose name holds `-<N>-` or ends in `-<N>`.
pub(super) fn worktree_issue(transcript: &str) -> Option<u64> {
    let first = records(transcript)
        .find(|record| record.get("type").and_then(Value::as_str) == Some("user"))?;
    let text = match first.pointer("/message/content") {
        Some(Value::String(text)) => text.clone(),
        _ => content_blocks(&first)
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    const MARK: &str = ".mintswarm/worktrees/";
    text.match_indices(MARK).find_map(|(at, _)| {
        let rest = &text[at + MARK.len()..];
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
            .unwrap_or(rest.len());
        name_issue(&rest[..name_end])
    })
}

/// The `<N>` of a worktree name that holds `-<N>-` or ends in `-<N>`: the first such.
fn name_issue(name: &str) -> Option<u64> {
    name.split('-')
        .skip(1)
        .find(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|part| part.parse().ok())
        .filter(|n| *n > 0)
}

/// The item of each of `issues`, the distinct issues of the runs without a started record, or
/// why it cannot be read.
pub(super) fn read_items(
    issues: &BTreeSet<u64>,
    config: &RepoConfig,
    tracker: Tracker<'_>,
    owner: &str,
    repo: &str,
) -> BTreeMap<u64, Result<Item, String>> {
    if issues.is_empty() {
        return BTreeMap::new();
    }
    let all = |reason: String| {
        issues
            .iter()
            .map(|issue| (*issue, Err(reason.clone())))
            .collect()
    };
    let token = match read_token(tracker.env) {
        Ok(token) => token,
        Err(reason) => return all(reason),
    };
    let reads = match reads(tracker.api_base, owner, repo) {
        Ok(reads) => reads,
        Err(reason) => return all(reason),
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(reason) => return all(reason),
    };
    runtime.block_on(async {
        let mut out = BTreeMap::new();
        for issue in issues {
            let read = item::read(&reads, &token, config, owner, repo, *issue)
                .await
                .map(|resolved| resolved.item);
            out.insert(*issue, read);
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(parse_label("plan:534"), Some(("plan", 534)));
        assert_eq!(parse_label("plan:#534 the thing"), Some(("plan", 534)));
        assert_eq!(parse_label("msw-review:12"), Some(("review", 12)));
        assert_eq!(
            parse_label("design-review:7: round 2"),
            Some(("design-review", 7))
        );
        for none in [
            "",
            "Explore: the code",
            "plan 534",
            "plan:",
            "plan:x",
            "plan:534x",
            "plan:0",
            ":534",
            " plan:534",
            "Plan:534",
        ] {
            assert_eq!(parse_label(none), None, "{none:?}");
        }
    }

    #[test]
    fn worktree_names() {
        assert_eq!(name_issue("mintswarm-534-thing"), Some(534));
        assert_eq!(name_issue("mintswarm-534"), Some(534));
        assert_eq!(name_issue("534-thing"), None);
        assert_eq!(name_issue("mintswarm-thing"), None);
        let transcript = r#"{"type":"user","message":{"role":"user","content":"Work in /r/.mintswarm/worktrees/other and /r/.mintswarm/worktrees/mintswarm-536-fact-sweep/x."}}"#;
        assert_eq!(worktree_issue(transcript), Some(536));
    }

    #[test]
    fn since_forms() {
        assert_eq!(
            parse_since("1970-01-02", USAGE).ok(),
            Some(86_400 * 1_000_000_000)
        );
        assert_eq!(
            parse_since("1970-01-01T00:00:01Z", USAGE).ok(),
            Some(1_000_000_000)
        );
        for bad in ["1970-13-01", "yesterday", "1970-1-1"] {
            assert!(parse_since(bad, USAGE).is_err(), "{bad}");
        }
    }

    #[test]
    fn project_names() {
        assert_eq!(project_name("/Users/a/repo.x/wt_1"), "-Users-a-repo-x-wt-1");
    }
}
