//! One reply per item (#339, #926 design §4.3, §5.6 and §7.1): [`PgReplies`] settles a work
//! item's question sets from one person's reply, writes the message it carries and trims the
//! sender's draft, all in one locked transaction of the job queue; and it saves and lists drafts.
//!
//! - **Respond.** [`PgReplies::respond_in`], in the caller's `LockedTx` under the queue's lock:
//!   1. a replay of the action key's request id in `actions` gives the stored answer and writes
//!      nothing;
//!   2. the reply's references resolve to the item's question-set asks by rank, an unknown set
//!      being a fault; each named set's `answer` interaction must be answerable, and any late set
//!      refuses the reply with every late set and its refusal; then every fault, as
//!      `REPLY_INVALID`, the domain's structure faults and [`check`]'s over the stored questions;
//!      then the reply's run, whatever the message, and the message's run, as `RUN_ENDED`; then an issue with no work item, as `ITEM_ENDED`;
//!   3. each named set ends through the queue's `answer_in`, as `answered`, with the outcome
//!      `answered` and each question's options, text and source, or `investigate` with its text;
//!   4. which deletes the set's job and so unblocks the asking job;
//!   5. and plans the assignment job, which removes a person only when no other open interaction
//!      of the item lists them;
//!   6. the message is written to `steer_messages`, and the sender's draft is trimmed or deleted;
//!   7. the answer is encoded by the caller's encoder and recorded in `actions`, and the
//!      transaction's finish writes the job-log rows and `NOTIFY msw_jobs`.
//!
//!   A refusal rolls back, so it writes nothing and keeps the draft. No GitHub or runner call runs
//!   inside it; the one read outside the queue's tables is the pinned program of the message's
//!   run, from the blob store, which never changes under its sha256.
//! - **The answer** gives, per set, its reference, outcome, each question's source,
//!   `no_stage_ahead`, always false since the asking job acts on it, and `resumes_after`: the live
//!   run that holds the item's owner row when the set's run, its asking job's bound run, is live
//!   but has yielded the item. For the message it gives its id, its run and `no_stage_ahead`,
//!   true when it has no run or no agent call lies ahead of its run's active frames.
//! - **Drafts.** [`PgReplies::save_draft`] keeps one draft per person and item, in place of any
//!   earlier one; [`PgReplies::drafts`] lists a person's drafts. A draft, like a message, needs
//!   the item's work item: one written after the item ended would never be dropped.
//! - **The draft's revision.** Every write that stores a draft, a save and a reply's trim that
//!   leaves part of it, gives it a new revision, a UUIDv7 that [`watch::next_id`] mints above the
//!   highest revision ever issued, which the one row of `item_draft_revision` holds and the write
//!   raises in the same locked transaction. A deleted draft never lowers it, so no later draft
//!   holds a revision an earlier one held. The revision's hyphenated text is the draft's etag: a
//!   save without one creates the draft only when there is none, and a save with one replaces
//!   the draft only when it is the revision the draft holds; otherwise it is `ETAG_STALE` and
//!   writes nothing.

mod check;
#[cfg(test)]
mod check_test;
mod sql;

use std::collections::BTreeMap;
use std::time::SystemTime;

use mintswarm_domain::ids::{IdentityId, InteractionId, IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::interaction::reply::{
    FaultKind, Reference, Reply, ReplyEntry, ReplyFault, Source, message_run, structure_faults,
    trim,
};
use mintswarm_domain::interaction::{AnswerRefusal, Answerer, InteractionEnding};
use mintswarm_domain::pipeline::load::CompiledProgram;
use mintswarm_domain::pipeline::{ActiveFrame, CallPath, agent_call_ahead};
use mintswarm_proto::job::interaction::{Answer, Answered};
use mintswarm_proto::runner::v1::QuestionsData;
use mintswarm_proto::serde_naming::{self, Read};
use serde_json::{Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, ToSql};
use uuid::Uuid;

use self::check::{SetAnswer, check};
use crate::blob::BlobStore;
use crate::queue::{
    ActionKey, LimitedClient, LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure, tx_error,
};
use crate::runs::RunId;
use crate::watch;

/// The name of the refusal of a message for a run that is no live run of the item.
pub const RUN_ENDED: &str = "RUN_ENDED";

/// The name of the refusal of a message or a draft for an issue whose work item has gone.
pub const ITEM_ENDED: &str = "ITEM_ENDED";

/// The outcome of a set that a person answered.
const ANSWERED: &str = "answered";

/// The outcome of a set that a person sent back as `investigate`.
const INVESTIGATE: &str = "investigate";

/// Why a replies call failed.
#[derive(Debug, thiserror::Error)]
pub enum RepliesError {
    /// The job queue, or its database, failed.
    #[error("the job queue failed")]
    Queue(#[from] PgJobQueueError),
    /// The blob store failed, or does not hold a run's pinned program.
    #[error("the blob store failed: {0}")]
    Blobs(String),
    /// A stored value does not read.
    #[error("a stored value is out of range: {0}")]
    OutOfRange(String),
}

impl From<TxError> for RepliesError {
    fn from(error: TxError) -> Self {
        Self::Queue(error.into())
    }
}

impl TxFailure for RepliesError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Queue(error) => error.keeps_session(),
            Self::Blobs(_) | Self::OutOfRange(_) => true,
        }
    }
}

/// What a reply is for: an issue, which may have a work item, or a pull request, which never
/// has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyTarget {
    /// An issue of the project.
    Issue(IssueNumber),
    /// A pull request, by its repository, `owner/name`, and number.
    Pull {
        /// The repository.
        repository: String,
        /// The number.
        pull: PrNumber,
    },
}

/// The key a `Respond` call's action record is replayed by, as the Control API writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRecord {
    /// The caller's identity, the holder's text.
    pub identity: String,
    /// The RPC's full method name.
    pub rpc: String,
    /// What the write changes, such as the item's resource name.
    pub target: String,
    /// The caller's request id.
    pub request_id: String,
}

/// One `Respond` call: the reply, what it is for, who sends it and its action record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Respond {
    /// The project.
    pub project: ProjectId,
    /// The issue or pull request.
    pub target: ReplyTarget,
    /// The reply.
    pub reply: Reply,
    /// Who sends it, and where.
    pub answerer: Answerer,
    /// What shows it, such as a comment's URL.
    pub source_url: Option<String>,
    /// The action record's key.
    pub action: ActionRecord,
}

/// A live run of an item, as a `RUN_ENDED` refusal lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRun {
    /// The run.
    pub run: RunId,
    /// Its pipeline.
    pub pipeline: String,
    /// When it was admitted.
    pub admitted_at: SystemTime,
}

/// A named set that a reply comes too late for, with its refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LateSet {
    /// The set.
    pub reference: Reference,
    /// Why its interaction takes no answer: `ALREADY_RESOLVED`, `INTERACTION_WITHDRAWN`,
    /// `INTERACTION_HELD` or `NOT_ANSWERABLE`.
    pub refusal: AnswerRefusal,
}

/// Why a reply was refused; nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RespondRefusal {
    /// Some named sets take no answer any more, or not yet: every one, by rank.
    Late(Vec<LateSet>),
    /// The reply has faults: every one.
    Invalid(Vec<ReplyFault>),
    /// The message names a run that is no live run of the item: the live runs, first admitted
    /// first.
    RunEnded(Vec<LiveRun>),
    /// The issue has no work item, so its message would never be taken or closed.
    ItemEnded,
}

impl RespondRefusal {
    /// The refusal's stable name; for late sets, the first one's.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Late(sets) => sets
                .first()
                .and_then(|set| set.refusal.name())
                .unwrap_or("NOT_ANSWERABLE"),
            Self::Invalid(_) => mintswarm_domain::interaction::reply::REPLY_INVALID,
            Self::RunEnded(_) => RUN_ENDED,
            Self::ItemEnded => ITEM_ENDED,
        }
    }
}

/// How a reply ended a set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOutcome {
    /// Its questions were answered.
    Answered,
    /// It was sent back as `investigate`.
    Investigate,
}

/// A set a reply ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetResponded {
    /// The set.
    pub reference: Reference,
    /// How it ended.
    pub outcome: SetOutcome,
    /// Each blocking question's id and source, in the set's order; empty for `investigate`.
    pub sources: Vec<(String, Source)>,
    /// Whether no stage that could act on it lies ahead in its run; false, since its asking job
    /// does.
    pub no_stage_ahead: bool,
    /// The live run that holds the item while the set's run, live but yielded, waits for it.
    pub resumes_after: Option<RunId>,
}

/// The message a reply wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageResponded {
    /// Its id, a UUIDv7.
    pub id: Uuid,
    /// The run it is for, if any.
    pub run: Option<RunId>,
    /// Whether no agent call lies ahead in its run, or it has no run.
    pub no_stage_ahead: bool,
}

/// What an accepted reply did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Responded {
    /// The sets it ended, by rank.
    pub sets: Vec<SetResponded>,
    /// The message it wrote.
    pub message: Option<MessageResponded>,
}

/// What became of a `Respond` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RespondOutcome {
    /// The request id was answered before: its stored answer, and nothing was written.
    Replayed(Vec<u8>),
    /// The reply was applied: what it did, and its encoded answer as recorded.
    Accepted {
        /// What it did.
        answer: Responded,
        /// The encoded answer.
        encoded: Vec<u8>,
    },
    /// The reply was refused; nothing was written.
    Refused(RespondRefusal),
}

/// The name of the refusal of a draft save whose etag is not the revision the draft holds, or
/// that gives none when a draft exists, or one when none does.
pub const ETAG_STALE: &str = "ETAG_STALE";

/// Whether a draft was saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftSaved {
    /// It was saved, in place of any earlier one: the draft as stored, with its new revision.
    Saved(StoredDraft),
    /// The issue has no work item; nothing was written (`ITEM_ENDED`).
    ItemEnded,
    /// The etag is not the revision the draft holds, or names a draft when there is none, or
    /// names none when there is one; nothing was written (`ETAG_STALE`).
    EtagStale,
}

/// A person's stored draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredDraft {
    /// The issue it is for.
    pub issue: IssueNumber,
    /// The unsent reply.
    pub reply: Reply,
    /// When it was last saved.
    pub updated_at: SystemTime,
    /// The revision it holds, a UUIDv7.
    pub revision: Uuid,
}

impl StoredDraft {
    /// The draft's etag: its revision's hyphenated text.
    pub fn etag(&self) -> String {
        self.revision.hyphenated().to_string()
    }
}

/// The replies store, on the job queue's database and under its lock, reading pinned programs
/// from `B`.
#[derive(Clone)]
pub struct PgReplies<B> {
    queue: PgJobQueue,
    blobs: B,
}

/// One question-set ask of an item, as a reply and the attention reads read it.
pub(crate) struct ItemSet {
    /// Its stored request.
    pub(crate) request: String,
    /// Its `answer` interaction; `None` when it opened none.
    pub(crate) interaction: Option<Uuid>,
    /// The run its asking job is bound to; `None` when the job is gone or bound to none.
    pub(crate) run: Option<Uuid>,
}

async fn query(
    client: &LimitedClient,
    text: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<Vec<Row>, RepliesError> {
    let statement = client.prepare_cached(text).await.map_err(tx_error)?;
    Ok(client.query(&statement, params).await.map_err(tx_error)?)
}

fn column<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T, RepliesError> {
    row.try_get(index)
        .map_err(|error| RepliesError::Queue(PgJobQueueError::Postgres(error)))
}

fn bigint(value: u64, what: &str) -> Result<i64, RepliesError> {
    i64::try_from(value).map_err(|_| RepliesError::OutOfRange(format!("{what} {value}")))
}

fn out_of_range(what: impl std::fmt::Display) -> RepliesError {
    RepliesError::OutOfRange(what.to_string())
}

/// The reply a draft row stores.
fn stored_reply(text: &str) -> Result<Reply, RepliesError> {
    serde_json::from_str(text).map_err(|error| out_of_range(format!("a draft: {error}")))
}

/// The JSON text of `reply`, as a draft stores it.
fn reply_text(reply: &Reply) -> Result<String, RepliesError> {
    serde_json::to_string(reply).map_err(|error| out_of_range(format!("a draft: {error}")))
}

/// A new draft revision, above every one issued before, raised in `item_draft_revision` on the
/// locked transaction's `client`.
async fn next_revision_in(client: &LimitedClient) -> Result<Uuid, RepliesError> {
    let rows = query(client, sql::DRAFT_REVISION, &[]).await?;
    let row = rows
        .first()
        .ok_or_else(|| out_of_range("the draft revision row is missing"))?;
    let latest: Option<Uuid> = column(row, 0)?;
    let revision = watch::next_id(latest).map_err(out_of_range)?;
    if query(client, sql::RAISE_DRAFT_REVISION, &[&revision])
        .await?
        .is_empty()
    {
        return Err(out_of_range(format!(
            "the draft revision {revision} is not above the latest"
        )));
    }
    Ok(revision)
}

/// Stores `reply` as the draft of `identity` for `issue` of `project` with a new revision, and
/// gives it as stored.
async fn store_draft_in(
    client: &LimitedClient,
    project: &ProjectId,
    issue: i64,
    identity: &IdentityId,
    reply: &Reply,
) -> Result<StoredDraft, RepliesError> {
    let revision = next_revision_in(client).await?;
    let text = reply_text(reply)?;
    let rows = query(
        client,
        sql::SAVE_DRAFT,
        &[&project.0, &issue, &identity.0, &text, &revision],
    )
    .await?;
    let row = rows
        .first()
        .ok_or_else(|| out_of_range("a saved draft gave no row"))?;
    Ok(StoredDraft {
        issue: IssueNumber(u64::try_from(issue).map_err(out_of_range)?),
        reply: reply.clone(),
        updated_at: column(row, 0)?,
        revision,
    })
}

/// Whether issue `issue` of `project` has a work item.
async fn has_item_in(
    client: &LimitedClient,
    project: &ProjectId,
    issue: i64,
) -> Result<bool, RepliesError> {
    let rows = query(client, sql::HAS_ITEM, &[&project.0, &issue]).await?;
    rows.first().map_or(Ok(false), |row| column(row, 0))
}

impl<B: BlobStore> PgReplies<B> {
    /// The store on `queue`'s database, reading pinned programs from `blobs`.
    pub fn new(queue: PgJobQueue, blobs: B) -> Self {
        Self { queue, blobs }
    }

    /// [`PgReplies::respond_in`] in a locked transaction of its own, which commits an accepted
    /// reply and rolls back a replay and a refusal.
    pub async fn respond(
        &self,
        request: &Respond,
        encode: impl FnOnce(&Responded) -> Vec<u8>,
    ) -> Result<RespondOutcome, RepliesError> {
        let tx = self.queue.begin_locked().await?;
        match self.respond_in(&tx, request, encode).await {
            Ok(outcome @ (RespondOutcome::Replayed(_) | RespondOutcome::Refused(_))) => {
                tx.rollback().await?;
                Ok(outcome)
            }
            result => tx.finish(result).await,
        }
    }

    /// Applies `request`'s reply in the caller's locked transaction, as the module's seven steps
    /// say, with `encode` giving the bytes its action record stores. A replay and a refusal write
    /// nothing, and the caller rolls back on them; an error rolls back through the transaction's
    /// finish.
    pub(crate) async fn respond_in(
        &self,
        tx: &LockedTx,
        request: &Respond,
        encode: impl FnOnce(&Responded) -> Vec<u8>,
    ) -> Result<RespondOutcome, RepliesError> {
        let refused = |refusal| Ok(RespondOutcome::Refused(refusal));
        let action = &request.action;
        let key = ActionKey {
            identity: &action.identity,
            rpc: &action.rpc,
            target: &action.target,
            request_id: &action.request_id,
        };
        if let Some(stored) = PgJobQueue::replay_in(tx, &key).await? {
            return Ok(RespondOutcome::Replayed(stored));
        }
        let reply = &request.reply;
        let client = tx.client();
        let project = &request.project;
        let issue = match &request.target {
            ReplyTarget::Issue(issue) => Some(bigint(issue.0, "issue")?),
            ReplyTarget::Pull { .. } => None,
        };

        // 2. The sets the reply names, the late ones, then the faults.
        let sets: BTreeMap<u64, ItemSet> = match issue {
            Some(issue) => item_sets_in(client, project, issue).await?,
            None => BTreeMap::new(),
        };
        let mut by_set: BTreeMap<u64, Vec<&ReplyEntry>> = BTreeMap::new();
        for entry in &reply.entries {
            by_set.entry(entry.set()).or_default().push(entry);
        }
        let mut faults = structure_faults(reply);
        let mut late = Vec::new();
        for &rank in by_set.keys() {
            let Some(set) = sets.get(&rank) else {
                continue;
            };
            let Some(interaction) = set.interaction else {
                continue;
            };
            let id = InteractionId(interaction.to_string());
            if let Answered::Refused(refusal) = PgJobQueue::answerable_in(tx, &id).await? {
                late.push(LateSet {
                    reference: Reference::Set(rank),
                    refusal,
                });
            }
        }
        if !late.is_empty() {
            return refused(RespondRefusal::Late(late));
        }
        let mut answers: Vec<(u64, SetAnswer)> = Vec::new();
        for (&rank, entries) in &by_set {
            let Some(set) = sets.get(&rank) else {
                let kind = if issue.is_none() {
                    FaultKind::NoSetsOnPull
                } else {
                    FaultKind::UnknownReference
                };
                for entry in entries {
                    let fault = ReplyFault::at(entry.reference(), kind);
                    if !faults.contains(&fault) {
                        faults.push(fault);
                    }
                }
                continue;
            };
            let questions = stored_questions(&set.request)?;
            match check(rank, entries, &questions) {
                Ok(answer) => answers.push((rank, answer)),
                Err(found) => {
                    for fault in found {
                        if !faults.contains(&fault) {
                            faults.push(fault);
                        }
                    }
                }
            }
        }
        if !faults.is_empty() {
            return refused(RespondRefusal::Invalid(faults));
        }

        // The reply's run, whatever the message, then the message's run and the item it needs.
        let named = reply
            .run
            .as_ref()
            .map(|run| Uuid::parse_str(&run.0).unwrap_or(Uuid::nil()));
        let mut message_for: Option<Option<RunId>> = None;
        if named.is_some() || reply.message_text().is_some() {
            let live = match issue {
                Some(issue) => live_runs_in(client, project, issue).await?,
                None => Vec::new(),
            };
            let ids: Vec<Uuid> = live.iter().map(|run| run.run.0).collect();
            if named.is_some_and(|named| !ids.contains(&named)) {
                return refused(RespondRefusal::RunEnded(live));
            }
            if reply.message_text().is_some() {
                let entry_runs: Vec<Option<Uuid>> = by_set
                    .keys()
                    .map(|rank| sets.get(rank).and_then(|set| set.run))
                    .collect();
                match message_run(named.as_ref(), &ids, &entry_runs) {
                    Ok(run) => message_for = Some(run.map(RunId)),
                    Err(_) => return refused(RespondRefusal::RunEnded(live)),
                }
                if let Some(issue) = issue
                    && !has_item_in(client, project, issue).await?
                {
                    return refused(RespondRefusal::ItemEnded);
                }
            }
        }

        // 3 to 5. Each set ends through the queue, which unblocks and plans the assignment.
        let holder = match issue {
            Some(issue) => item_holder_in(client, project, issue).await?,
            None => None,
        };
        let mut ended = Vec::new();
        for (rank, answer) in answers {
            let set = &sets[&rank];
            let Some(interaction) = set.interaction else {
                return Err(out_of_range(format!(
                    "set s{rank} has no answer interaction"
                )));
            };
            let (outcome, body, sources, kind) = match &answer {
                SetAnswer::Answered(settled) => {
                    let questions: Vec<Value> = settled
                        .iter()
                        .map(|question| {
                            json!({
                                "id": question.id,
                                "options": question.options,
                                "text": question.text,
                                "source": question.source.as_str(),
                            })
                        })
                        .collect();
                    let sources = settled
                        .iter()
                        .map(|question| (question.id.clone(), question.source))
                        .collect();
                    (
                        ANSWERED,
                        json!({ "questions": questions }),
                        sources,
                        SetOutcome::Answered,
                    )
                }
                SetAnswer::Investigate(text) => (
                    INVESTIGATE,
                    json!({ "text": text }),
                    Vec::new(),
                    SetOutcome::Investigate,
                ),
            };
            let answer = Answer {
                outcome: Some(outcome.to_owned()),
                answer: body,
                answerer: request.answerer.clone(),
                source_url: request.source_url.clone(),
            };
            let id = InteractionId(interaction.to_string());
            let ending = InteractionEnding::Answered;
            if let Answered::Refused(refusal) =
                PgJobQueue::answer_in(tx, &id, answer, ending, Vec::new(), Vec::new()).await?
            {
                return refused(RespondRefusal::Late(vec![LateSet {
                    reference: Reference::Set(rank),
                    refusal,
                }]));
            }
            let resumes_after = match (set.run, holder) {
                (Some(run), Some(holder)) if run != holder && run_live_in(client, run).await? => {
                    Some(RunId(holder))
                }
                _ => None,
            };
            ended.push(SetResponded {
                reference: Reference::Set(rank),
                outcome: kind,
                sources,
                no_stage_ahead: false,
                resumes_after,
            });
        }

        // 6. The message, and the sender's draft.
        let message = match (reply.message_text(), message_for) {
            (Some(body), Some(run)) => Some(self.write_message_in(tx, request, body, run).await?),
            _ => None,
        };
        let (identity, _, client_name) = request.answerer.clone().into_parts();
        if let (Some(issue), Some(identity)) = (issue, &identity) {
            trim_draft_in(client, project, issue, identity, reply).await?;
        }

        // 7. The answer and its action record.
        let answer = Responded {
            sets: ended,
            message,
        };
        let encoded = encode(&answer);
        PgJobQueue::record_action_in(tx, &key, Some(client_name.as_str()), &encoded).await?;
        Ok(RespondOutcome::Accepted { answer, encoded })
    }

    /// Writes the message `body` of `request` for `run`, and says whether an agent call lies
    /// ahead of it.
    async fn write_message_in(
        &self,
        tx: &LockedTx,
        request: &Respond,
        body: &str,
        run: Option<RunId>,
    ) -> Result<MessageResponded, RepliesError> {
        let client = tx.client();
        let newest: Option<Uuid> = query(client, sql::NEWEST_MESSAGE, &[])
            .await?
            .first()
            .map(|row| column(row, 0))
            .transpose()?;
        let id = watch::next_id(newest).map_err(out_of_range)?;
        let (issue, repository, pull) = match &request.target {
            ReplyTarget::Issue(issue) => (Some(bigint(issue.0, "issue")?), None, None),
            ReplyTarget::Pull { repository, pull } => (
                None,
                Some(repository.as_str()),
                Some(bigint(pull.0, "pull")?),
            ),
        };
        let (identity, login, sender) = request.answerer.clone().into_parts();
        let identity = identity.map(|identity| identity.0);
        let run_id = run.map(|run| run.0);
        query(
            client,
            sql::INSERT_MESSAGE,
            &[
                &id,
                &request.project.0,
                &issue,
                &repository,
                &pull,
                &run_id,
                &identity,
                &login,
                &sender.as_str(),
                &body,
            ],
        )
        .await?;
        let no_stage_ahead = match run {
            None => true,
            Some(run) => !self.agent_ahead_in(client, run).await?,
        };
        Ok(MessageResponded {
            id,
            run,
            no_stage_ahead,
        })
    }

    /// Whether an agent call lies ahead of the active frames of `run` in its pinned program.
    async fn agent_ahead_in(
        &self,
        client: &LimitedClient,
        run: RunId,
    ) -> Result<bool, RepliesError> {
        let rows = query(client, sql::RUN, &[&run.0]).await?;
        let row = rows
            .first()
            .ok_or_else(|| out_of_range(format!("run {} is gone", run.0)))?;
        let sha256: String = column(row, 1)?;
        let frames = query(client, sql::ACTIVE_FRAMES, &[&run.0])
            .await?
            .iter()
            .map(|row| {
                let path: String = column(row, 0)?;
                let position: i32 = column(row, 1)?;
                Ok(ActiveFrame {
                    path: CallPath::parse(&path).map_err(out_of_range)?,
                    position: usize::try_from(position).map_err(out_of_range)?,
                })
            })
            .collect::<Result<Vec<_>, RepliesError>>()?;
        if frames.is_empty() {
            return Ok(false);
        }
        let bytes = self
            .blobs
            .get(&sha256)
            .await
            .map_err(|error| RepliesError::Blobs(error.to_string()))?
            .ok_or_else(|| RepliesError::Blobs(format!("no program {sha256}")))?;
        let program = CompiledProgram::from_canonical_bytes(&bytes)
            .map_err(|error| RepliesError::Blobs(format!("program {sha256}: {error}")))?;
        Ok(agent_call_ahead(&program, &frames))
    }

    /// Saves `reply` as the draft of `identity` for `issue` of `project`, in place of the one
    /// whose revision `etag` names, or as a new one when `etag` is `None`, in a locked
    /// transaction of its own. A refusal writes nothing.
    pub async fn save_draft(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        identity: &IdentityId,
        etag: Option<&str>,
        reply: &Reply,
    ) -> Result<DraftSaved, RepliesError> {
        let tx = self.queue.begin_locked().await?;
        match Self::save_draft_in(&tx, project, issue, identity, etag, reply).await {
            Ok(refused @ (DraftSaved::ItemEnded | DraftSaved::EtagStale)) => {
                tx.rollback().await?;
                Ok(refused)
            }
            result => tx.finish(result).await,
        }
    }

    /// [`PgReplies::save_draft`] in the caller's locked transaction: an issue with no work item
    /// is `ITEM_ENDED`; then, without an `etag`, the draft is created when the issue has none and
    /// refused when it has one, and with an `etag`, it is replaced only when `etag` is the
    /// revision it holds, and refused when it is not or there is no draft. A refusal writes
    /// nothing; a save stores a new revision.
    pub(crate) async fn save_draft_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
        identity: &IdentityId,
        etag: Option<&str>,
        reply: &Reply,
    ) -> Result<DraftSaved, RepliesError> {
        let client = tx.client();
        let issue = bigint(issue.0, "issue")?;
        if !has_item_in(client, project, issue).await? {
            return Ok(DraftSaved::ItemEnded);
        }
        let rows = query(client, sql::DRAFT, &[&project.0, &issue, &identity.0]).await?;
        let held: Option<Uuid> = rows.first().map(|row| column(row, 1)).transpose()?;
        let current = match (etag, held) {
            (None, None) => true,
            (Some(etag), Some(held)) => held.hyphenated().to_string() == etag,
            (None, Some(_)) | (Some(_), None) => false,
        };
        if !current {
            return Ok(DraftSaved::EtagStale);
        }
        let stored = store_draft_in(client, project, issue, identity, reply).await?;
        Ok(DraftSaved::Saved(stored))
    }

    /// The drafts of `identity` in `project`, by issue, in one snapshot without the lock.
    pub async fn drafts(
        &self,
        project: &ProjectId,
        identity: &IdentityId,
    ) -> Result<Vec<StoredDraft>, RepliesError> {
        let snapshot = self.queue.begin_snapshot().await?;
        let result = drafts_in(snapshot.client(), project, identity, None, None).await;
        snapshot.end(result).await
    }
}

/// The drafts of `identity` in `project`, by issue, read on `client`: those for issues after
/// `after`, every one when it is `None`, and at most `limit` of them, every one when it is
/// `None`.
pub(crate) async fn drafts_in(
    client: &LimitedClient,
    project: &ProjectId,
    identity: &IdentityId,
    after: Option<i64>,
    limit: Option<i64>,
) -> Result<Vec<StoredDraft>, RepliesError> {
    let after = after.unwrap_or(-1);
    query(
        client,
        sql::DRAFTS_OF,
        &[&project.0, &identity.0, &after, &limit],
    )
    .await?
    .iter()
    .map(|row| {
        let issue: i64 = column(row, 0)?;
        let reply: String = column(row, 1)?;
        Ok(StoredDraft {
            issue: IssueNumber(u64::try_from(issue).map_err(out_of_range)?),
            reply: stored_reply(&reply)?,
            updated_at: column(row, 2)?,
            revision: column(row, 3)?,
        })
    })
    .collect()
}

/// The item's question-set asks, by rank.
pub(crate) async fn item_sets_in(
    client: &LimitedClient,
    project: &ProjectId,
    issue: i64,
) -> Result<BTreeMap<u64, ItemSet>, RepliesError> {
    query(client, sql::ITEM_SETS, &[&project.0, &issue])
        .await?
        .iter()
        .map(|row| {
            let rank: i64 = column(row, 0)?;
            Ok((
                u64::try_from(rank).map_err(out_of_range)?,
                ItemSet {
                    request: column(row, 1)?,
                    interaction: column(row, 2)?,
                    run: column(row, 3)?,
                },
            ))
        })
        .collect()
}

/// The questions an ask's stored `request` holds, in serde naming under `questions`.
fn stored_questions(
    request: &str,
) -> Result<Vec<mintswarm_proto::runner::v1::Question>, RepliesError> {
    let value: Value = serde_json::from_str(request)
        .map_err(|error| out_of_range(format!("an ask's request: {error}")))?;
    let data: QuestionsData = serde_naming::from_value(&value, Read::Lenient)
        .map_err(|error| out_of_range(format!("an ask's request: {error:?}")))?;
    Ok(data.questions)
}

/// The item's live runs, first admitted first, as the domain's
/// [`default_run`](mintswarm_domain::interaction::reply::default_run) takes them.
pub(crate) async fn live_runs_in(
    client: &LimitedClient,
    project: &ProjectId,
    issue: i64,
) -> Result<Vec<LiveRun>, RepliesError> {
    query(client, sql::LIVE_RUNS, &[&project.0, &issue])
        .await?
        .iter()
        .map(|row| {
            Ok(LiveRun {
                run: RunId(column(row, 0)?),
                pipeline: column(row, 1)?,
                admitted_at: column(row, 2)?,
            })
        })
        .collect()
}

/// Whether `run` is live.
pub(crate) async fn run_live_in(client: &LimitedClient, run: Uuid) -> Result<bool, RepliesError> {
    let rows = query(client, sql::RUN, &[&run]).await?;
    rows.first().map_or(Ok(false), |row| column(row, 0))
}

/// The live run that holds the default owner row of the work item of `issue`; `None` when no
/// live run holds it.
pub(crate) async fn item_holder_in(
    client: &LimitedClient,
    project: &ProjectId,
    issue: i64,
) -> Result<Option<Uuid>, RepliesError> {
    query(client, sql::ITEM_HOLDER, &[&project.0, &issue])
        .await?
        .first()
        .map(|row| column::<Uuid>(row, 0))
        .transpose()
}

/// Removes from the draft of `identity` for `issue` what `sent` sent, storing what is left with
/// a new revision, or deleting a draft left empty.
async fn trim_draft_in(
    client: &LimitedClient,
    project: &ProjectId,
    issue: i64,
    identity: &IdentityId,
    sent: &Reply,
) -> Result<(), RepliesError> {
    let rows = query(client, sql::DRAFT, &[&project.0, &issue, &identity.0]).await?;
    let Some(row) = rows.first() else {
        return Ok(());
    };
    let draft = stored_reply(&column::<String>(row, 0)?)?;
    match trim(&draft, sent) {
        Some(left) if left == draft => {}
        Some(left) => {
            store_draft_in(client, project, issue, identity, &left).await?;
        }
        None => {
            query(
                client,
                sql::DELETE_DRAFT,
                &[&project.0, &issue, &identity.0],
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(all(test, feature = "pg-tests"))]
mod prepare_tests {
    use tokio_postgres::NoTls;

    use super::sql::ALL;
    use crate::migrations;
    use crate::testing::pg;

    /// Every text prepares on a migrated database.
    #[tokio::test]
    async fn every_text_prepares() {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        for sql in ALL {
            if let Err(error) = client.prepare(sql).await {
                panic!("{sql} does not prepare: {error:?}");
            }
        }
    }
}
