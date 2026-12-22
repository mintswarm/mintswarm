//! `mintswarm-runner tool related`: the relation stop rule on one stage artefact, and the
//! relation write after an approval.
//!
//! `check --artefact PATH` checks a design, which has no floor, before its approval package is
//! posted. It opens no checkout and refuses `--worktree`. PATH is read as UTF-8, relative to the
//! current directory, through
//! [`mintswarm_rules::frontmatter::read`]. Its related list is checked against the `must_decide`
//! questions of its frontmatter header by [`mintswarm_rules::related::unquestioned`], the rule the
//! plan and decomposition floors apply:
//!
//! - each `duplicate` or `contradicts` row that no `must_decide` question names is one finding
//!   line on stdout, `<relation> <item>: no must_decide question names it`, then `related: hit`,
//!   exit 1;
//! - otherwise `related: clean`, exit 0.
//!
//! Wrong arguments, a file that cannot be read or is not UTF-8, a document the reader refuses and
//! a kind that carries no related list are one `related: ` line on stderr, exit 2 and nothing on
//! stdout.
//!
//! `write --artefact PATH --repo OWNER/NAME --issue N --project-setup FILE --config-commit
//! COMMIT` records an approved design's, plan's or decomposition's related list as tracker
//! links of issue N of OWNER/NAME, the home repository, run as the keeper. It requires
//! `--worktree DIR`, the checkout that holds COMMIT, which PATH and FILE resolve against:
//!
//! - a `depends_on` row is a blocked-by link on N, and a `blocks` row a blocked-by link on the
//!   row's issue, blocked by N;
//! - a decomposition's `existing` children become sub-issues of N, only when parentless: a child
//!   that already has a parent is skipped, never reparented;
//! - a row on one of FILE's source trackers, on any other repository, naming N itself or not
//!   written `#N` or `owner/repo#N` is skipped, so nothing is written to a source tracker; rows of
//!   the other relations are not links.
//!
//! The links are planned by [`mintswarm_rules::related::plan`]. Every link is read before any
//! write: each blocked issue's blockers and each child's parent, then each issue a missing link
//! names (`GET issues/N`, for its database id and its fact's item). Only the missing links are
//! sent, through [`IssueWrites::add_blocked_by`] and [`IssueWrites::add_sub_issue`], so a second
//! run sends nothing but reads; a write GitHub answers as already there counts as present. No
//! text is posted, so nothing carries a source reference to neutralise.
//!
//! After the last write, each added link records one `link_changed` fact, `added`, `live` from
//! `tool`, in the fact journal (`MINTSWARM_JOURNAL`, else under `HOME`): on the blocked issue
//! for `blocked_by`, on N for `sub_issue`, with the other issue as its target, the item read
//! through [`fact::item`] under the repository config at `--config-commit` (a full commit id of
//! the repository at the working directory). A link that was present records nothing.
//!
//! Stdout holds one line per link or skipped row, `<link>: added`, `<link>: present` or
//! `<link or row>: skipped, <reason>`, then `related: A added, P present, S skipped`. It exits 0
//! when every planned link is added, present or skipped, and 2 with one `related: ` line on
//! stderr:
//!
//! - with nothing sent, for wrong arguments, a file that cannot be read, a kind with no related
//!   list, an unusable setup file or config, no token in `MSW_TOKEN` or a failed read;
//! - for a failed write, after the lines and facts of the writes before it, which stand;
//! - with `related: links written but link_changed was not recorded: …` when a fact fails.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use mintswarm_config::RepoConfig;
use mintswarm_domain::facts::catalogue::{
    LinkKind, LinkOp, Linked, Provenance, ProvenanceKind, ProvenanceSource,
};
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::source_ref::RepoLocator;
use mintswarm_domain::tracker::Direction;
use mintswarm_github::{Clock, ContentLimiter, GitHubReads, IssueWrites, LinkWrite, Token};
use mintswarm_proto::frontmatter::KindFrontmatter;
use mintswarm_proto::runner::v1::QuestionKind;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter::read;
use mintswarm_rules::io_phrase::{NOT_UTF8, read_phrase};
use mintswarm_rules::py::flat;
use mintswarm_rules::related::{Link, LinkState, LinksRead, compare, plan, unquestioned};
use serde_json::Value;

use super::fact;
use super::plan_args::{self, Spec};
use super::project_setup::{SetupError, record_from};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};
use crate::journal::{self, JOURNAL_ENV};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool related check --artefact PATH | mintswarm-runner tool related --worktree DIR write --artefact PATH --repo OWNER/NAME --issue N --project-setup FILE --config-commit COMMIT";

const WRITE_SPEC: Spec = Spec {
    required: &[
        "--artefact",
        "--repo",
        "--issue",
        "--project-setup",
        "--config-commit",
    ],
    optional: &[],
    usage: USAGE,
    issue: true,
};

/// Runs the tool on `argv`, the arguments after `tool related` and its `--worktree` exactly as
/// given, reading the environment through `env` and sending to the API at `api_base`. `write`
/// works on the job's checkout `worktree`, which it requires and resolves its paths against;
/// `check` opens no checkout, refuses one and resolves its path against the current directory
/// `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    worktree: Option<&Path>,
    cwd: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    if let Some(("write", rest)) = argv
        .split_first()
        .and_then(|(verb, rest)| verb.to_str().map(|verb| (verb, rest)))
    {
        let Some(worktree) = worktree else {
            return refuse(
                Unusable::new(format!(
                    "write works on the job's checkout and needs --worktree DIR; {USAGE}"
                )),
                stderr,
            );
        };
        return write_verb(rest, worktree, env, api_base, stdout, stderr);
    }
    if worktree.is_some() {
        return refuse(
            Unusable::new(format!(
                "check opens no checkout and takes no --worktree; {USAGE}"
            )),
            stderr,
        );
    }
    match check(argv, cwd) {
        Ok(findings) => {
            let mut text: String = findings.iter().map(|line| format!("{line}\n")).collect();
            let verdict = if findings.is_empty() {
                Verdict::Clean
            } else {
                Verdict::Hit
            };
            text.push_str(match verdict {
                Verdict::Clean => "related: clean\n",
                Verdict::Hit => "related: hit\n",
            });
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(verdict)
        }
        Err(unusable) => refuse(unusable, stderr),
    }
}

/// Writes `related: <unusable>` on `stderr`, and gives the refusal.
fn refuse(unusable: Unusable, stderr: &mut impl Write) -> Outcome {
    let _ = writeln!(stderr, "related: {unusable}");
    Err(unusable)
}

/// The findings of the artefact the arguments name.
fn check(argv: &[OsString], cwd: &Path) -> Result<Vec<String>, Unusable> {
    let strs: Option<Vec<&str>> = argv.iter().map(|arg| arg.to_str()).collect();
    let path = match strs.as_deref() {
        Some(["check", "--artefact", path]) if !path.is_empty() => *path,
        _ => return Err(Unusable::new(USAGE)),
    };
    let document = artefact(cwd, path)?;
    let rows = related_rows(&document, path)?;
    let must_decide: Vec<&str> = document
        .header()
        .questions
        .iter()
        .filter(|question| question.kind() == QuestionKind::MustDecide)
        .map(|question| question.question.as_str())
        .collect();
    Ok(unquestioned(rows, &must_decide))
}

/// The frontmatter of the artefact at `path`, relative to `cwd`.
fn artefact(cwd: &Path, path: &str) -> Result<KindFrontmatter, Unusable> {
    let shown = Path::new(path).display();
    let bytes = std::fs::read(cwd.join(path)).map_err(|error| {
        Unusable::new(format!(
            "cannot read {shown}: {}",
            read_phrase(error.kind())
        ))
    })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("cannot read {shown}: {NOT_UTF8}")))?;
    let document = read(&text).map_err(|error| Unusable::new(format!("{shown}: {error}")))?;
    Ok(document.frontmatter)
}

/// The related list of `frontmatter`, read from `path`; a kind that carries none is refused.
fn related_rows<'a>(
    frontmatter: &'a KindFrontmatter,
    path: &str,
) -> Result<&'a [mintswarm_domain::RelatedItem], Unusable> {
    frontmatter.related().ok_or_else(|| {
        Unusable::new(format!(
            "{}: a {} carries no related list",
            Path::new(path).display(),
            frontmatter.kind().as_str()
        ))
    })
}

/// What `write` was asked to do, read and checked before anything is sent.
struct Request {
    owner: String,
    name: String,
    links: Vec<Link>,
    skipped: Vec<String>,
    config: RepoConfig,
    token: Token,
}

/// What a write run did, for its lines and facts.
#[derive(Default)]
struct Written {
    lines: Vec<String>,
    added: Vec<Link>,
    present: usize,
    skipped: usize,
}

/// `write` with the arguments after it.
fn write_verb(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let request = match write_request(argv, cwd, env) {
        Ok(request) => request,
        Err(unusable) => return refuse(unusable, stderr),
    };
    let mut written = Written {
        lines: request.skipped.clone(),
        skipped: request.skipped.len(),
        ..Written::default()
    };
    let result = runtime()
        .and_then(|runtime| runtime.block_on(write_links(&request, api_base, env, &mut written)));
    for line in &written.lines {
        let _ = writeln!(stdout, "{line}");
    }
    let outcome = match result {
        Ok(()) => {
            let _ = writeln!(
                stdout,
                "related: {} added, {} present, {} skipped",
                written.added.len(),
                written.present,
                written.skipped
            );
            Ok(Verdict::Clean)
        }
        Err(message) => refuse(Unusable::new(message), stderr),
    };
    let _ = stdout.flush();
    outcome
}

/// The checked request `argv` asks for, in `cwd`, with the token in `env`.
fn write_request(argv: &[OsString], cwd: &Path, env: Env<'_>) -> Result<Request, Unusable> {
    let args = plan_args::parse(argv, &WRITE_SPEC)?;
    let repo = args.required("--repo");
    let (owner, name) = split_repo(repo).map_err(Unusable::new)?;
    let home = RepoLocator::parse(repo).map_err(|_| Unusable::new("--repo must be OWNER/NAME"))?;
    let issue = fact::issue_number(args.required("--issue"))?;
    let path = args.required("--artefact");
    let document = artefact(cwd, path)?;
    let rows = related_rows(&document, path)?;
    let existing: Vec<u64> = match &document {
        KindFrontmatter::Decomposition(decomposition) => decomposition
            .data
            .children
            .iter()
            .filter_map(|child| child.existing)
            .map(|number| u64::from(number.get()))
            .collect(),
        _ => Vec::new(),
    };
    let setup = args.required("--project-setup");
    let record = record_from(&cwd.join(setup), setup).map_err(|error| match error {
        SetupError::Missing => Unusable::new(format!("there is no {setup}")),
        other => Unusable::new(other.to_string()),
    })?;
    let sources: Vec<RepoLocator> = record
        .trackers()
        .iter()
        .filter(|tracker| tracker.role == TrackerRole::Source)
        .filter_map(|tracker| RepoLocator::parse(&tracker.locator).ok())
        .collect();
    let config = fact::item::base_config(cwd, args.required("--config-commit"))
        .map_err(|error| Unusable::new(format!("--config-commit: {error}")))?;
    let token = read_token(env).map_err(Unusable::new)?;
    let planned = plan(rows, &existing, issue, &home, &sources);
    let skipped = planned
        .skipped
        .iter()
        .map(|row| {
            format!(
                "{} {}: skipped, {}",
                row.relation.as_str(),
                flat(&row.item),
                row.skip
            )
        })
        .collect();
    Ok(Request {
        owner: owner.to_owned(),
        name: name.to_owned(),
        links: planned.links,
        skipped,
        config,
        token,
    })
}

/// Reads every link of `request`, writes the missing ones and records their facts, filling
/// `written` as it goes.
async fn write_links(
    request: &Request,
    api_base: &str,
    env: Env<'_>,
    written: &mut Written,
) -> Result<(), String> {
    let (owner, name, token) = (&request.owner, &request.name, &request.token);
    let reads = reads(api_base, owner, name)?;
    let read = read_links(&reads, token, request).await?;
    let mut missing = Vec::new();
    for (link, state) in compare(&request.links, &read) {
        match state {
            LinkState::Missing => missing.push(link),
            LinkState::Present => {
                written.present += 1;
                written.lines.push(format!("{link}: present"));
            }
            LinkState::Skipped(skip) => {
                written.skipped += 1;
                written.lines.push(format!("{link}: skipped, {skip}"));
            }
        }
    }
    let mut replies: BTreeMap<u64, Value> = BTreeMap::new();
    for link in &missing {
        for number in [link.on(), link.target()] {
            if let Entry::Vacant(slot) = replies.entry(number) {
                let reply = reads
                    .read_issue_reply(token, IssueNumber(number))
                    .await
                    .map_err(|error| format!("cannot read #{number}: {error}"))?;
                slot.insert(reply);
            }
        }
    }
    let mut ids = BTreeMap::new();
    for link in &missing {
        let target = link.target();
        let id = replies
            .get(&target)
            .and_then(|reply| reply.get("id"))
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("#{target}'s reply names no id"))?;
        ids.insert(target, id);
    }
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let writes = IssueWrites::new(api_base, owner, name, limiter).map_err(|e| e.to_string())?;
    let mut failed = None;
    for link in missing {
        let id = ids[&link.target()];
        let sent = match link {
            Link::BlockedBy { issue, .. } => {
                writes.add_blocked_by(token, IssueNumber(issue), id).await
            }
            Link::SubIssue { parent, child } => {
                writes
                    .add_sub_issue(token, IssueNumber(parent), IssueNumber(child), id)
                    .await
            }
        };
        match sent {
            Ok(LinkWrite::Added) => {
                written.lines.push(format!("{link}: added"));
                written.added.push(link);
            }
            Ok(LinkWrite::Present) => {
                written.present += 1;
                written.lines.push(format!("{link}: present"));
            }
            Err(error) => {
                failed = Some(format!("{link}: {error}"));
                break;
            }
        }
    }
    let recorded = record(request, &written.added, &replies, env);
    match (failed, recorded) {
        (None, Ok(())) => Ok(()),
        (Some(failed), Ok(())) => Err(failed),
        (None, Err(facts)) => Err(not_recorded(&facts)),
        (Some(failed), Err(facts)) => Err(format!("{failed}; {}", not_recorded(&facts))),
    }
}

/// The failure of links written whose facts were not all recorded.
fn not_recorded(errors: &str) -> String {
    format!("links written but link_changed was not recorded: {errors}")
}

/// The links read for `request`'s planned links: the home repository's blockers of each
/// blocked issue, and the parent of each child.
async fn read_links(
    reads: &GitHubReads,
    token: &Token,
    request: &Request,
) -> Result<LinksRead, String> {
    let home = format!("{}/{}", request.owner, request.name);
    let mut read = LinksRead::default();
    for link in &request.links {
        match *link {
            Link::BlockedBy { issue, .. } if !read.blocked_by.contains_key(&issue) => {
                let blockers = reads
                    .read_dependencies(token, IssueNumber(issue), Direction::BlockedBy)
                    .await
                    .map_err(|error| format!("cannot read #{issue}'s blockers: {error}"))?
                    .into_iter()
                    .filter(|dependency| dependency.repository.eq_ignore_ascii_case(&home))
                    .map(|dependency| dependency.number.0)
                    .collect();
                read.blocked_by.insert(issue, blockers);
            }
            Link::SubIssue { child, .. } if !read.parents.contains_key(&child) => {
                let parent = fact::item::parent(reads, token, child).await?;
                read.parents.insert(child, parent);
            }
            Link::BlockedBy { .. } | Link::SubIssue { .. } => {}
        }
    }
    Ok(read)
}

/// Records one `link_changed` per `added` link, its item from `replies` under `request`'s
/// config, in the journal `env` names. Every fact is tried; the failures, joined by `; `.
fn record(
    request: &Request,
    added: &[Link],
    replies: &BTreeMap<u64, Value>,
    env: Env<'_>,
) -> Result<(), String> {
    if added.is_empty() {
        return Ok(());
    }
    let dir = journal::directory(env(JOURNAL_ENV).as_deref(), env("HOME").as_deref())
        .map_err(|e| e.to_string())?;
    let (owner, name) = (request.owner.as_str(), request.name.as_str());
    let errors: Vec<String> = added
        .iter()
        .filter_map(|&link| {
            link_fact(link, replies, &request.config, owner, name)
                .and_then(|fact| {
                    fact::write(&fact, &dir, &fact::origin(), SystemTime::now)
                        .map_err(|e| e.message().to_owned())
                })
                .err()
                .map(|error| format!("{link}: {error}"))
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// The `link_changed` fact of `link`, added now, on the issue it is written on.
fn link_fact(
    link: Link,
    replies: &BTreeMap<u64, Value>,
    config: &RepoConfig,
    owner: &str,
    name: &str,
) -> Result<Fact, String> {
    let on = link.on();
    let reply = replies
        .get(&on)
        .ok_or_else(|| format!("#{on} was not read"))?;
    let resolved = fact::item::resolve(reply, config, owner, name, on)?;
    let time = fact::now_nanos(SystemTime::now()).map_err(|e| e.message().to_owned())?;
    let kind = match link {
        Link::BlockedBy { .. } => LinkKind::BlockedBy,
        Link::SubIssue { .. } => LinkKind::SubIssue,
    };
    Ok(Fact::LinkChanged(LogFact {
        item: resolved.item,
        time,
        concerns: None,
        attributes: kinds::LinkChanged {
            provenance: Provenance {
                kind: ProvenanceKind::Live,
                source: ProvenanceSource::Tool,
                gaps: None,
            },
            linked: Linked { kind },
            target: fact::item::key(owner, name, link.target())?,
            op: LinkOp::Added,
        },
    }))
}
