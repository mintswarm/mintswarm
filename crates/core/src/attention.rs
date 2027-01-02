//! The Control API's `AttentionService` (design #926, §8.1 and §10): the reads `ListAttention`
//! and `GetItemAttention`, served over the open interaction jobs, lock-free, with the domain's
//! rules of [`mintswarm_domain::interaction::attention`]; and the writes `Respond`, `SaveDraft`,
//! `AnswerPermission` and `Answer`, with the read `ListDrafts`, served in `attention/write.rs`
//! over the replies' store ([`PgReplies`], on the queue's blob store) and the item rules' locked
//! writes; `Answer` is answered `UNIMPLEMENTED` until #1966.
//!
//! - **One snapshot per call.** Each call reads, in one snapshot of the job queue's database: the
//!   project's open interaction jobs with their records ([`PgJobQueue::interactions_in`]); the
//!   tracker rows of their items, with their owners; the pull rows of their pull requests, with
//!   their heads; and the runner jobs that open `capacity` jobs block. `GetItemAttention` also
//!   reads the item's live runs, the live run that holds its default owner row and its
//!   question-set asks, through the replies' reads.
//! - **Entries.** An entry is an open interaction a person can answer now: a job that something
//!   still blocks is not one, and a `capacity` job never is; those are served as
//!   `waiting_for_runner`. Every entry carries its interaction's id, its served subject whole, as
//!   canonical JSON, and that subject's digest ([`served_sha256`]): a review request's is joined
//!   by its pull request and current head, and an escalation on a pull request's by its pull
//!   request. Its reference, outcomes and GitHub link are served empty until #1966.
//! - **Rows.** One per work item, with its counts per kind; one per pull request without a work
//!   item, holding its review requests and escalations whole; and one per notice. Rows sort by
//!   [`row_order`] and page by a keyset of group, oldest entry and row key, bound to the project
//!   and the view.
//! - **The default view** ([`Viewer`]) is the caller's: the session of the request's
//!   `authorization` with its active GitHub link (`with_caller`). A caller the plane cannot
//!   identify sees every row.
//! - **Team reads.** For an identified caller's default view only, after the snapshot, the
//!   members of each team that an open notice or review request names are read through
//!   [`TeamMembers`], each bounded by the team read timeout. A read that fails or times out is
//!   logged with its team: a notice addressed to that team stays shown, and a review request
//!   asked of it counts as not the caller's. Without a [`TeamMembers`] every read counts as
//!   failed.
//! - **`GetItemAttention`** serves the item's live runs, first admitted first, the domain's
//!   [`default_run`] marked; its answerable entries; and each question set already answered whose
//!   asking job is bound to a live run that does not hold the item's default owner row, as
//!   answered, with `resumes_after` naming the run that holds it.
//!
//! The reads' errors are `ObserveService`'s: `PROJECT_NOT_FOUND`, `ITEM_NOT_FOUND` for an issue
//! with no full row in the tracker repository, `PAGE_SIZE_INVALID`, `PAGE_TOKEN_INVALID`,
//! `FILTER_INVALID` for an unknown view, `DATABASE_UNAVAILABLE` and `DATABASE_FAILED`. The
//! writes' are listed in `attention/write.rs`.

mod deadline;
#[cfg(test)]
mod deadline_test;
mod sql;
mod write;

#[cfg(all(test, feature = "pg-tests"))]
mod service_test;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::digest::canonical_json;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::interaction::attention::{
    EntryKind, Group, ItemEntry, Joined, Viewer, item_in_view, notice_in_view, pull_escalation,
    pull_escalation_in_view, review_request_in_view, row_order, served_sha256, served_subject,
};
use mintswarm_domain::interaction::notice::NoticeContent;
use mintswarm_domain::interaction::reply::default_run;
use mintswarm_domain::item_dag::ItemState;
use mintswarm_domain::item_dag::pull::PullPhase;
use mintswarm_domain::item_dag::review_request::{ReviewRequestSubject, Reviewer};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::assignment::Requirements;
use mintswarm_proto::job::v1::InteractionKind;
use mintswarm_proto::watch::v1::UntrustedText;
use serde_json::Value;
use tokio_postgres::Row;
use tonic::metadata::MetadataMap;
use tonic::{Code, Request, Response, Status};

use self::deadline::human_call_deadline;
use crate::availability::load::Availability;
use crate::blob::PgBlobs;
use crate::executor::reconcile::github::GitHubReconcileReads;
use crate::executor::reconcile::pull::PullReads;
use crate::item_dag::micros;
use crate::observe::page_token::{self, After, AttentionCursor, Rpc};
use crate::observe::{
    after, error, invalid_filter, invalid_token, item_state, jobs_error, page_size,
    project_not_found, pull_phase, timestamp,
};
use crate::queue::{
    InteractionRecord, LimitedClient, ListedInteraction, PgJobQueue, PgJobQueueError, tx_error,
};
use crate::reply::{self, PgReplies, RepliesError};
use crate::tracker::github::InstallationTokens;
use crate::watch::{AdmissionLookup, AdmissionSettings, ProjectAdmission, untrusted};

/// How long one team's members read may take before it counts as failed.
pub const TEAM_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// A team members read's future: the members' logins, or why the read failed.
pub type MembersRead<'a> = Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send + 'a>>;

/// Reads the members of a team of a repository's owner, as `reconcile_pull` reads them.
pub trait TeamMembers: Send + Sync {
    /// Every member of the team `slug` of `repository`'s owner, under `settings`.
    fn members<'a>(
        &'a self,
        repository: &'a str,
        settings: &'a AdmissionSettings,
        slug: &'a str,
    ) -> MembersRead<'a>;
}

impl<T: InstallationTokens + 'static> TeamMembers for GitHubReconcileReads<T> {
    fn members<'a>(
        &'a self,
        repository: &'a str,
        settings: &'a AdmissionSettings,
        slug: &'a str,
    ) -> MembersRead<'a> {
        Box::pin(async move {
            PullReads::read_team_members(self, repository, settings, slug)
                .await
                .map(|members| members.into_iter().map(|login| login.0).collect())
                .map_err(|error| error.to_string())
        })
    }
}

/// A caller login read's future: the login, or `None` for a caller the plane cannot identify.
pub type LoginRead<'a> = Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;

/// Identifies the caller of a request.
pub trait CallerLogin: Send + Sync {
    /// The tracker login of the caller of a request with `metadata`; `None` when the plane cannot
    /// identify one.
    fn login<'a>(&'a self, metadata: &'a MetadataMap) -> LoginRead<'a>;
}

impl CallerLogin for Availability {
    /// The login of the active GitHub link of the session the request's `authorization` names,
    /// when the session check admits it.
    fn login<'a>(&'a self, metadata: &'a MetadataMap) -> LoginRead<'a> {
        Box::pin(async move {
            let caller = self.caller(metadata).await?;
            self.github_login(&caller).await
        })
    }
}

pub use write::{ANSWER_PERMISSION_RPC, RESPOND_RPC, SAVE_DRAFT_RPC};

/// The Control API's attention reads and writes over the job queue.
#[derive(Clone)]
pub struct AttentionService {
    queue: PgJobQueue,
    replies: PgReplies<PgBlobs>,
    admission: ProjectAdmission,
    teams: Option<Arc<dyn TeamMembers>>,
    caller: Option<Arc<dyn CallerLogin>>,
    team_timeout: Duration,
}

impl std::fmt::Debug for AttentionService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttentionService")
            .field("teams", &self.teams.is_some())
            .field("caller", &self.caller.is_some())
            .field("team_timeout", &self.team_timeout)
            .finish_non_exhaustive()
    }
}

/// What one tracker row says of an item.
struct Node {
    repository: String,
    state: String,
    owner: Option<String>,
}

/// What one pull row says of a pull request.
struct PullRow {
    head: String,
    phase: String,
}

/// What `ListAttention` read in its snapshot.
struct Listing {
    now: SystemTime,
    interactions: Vec<ListedInteraction>,
    nodes: HashMap<u64, Node>,
    pulls: HashMap<(String, u64), PullRow>,
    waiting: Vec<(SystemTime, String)>,
}

/// The key of an attention row.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RowKey {
    /// A work item, by issue number.
    Item(u64),
    /// A pull request without a work item, by its repository in lower case and number.
    Pull(String, u64),
    /// A notice, by its interaction id.
    Notice(String),
}

impl RowKey {
    fn text(&self) -> String {
        match self {
            Self::Item(number) => number.to_string(),
            Self::Pull(repository, number) => format!("{repository}#{number}"),
            Self::Notice(id) => id.clone(),
        }
    }
}

/// One entry, as the reads hold it before serving.
struct Entry<'a> {
    record: &'a InteractionRecord,
    kind: EntryKind,
}

/// A row, built and ordered.
struct Built {
    order: (i32, i64, String),
    row: pb::AttentionRow,
}

/// The proto value of `group`.
fn group_proto(group: Group) -> pb::AttentionGroup {
    match group {
        Group::Blocking => pb::AttentionGroup::Blocking,
        Group::ReviewRequest => pb::AttentionGroup::ReviewRequest,
        Group::Assumption => pb::AttentionGroup::Assumption,
        Group::Notice => pb::AttentionGroup::Notice,
    }
}

/// The entry kind of an interaction of `kind` whose record is `record`; `None` for a `capacity`
/// job and an unspecified kind, which are no entries.
fn entry_kind(kind: InteractionKind, record: &InteractionRecord) -> Option<EntryKind> {
    Some(match kind {
        InteractionKind::Answer => EntryKind::QuestionSet,
        InteractionKind::HumanCall => EntryKind::HumanCall,
        InteractionKind::Escalation if record.issue.is_none() && record.pull.is_some() => {
            EntryKind::PullEscalation
        }
        InteractionKind::Escalation => EntryKind::Escalation,
        InteractionKind::Permission => EntryKind::Permission,
        InteractionKind::Cancelled => EntryKind::Cancelled,
        InteractionKind::ApproveDesign
        | InteractionKind::ApproveDecomposition
        | InteractionKind::ApprovePlan
        | InteractionKind::ReviewPr
        | InteractionKind::ExternalSteps => EntryKind::Approval,
        InteractionKind::ReviewRequest => EntryKind::ReviewRequest,
        InteractionKind::Assumption => EntryKind::Assumption,
        InteractionKind::Notice => EntryKind::Notice,
        InteractionKind::Capacity | InteractionKind::Unspecified => return None,
    })
}

/// The repository of `record`'s pull request in lower case, with its number, when it has one.
fn record_pull(record: &InteractionRecord) -> Option<(String, u64)> {
    Some((
        record.repository.as_ref()?.to_ascii_lowercase(),
        record.pull.as_ref()?.0,
    ))
}

/// What the served subject of an entry of `kind` with `record` is joined by, its pull request's
/// head from `pulls`.
fn joined<'a>(
    kind: EntryKind,
    pulls: &'a HashMap<(String, u64), PullRow>,
    pull: Option<&'a (String, u64)>,
) -> Joined<'a> {
    let Some((repository, number)) = pull else {
        return Joined::Nothing;
    };
    match kind {
        EntryKind::ReviewRequest => Joined::PullHead {
            repository,
            number: *number,
            head: pulls
                .get(&(repository.clone(), *number))
                .map(|row| row.head.as_str()),
        },
        EntryKind::PullEscalation => Joined::Pull {
            repository,
            number: *number,
        },
        _ => Joined::Nothing,
    }
}

/// `text` whole, never cut.
fn whole(text: String) -> UntrustedText {
    UntrustedText {
        original_length: u32::try_from(text.len()).unwrap_or(u32::MAX),
        text,
        truncated: false,
    }
}

/// The detail an entry of `kind` with `record` shows; `None` for a kind with none, or a subject
/// that does not read as its kind's.
fn detail(kind: EntryKind, record: &InteractionRecord) -> Option<pb::attention_entry::Detail> {
    use pb::attention_entry::Detail;
    match kind {
        EntryKind::Notice => {
            let content = NoticeContent::from_subject(&record.subject).ok()?;
            let (logins, teams) = record.notice.as_ref().map_or_else(
                || (Vec::new(), Vec::new()),
                |header| {
                    (
                        header.recipients.logins().to_vec(),
                        header.recipients.teams().to_vec(),
                    )
                },
            );
            Some(Detail::Notice(pb::NoticeDetail {
                title: Some(untrusted(content.title())),
                facts: content
                    .facts()
                    .iter()
                    .map(|fact| pb::NoticeFact {
                        label: Some(untrusted(&fact.label)),
                        value: Some(untrusted(&fact.value)),
                    })
                    .collect(),
                links: content
                    .links()
                    .iter()
                    .map(|link| pb::NoticeLink {
                        label: Some(untrusted(&link.label)),
                        url: link.url.clone(),
                    })
                    .collect(),
                incident: content.incident(),
                recipient_logins: logins,
                recipient_teams: teams,
            }))
        }
        EntryKind::ReviewRequest => {
            let subject = ReviewRequestSubject::from_json(&record.subject)?;
            Some(Detail::ReviewRequest(pb::ReviewRequestDetail {
                reviewer: subject.reviewer.name().to_owned(),
                team: matches!(subject.reviewer, Reviewer::Team(_)),
            }))
        }
        EntryKind::PullEscalation => {
            let escalation = pull_escalation(&record.subject)?;
            Some(Detail::PullEscalation(pb::PullEscalationDetail {
                reason: Some(untrusted(&escalation.reason)),
                assignee: record.assigned_logins.first().cloned().unwrap_or_default(),
                head_sha: escalation.head.unwrap_or_default(),
            }))
        }
        _ => None,
    }
}

/// The entry `record` of `kind` serves, its subject joined by `joined`, with its deadline at
/// `deadline` when it has one: for a human call with a declared timeout, its next timeout step,
/// whose effect is a pipeline timeout. A question set has no deadline until `auto-accept`
/// (#1972).
fn entry_proto(
    record: &InteractionRecord,
    kind: EntryKind,
    joined: Joined<'_>,
    deadline: Option<SystemTime>,
) -> pb::AttentionEntry {
    let served = served_subject(&record.subject, joined);
    let text = String::from_utf8(canonical_json(&served)).unwrap_or_default();
    pb::AttentionEntry {
        interaction: record.id.0.clone(),
        kind: record.kind as i32,
        job: record.job.0.clone(),
        run: record
            .run
            .as_ref()
            .map(|run| run.0.to_string())
            .unwrap_or_default(),
        call_path: record.call_path.clone().unwrap_or_default(),
        opened_at: Some(timestamp(record.opened_at)),
        assigned_logins: record.assigned_logins.clone(),
        subject_sha256: served_sha256(&record.subject, joined),
        subject: Some(whole(text)),
        answered: false,
        resumes_after: String::new(),
        detail: detail(kind, record),
        reference: String::new(),
        outcomes: Vec::new(),
        github_url: String::new(),
        deadline_at: deadline.map(timestamp),
        deadline_effect: if deadline.is_some() {
            pb::DeadlineEffect::PipelineTimeout
        } else {
            pb::DeadlineEffect::Unspecified
        } as i32,
    }
}

/// The open state an item row's stored `state` serves.
fn open_state(stored: &str) -> pb::ItemState {
    ItemState::ALL
        .iter()
        .copied()
        .find(|state| state.as_str() == stored)
        .map_or(pb::ItemState::Unknown, item_state)
}

/// The phase a pull row's stored `phase` serves.
fn phase(stored: &str) -> pb::PullPhase {
    PullPhase::ALL
        .iter()
        .copied()
        .find(|phase| phase.as_str() == stored)
        .map_or(pb::PullPhase::Unspecified, pull_phase)
}

/// The owner of the repository `owner/name`.
fn owner_of(repository: &str) -> &str {
    repository
        .split_once('/')
        .map_or(repository, |(owner, _)| owner)
}

/// A store error of the replies' reads, as the queue's.
fn replies_error(error: RepliesError) -> PgJobQueueError {
    match error {
        RepliesError::Queue(error) => error,
        RepliesError::Blobs(what) | RepliesError::OutOfRange(what) => {
            PgJobQueueError::OutOfRange(what)
        }
    }
}

fn column<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    index: usize,
) -> Result<T, PgJobQueueError> {
    row.try_get(index).map_err(PgJobQueueError::Postgres)
}

async fn query(
    client: &LimitedClient,
    text: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<Vec<Row>, PgJobQueueError> {
    let statement = client
        .prepare_cached(text)
        .await
        .map_err(|error| PgJobQueueError::from(tx_error(error)))?;
    client
        .query(&statement, params)
        .await
        .map_err(|error| PgJobQueueError::from(tx_error(error)))
}

fn bigint(value: u64) -> Result<i64, PgJobQueueError> {
    i64::try_from(value).map_err(|_| PgJobQueueError::OutOfRange(format!("number {value}")))
}

/// The tracker rows of `issues` in `project`'s tracker repository, by issue.
async fn nodes_in(
    client: &LimitedClient,
    project: &ProjectId,
    issues: &[i64],
) -> Result<HashMap<u64, Node>, PgJobQueueError> {
    query(client, sql::ITEM_OWNERS, &[&project.0, &issues])
        .await?
        .iter()
        .map(|row| {
            let issue: i64 = column(row, 0)?;
            Ok((
                u64::try_from(issue).map_err(|_| PgJobQueueError::OutOfRange(issue.to_string()))?,
                Node {
                    repository: column(row, 1)?,
                    state: column(row, 2)?,
                    owner: column(row, 3)?,
                },
            ))
        })
        .collect()
}

/// The pull rows of `pulls` in `project`, by repository and number.
async fn pulls_in(
    client: &LimitedClient,
    project: &ProjectId,
    pulls: &BTreeSet<(String, u64)>,
) -> Result<HashMap<(String, u64), PullRow>, PgJobQueueError> {
    let repositories: Vec<&str> = pulls
        .iter()
        .map(|(repository, _)| repository.as_str())
        .collect();
    let numbers = pulls
        .iter()
        .map(|(_, number)| bigint(*number))
        .collect::<Result<Vec<_>, _>>()?;
    query(
        client,
        sql::PULL_HEADS,
        &[&project.0, &repositories, &numbers],
    )
    .await?
    .iter()
    .map(|row| {
        let number: i64 = column(row, 1)?;
        Ok((
            (
                column(row, 0)?,
                u64::try_from(number)
                    .map_err(|_| PgJobQueueError::OutOfRange(number.to_string()))?,
            ),
            PullRow {
                head: column(row, 2)?,
                phase: column(row, 3)?,
            },
        ))
    })
    .collect()
}

/// The runner jobs of `project` that its open `capacity` jobs block: when each was inserted and
/// its requirements' JSON text.
async fn waiting_in(
    client: &LimitedClient,
    project: &ProjectId,
) -> Result<Vec<(SystemTime, String)>, PgJobQueueError> {
    query(client, sql::WAITING_FOR_RUNNER, &[&project.0])
        .await?
        .iter()
        .map(|row| Ok((column(row, 1)?, column(row, 2)?)))
        .collect()
}

/// The `waiting_for_runner` of the runner jobs `waiting`.
fn waiting_proto(waiting: &[(SystemTime, String)]) -> pb::WaitingForRunner {
    let mut requirements: BTreeSet<(String, String, Vec<String>)> = BTreeSet::new();
    for (_, text) in waiting {
        let read = serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|value| Requirements::read(&value))
            .unwrap_or_default();
        let mut probes = read.probes;
        probes.sort();
        probes.dedup();
        requirements.insert((
            read.harness.unwrap_or_default(),
            read.model.unwrap_or_default(),
            probes,
        ));
    }
    pb::WaitingForRunner {
        jobs: u32::try_from(waiting.len()).unwrap_or(u32::MAX),
        oldest: waiting.iter().map(|(at, _)| *at).min().map(timestamp),
        requirements: requirements
            .into_iter()
            .map(|(harness, model, probes)| pb::RunnerRequirement {
                harness,
                model,
                probes,
            })
            .collect(),
    }
}

/// The open interactions of `listed` that are entries: answerable, so not blocked, and with a
/// record of a kind that is one.
fn entries(listed: &[ListedInteraction]) -> Vec<(&ListedInteraction, Entry<'_>)> {
    listed
        .iter()
        .filter(|row| !row.listed.blocked())
        .filter_map(|row| {
            let record = row.record.as_ref()?;
            let kind = entry_kind(record.kind, record)?;
            Some((row, Entry { record, kind }))
        })
        .collect()
}

/// The row an entry belongs to.
fn row_key(row: &ListedInteraction, entry: &Entry<'_>) -> Option<RowKey> {
    if entry.kind == EntryKind::Notice {
        return Some(RowKey::Notice(entry.record.id.0.clone()));
    }
    if entry.record.issue.is_none()
        && let Some((repository, number)) = record_pull(entry.record)
    {
        return Some(RowKey::Pull(repository, number));
    }
    entry
        .record
        .issue
        .as_ref()
        .or(row.listed.issue.as_ref())
        .map(|issue| RowKey::Item(issue.0))
}

impl AttentionService {
    /// The service over `queue`, reading team reads' settings from `admission`, with no team
    /// reads and no caller identification until [`AttentionService::with_teams`] and
    /// [`AttentionService::with_caller`] give them. Its replies read pinned programs from the
    /// blob store on `queue`'s database.
    pub fn new(queue: PgJobQueue, admission: ProjectAdmission) -> Self {
        Self {
            replies: PgReplies::new(queue.clone(), PgBlobs::new(queue.pool().clone())),
            queue,
            admission,
            teams: None,
            caller: None,
            team_timeout: TEAM_READ_TIMEOUT,
        }
    }

    /// The service reading team members through `teams`.
    #[must_use]
    pub fn with_teams(mut self, teams: Arc<dyn TeamMembers>) -> Self {
        self.teams = Some(teams);
        self
    }

    /// The service identifying a request's caller through `caller`, such as the plane's
    /// [`Availability`].
    #[must_use]
    pub fn with_caller(mut self, caller: Arc<dyn CallerLogin>) -> Self {
        self.caller = Some(caller);
        self
    }

    /// The service bounding each team read by `timeout`; [`TEAM_READ_TIMEOUT`] unless set.
    #[must_use]
    pub fn with_team_timeout(mut self, timeout: Duration) -> Self {
        self.team_timeout = timeout;
        self
    }

    /// The viewer of a request with `metadata`.
    async fn viewer(&self, metadata: &MetadataMap) -> Viewer {
        let Some(caller) = &self.caller else {
            return Viewer::Unidentified;
        };
        match caller.login(metadata).await {
            Some(login) => Viewer::person(login, Vec::new()),
            None => Viewer::Unidentified,
        }
    }

    /// Reads `ListAttention`'s inputs in one snapshot; `None` for an unknown project.
    async fn listing(&self, project: &ProjectId) -> Result<Option<Listing>, PgJobQueueError> {
        let snapshot = self.queue.begin_snapshot().await?;
        let result = async {
            let client = snapshot.client();
            let listed = PgJobQueue::interactions_in(client, project).await?;
            if !listed.known {
                return Ok(None);
            }
            let found = entries(&listed.rows);
            let issues = found
                .iter()
                .filter_map(|(row, entry)| match row_key(row, entry)? {
                    RowKey::Item(issue) => Some(bigint(issue)),
                    _ => None,
                })
                .collect::<Result<BTreeSet<i64>, _>>()?;
            let pulls: BTreeSet<(String, u64)> = found
                .iter()
                .filter(|(_, entry)| {
                    matches!(
                        entry.kind,
                        EntryKind::ReviewRequest | EntryKind::PullEscalation
                    )
                })
                .filter_map(|(_, entry)| record_pull(entry.record))
                .collect();
            let issues: Vec<i64> = issues.into_iter().collect();
            let nodes = nodes_in(client, project, &issues).await?;
            let pulls = pulls_in(client, project, &pulls).await?;
            let waiting = waiting_in(client, project).await?;
            Ok(Some(Listing {
                now: listed.now,
                interactions: listed.rows,
                nodes,
                pulls,
                waiting,
            }))
        }
        .await;
        snapshot.end(result).await
    }

    /// Reads the members of the teams that `listing`'s notices and review requests name, for
    /// `login`, and gives the viewer they make.
    async fn read_teams(&self, project: &ProjectId, login: String, listing: &Listing) -> Viewer {
        // Each team once, as `<owner>/<slug>` in lower case, with the repository it is read on.
        let mut wanted: BTreeMap<String, (String, String)> = BTreeMap::new();
        for (row, entry) in entries(&listing.interactions) {
            match entry.kind {
                EntryKind::Notice => {
                    let tracker = &row.listed.tracker_repository;
                    if tracker.is_empty() {
                        continue;
                    }
                    let owner = owner_of(tracker);
                    for slug in entry
                        .record
                        .notice
                        .iter()
                        .flat_map(|header| header.recipients.teams())
                    {
                        let name = format!("{owner}/{slug}").to_lowercase();
                        wanted
                            .entry(name)
                            .or_insert_with(|| (tracker.clone(), slug.clone()));
                    }
                }
                EntryKind::ReviewRequest => {
                    let Some(subject) = ReviewRequestSubject::from_json(&entry.record.subject)
                    else {
                        continue;
                    };
                    let (Some(slug), Some((repository, _))) =
                        (subject.reviewer.slug(), record_pull(entry.record))
                    else {
                        continue;
                    };
                    wanted
                        .entry(subject.reviewer.name().to_lowercase())
                        .or_insert_with(|| (repository, slug.to_owned()));
                }
                _ => {}
            }
        }
        let settings = match self.admission.get(project) {
            AdmissionLookup::Loaded(settings) => Some(settings),
            AdmissionLookup::NotLoaded => None,
        };
        let (mut teams, mut unread) = (Vec::new(), Vec::new());
        for (name, (repository, slug)) in wanted {
            let read = match (&self.teams, &settings) {
                (Some(reader), Some(settings)) => {
                    match tokio::time::timeout(
                        self.team_timeout,
                        reader.members(&repository, settings, &slug),
                    )
                    .await
                    {
                        Ok(read) => read,
                        Err(_) => Err(format!("the read took longer than {:?}", self.team_timeout)),
                    }
                }
                (None, _) => Err("the plane has no team reads".to_owned()),
                (_, None) => Err("the project's settings have not loaded".to_owned()),
            };
            match read {
                Ok(members) => {
                    if members
                        .iter()
                        .any(|member| member.to_lowercase() == login.to_lowercase())
                    {
                        teams.push(name);
                    }
                }
                Err(failure) => {
                    tracing::warn!(
                        team = %name,
                        error = %failure,
                        "an attention team read failed, so the team's notices stay shown and its \
                         review requests count as not the caller's"
                    );
                    unread.push(name);
                }
            }
        }
        Viewer::Person {
            login,
            teams,
            unread,
        }
    }

    /// The rows of `listing` in `viewer`'s view, all of them for `full`, in their order.
    fn rows(listing: &Listing, viewer: &Viewer, full: bool) -> Vec<Built> {
        let mut grouped: BTreeMap<RowKey, Vec<(&ListedInteraction, Entry<'_>)>> = BTreeMap::new();
        for (row, entry) in entries(&listing.interactions) {
            if let Some(key) = row_key(row, &entry) {
                grouped.entry(key).or_default().push((row, entry));
            }
        }
        let mut built = Vec::new();
        for (key, mut found) in grouped {
            found.sort_by(|(_, a), (_, b)| {
                (a.record.opened_at, &a.record.id.0).cmp(&(b.record.opened_at, &b.record.id.0))
            });
            let row = match &key {
                RowKey::Item(issue) => {
                    let node = listing.nodes.get(issue);
                    if !full {
                        let shown: Vec<ItemEntry<'_>> = found
                            .iter()
                            .map(|(_, entry)| ItemEntry {
                                kind: entry.kind,
                                assigned: &entry.record.assigned_logins,
                            })
                            .collect();
                        let owner = node.and_then(|node| node.owner.as_deref());
                        if !item_in_view(viewer, owner, &shown) {
                            continue;
                        }
                    }
                    let mut counts: BTreeMap<i32, u32> = BTreeMap::new();
                    for (_, entry) in &found {
                        *counts.entry(entry.record.kind as i32).or_default() += 1;
                    }
                    let item = pb::ItemRef {
                        repository: node.map_or_else(
                            || found[0].0.listed.tracker_repository.clone(),
                            |node| node.repository.clone(),
                        ),
                        number: *issue,
                        open_state: node
                            .map_or(pb::ItemState::Unknown, |node| open_state(&node.state))
                            as i32,
                        stub: false,
                    };
                    pb::AttentionRow {
                        subject: Some(pb::attention_row::Subject::Item(item)),
                        counts: counts
                            .into_iter()
                            .map(|(kind, count)| pb::AttentionCount { kind, count })
                            .collect(),
                        ..pb::AttentionRow::default()
                    }
                }
                RowKey::Pull(repository, number) => {
                    let pull = (repository.clone(), *number);
                    found.retain(|(_, entry)| {
                        full || match entry.kind {
                            EntryKind::ReviewRequest => {
                                ReviewRequestSubject::from_json(&entry.record.subject).is_some_and(
                                    |subject| review_request_in_view(viewer, &subject.reviewer),
                                ) || matches!(viewer, Viewer::Unidentified)
                            }
                            EntryKind::PullEscalation => {
                                pull_escalation_in_view(viewer, &entry.record.assigned_logins)
                            }
                            _ => true,
                        }
                    });
                    if found.is_empty() {
                        continue;
                    }
                    let stored = listing.pulls.get(&pull);
                    pb::AttentionRow {
                        subject: Some(pb::attention_row::Subject::Pull(pb::AttentionPull {
                            pull: Some(pb::PullRef {
                                repository: repository.clone(),
                                number: *number,
                                phase: stored
                                    .map_or(pb::PullPhase::Unspecified, |row| phase(&row.phase))
                                    as i32,
                            }),
                            head_sha: stored.map(|row| row.head.clone()).unwrap_or_default(),
                        })),
                        entries: found
                            .iter()
                            .map(|(row, entry)| {
                                entry_proto(
                                    entry.record,
                                    entry.kind,
                                    joined(entry.kind, &listing.pulls, Some(&pull)),
                                    human_call_deadline(&row.listed.job),
                                )
                            })
                            .collect(),
                        ..pb::AttentionRow::default()
                    }
                }
                RowKey::Notice(_) => {
                    let (row, entry) = &found[0];
                    if !full {
                        let shown = entry.record.notice.as_ref().is_none_or(|header| {
                            notice_in_view(
                                viewer,
                                &header.recipients,
                                owner_of(&row.listed.tracker_repository),
                            )
                        });
                        if !shown {
                            continue;
                        }
                    }
                    pb::AttentionRow {
                        entries: vec![entry_proto(
                            entry.record,
                            entry.kind,
                            Joined::Nothing,
                            human_call_deadline(&row.listed.job),
                        )],
                        ..pb::AttentionRow::default()
                    }
                }
            };
            let text = key.text();
            let Some(order) = row_order(
                &text,
                found
                    .iter()
                    .map(|(_, entry)| (entry.kind, entry.record.opened_at)),
            ) else {
                continue;
            };
            let group = group_proto(order.group);
            built.push(Built {
                order: (group as i32, micros(order.oldest), text.clone()),
                row: pb::AttentionRow {
                    row: text,
                    group: group as i32,
                    oldest: Some(timestamp(order.oldest)),
                    ..row
                },
            });
        }
        built.sort_by(|a, b| a.order.cmp(&b.order));
        built
    }

    /// `ListAttention`: one page of the project's attention rows in the request's view.
    pub async fn list_attention(
        &self,
        request: Request<pb::ListAttentionRequest>,
    ) -> Result<Response<pb::ListAttentionResponse>, Status> {
        let (metadata, _, request) = request.into_parts();
        let project = ProjectId(request.project);
        let full = match pb::AttentionView::try_from(request.view) {
            Ok(pb::AttentionView::Full) => true,
            Ok(pb::AttentionView::Default | pb::AttentionView::Unspecified) => false,
            Err(_) => return Err(invalid_filter("view")),
        };
        let size = page_size(request.page_size)?;
        let form = page_token::attention_filter_form(full);
        let cursor = match after(&request.page_token, Rpc::Attention, &project.0, &form)? {
            None => None,
            Some(After::Attention(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
        };
        let viewer = if full {
            Viewer::Unidentified
        } else {
            self.viewer(&metadata).await
        };
        let listing = self
            .listing(&project)
            .await
            .map_err(jobs_error)?
            .ok_or_else(|| project_not_found(&project))?;
        let viewer = match viewer {
            Viewer::Person { login, .. } => self.read_teams(&project, login, &listing).await,
            Viewer::Unidentified => Viewer::Unidentified,
        };
        let built = Self::rows(&listing, &viewer, full);
        let start = cursor.as_ref().map_or(0, |cursor| {
            let at = (cursor.group, cursor.oldest, cursor.row.clone());
            built.partition_point(|row| row.order <= at)
        });
        let page: Vec<&Built> = built[start..].iter().take(size).collect();
        let next_page_token = match page.last() {
            Some(last) if start + page.len() < built.len() => {
                let (group, oldest, row) = last.order.clone();
                page_token::encode(
                    Rpc::Attention,
                    &project.0,
                    &form,
                    &After::Attention(AttentionCursor { group, oldest, row }),
                )
            }
            _ => String::new(),
        };
        Ok(Response::new(pb::ListAttentionResponse {
            rows: page.into_iter().map(|built| built.row.clone()).collect(),
            waiting_for_runner: Some(waiting_proto(&listing.waiting)),
            next_page_token,
            plane_time: Some(timestamp(listing.now)),
        }))
    }

    /// `GetItemAttention`: the item's live runs, its entries and its answered sets that resume.
    pub async fn get_item_attention(
        &self,
        request: Request<pb::GetItemAttentionRequest>,
    ) -> Result<Response<pb::GetItemAttentionResponse>, Status> {
        let request = request.into_inner();
        let project = ProjectId(request.project);
        let not_found = || {
            error(
                Code::NotFound,
                "ITEM_NOT_FOUND",
                "no such item",
                &[
                    ("project", project.0.clone()),
                    ("number", request.number.to_string()),
                ],
            )
        };
        let Ok(issue) = i64::try_from(request.number) else {
            return Err(not_found());
        };
        let snapshot = self
            .queue
            .begin_snapshot()
            .await
            .map_err(|error| jobs_error(error.into()))?;
        let result = Self::item_in(snapshot.client(), &project, issue, request.number).await;
        let read = snapshot.end(result).await.map_err(jobs_error)?;
        match read {
            ItemRead::NoProject => Err(project_not_found(&project)),
            ItemRead::NoItem => Err(not_found()),
            ItemRead::Item(response) => Ok(Response::new(*response)),
        }
    }

    /// Reads `GetItemAttention`'s answer for `issue` (`number`) of `project` on `client`.
    async fn item_in(
        client: &LimitedClient,
        project: &ProjectId,
        issue: i64,
        number: u64,
    ) -> Result<ItemRead, PgJobQueueError> {
        let listed = PgJobQueue::interactions_in(client, project).await?;
        if !listed.known {
            return Ok(ItemRead::NoProject);
        }
        let Some(node) = query(client, sql::ITEM_NODE, &[&project.0, &issue])
            .await?
            .first()
            .map(|row| {
                Ok::<_, PgJobQueueError>((column::<String>(row, 0)?, column::<String>(row, 1)?))
            })
            .transpose()?
        else {
            return Ok(ItemRead::NoItem);
        };
        let no_pulls = HashMap::new();
        let mut served: Vec<pb::AttentionEntry> = entries(&listed.rows)
            .into_iter()
            .filter(|(row, entry)| row_key(row, entry) == Some(RowKey::Item(number)))
            .map(|(row, entry)| {
                entry_proto(
                    entry.record,
                    entry.kind,
                    joined(entry.kind, &no_pulls, None),
                    human_call_deadline(&row.listed.job),
                )
            })
            .collect();

        let live = reply::live_runs_in(client, project, issue)
            .await
            .map_err(replies_error)?;
        let default = default_run(&live).map(|run| run.run);
        let runs = live
            .iter()
            .map(|run| pb::AttentionRun {
                run: run.run.0.to_string(),
                pipeline: run.pipeline.clone(),
                admitted_at: Some(timestamp(run.admitted_at)),
                default_run: Some(run.run) == default,
            })
            .collect();

        let holder = reply::item_holder_in(client, project, issue)
            .await
            .map_err(replies_error)?;
        if let Some(holder) = holder {
            let sets = reply::item_sets_in(client, project, issue)
                .await
                .map_err(replies_error)?;
            for set in sets.values() {
                let (Some(interaction), Some(run)) = (set.interaction, set.run) else {
                    continue;
                };
                if run == holder
                    || !reply::run_live_in(client, run)
                        .await
                        .map_err(replies_error)?
                {
                    continue;
                }
                let Some(record) = PgJobQueue::interaction_in(client, interaction).await? else {
                    continue;
                };
                if !matches!(&record.ended, Some((_, outcome)) if outcome.ending == InteractionEnding::Answered)
                {
                    continue;
                }
                let mut entry = entry_proto(&record, EntryKind::QuestionSet, Joined::Nothing, None);
                if entry.run.is_empty() {
                    entry.run = run.to_string();
                }
                entry.answered = true;
                entry.resumes_after = holder.to_string();
                served.push(entry);
            }
        }
        served.sort_by(|a, b| {
            let at = |entry: &pb::AttentionEntry| {
                entry
                    .opened_at
                    .map(|at| (at.seconds, at.nanos))
                    .unwrap_or_default()
            };
            (at(a), &a.interaction).cmp(&(at(b), &b.interaction))
        });
        let item = pb::ItemRef {
            repository: node.0,
            number,
            open_state: open_state(&node.1) as i32,
            stub: false,
        };
        Ok(ItemRead::Item(Box::new(pb::GetItemAttentionResponse {
            item: Some(item),
            runs,
            entries: served,
            plane_time: Some(timestamp(listed.now)),
        })))
    }
}

/// What `GetItemAttention` read.
enum ItemRead {
    /// The project is unknown.
    NoProject,
    /// The issue has no full row in the tracker repository.
    NoItem,
    /// The answer.
    Item(Box<pb::GetItemAttentionResponse>),
}

#[tonic::async_trait]
impl pb::attention_service_server::AttentionService for AttentionService {
    async fn list_attention(
        &self,
        request: Request<pb::ListAttentionRequest>,
    ) -> Result<Response<pb::ListAttentionResponse>, Status> {
        Self::list_attention(self, request).await
    }

    async fn get_item_attention(
        &self,
        request: Request<pb::GetItemAttentionRequest>,
    ) -> Result<Response<pb::GetItemAttentionResponse>, Status> {
        Self::get_item_attention(self, request).await
    }

    async fn respond(
        &self,
        request: Request<pb::RespondRequest>,
    ) -> Result<Response<pb::RespondResponse>, Status> {
        Self::respond(self, request).await
    }

    async fn save_draft(
        &self,
        request: Request<pb::SaveDraftRequest>,
    ) -> Result<Response<pb::ItemDraft>, Status> {
        Self::save_draft(self, request).await
    }

    async fn list_drafts(
        &self,
        request: Request<pb::ListDraftsRequest>,
    ) -> Result<Response<pb::ListDraftsResponse>, Status> {
        Self::list_drafts(self, request).await
    }

    async fn answer_permission(
        &self,
        request: Request<pb::AnswerPermissionRequest>,
    ) -> Result<Response<pb::AnswerPermissionResponse>, Status> {
        Self::answer_permission(self, request).await
    }

    async fn answer(
        &self,
        request: Request<pb::AnswerRequest>,
    ) -> Result<Response<pb::AnswerResponse>, Status> {
        Self::answer(self, request).await
    }
}
