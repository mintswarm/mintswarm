//! `mintswarm-runner tool fact --worktree DIR backfill --repo OWNER/NAME --base COMMIT --since
//! DATE [--transcripts DIR ...] [--jobs DIR ...] [--rounds DIR ...] [--github --work-branch
//! BRANCH]`: the fact backfill, `docs/architecture/metrics.md` "Fact backfill". Its local pass
//! writes reconstructed stage runs, with the outcomes and rounds their records give, and judges'
//! confidence scores from backed-up transcripts, job records and kept rounds; its GitHub pass,
//! with `--github`, writes decisions, pull request facts, confidence scores, interventions, links,
//! reverts and regression links from the GitHub trail, in [`super::github`].
//!
//! `--since` is required, in the form [`super::sweep`] reads. `--github` is a switch, with no
//! value, and requires `--work-branch`, the branch whose pull requests and commits the GitHub
//! pass reads; without `--github`, at least one `--transcripts` is required. Every root is used as
//! given, with no default location. The local pass runs first, when any root is given, and
//! writes its facts; the GitHub pass runs after it, reading the journal again, and writes only
//! once every read of it is done. In order, the local pass:
//!
//! 1. **Journal:** reads the journal once into the sweep's index: per run id the started record,
//!    the `stage_run` span the ledger fold would keep (a live copy over a reconstructed one,
//!    otherwise the later write) and per fact id the `confidence_scored` it would keep;
//! 2. **Transcripts:** lists every `projects/*/*/subagents/agent-<id>.jsonl` under each
//!    `--transcripts DIR`, a Claude Code config root, in the order the roots are given. When an
//!    id appears in more than one place, identical bytes count as one copy, and when one copy's
//!    bytes start with another's the longer copy is kept; copies that differ in any other way
//!    skip the id with one `fact backfill: <id>: skipped copies of this transcript differ` line.
//!    `--since`, the eligibility rule (60 quiet minutes or a final reply), the dispatch label,
//!    the inferred label and the tracker read of each distinct issue work as in the sweep,
//!    through its functions;
//! 3. **Project limit:** a run without a started record is considered only from a project
//!    directory named after a current worktree of the repository, as the sweep names it, or
//!    whose name starts with such a name followed by `--mintswarm-worktrees-`: a job worktree
//!    under that checkout's `.mintswarm/worktrees/`, including one since removed. A run from any
//!    other project directory is skipped silently;
//! 4. **Document hashes:** captures each eligible transcript's document as save-output does,
//!    with [`capture_transcript`], and takes the sha256 of its bytes. A transcript whose reply
//!    does not capture has none. A hash that more than one run gives belongs to none of them and
//!    is reported once, `fact backfill: <sha256>: skipped more than one run saved this document`;
//! 5. **Outcomes:** indexes, by document sha256, the stage results that record it:
//!    - every `*.result.json` under each `--jobs` root, walked without following symbolic
//!      links and read with [`read_record`], once for each `outputs[].sha256`;
//!    - every `round.json` under each `--rounds` root whose `tool` is `mintswarm-keep-round`,
//!      read for `round` and `files[]`. Each listed `*.md` file beside it whose bytes hash to its
//!      listed sha256 holds the saved document with no fence: its header, read with
//!      [`frontmatter::read`] on its [`canonical`] text, with `round` from `round.json` and one
//!      output of the header's artefact, the file's name and the listed sha256, is its result.
//!
//!    Results equal in all but their outputs count as one. When a sha256's results differ
//!    otherwise, no run gets an outcome from it, with one `fact backfill: <sha256>: skipped the
//!    records of this document disagree` line. A record or kept file that cannot be read gives
//!    one `fact backfill: <path>: skipped <reason>` line;
//! 6. **Runs:** builds a run with the outcome its document hash matched, or none, through the
//!    sweep's span building, and writes it only when the journal holds no `stage_run` for its
//!    id, or when the journal's is `reconstructed` with the gap `outcome_unknown` and this run
//!    has an outcome. A live copy, a copy that has an outcome and one this pass cannot improve
//!    are left as they are. A written run's phase, turn and tool-call spans go first and its
//!    `stage_run` span last, runs in run-id order, and the tool prints `<run id> backfilled
//!    <span id>`;
//! 7. **Scores:** reads every `*.json` under each `--jobs` root whose `tool` is
//!    `mintswarm-approval-decision` or `mintswarm-landing-decision`, at any `version`, for
//!    `approval`, `min_confidence` and `layers.judgement`'s `sha256`, `confidence`, `band` and
//!    `hard_triggers`. The judge is `plan` for the approval `plan`, `decomposition` for
//!    `decomposition` and `landing` for a landing record. The judge's run is the run whose
//!    document hash is the judgement's sha256, one the journal already ends or one built in this
//!    pass. The score is a `confidence_scored` with that run's `stage_run` item and end, as the
//!    ledger keeps it, concerning that span, its value confidence over 100 and its threshold
//!    min_confidence over 100, and the layer's hard triggers, left out when there are none.
//!    Scores of one fact id that differ are all skipped with a line. Each is written after every
//!    run, in fact-id order, only when the journal holds no `confidence_scored` under its fact
//!    id, and the tool prints `<fact id> scored <run id>`. A record with another approval, a
//!    layer without sha256, confidence or band, and a score with no judge run write nothing,
//!    with one `fact backfill: <path>: skipped <reason>` line.
//!
//! **Provenance.** Every span is `reconstructed` from `transcript`, as [`run_facts`] sets it,
//! with its gaps: `outcome_unknown` and `round_unknown` only when no record matched, and
//! `label_inferred` for an inferred label. Every score is `reconstructed` from `job_record`, with
//! no gaps.
//!
//! **Exits.** 0 once every run, score and trail fact is written or skipped, so a second pass over
//! the same inputs writes nothing. 2, with one `fact backfill: ` line on stderr, for wrong
//! arguments (`--github` without `--work-branch` among them), a missing root, a journal that
//! cannot be resolved, read or written, a config that cannot be read, no config at `--base`, a
//! worktree list that cannot be read, and, for the GitHub pass, a missing token or App config and
//! a read of the trail that fails, with nothing of the GitHub pass written.
//!
//! [`run_facts`]: mintswarm_rules::run_facts

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mintswarm_domain::facts::catalogue::{
    Band, Judge, Provenance, ProvenanceKind, ProvenanceSource,
};
use mintswarm_domain::facts::ids::{FactId, SpanKind};
use mintswarm_domain::facts::{Fact, LogFact, SpanFact, SpanRef, kinds};
use mintswarm_domain::records::{DecisionRecord, LandingDecisionRecord, RoundRecord};
use mintswarm_proto::otlp::Origin;
use mintswarm_proto::runner::v1::{StageOutput, StageResult};
use mintswarm_rules::binding::digest;
use mintswarm_rules::exit::{Outcome, Unusable};
use mintswarm_rules::frontmatter;
use mintswarm_rules::output::harvest::{Harvest, harvest};
use mintswarm_rules::output::{canonical, capture_transcript, read_record};
use mintswarm_rules::run_facts::OUTCOME_UNKNOWN;
use serde_json::Value;

use mintswarm_config::RepoConfig;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::vcs::BranchName;

use super::end::{self, Meta};
use super::github;
use super::item;
use super::root::Tracker;
use super::sweep::{self, Candidate, Transcript};
use super::{Flags, Stopped, now_nanos};
use crate::journal;
use crate::tool::tracker::{runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool fact --worktree DIR backfill --repo \
                         OWNER/NAME --base COMMIT --since DATE [--transcripts DIR ...] [--jobs \
                         DIR ...] [--rounds DIR ...] [--github --work-branch BRANCH]";

/// The switch that runs the GitHub pass.
const GITHUB: &str = "--github";

/// The prefix of the backfill's lines.
const PREFIX: &str = "fact backfill";

/// What a job worktree's project directory name adds to its checkout's.
const JOB_WORKTREES: &str = "--mintswarm-worktrees-";

/// Runs `tool fact backfill` on `argv`, the arguments after `backfill`, for the checkout
/// `tracker` names. `clock` is the time eligibility is judged at, and is read under the
/// journal's lock for each line. Failures to write either stream are ignored.
pub fn backfill(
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

/// An eligible transcript, with what it gives.
struct Seen {
    transcript: Transcript,
    harvest: Harvest,
    meta: Meta,
    /// What [`sweep::worktree_issue`] reads from its first prompt.
    prompt_issue: Option<u64>,
    /// The sha256 of the document save-output would capture from it.
    hash: Option<String>,
}

/// A run to write, with the outcome its document matched.
struct Built {
    candidate: Candidate,
    outcome: Option<StageResult>,
}

fn run(
    argv: &[OsString],
    context: &end::Context,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
    stderr: &mut impl Write,
) -> Result<Vec<String>, Stopped> {
    let github = argv.iter().any(|arg| arg == GITHUB);
    let argv: Vec<OsString> = argv.iter().filter(|arg| *arg != GITHUB).cloned().collect();
    let flags = Flags::parse(
        &argv,
        &["--repo", "--base", "--since"],
        &["--transcripts", "--jobs", "--rounds", "--work-branch"],
        &["--transcripts", "--jobs", "--rounds"],
        USAGE,
    )?;
    let work_branch = flags.get("--work-branch");
    if github && work_branch.is_none() {
        return Err(Unusable::new(format!("--github needs --work-branch BRANCH; {USAGE}")).into());
    }
    if !github && work_branch.is_some() {
        return Err(Unusable::new(format!("--work-branch needs --github; {USAGE}")).into());
    }
    if !github && flags.all("--transcripts").is_empty() {
        return Err(Unusable::new(format!("missing --transcripts; {USAGE}")).into());
    }
    let (owner, repo) =
        split_repo(flags.required("--repo")).map_err(|e| Unusable::new(format!("{e}; {USAGE}")))?;
    let since = sweep::parse_since(flags.required("--since"), USAGE)?;
    let dir = context
        .journal
        .as_ref()
        .map_err(|e| Unusable::new(e.to_string()))?
        .clone();
    let (trust, config) = runtime()
        .map_err(Unusable::new)?
        .block_on(item::base_intake(
            tracker.worktree,
            flags.required("--base"),
        ))
        .map_err(Unusable::new)?;
    let local = ["--transcripts", "--jobs", "--rounds"]
        .iter()
        .any(|flag| !flags.all(flag).is_empty());
    let mut printed = Vec::new();
    if local {
        let roots = Local {
            flags: &flags,
            owner,
            repo,
            since,
            dir: &dir,
            config: &config,
        };
        printed.extend(local_pass(&roots, tracker, origin, clock, stderr)?);
    }
    if let Some(branch) = work_branch {
        let pass = github::Pass {
            owner,
            repo,
            since: format_utc_seconds(since / 1_000_000_000),
            work_branch: BranchName(branch.to_owned()),
            config: &config,
            trust: &trust,
        };
        let written = github::pass(&pass, tracker, &dir, origin, PREFIX, stderr)?;
        for line in &written.lines {
            journal::append(&dir, line, clock).map_err(|e| Unusable::new(e.to_string()))?;
        }
        printed.extend(written.printed);
    }
    Ok(printed)
}

/// What the local pass reads besides the tool's context.
struct Local<'a> {
    flags: &'a Flags,
    owner: &'a str,
    repo: &'a str,
    since: u64,
    dir: &'a Path,
    config: &'a RepoConfig,
}

/// The local pass over the roots, steps 1 to 7 of the module doc: its printed lines, once its
/// facts are appended.
fn local_pass(
    roots_of: &Local<'_>,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
    stderr: &mut impl Write,
) -> Result<Vec<String>, Stopped> {
    let Local {
        flags,
        owner,
        repo,
        since,
        dir,
        config,
    } = *roots_of;
    let transcript_roots = roots(flags, "--transcripts")?;
    for root in &transcript_roots {
        let projects = root.join("projects");
        if !projects.is_dir() {
            return Err(
                Unusable::new(format!("no transcript directory {}", projects.display())).into(),
            );
        }
    }
    let jobs = roots(flags, "--jobs")?;
    let rounds = roots(flags, "--rounds")?;
    let rules = end::activity_rules(tracker.worktree)?;
    let index = sweep::read_index(dir, PREFIX, stderr)?;
    let worktrees = sweep::worktree_projects(tracker.worktree)?;
    let now = now_nanos(clock())?;
    let in_limit = |project: &str| {
        worktrees.contains(project)
            || worktrees.iter().any(|name| {
                project
                    .strip_prefix(name.as_str())
                    .is_some_and(|rest| rest.starts_with(JOB_WORKTREES))
            })
    };

    // Every eligible transcript that is a run: one the journal ends or starts, or one from a
    // project directory within the limit.
    let mut seen: Vec<Seen> = Vec::new();
    for (id, copies) in copies(&transcript_roots) {
        let Some((transcript, text)) = one_copy(&id, copies, since, stderr) else {
            continue;
        };
        let harvested = harvest(&text);
        if harvested.last.is_some_and(|last| last < since) {
            continue;
        }
        let old = harvested
            .last
            .is_some_and(|last| now.saturating_sub(last) >= sweep::QUIET_NANOS);
        if !old && !harvested.final_reply {
            continue;
        }
        let known = index.runs.contains_key(&id) || index.started.contains_key(&id);
        if !known && !in_limit(&transcript.project) {
            continue;
        }
        let hash = capture_transcript(&text, 1, "backfill.md")
            .result
            .ok()
            .map(|capture| digest(capture.document.as_bytes()));
        seen.push(Seen {
            meta: end::read_meta(&transcript.path.with_extension("meta.json")),
            prompt_issue: sweep::worktree_issue(&text),
            transcript,
            harvest: harvested,
            hash,
        });
    }

    // Each document hash to the one run that gave it.
    let mut by_hash: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for one in &seen {
        if let Some(hash) = &one.hash {
            by_hash
                .entry(hash.clone())
                .or_default()
                .push(one.transcript.id.clone());
        }
    }
    let mut run_of: HashMap<String, String> = HashMap::new();
    for (hash, ids) in by_hash {
        match ids.as_slice() {
            [id] => {
                run_of.insert(hash, id.clone());
            }
            _ => sweep::skip(
                stderr,
                PREFIX,
                &hash,
                "more than one run saved this document",
            ),
        }
    }

    let outcomes = outcomes(&jobs, &rounds, stderr);

    // The runs to write.
    let mut parents: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
    let mut built: Vec<Built> = Vec::new();
    for one in seen {
        let id = one.transcript.id.clone();
        let outcome = one
            .hash
            .as_ref()
            .filter(|hash| run_of.contains_key(*hash))
            .and_then(|hash| outcomes.get(hash))
            .cloned();
        let wanted = match index.runs.get(&id) {
            None => true,
            Some(kept) => {
                let provenance = &kept.attributes.provenance;
                provenance.kind == ProvenanceKind::Reconstructed
                    && provenance
                        .gaps
                        .as_ref()
                        .is_some_and(|gaps| gaps.iter().any(|gap| gap == OUTCOME_UNKNOWN))
                    && outcome.is_some()
            }
        };
        if !wanted {
            continue;
        }
        let started = index.started.get(&id).cloned();
        let labelled = match started {
            Some(_) => None,
            None => {
                if !in_limit(&one.transcript.project) {
                    continue;
                }
                let Some(labelled) = sweep::label(
                    &one.transcript,
                    &one.meta,
                    one.prompt_issue,
                    &mut parents,
                    PREFIX,
                    stderr,
                ) else {
                    continue;
                };
                Some(labelled)
            }
        };
        built.push(Built {
            candidate: Candidate {
                id,
                harvest: one.harvest,
                meta: one.meta,
                started,
                labelled,
            },
            outcome,
        });
    }

    let issues: BTreeSet<u64> = built
        .iter()
        .filter_map(|b| b.candidate.labelled.map(|(issue, _)| issue))
        .collect();
    let items = sweep::read_items(&issues, config, tracker, owner, repo);
    let mut printed = Vec::new();
    let mut lines = Vec::new();
    let mut written: HashMap<String, SpanFact<kinds::StageRun>> = HashMap::new();
    for Built { candidate, outcome } in built {
        let fallback_item = match &candidate.labelled {
            None => None,
            Some((issue, _)) => match items.get(issue) {
                Some(Ok(item)) => Some(item.clone()),
                Some(Err(reason)) => {
                    sweep::skip(stderr, PREFIX, &candidate.id, reason);
                    continue;
                }
                None => continue,
            },
        };
        let facts = match sweep::build(&candidate, fallback_item, outcome, &rules)
            .and_then(|facts| Ok((sweep::encode_facts(&facts, origin)?, facts)))
        {
            Ok(built) => built,
            Err(reason) => {
                sweep::skip(stderr, PREFIX, &candidate.id, &reason);
                continue;
            }
        };
        let (encoded, facts) = facts;
        if let Some(Fact::StageRun(span)) = facts.first() {
            printed.push(format!(
                "{} backfilled {}",
                candidate.id,
                facts[0].span_id()
            ));
            written.insert(candidate.id.clone(), span.clone());
            lines.extend(encoded);
        }
    }

    // The scores, by fact id.
    let mut scores: BTreeMap<FactId, Vec<(Fact, String)>> = BTreeMap::new();
    for (path, record) in decisions(&jobs) {
        let score = score(&record).and_then(|(hash, attributes)| {
            let id = run_of
                .get(&hash)
                .ok_or_else(|| "no transcript of the judge's run".to_owned())?;
            let span = written
                .get(id)
                .or_else(|| index.runs.get(id))
                .ok_or_else(|| "no stage run of the judge's run".to_owned())?;
            let fact = Fact::ConfidenceScored(LogFact {
                item: span.item.clone(),
                time: span.end,
                concerns: Some(SpanRef {
                    span: SpanKind::StageRun,
                    local: span.concerns.local.clone(),
                }),
                attributes,
            });
            Ok((fact, id.clone()))
        });
        match score {
            Ok((fact, run)) => {
                if let Some(id) = fact.fact_id() {
                    scores.entry(id).or_default().push((fact, run));
                }
            }
            Err(reason) => sweep::skip(stderr, PREFIX, &path.display().to_string(), &reason),
        }
    }
    for (id, found) in scores {
        let Some((first, run)) = found.first() else {
            continue;
        };
        if found.iter().any(|(fact, _)| fact != first) {
            sweep::skip(
                stderr,
                PREFIX,
                &id.to_string(),
                "the decision records of this score disagree",
            );
            continue;
        }
        if index.scores.contains_key(&id) {
            continue;
        }
        let line = sweep::encode_facts(std::slice::from_ref(first), origin);
        match line {
            Ok(encoded) => {
                printed.push(format!("{id} scored {run}"));
                lines.extend(encoded);
            }
            Err(reason) => sweep::skip(stderr, PREFIX, &id.to_string(), &reason),
        }
    }

    for line in &lines {
        journal::append(dir, line, clock).map_err(|e| Unusable::new(e.to_string()))?;
    }
    Ok(printed)
}

/// Every value of the root flag `flag`, each of which must be a directory.
fn roots(flags: &Flags, flag: &str) -> Result<Vec<PathBuf>, Unusable> {
    flags
        .all(flag)
        .into_iter()
        .map(PathBuf::from)
        .map(|root| {
            if root.is_dir() {
                Ok(root)
            } else {
                Err(Unusable::new(format!(
                    "{flag}: no directory {}",
                    root.display()
                )))
            }
        })
        .collect()
}

/// Every transcript under the roots, by id, in the order the roots are given.
fn copies(roots: &[PathBuf]) -> BTreeMap<String, Vec<Transcript>> {
    let mut out: BTreeMap<String, Vec<Transcript>> = BTreeMap::new();
    for root in roots {
        for transcript in sweep::transcripts(&root.join("projects")) {
            out.entry(transcript.id.clone())
                .or_default()
                .push(transcript);
        }
    }
    out
}

/// The one copy of transcript `id` to read, and its text: none when every copy was last
/// modified before `since`, and none, with a skip line, when copies differ other than by one
/// starting with another, or the one kept cannot be read as text.
fn one_copy(
    id: &str,
    copies: Vec<Transcript>,
    since: u64,
    stderr: &mut impl Write,
) -> Option<(Transcript, String)> {
    let mut kept: Option<(Transcript, Vec<u8>)> = None;
    for copy in copies {
        if sweep::modified_before(&copy.path, since) {
            continue;
        }
        let Ok(bytes) = fs::read(&copy.path) else {
            sweep::skip(stderr, PREFIX, id, "the transcript cannot be read");
            return None;
        };
        kept = match kept {
            None => Some((copy, bytes)),
            Some((held, held_bytes)) => {
                if held_bytes.starts_with(&bytes) {
                    Some((held, held_bytes))
                } else if bytes.starts_with(&held_bytes) {
                    Some((copy, bytes))
                } else {
                    sweep::skip(stderr, PREFIX, id, "copies of this transcript differ");
                    return None;
                }
            }
        };
    }
    let (transcript, bytes) = kept?;
    match String::from_utf8(bytes) {
        Ok(text) => Some((transcript, text)),
        Err(_) => {
            sweep::skip(stderr, PREFIX, id, "the transcript cannot be read");
            None
        }
    }
}

/// Every file under `root`, in path order, without following symbolic links.
fn files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => out.push(entry.path()),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// The file name of `path`, when it is text.
fn name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

/// The outcome each document sha256 is recorded with, as the module doc's step 5 reads them.
fn outcomes(
    jobs: &[PathBuf],
    rounds: &[PathBuf],
    stderr: &mut impl Write,
) -> HashMap<String, StageResult> {
    let mut found: BTreeMap<String, Vec<StageResult>> = BTreeMap::new();
    for path in jobs.iter().flat_map(|root| files(root)) {
        if !name(&path).ends_with(".result.json") {
            continue;
        }
        let read = fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| read_record(&text));
        match read {
            Ok(result) => {
                for output in &result.outputs {
                    found
                        .entry(output.sha256.clone())
                        .or_default()
                        .push(result.clone());
                }
            }
            Err(reason) => sweep::skip(stderr, PREFIX, &path.display().to_string(), &reason),
        }
    }
    for path in rounds.iter().flat_map(|root| files(root)) {
        if name(&path) != "round.json" {
            continue;
        }
        for kept in kept_round(&path) {
            match kept {
                Ok((sha256, result)) => found.entry(sha256).or_default().push(result),
                Err((at, reason)) => {
                    sweep::skip(stderr, PREFIX, &at.display().to_string(), &reason);
                }
            }
        }
    }
    let mut out = HashMap::new();
    for (sha256, results) in found {
        let bare = |result: &StageResult| StageResult {
            outputs: Vec::new(),
            ..result.clone()
        };
        let Some(first) = results.first() else {
            continue;
        };
        if results.iter().any(|result| bare(result) != bare(first)) {
            sweep::skip(
                stderr,
                PREFIX,
                &sha256,
                "the records of this document disagree",
            );
            continue;
        }
        out.insert(sha256, first.clone());
    }
    out
}

/// The listed documents of the kept round whose `round.json` is at `path`, each with its sha256
/// and stage result, or the path and reason it cannot be read. A `round.json` another tool wrote
/// and a listed file that is no `*.md` or does not hash to its listed sha256 give nothing.
fn kept_round(path: &Path) -> Vec<Result<(String, StageResult), (PathBuf, String)>> {
    let value: Value = match fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|e| format!("not JSON: {e}")))
    {
        Ok(value) => value,
        Err(reason) => return vec![Err((path.to_owned(), reason))],
    };
    if value.get("tool").and_then(Value::as_str) != Some(RoundRecord::TOOL) {
        return Vec::new();
    }
    let round = value
        .get("round")
        .and_then(Value::as_u64)
        .and_then(|round| u32::try_from(round).ok());
    let listed = value.get("files").and_then(Value::as_array);
    let (Some(round), Some(listed)) = (round, listed) else {
        return vec![Err((path.to_owned(), "no round or files".to_owned()))];
    };
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for file in listed {
        let (Some(file_name), Some(sha256)) = (
            file.get("name").and_then(Value::as_str),
            file.get("sha256").and_then(Value::as_str),
        ) else {
            continue;
        };
        if !file_name.ends_with(".md") || file_name.contains('/') {
            continue;
        }
        let at = dir.join(file_name);
        let Ok(bytes) = fs::read(&at) else {
            continue;
        };
        if digest(&bytes) != sha256 {
            continue;
        }
        let read = String::from_utf8(bytes)
            .map_err(|_| "the document is not UTF-8".to_owned())
            .and_then(|text| frontmatter::read(&canonical(&text)).map_err(|e| e.to_string()));
        out.push(match read {
            Ok(document) => {
                let header = document.frontmatter.header();
                Ok((
                    sha256.to_owned(),
                    StageResult {
                        round,
                        outputs: vec![StageOutput {
                            kind: header.artefact,
                            path: file_name.to_owned(),
                            sha256: sha256.to_owned(),
                        }],
                        ..header.clone()
                    },
                ))
            }
            Err(reason) => Err((at, reason)),
        });
    }
    out
}

/// Every approval or landing decision record under the job roots, with its path, in path order.
fn decisions(jobs: &[PathBuf]) -> Vec<(PathBuf, Value)> {
    jobs.iter()
        .flat_map(|root| files(root))
        .filter(|path| name(path).ends_with(".json"))
        .filter_map(|path| {
            let value: Value = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()?;
            let tool = value.get("tool").and_then(Value::as_str)?;
            [DecisionRecord::TOOL, LandingDecisionRecord::TOOL]
                .contains(&tool)
                .then_some((path, value))
        })
        .collect()
}

/// A decision record's judgement sha256 and score, or why it gives none.
fn score(record: &Value) -> Result<(String, kinds::ConfidenceScored), String> {
    let text = |pointer: &str| record.pointer(pointer).and_then(Value::as_str);
    let judge = if text("/tool") == Some(LandingDecisionRecord::TOOL) {
        Judge::Landing
    } else {
        match text("/approval") {
            Some("plan") => Judge::Plan,
            Some("decomposition") => Judge::Decomposition,
            other => return Err(format!("the approval {other:?} names no judge")),
        }
    };
    let number = |pointer: &str| {
        record
            .pointer(pointer)
            .and_then(Value::as_u64)
            .map(|n| n as f64 / 100.0)
    };
    let threshold = number("/min_confidence").ok_or("no min_confidence")?;
    let hash = text("/layers/judgement/sha256").ok_or("the judgement layer has no sha256")?;
    let value =
        number("/layers/judgement/confidence").ok_or("the judgement layer has no confidence")?;
    let band: Band = record
        .pointer("/layers/judgement/band")
        .filter(|band| !band.is_null())
        .and_then(|band| serde_json::from_value(band.clone()).ok())
        .ok_or("the judgement layer has no band")?;
    let triggers: Vec<String> = record
        .pointer("/layers/judgement/hard_triggers")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok((
        hash.to_owned(),
        kinds::ConfidenceScored {
            provenance: Provenance {
                kind: ProvenanceKind::Reconstructed,
                source: ProvenanceSource::JobRecord,
                gaps: None,
            },
            judge,
            value,
            band,
            threshold,
            hard_triggers: (!triggers.is_empty()).then_some(triggers),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scores_read_any_version() {
        let record = json!({
            "tool": "mintswarm-approval-decision", "version": 4, "approval": "plan",
            "min_confidence": 75, "extra": true,
            "layers": { "judgement": {
                "sha256": "ab", "confidence": 82, "band": "likely-safe", "hard_triggers": [],
            } },
        });
        let (hash, attributes) = score(&record).unwrap();
        assert_eq!((attributes.judge, hash.as_str()), (Judge::Plan, "ab"));
        assert_eq!((attributes.value, attributes.threshold), (0.82, 0.75));
        assert_eq!(attributes.band, Band::LikelySafe);
        assert_eq!(attributes.hard_triggers, None);
        let mut other = record.clone();
        other["approval"] = json!("design");
        assert!(score(&other).is_err());
        let mut no_band = record;
        no_band["layers"]["judgement"]["band"] = Value::Null;
        assert!(score(&no_band).is_err());
    }
}
