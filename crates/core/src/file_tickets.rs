//! The plane's built-in `file_tickets`: an approved decomposition's children filed on the tracker,
//! each with its type and labels, linked as a sub-issue of the parent, and blocked by the siblings
//! its `depends_on` names and the existing issues its `external_waits` number.
//!
//! Its contract is the catalogue entry `builtins::signature("file_tickets")`
//! ([`mintswarm_domain::pipeline::builtins`]): the input `decomposition`, an artefact whose
//! frontmatter reads as `decomposition_data`; the output `tickets`, a [`TicketRefsData`]; and the
//! outcomes `done` and `partial` ([`FileTicketsOutcome`]). Nothing dispatches a built-in yet: until
//! the job queue does (#753), the plane's tool `mintswarm-server tool file-tickets` runs it for one
//! parent. A `file_children` job handler will call [`file_tickets`] and map its answer onto
//! `JobKind::FileChildren`'s events: [`FileTicketsOutcome::Done`] to `children_filed`, with
//! [`Filed::children`] as the planner's `FiledChild` list; [`FileTicketsError::ParentType`] to
//! `parent_type_refused`; [`FileTicketsError::InputUnusable`] to `input_unusable`; and a
//! [`FileTicketsOutcome::Partial`] to the pipeline's restart.
//!
//! The tracker it runs on files as the keeper ([`KeeperClient`](crate::keeper_client::KeeperClient)
//! in the tool, the fake tracker in tests). [`approved_decomposition`] reads the decomposition
//! artefact the approval record binds and holds its canonical bytes to the record's sha256; in the
//! plane the same bytes come from the blob store under that digest.
//!
//! [`file_tickets`] works in this order, and writes nothing before its sixth step:
//! 1. it renders the decomposition offline and refuses it on any of the shared checks (sections,
//!    keys, siblings, cycles, external waits), or when its sha256 is not the one given;
//! 2. it reads the parent and refuses one that is neither a plan nor a design issue;
//! 3. it finds the record among the parent's comments by id, and requires it to be by the filer,
//!    to be a `decomposition approved` record and to bind the decomposition's sha256;
//! 4. it renders the children with the record's approval sentence;
//! 5. it finds the children an earlier round filed, by the key line their body opens with, among
//!    the parent's sub-issues and the filer's issues of any state updated since the approval
//!    record was posted, which every child is filed after. GitHub's listing lags behind a
//!    create, so while a child is still unaccounted for it reads the listing again, three reads in
//!    all, [`LISTING_WAITS`] apart, through the injected pause. Two issues for one key, and a found
//!    child whose type or labels are not the rendered ones, are refused;
//! 6. it files each child it did not find, unless the child names an `existing` issue, which is
//!    filed as none and not linked, and links each found child that is not yet a sub-issue;
//! 7. it adds each blocked-by link the tracker does not list yet, on the child's own issue or its
//!    `existing` one.
//!
//! A tracker failure after the refusals ends the round [`FileTicketsOutcome::Partial`], with what
//! it did before and the failure kept; a restart finds what it filed and adds only what is
//! missing. The tickets list every child with an issue, in decomposition order, whichever round
//! filed it.

use std::future::Future;
use std::num::NonZeroU64;
use std::time::Duration;

use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::record_kinds::{TicketRef, TicketRefsData};
use mintswarm_domain::tracker::{
    ArtifactReads, Direction, Issue, IssueType, Issues, LinkKind, Links, Login, SubItem,
    TrackerBase,
};
use mintswarm_domain::{ArtefactKind, ChildKind};
use mintswarm_github::{IssueQuery, IssueState};
use mintswarm_proto::job::planner::{ChildDependency, FiledChild};
use mintswarm_proto::job::v1::WorkItemKind;
use mintswarm_rules::binding::digest;
use mintswarm_rules::children::{self, Inputs, RenderedChild, approval_sentence, filed_key};
use mintswarm_rules::command::PackageKind;
use mintswarm_rules::output::canonical;
use mintswarm_rules::pr_labels;
use mintswarm_rules::render::decision::{self, Bound, Marker, Ruling};

use crate::tracker::Listing;

pub use mintswarm_github::LISTING_WAITS;

/// The outcome of a round, named as the catalogue entry names its outcomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileTicketsOutcome {
    /// Every child has its issue, its sub-issue link and its blocked-by links.
    Done,
    /// A tracker failure stopped the round; a restart completes it.
    Partial,
}

impl FileTicketsOutcome {
    /// The outcome's name in the catalogue: `done` or `partial`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Partial => "partial",
        }
    }
}

/// Why a round wrote nothing.
#[derive(Debug, thiserror::Error)]
pub enum FileTicketsError<E: std::error::Error + 'static> {
    /// The parent is neither a plan nor a design issue.
    #[error(
        "refusing to file children under #{issue}: its kind is {}, neither plan nor design",
        found.map_or("none", issue_type_name)
    )]
    ParentType {
        /// The parent.
        issue: u64,
        /// Its kind, `None` when it has none.
        found: Option<IssueType>,
    },
    /// The decomposition, the record or the children already filed cannot be used.
    #[error("{0}")]
    InputUnusable(String),
    /// A tracker read before any write failed.
    #[error("a tracker read failed before any write")]
    Read(#[source] E),
}

fn issue_type_name(kind: IssueType) -> &'static str {
    match kind {
        IssueType::Design => "design",
        IssueType::Plan => "plan",
        IssueType::Implementation => "implementation",
    }
}

fn unusable<E: std::error::Error + 'static>(reason: impl Into<String>) -> FileTicketsError<E> {
    FileTicketsError::InputUnusable(reason.into())
}

/// The decomposition an approval record binds, in canonical form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedDecomposition {
    /// Its canonical text.
    pub text: String,
    /// The sha256 of that text, as 64 lowercase hexadecimal characters.
    pub sha256: String,
    /// Where people read it: the artefact's URL on the parent.
    pub url: String,
}

/// The decomposition artefact the record `record_body` at `record_url` binds, read from `parent`
/// through `tracker`: the artefact the record's binding list names, which `artefact` must agree
/// with when given, or for a record that binds only its digest the artefact `artefact` names.
/// Its canonical bytes must have the sha256 the record binds; its URL is the record's issue URL
/// with `/artifacts/<number>`.
pub async fn approved_decomposition<T: ArtifactReads>(
    tracker: &T,
    parent: IssueNumber,
    record_body: &str,
    record_url: &str,
    artefact: Option<u64>,
) -> Result<ApprovedDecomposition, FileTicketsError<T::Error>> {
    let (number, sha256) = match decision::bound(record_body) {
        Some(Bound::Listed(entries)) => {
            let entry = entries
                .iter()
                .find(|entry| entry.kind == ArtefactKind::Decomposition)
                .ok_or_else(|| unusable("the record's binding list names no decomposition"))?;
            if let Some(given) = artefact
                && given != entry.number
            {
                return Err(unusable(format!(
                    "--artefact {given} is not the decomposition the record binds, artefact {}",
                    entry.number
                )));
            }
            (entry.number, entry.sha256.clone())
        }
        Some(Bound::DigestOnly {
            kind: ArtefactKind::Decomposition,
            sha256,
        }) => {
            let number = artefact.ok_or_else(|| {
                unusable("the record binds only its digest; name the decomposition artefact")
            })?;
            (number, sha256)
        }
        Some(Bound::DigestOnly { .. }) => {
            return Err(unusable("the record is not a decomposition's"));
        }
        None => return Err(unusable("the record binds nothing")),
    };
    let artifact = tracker
        .read_artifact(parent, number)
        .await
        .map_err(FileTicketsError::Read)?;
    let text = canonical(&artifact.body);
    if digest(text.as_bytes()) != sha256 {
        return Err(unusable(format!(
            "artefact {number} does not have the sha256 the record binds, {sha256}"
        )));
    }
    let issue_url = record_url.split('#').next().unwrap_or(record_url);
    Ok(ApprovedDecomposition {
        text,
        sha256,
        url: format!("{issue_url}/artifacts/{number}"),
    })
}

/// The component labels of a loaded repository `config`, checked as the pull request labelling
/// rule checks them: the template and per-name labels of `tracker.components`, in either mode,
/// with `component:{name}` the template when none is set outside labels mode; why they are
/// unusable otherwise.
pub fn component_labels(config: &mintswarm_config::RepoConfig) -> Result<ComponentLabels, String> {
    pr_labels::view_of(config)
        .map(|view| view.labels)
        .map_err(|error| error.to_string())
}

/// What a round of [`file_tickets`] is given.
#[derive(Clone, Debug)]
pub struct FileTickets<'a> {
    /// The parent issue.
    pub parent: IssueNumber,
    /// The approved decomposition.
    pub decomposition: &'a ApprovedDecomposition,
    /// The id of the approval record's comment on the parent.
    pub record_id: u64,
    /// The approval record's URL.
    pub record_url: &'a str,
    /// The login that files: the record's author, and the author of every child it files.
    pub filer: &'a Login,
    /// The repository a same-repository dependency names, `owner/name`.
    pub repository: &'a str,
    /// The labels every child carries, `tracker.ingest.trusted.labels`.
    pub trusted_labels: &'a [String],
    /// The component labels each child's components are labelled by.
    pub component_labels: &'a ComponentLabels,
}

/// How a child came to have its issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketState {
    /// This round filed it.
    Filed,
    /// An earlier round filed it, and this round found it.
    Found,
    /// The decomposition names an existing issue for it.
    Existing,
}

impl TicketState {
    /// The state's word: `filed`, `found` or `existing`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Filed => "filed",
            Self::Found => "found",
            Self::Existing => "existing",
        }
    }
}

/// A child with its issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildTicket {
    /// The child's key.
    pub key: String,
    /// How it came to have its issue.
    pub state: TicketState,
    /// The child as the planner reads it: its issue, its kind and its blocked-by links, a
    /// sibling by its index among [`Filed::children`].
    pub child: FiledChild,
    /// The issue's type: the rendered one for a filed child, and the one the round read for a
    /// found or existing child, `None` when it maps to none.
    pub issue_type: Option<IssueType>,
    /// The issue's labels: the rendered ones for a filed child, and the ones the round read for
    /// a found or existing child.
    pub labels: Vec<String>,
}

/// Which link a round added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkAdded {
    /// The target was linked as a sub-issue of the issue.
    SubIssue,
    /// The issue was made blocked by the target.
    BlockedBy,
}

impl LinkAdded {
    /// The link kind's name in a `link_changed` fact: `sub_issue` or `blocked_by`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SubIssue => "sub_issue",
            Self::BlockedBy => "blocked_by",
        }
    }
}

/// A link a round added: on `issue`, to `target`, at `time`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddedLink {
    /// The issue the link is recorded on: the parent for a sub-issue, the blocked issue for a
    /// blocker.
    pub issue: IssueNumber,
    pub kind: LinkAdded,
    pub target: IssueNumber,
    /// When it was added, as the round's clock gave it.
    pub time: u64,
}

/// What a round did.
#[derive(Debug)]
pub struct Filed<E> {
    pub outcome: FileTicketsOutcome,
    /// The `tickets` output: every child with an issue, in decomposition order, and `partial`
    /// when the outcome is.
    pub tickets: TicketRefsData,
    /// Every child with an issue, in decomposition order.
    pub children: Vec<ChildTicket>,
    /// The links the round added, in order.
    pub links: Vec<AddedLink>,
    /// The tracker failure that ended a partial round.
    pub error: Option<E>,
}

/// A child's issue, as found or filed.
#[derive(Clone, Debug)]
struct Ticket {
    number: IssueNumber,
    url: String,
    state: TicketState,
    issue_type: Option<IssueType>,
    labels: Vec<String>,
}

/// Runs one round of the built-in for `input` on `tracker`, as the module doc says. `pause` waits
/// between the listing's reads, and `now` stamps each link added.
pub async fn file_tickets<T, P, F>(
    tracker: &T,
    input: &FileTickets<'_>,
    pause: P,
    now: impl Fn() -> u64,
) -> Result<Filed<<T as TrackerBase>::Error>, FileTicketsError<<T as TrackerBase>::Error>>
where
    T: Issues + Links + Listing<Error = <T as TrackerBase>::Error>,
    P: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let parent = input.parent.clone();
    let decomposition = input.decomposition;
    // 1. Offline: the decomposition and its digest.
    if digest(decomposition.text.as_bytes()) != decomposition.sha256 {
        return Err(unusable(
            "the decomposition does not have the sha256 it is given",
        ));
    }
    let inputs = |sentence| Inputs {
        parent: parent.0,
        approval_sentence: sentence,
        decomposition_url: &decomposition.url,
        trusted_labels: input.trusted_labels,
        component_labels: input.component_labels,
    };
    children::render(&decomposition.text, &inputs(""))
        .map_err(|refused| unusable(format!("the decomposition: {refused}")))?;
    // 2. The parent.
    let read = tracker
        .read_issue(parent.clone(), None)
        .await
        .map_err(FileTicketsError::Read)?;
    match read.issue.issue_type {
        Some(IssueType::Plan | IssueType::Design) => {}
        found => {
            return Err(FileTicketsError::ParentType {
                issue: parent.0,
                found,
            });
        }
    }
    // 3. The record.
    let record = read
        .comments
        .iter()
        .find(|comment| comment.id == input.record_id)
        .ok_or_else(|| {
            unusable(format!(
                "#{} has no comment {}, the approval record",
                parent.0, input.record_id
            ))
        })?;
    if !record.author.0.eq_ignore_ascii_case(&input.filer.0) {
        return Err(unusable(format!(
            "the approval record is by {}, not {}",
            record.author.0, input.filer.0
        )));
    }
    let approved = matches!(
        decision::read(&record.body),
        Some(Marker::Decision {
            kind: PackageKind::Decomposition,
            ruling: Ruling::Approved,
            ..
        })
    );
    if !approved {
        return Err(unusable("the record is no decomposition approval"));
    }
    let binds = match decision::bound(&record.body) {
        Some(Bound::Listed(entries)) => entries.iter().any(|entry| {
            entry.kind == ArtefactKind::Decomposition && entry.sha256 == decomposition.sha256
        }),
        Some(Bound::DigestOnly { sha256, .. }) => sha256 == decomposition.sha256,
        None => false,
    };
    if !binds {
        return Err(unusable(
            "the approval record does not bind the decomposition's sha256",
        ));
    }
    // 4. The children, with the record's sentence.
    let sentence = approval_sentence(&record.body, input.record_url)
        .ok_or_else(|| unusable("the approval record gives no approval sentence"))?;
    let rendered = children::render(&decomposition.text, &inputs(&sentence))
        .map_err(|refused| unusable(format!("the decomposition: {refused}")))?;
    // 5. What earlier rounds filed.
    let since = record.created_at.clone();
    let (mut tickets, mut linked) = discover(tracker, input, &rendered, &since, &pause).await?;
    // 6 and 7. The writes.
    let mut links = Vec::new();
    let error = write(
        tracker,
        input,
        &rendered,
        &mut tickets,
        &mut linked,
        &mut links,
        &now,
    )
    .await
    .err();
    let outcome = if error.is_none() {
        FileTicketsOutcome::Done
    } else {
        FileTicketsOutcome::Partial
    };
    Ok(report(&rendered, &tickets, outcome, links, error))
}

/// The tickets earlier rounds filed or the decomposition names, by child, and the parent's
/// sub-issues, read before any write. The filer's listing is bounded to the issues updated at or
/// after `since`, the approval record's creation time.
async fn discover<T, P, F>(
    tracker: &T,
    input: &FileTickets<'_>,
    rendered: &[RenderedChild],
    since: &str,
    pause: &P,
) -> Result<(Vec<Option<Ticket>>, Vec<u64>), FileTicketsError<<T as TrackerBase>::Error>>
where
    T: Issues + Links + Listing<Error = <T as TrackerBase>::Error>,
    P: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let parent = input.parent.0;
    let linked: Vec<u64> = tracker
        .read_links(input.parent.clone())
        .await
        .map_err(FileTicketsError::Read)?
        .into_iter()
        .filter(|link| link.kind == LinkKind::SubItem)
        .map(|link| link.number)
        .collect();
    // Every issue carrying a child's key line, by number.
    let mut keyed: Vec<Issue> = Vec::new();
    let keep = |issue: Issue, keyed: &mut Vec<Issue>| {
        let ours = filed_key(parent, &issue.body)
            .is_some_and(|key| rendered.iter().any(|child| child.key == key));
        if ours && !keyed.iter().any(|known| known.number == issue.number) {
            keyed.push(issue);
        }
    };
    for number in &linked {
        let issue = tracker
            .read_issue(IssueNumber(*number), None)
            .await
            .map_err(FileTicketsError::Read)?
            .issue;
        keep(issue, &mut keyed);
    }
    // Every child is filed after the approval record, and an issue's update time is never
    // before its creation, so the filer's issues updated before the record are none of them.
    let query = IssueQuery {
        state: IssueState::All,
        since: Some(since.to_owned()),
        labels: Vec::new(),
        creator: Some(input.filer.clone()),
    };
    let mut waits = LISTING_WAITS.iter();
    loop {
        let listed = tracker
            .list_issues(&query)
            .await
            .map_err(FileTicketsError::Read)?;
        for issue in listed.issues {
            keep(issue, &mut keyed);
        }
        let missing = rendered.iter().any(|child| {
            child.existing.is_none()
                && !keyed
                    .iter()
                    .any(|issue| filed_key(parent, &issue.body) == Some(child.key.as_str()))
        });
        if !missing {
            break;
        }
        let Some(wait) = waits.next() else {
            break;
        };
        pause(*wait).await;
    }
    let mut tickets = Vec::with_capacity(rendered.len());
    for child in rendered {
        if let Some(number) = child.existing {
            let issue = tracker
                .read_issue(IssueNumber(number), None)
                .await
                .map_err(FileTicketsError::Read)?
                .issue;
            tickets.push(Some(Ticket {
                number: issue.number,
                url: issue.url,
                state: TicketState::Existing,
                issue_type: issue.issue_type,
                labels: issue.labels,
            }));
            continue;
        }
        let found: Vec<&Issue> = keyed
            .iter()
            .filter(|issue| filed_key(parent, &issue.body) == Some(child.key.as_str()))
            .collect();
        match found.as_slice() {
            [] => tickets.push(None),
            [issue] => {
                check_found(child, issue)?;
                tickets.push(Some(Ticket {
                    number: issue.number.clone(),
                    url: issue.url.clone(),
                    state: TicketState::Found,
                    issue_type: issue.issue_type,
                    labels: issue.labels.clone(),
                }));
            }
            several => {
                let numbers: Vec<String> = several
                    .iter()
                    .map(|issue| format!("#{}", issue.number.0))
                    .collect();
                return Err(unusable(format!(
                    "child '{}': {} were all filed for it; close all but one",
                    child.key,
                    numbers.join(", ")
                )));
            }
        }
    }
    Ok((tickets, linked))
}

/// Refuses a found child whose kind or labels are not the rendered ones.
fn check_found<E: std::error::Error + 'static>(
    child: &RenderedChild,
    issue: &Issue,
) -> Result<(), FileTicketsError<E>> {
    if issue.issue_type != Some(child.issue_type) {
        return Err(unusable(format!(
            "child '{}': #{} has kind {}, not {}; fix its type",
            child.key,
            issue.number.0,
            issue.issue_type.map_or("none", issue_type_name),
            issue_type_name(child.issue_type)
        )));
    }
    let missing: Vec<&str> = child
        .labels
        .iter()
        .filter(|label| {
            !issue
                .labels
                .iter()
                .any(|held| held.eq_ignore_ascii_case(label))
        })
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(unusable(format!(
            "child '{}': #{} lacks the labels {}; add them",
            child.key,
            issue.number.0,
            missing.join(", ")
        )));
    }
    Ok(())
}

/// Steps 6 and 7: files and links what is missing, adding to `tickets`, `linked` and `links`;
/// the first tracker failure ends it.
async fn write<T>(
    tracker: &T,
    input: &FileTickets<'_>,
    rendered: &[RenderedChild],
    tickets: &mut [Option<Ticket>],
    linked: &mut Vec<u64>,
    links: &mut Vec<AddedLink>,
    now: &impl Fn() -> u64,
) -> Result<(), <T as TrackerBase>::Error>
where
    T: Issues + Links,
{
    let parent = input.parent.clone();
    for (child, ticket) in rendered.iter().zip(tickets.iter_mut()) {
        match ticket {
            Some(found) if found.state == TicketState::Existing => {}
            Some(found) => {
                if !linked.contains(&found.number.0) {
                    tracker
                        .link_sub_item(parent.clone(), found.number.clone())
                        .await?;
                    linked.push(found.number.0);
                    links.push(added(&parent, LinkAdded::SubIssue, &found.number, now));
                }
            }
            None => {
                let item = SubItem {
                    title: child.title.clone(),
                    body: child.body.clone(),
                    labels: child.labels.clone(),
                    issue_type: Some(child.issue_type),
                };
                let issue = tracker.create_sub_item(parent.clone(), item).await?;
                linked.push(issue.number.0);
                links.push(added(&parent, LinkAdded::SubIssue, &issue.number, now));
                *ticket = Some(Ticket {
                    number: issue.number,
                    url: issue.url,
                    state: TicketState::Filed,
                    issue_type: Some(child.issue_type),
                    labels: child.labels.clone(),
                });
            }
        }
    }
    for (index, child) in rendered.iter().enumerate() {
        let Some(own) = tickets[index].as_ref().map(|t| t.number.clone()) else {
            continue;
        };
        let mut blockers: Vec<IssueNumber> = child
            .depends_on
            .iter()
            .filter_map(|key| rendered.iter().position(|c| &c.key == key))
            .filter_map(|at| tickets[at].as_ref().map(|t| t.number.clone()))
            .collect();
        blockers.extend(
            child
                .external_waits
                .iter()
                .map(|wait| IssueNumber(u64::from(*wait))),
        );
        if blockers.is_empty() {
            continue;
        }
        let listed = tracker
            .read_dependencies(own.clone(), Direction::BlockedBy)
            .await?;
        let mut present: Vec<IssueNumber> = listed
            .into_iter()
            .filter(|dependency| dependency.repository.eq_ignore_ascii_case(input.repository))
            .map(|dependency| dependency.number)
            .collect();
        for blocker in blockers {
            if present.contains(&blocker) {
                continue;
            }
            tracker
                .link_dependency(own.clone(), blocker.clone())
                .await?;
            links.push(added(&own, LinkAdded::BlockedBy, &blocker, now));
            present.push(blocker);
        }
    }
    Ok(())
}

fn added(
    issue: &IssueNumber,
    kind: LinkAdded,
    target: &IssueNumber,
    now: &impl Fn() -> u64,
) -> AddedLink {
    AddedLink {
        issue: issue.clone(),
        kind,
        target: target.clone(),
        time: now(),
    }
}

/// The round's answer: the tickets and children of every child with an issue, in order.
fn report<E>(
    rendered: &[RenderedChild],
    tickets: &[Option<Ticket>],
    outcome: FileTicketsOutcome,
    links: Vec<AddedLink>,
    error: Option<E>,
) -> Filed<E> {
    let mut refs = Vec::new();
    let mut children = Vec::new();
    // The index among `children` of each rendered child that has an issue.
    let mut next = 0;
    let positions: Vec<Option<usize>> = tickets
        .iter()
        .map(|ticket| {
            ticket.as_ref().map(|_| {
                next += 1;
                next - 1
            })
        })
        .collect();
    for (child, ticket) in rendered.iter().zip(tickets) {
        let Some(ticket) = ticket else { continue };
        if let Some(number) = NonZeroU64::new(ticket.number.0) {
            refs.push(TicketRef {
                key: child.key.clone(),
                number,
                url: ticket.url.clone(),
            });
        }
        let mut blocked_by: Vec<ChildDependency> = child
            .depends_on
            .iter()
            .filter_map(|key| rendered.iter().position(|c| &c.key == key))
            .filter_map(|at| positions[at].map(ChildDependency::Sibling))
            .collect();
        blocked_by.extend(
            child
                .external_waits
                .iter()
                .map(|wait| ChildDependency::Issue(IssueNumber(u64::from(*wait)))),
        );
        children.push(ChildTicket {
            key: child.key.clone(),
            state: ticket.state,
            child: FiledChild {
                issue: ticket.number.clone(),
                kind: match child.kind {
                    ChildKind::Implementation => WorkItemKind::Implementation,
                    ChildKind::Plan => WorkItemKind::Plan,
                },
                blocked_by,
            },
            issue_type: ticket.issue_type,
            labels: ticket.labels.clone(),
        });
    }
    Filed {
        outcome,
        tickets: TicketRefsData {
            tickets: refs,
            partial: outcome == FileTicketsOutcome::Partial,
        },
        children,
        links,
        error,
    }
}
