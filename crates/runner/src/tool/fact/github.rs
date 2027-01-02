//! The GitHub pass of `tool fact backfill --github --work-branch BRANCH`: decisions, pull request
//! facts, confidence scores, interventions, links, reverts and regression links from the GitHub
//! trail since `--since`, built by [`mintswarm_rules::trail`], `docs/architecture/metrics.md`
//! "Fact backfill". Rerun over a short window, it is the revert sweep.
//!
//! It reads everything before it writes anything, with the token in `MSW_TOKEN`:
//!
//! - the issues updated since `--since`, of any state, each with its comments and link events;
//! - the pull requests into the work branch updated since `--since`, each whole; a factory pull
//!   request, one whose head branch is `mintswarm/<N>-<slug>`, with its reviews and comments too,
//!   and a revert pull request, a `Revert "…"` title with a `Reverts <repo>#M` body line, with
//!   the pull request it reverts;
//! - the work branch's commits since `--since`: each `This reverts commit <sha>` line gives the
//!   pull request of the reverting commit and of the reverted one, both into the work branch;
//! - each distinct issue once, as the fact's item, through [`item::resolve`];
//! - the trusted authors from `tracker.ingest.trusted.authors` and the thresholds
//!   `pipeline.plan.approval.min_confidence` and `pipeline.landing.min_confidence` at `--base`,
//!   and the bee's and the keeper's logins from their App configs (`MSW_APP_CONFIG` and
//!   `MSW_KEEPER_CONFIG`, else under `HOME`);
//! - the journal, every item's facts.
//!
//! A revert goes on the reverted pull request's item, once whether its revert pull request and
//! its commit both name it, at the revert's merge. A revert of a pull request from any other
//! branch, or one whose pull requests GitHub does not list, is skipped with a line. An issue that
//! `tracker.kinds` maps to no kind gives no fact, with a line.
//!
//! Each fact the write rule ([`Seen`]) does not skip is appended in time order, and the pass
//! prints `<fact id> backfilled <kind>`, or a span's id for a `human` wait. Each skip with a reason
//! is one `fact backfill: <url>: skipped <reason>` line on stderr. A read that fails stops the
//! pass with its error, before anything of it is written.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use mintswarm_config::{IntakeTrust, RepoConfig};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Item};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{Comment, Issue, Login, PullDetail, Review};
use mintswarm_domain::trail::LinkEvent;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{AppConfig, GitHubReads, IssueQuery, IssueState, ReadError, Token};
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_rules::branch::factory_issue;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::trail::forms::{reverted_commits, reverted_pull};
use mintswarm_rules::trail::{self, Context, IssueTrail, PullTrail, Seen};

use super::item;
use super::root::Tracker;
use super::sweep;
use crate::tool::tracker::{app_login, read_token, reads, runtime};

/// What the pass reads from outside the trail: the repository, the window, the work branch and
/// the config at the base.
pub(super) struct Pass<'a> {
    pub(super) owner: &'a str,
    pub(super) repo: &'a str,
    /// `--since` as `YYYY-MM-DDTHH:MM:SSZ`.
    pub(super) since: String,
    pub(super) work_branch: BranchName,
    pub(super) config: &'a RepoConfig,
    pub(super) trust: &'a IntakeTrust,
}

/// One issue as read.
struct ReadIssue {
    issue: Issue,
    created_at: String,
    comments: Vec<Comment>,
    links: Vec<LinkEvent>,
}

/// One factory pull request as read.
struct ReadPull {
    pull: PullDetail,
    reviews: Vec<Review>,
    comments: Vec<Comment>,
}

/// A revert: the reverted pull request, the reverting one, and when it landed.
struct Revert {
    reverted: PrNumber,
    revert_pr: PrNumber,
    time: String,
    /// Where it was found, for a skip line.
    at: String,
}

/// Everything the pass read.
#[derive(Default)]
struct Trail {
    issues: Vec<ReadIssue>,
    pulls: Vec<ReadPull>,
    reverts: Vec<Revert>,
    /// Where a revert commit whose pull requests GitHub does not list was found.
    unlisted: Vec<String>,
    /// Every pull request read, by number.
    details: BTreeMap<u64, PullDetail>,
    /// Each issue's item, or why it has none.
    items: BTreeMap<u64, Result<Item, String>>,
}

/// The pass's lines: what it printed, and the journal lines to append.
pub(super) struct Written {
    pub(super) printed: Vec<String>,
    pub(super) lines: Vec<String>,
}

/// Runs the GitHub pass over the journal `dir`, as the module doc describes; skip lines go to
/// `stderr` under `prefix`.
pub(super) fn pass(
    pass: &Pass<'_>,
    tracker: Tracker<'_>,
    dir: &Path,
    origin: &Origin,
    prefix: &str,
    stderr: &mut impl Write,
) -> Result<Written, Unusable> {
    let token = read_token(tracker.env).map_err(Unusable::new)?;
    let bee = app_login(
        tracker.env,
        "bee",
        "MSW_APP_CONFIG",
        AppConfig::default_path,
    )
    .map_err(Unusable::new)?;
    let keeper = app_login(
        tracker.env,
        "keeper",
        "MSW_KEEPER_CONFIG",
        AppConfig::keeper_path,
    )
    .map_err(Unusable::new)?;
    let reads = reads(tracker.api_base, pass.owner, pass.repo).map_err(Unusable::new)?;
    let trail = runtime()
        .map_err(Unusable::new)?
        .block_on(read_trail(&reads, &token, pass))
        .map_err(|e| Unusable::new(format!("cannot read the trail: {e}")))?;
    let journal = journal_facts(dir, prefix, stderr)?;
    let mut by_item: BTreeMap<ItemKey, Vec<Fact>> = BTreeMap::new();
    for fact in &journal {
        by_item
            .entry(fact.item().key().clone())
            .or_default()
            .push(fact.clone());
    }
    let keeper = Login(keeper);
    let bots = [Login(bee), keeper.clone()];
    let context = Context {
        trusted: &pass.trust.authors,
        bots: &bots,
        keeper: Some(&keeper),
        plan_threshold: u32::try_from(pass.config.plan_approval().min_confidence).ok(),
        landing_threshold: u32::try_from(pass.config.landing().min_confidence).ok(),
    };
    let facts_of = |item: &Item| by_item.get(item.key()).cloned().unwrap_or_default();
    let mut built = Vec::new();
    let mut skip = |url: &str, reason: &str| sweep::skip(stderr, prefix, url, reason);
    for read in &trail.issues {
        let item = match trail.items.get(&read.issue.number.0) {
            Some(Ok(item)) => item,
            Some(Err(reason)) => {
                skip(&read.issue.url, reason);
                continue;
            }
            None => continue,
        };
        let out = trail::issue_facts(
            &context,
            &IssueTrail {
                item,
                body: &read.issue.body,
                created_at: &read.created_at,
                comments: &read.comments,
                links: &read.links,
            },
            &facts_of(item),
        );
        for (url, reason) in &out.skipped {
            skip(url, reason);
        }
        built.extend(out.facts);
    }
    for read in &trail.pulls {
        let Some(issue) = factory_issue(&read.pull.branch) else {
            continue;
        };
        let item = match trail.items.get(&issue.0) {
            Some(Ok(item)) => item,
            Some(Err(reason)) => {
                skip(&read.pull.url, reason);
                continue;
            }
            None => continue,
        };
        let out = trail::pull_facts(
            &context,
            &PullTrail {
                item,
                pull: &read.pull,
                reviews: &read.reviews,
                comments: &read.comments,
            },
            &facts_of(item),
        );
        for (url, reason) in &out.skipped {
            skip(url, reason);
        }
        built.extend(out.facts);
    }
    for at in &trail.unlisted {
        skip(
            at,
            "no pull request into the work branch holds the revert or the reverted commit",
        );
    }
    for revert in &trail.reverts {
        let Some(detail) = trail.details.get(&revert.reverted.0) else {
            continue;
        };
        let Some(issue) = factory_issue(&detail.branch) else {
            skip(
                &revert.at,
                "the reverted pull request is from no factory branch",
            );
            continue;
        };
        let item = match trail.items.get(&issue.0) {
            Some(Ok(item)) => item,
            Some(Err(reason)) => {
                skip(&revert.at, reason);
                continue;
            }
            None => continue,
        };
        let Some(time) = trail::nanos(&revert.time) else {
            skip(&revert.at, "the revert has no merge time");
            continue;
        };
        built.push(trail::reverted(
            item,
            revert.reverted.0,
            revert.revert_pr.0,
            time,
        ));
    }
    let mut kept = Seen::new(&journal).admit_all(built);
    kept.sort_by_key(Fact::instant);
    let mut written = Written {
        printed: Vec::new(),
        lines: Vec::new(),
    };
    for fact in kept {
        let id = fact
            .fact_id()
            .map_or_else(|| fact.span_id().to_string(), |id| id.to_string());
        match otlp::encode_line(&fact, origin) {
            Ok(line) => {
                written
                    .printed
                    .push(format!("{id} backfilled {}", fact.kind().tag()));
                written.lines.push(line);
            }
            Err(e) => skip(&id, &format!("cannot encode the fact: {e}")),
        }
    }
    Ok(written)
}

/// Every fact of the journal `dir`, oldest day first and in line order within a day; each
/// skipped part is one `<prefix>: <path>: skipped <reason>` line.
fn journal_facts(dir: &Path, prefix: &str, stderr: &mut impl Write) -> Result<Vec<Fact>, Unusable> {
    let mut days = Vec::new();
    for day in otlp::journal::read(dir).map_err(|e| Unusable::new(e.to_string()))? {
        let day = day.map_err(|e| Unusable::new(e.to_string()))?;
        for skipped in &day.skipped {
            sweep::skip(
                stderr,
                prefix,
                &skipped.path.display().to_string(),
                &skipped.reason.to_string(),
            );
        }
        days.push(day.into_facts());
    }
    Ok(days.into_iter().rev().flatten().collect())
}

/// The first pull request of `pulls` into `branch`.
fn into_branch(
    pulls: Vec<mintswarm_github::CommitPull>,
    branch: &BranchName,
) -> Option<mintswarm_github::CommitPull> {
    pulls.into_iter().find(|pull| &pull.base == branch)
}

/// Reads the trail the module doc lists.
async fn read_trail(
    reads: &GitHubReads,
    token: &Token,
    pass: &Pass<'_>,
) -> Result<Trail, ReadError> {
    let mut trail = Trail::default();
    let repo = format!("{}/{}", pass.owner, pass.repo);
    let listed = reads
        .list_issues(
            token,
            &IssueQuery {
                state: IssueState::All,
                since: Some(pass.since.clone()),
                labels: Vec::new(),
                creator: None,
            },
        )
        .await?;
    let mut numbers: BTreeSet<u64> = BTreeSet::new();
    for issue in listed.issues {
        let number = issue.number.clone();
        let read = reads.read_issue(token, number.clone(), None).await?;
        let links = reads.read_link_events(token, number.clone()).await?;
        numbers.insert(number.0);
        trail.issues.push(ReadIssue {
            created_at: read.created_at.unwrap_or_default(),
            issue: read.issue,
            comments: read.comments,
            links,
        });
    }
    let mut reverted: Vec<(PrNumber, PrNumber, Option<String>, String)> = Vec::new();
    for summary in reads
        .list_pulls_since(token, &pass.work_branch, &pass.since)
        .await?
    {
        let detail = reads.read_pull(token, summary.number.clone()).await?;
        if let Some(issue) = factory_issue(&detail.branch) {
            numbers.insert(issue.0);
            let reviews = reads.read_reviews(token, summary.number.clone()).await?;
            let comments = reads
                .read_issue(token, IssueNumber(summary.number.0), None)
                .await?
                .comments;
            trail.pulls.push(ReadPull {
                pull: detail.clone(),
                reviews,
                comments,
            });
        }
        if let Some(target) = reverted_pull(&detail.title, &detail.body, &repo) {
            reverted.push((
                PrNumber(target),
                detail.number.clone(),
                detail.merged_at.clone(),
                detail.url.clone(),
            ));
        }
        trail.details.insert(detail.number.0, detail);
    }
    for commit in reads
        .list_branch_commits(token, &pass.work_branch, &pass.since)
        .await?
    {
        for sha in reverted_commits(&commit.message) {
            let at = format!("commit {}", commit.sha);
            let reverting = into_branch(
                reads
                    .read_commit_pulls(token, &RevId(commit.sha.clone()))
                    .await?,
                &pass.work_branch,
            );
            let target = into_branch(
                reads.read_commit_pulls(token, &RevId(sha)).await?,
                &pass.work_branch,
            );
            match (reverting, target) {
                (Some(reverting), Some(target)) => reverted.push((
                    target.number,
                    reverting.number,
                    reverting
                        .merged_at
                        .or_else(|| Some(commit.committed_at.clone())),
                    at,
                )),
                _ => trail.unlisted.push(at),
            }
        }
    }
    for (target, revert_pr, time, at) in reverted {
        if let std::collections::btree_map::Entry::Vacant(entry) = trail.details.entry(target.0) {
            entry.insert(reads.read_pull(token, target.clone()).await?);
        }
        if let Some(issue) = trail
            .details
            .get(&target.0)
            .and_then(|detail| factory_issue(&detail.branch))
        {
            numbers.insert(issue.0);
        }
        trail.reverts.push(Revert {
            reverted: target,
            revert_pr,
            time: time.unwrap_or_default(),
            at,
        });
    }
    for number in numbers {
        let reply = reads.read_issue_reply(token, IssueNumber(number)).await?;
        trail.items.insert(
            number,
            item::resolve(&reply, pass.config, pass.owner, pass.repo, number)
                .map(|resolved| resolved.item),
        );
    }
    Ok(trail)
}
