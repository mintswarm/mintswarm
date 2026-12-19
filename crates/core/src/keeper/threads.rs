//! The bot review threads the keeper resolves before it lands a pull request, and `tool
//! settle-threads` before approval is asked: those an address round answered `fixed`, and those a
//! later passing review round accepted.
//!
//! Only open threads whose first comment is by the bee count, and a thread's finding and round
//! are read by the rule in [`mintswarm_domain::review_threads`], which the runner's address
//! round shares.
//!
//! - **Fixed.** An address artefact titled `# Address round N:` whose frontmatter's `responses`
//!   answer the thread's finding `fixed` resolves each open bee thread of round N with that
//!   finding, replying `Fixed in SHA (address round N).`
//! - **Accepted.** The highest-numbered review round given whose frontmatter holds no
//!   findings, titled `# Review round M:`, resolves every open bee thread of an earlier round,
//!   and every one whose round cannot be read, replying `Dispute accepted: review round M
//!   ([review](URL)) passed without raising it again.`, URL the review artefact's.
//!
//! A thread in which anyone but the bee and the keeper commented after the first comment
//! ([`objected`]) is resolved by neither: an objection is the person's to close. The
//! thread read does not tell who reopened a thread, so one reopened without a comment is treated
//! as any other open thread.
//!
//! An artefact's title is the first line after its frontmatter block. An artefact that cannot
//! be read, has no such title, or whose frontmatter does not read is skipped with one line on
//! stderr, and its threads stay open; so is a review round whose frontmatter holds no
//! `findings` list, since only a present, empty list makes a round clean. [`answered`] is the
//! pure rule; [`resolve_answered`] reads the artefacts by number, each once, and writes the
//! replies unless it is a dry run.

use std::collections::BTreeSet;

use mintswarm_domain::hosting::artefact_url;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::review_threads::{finding_of, is_bee, objected, round_of, titled_round};
use mintswarm_domain::tracker::{ArtifactReads, Login, ReviewThread, Reviews, ThreadWrites};
use mintswarm_rules::frontmatter;
use serde_json::Value;

/// A thread to resolve, with the reply that resolves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answered {
    /// The thread's id.
    pub thread: String,
    /// The finding the thread raised, when its first comment names one.
    pub finding: Option<String>,
    /// The reply.
    pub reply: String,
}

/// An address round as [`answered`] reads it: its round and the findings it answered `fixed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressRound {
    /// The round, from its title.
    pub round: u64,
    /// The findings its `responses` answer `fixed`.
    pub fixed: BTreeSet<String>,
}

/// A review round as [`answered`] reads it: its round, whether it raised any finding, and its
/// artefact's URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRound {
    /// The round, from its title.
    pub round: u64,
    /// Whether its frontmatter holds no findings.
    pub clean: bool,
    /// Its artefact's URL.
    pub url: String,
}

/// The open threads to resolve, each with its reply, in thread order: a bee thread whose
/// finding an address round of its round answered `fixed` replies naming `sha`, and failing
/// that, any bee thread of a round before the highest clean review round, or of no readable
/// round, replies that the dispute was accepted. A thread someone other than `bee` and `keeper`
/// commented in after its first comment is never among them.
pub fn answered(
    threads: &[ReviewThread],
    address: &[AddressRound],
    reviews: &[ReviewRound],
    sha: &RevId,
    bee: &Login,
    keeper: &Login,
) -> Vec<Answered> {
    let accepting = reviews
        .iter()
        .filter(|review| review.clean)
        .max_by_key(|review| review.round);
    threads
        .iter()
        .filter(|thread| !thread.resolved)
        .filter(|thread| {
            thread
                .first_author
                .as_ref()
                .is_some_and(|author| is_bee(author, bee))
        })
        .filter(|thread| !objected(thread, &[bee, keeper]))
        .filter_map(|thread| {
            let body = thread.first_body.as_deref().unwrap_or_default();
            let finding = finding_of(body);
            let round = round_of(body);
            let fixed = match (&finding, round) {
                (Some(finding), Some(round)) => address
                    .iter()
                    .find(|answer| answer.round == round && answer.fixed.contains(finding))
                    .map(|answer| format!("Fixed in {} (address round {}).", sha.0, answer.round)),
                _ => None,
            };
            let reply = fixed.or_else(|| {
                let review = accepting?;
                round.is_none_or(|round| round < review.round).then(|| {
                    format!(
                        "Dispute accepted: review round {} ([review]({})) passed without \
                         raising it again.",
                        review.round, review.url
                    )
                })
            })?;
            Some(Answered {
                thread: thread.id.clone(),
                finding,
                reply,
            })
        })
        .collect()
}

/// What a resolution step is given: where the artefacts are, and what to cite.
#[derive(Clone, Debug)]
pub struct Resolution<'a> {
    /// The repository, as `owner/name`, the review artefacts' URLs name.
    pub repo: &'a str,
    /// The issue the artefacts are published on.
    pub issue: IssueNumber,
    /// The pull request whose threads are resolved.
    pub pr: PrNumber,
    /// The head the fixed replies name.
    pub sha: &'a RevId,
    /// The bee's login.
    pub bee: &'a Login,
    /// The keeper's login.
    pub keeper: &'a Login,
    /// The address artefacts' numbers on the issue.
    pub address: &'a [u64],
    /// The review artefacts' numbers on the issue.
    pub review: &'a [u64],
    /// Whether to write nothing.
    pub dry_run: bool,
}

/// Reads the address and review artefacts of `resolution` by number, each once in ascending
/// order, reads the pull request's threads, and resolves each [`answered`] thread with its
/// reply, unless it is a dry run. Each thread is added to `resolved` once it is resolved, or when
/// a dry run would resolve it, so an error leaves there those resolved before it. Each skipped
/// artefact writes one line on `stderr`.
///
/// # Errors
///
/// The tracker's error for the thread read or a write; an artefact that cannot be read is
/// skipped instead.
pub async fn resolve_answered<T>(
    tracker: &T,
    resolution: &Resolution<'_>,
    resolved: &mut Vec<Answered>,
    stderr: &mut Vec<String>,
) -> Result<(), T::Error>
where
    T: ArtifactReads + Reviews + ThreadWrites,
{
    let mut address = Vec::new();
    for number in resolution.address.iter().collect::<BTreeSet<_>>() {
        let Some((round, value)) = read_round(
            tracker,
            resolution.issue.clone(),
            *number,
            "# Address round ",
            "address",
            stderr,
        )
        .await
        else {
            continue;
        };
        let fixed = value
            .get("responses")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|answer| answer.get("response").and_then(Value::as_str) == Some("fixed"))
            .filter_map(|answer| answer.get("finding").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        address.push(AddressRound { round, fixed });
    }
    let mut reviews = Vec::new();
    for number in resolution.review.iter().collect::<BTreeSet<_>>() {
        let Some((round, value)) = read_round(
            tracker,
            resolution.issue.clone(),
            *number,
            "# Review round ",
            "review",
            stderr,
        )
        .await
        else {
            continue;
        };
        let Some(findings) = value.get("findings").and_then(Value::as_array) else {
            stderr.push(format!(
                "review round {round}: its frontmatter holds no findings list; skipped"
            ));
            continue;
        };
        let clean = findings.is_empty();
        reviews.push(ReviewRound {
            round,
            clean,
            url: artefact_url(resolution.repo, resolution.issue.0, *number),
        });
    }
    let threads = tracker.read_review_threads(resolution.pr.clone()).await?;
    for answer in answered(
        &threads,
        &address,
        &reviews,
        resolution.sha,
        resolution.bee,
        resolution.keeper,
    ) {
        if !resolution.dry_run {
            tracker
                .reply_and_resolve(answer.thread.clone(), answer.reply.clone())
                .await?;
        }
        resolved.push(answer);
    }
    Ok(())
}

/// The round and frontmatter of artefact `number`, titled `prefix N:`; `None`, with one line
/// on `stderr`, when it cannot be read, has no such title or its frontmatter does not read.
async fn read_round<T: ArtifactReads>(
    tracker: &T,
    issue: IssueNumber,
    number: u64,
    prefix: &str,
    kind: &str,
    stderr: &mut Vec<String>,
) -> Option<(u64, Value)> {
    let Ok(artifact) = tracker.read_artifact(issue, number).await else {
        stderr.push(format!("{kind} artefact {number} cannot be read; skipped"));
        return None;
    };
    let body = frontmatter::split(&artifact.body).map_or("", |(_, body)| body);
    let Some(round) = titled_round(body, prefix) else {
        stderr.push(format!(
            "artefact {number} has no '{prefix}N:' title; skipped"
        ));
        return None;
    };
    match frontmatter::read(&artifact.body) {
        Ok(document) => Some((round, document.value)),
        Err(error) => {
            stderr.push(format!(
                "{kind} round {round}: its frontmatter does not read ({error}); its threads stay \
                 open"
            ));
            None
        }
    }
}
