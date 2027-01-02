//! `AttentionService`'s writes and `ListDrafts` (design #926, §8.1): `Respond`, `SaveDraft`,
//! `AnswerPermission` and `Answer`, each but `Answer` in one locked transaction of the job queue through the shared write
//! rules of `api_write.rs`, over the replies' and the item rules' stores.
//!
//! - **The caller** is the request's `session`, as `session:<uuid>`: the action record's
//!   identity, the draft's key, and the identity of the `Answerer` of `Respond` and
//!   `AnswerPermission`, whose client is the `x-mintswarm-client` metadata, one of the closed set
//!   of [`Client`]; any other, or none, is `REQUEST_INVALID` naming it. `SaveDraft` records the
//!   header as it is, or NULL.
//! - **Each write**, after its request is checked, runs in [`locked`]: the replay of its request
//!   id, which answers the stored answer and writes nothing; then the project, unknown as
//!   `PROJECT_NOT_FOUND`; then its effect; then its action record with the encoded answer. A
//!   refusal rolls back and records nothing.
//! - **`Respond`** runs [`PgReplies::respond_in`]; its refusals carry a `RespondRefusalDetail`
//!   whose list is kept within [`DETAIL_MAX_BYTES`].
//! - **`SaveDraft`** runs [`PgReplies::save_draft_in`], whose etag is the revision the draft
//!   holds.
//! - **`AnswerPermission`** runs [`PgItemRules::answer_in`] with the request's project and
//!   subject digest.
//! - **`Answer`** is not served yet: it is answered `UNIMPLEMENTED` with `ANSWER_UNIMPLEMENTED`
//!   before anything of the request is read, until #1966.
//! - **`ListDrafts`** reads a page of the session's drafts by issue, in one snapshot, after a
//!   page token bound to the project and the session.

use mintswarm_domain::ids::{
    ConsoleSessionId, IdentityId, InteractionId, IssueNumber, PrNumber, ProjectId,
    RunId as ReplyRun,
};
use mintswarm_domain::interaction::reply::{
    Reference, Reply, ReplyEntry, ReplyFault, Source, default_run,
};
use mintswarm_domain::interaction::{AnswerRefusal as InteractionRefusal, Answerer};
use mintswarm_domain::ownership::Client;
use mintswarm_domain::permissions::{AnswerRefusal as RuleRefusal, PersonAnswer, ShellMatcher};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::queue::Holder;
use mintswarm_proto::job::v1::PermissionDecision;
use prost::Message;
use tonic::metadata::MetadataMap;
use tonic::{Code, Request, Response, Status};

use super::{AttentionService, column, query, replies_error, sql};
use crate::api_write::{
    CLIENT_HEADER, End, client_of, decode, error_with_detail, invalid_request, locked, uuid_field,
};
use crate::blob::PgBlobs;
use crate::intake::DETAIL_MAX_BYTES;
use crate::observe::page_token::{self, After, Rpc};
use crate::observe::{
    after, error, invalid_token, jobs_error, page_size, project_not_found, timestamp,
};
use crate::permissions::convert::wire_answer;
use crate::permissions::{AnswerOutcome, AnswerRefused, ItemRulesError, PgItemRules};
use crate::queue::{ActionKey, LimitedClient, LockedTx, PgJobQueue, PgJobQueueError};
use crate::reply::{
    self, ActionRecord, DraftSaved, ETAG_STALE, ITEM_ENDED, LateSet, LiveRun, MessageResponded,
    PgReplies, ReplyTarget, Respond, RespondOutcome, RespondRefusal, Responded, SetOutcome,
    SetResponded, StoredDraft,
};

/// The full method name of `Respond`, as an action record's `rpc`.
pub const RESPOND_RPC: &str = "/mintswarm.control.v1.AttentionService/Respond";

/// The full method name of `SaveDraft`, as an action record's `rpc`.
pub const SAVE_DRAFT_RPC: &str = "/mintswarm.control.v1.AttentionService/SaveDraft";

/// The full method name of `AnswerPermission`, as an action record's `rpc`.
pub const ANSWER_PERMISSION_RPC: &str = "/mintswarm.control.v1.AttentionService/AnswerPermission";

/// The largest number the store holds: a `bigint`.
const NUMBER_MAX: u64 = i64::MAX as u64;

/// The project a request names. A NUL character, which no stored id holds, names none.
fn project_of(project: String) -> Result<ProjectId, Status> {
    let project = ProjectId(project);
    if project.0.contains('\0') {
        return Err(project_not_found(&project));
    }
    Ok(project)
}

/// A request's issue or pull request number, which a `bigint` holds; any other is
/// `REQUEST_INVALID` naming `number`.
fn number_of(number: u64) -> Result<u64, Status> {
    if number > NUMBER_MAX {
        return Err(invalid_request("number"));
    }
    Ok(number)
}

/// The client the call names, one of the closed set; any other, or none, is `REQUEST_INVALID`
/// naming the header.
fn answerer_client(metadata: &MetadataMap) -> Result<Client, Status> {
    client_of(metadata)
        .as_deref()
        .and_then(Client::parse)
        .ok_or_else(|| invalid_request(CLIENT_HEADER))
}

/// The caller's identity, `session:<uuid>`, of the canonical session text `session`.
fn session_identity(session: String) -> String {
    Holder::Session(ConsoleSessionId(session)).to_string()
}

/// `text`, refused as `REQUEST_INVALID` naming `field` when it holds a NUL character, which the
/// store cannot hold.
fn stored_text(text: String, field: &str) -> Result<String, Status> {
    if text.contains('\0') {
        return Err(invalid_request(field));
    }
    Ok(text)
}

/// The domain's reply of `reply`: an entry with no kind is `REQUEST_INVALID` naming
/// `reply.entries`, a `run` that is not a UUID names `reply.run`, and text holding a NUL
/// character names its field.
pub(super) fn reply_of(reply: pb::Reply) -> Result<Reply, Status> {
    let optional =
        |text: Option<String>, field: &str| text.map(|text| stored_text(text, field)).transpose();
    let entries = reply
        .entries
        .into_iter()
        .map(|entry| match entry.kind {
            Some(pb::reply_entry::Kind::Answer(answer)) => Ok(ReplyEntry::Answer {
                set: entry.set,
                question: stored_text(answer.question, "reply.entries.answer.question")?,
                labels: answer
                    .labels
                    .into_iter()
                    .map(|label| stored_text(label, "reply.entries.answer.labels"))
                    .collect::<Result<_, _>>()?,
                text: optional(answer.text, "reply.entries.answer.text")?,
            }),
            Some(pb::reply_entry::Kind::Investigate(investigate)) => Ok(ReplyEntry::Investigate {
                set: entry.set,
                text: optional(investigate.text, "reply.entries.investigate.text")?,
            }),
            None => Err(invalid_request("reply.entries")),
        })
        .collect::<Result<Vec<_>, Status>>()?;
    let run = if reply.run.is_empty() {
        None
    } else {
        Some(ReplyRun(uuid_field(&reply.run, "reply.run")?))
    };
    Ok(Reply {
        entries,
        message: optional(reply.message, "reply.message")?,
        run,
    })
}

/// The reply `reply` as the Control API serves it.
pub(super) fn reply_proto(reply: &Reply) -> pb::Reply {
    pb::Reply {
        entries: reply
            .entries
            .iter()
            .map(|entry| match entry {
                ReplyEntry::Answer {
                    set,
                    question,
                    labels,
                    text,
                } => pb::ReplyEntry {
                    set: *set,
                    kind: Some(pb::reply_entry::Kind::Answer(pb::ReplyAnswer {
                        question: question.clone(),
                        labels: labels.clone(),
                        text: text.clone(),
                    })),
                },
                ReplyEntry::Investigate { set, text } => pb::ReplyEntry {
                    set: *set,
                    kind: Some(pb::reply_entry::Kind::Investigate(pb::ReplyInvestigate {
                        text: text.clone(),
                    })),
                },
            })
            .collect(),
        message: reply.message.clone(),
        run: reply
            .run
            .as_ref()
            .map(|run| run.0.clone())
            .unwrap_or_default(),
    }
}

/// What an accepted reply did, as `Respond` answers it.
pub(super) fn responded_proto(responded: &Responded) -> pb::RespondResponse {
    pb::RespondResponse {
        sets: responded.sets.iter().map(set_proto).collect(),
        message: responded.message.as_ref().map(message_proto),
    }
}

fn set_proto(set: &SetResponded) -> pb::RespondedSet {
    pb::RespondedSet {
        reference: set.reference.to_string(),
        outcome: match set.outcome {
            SetOutcome::Answered => pb::SetOutcome::Answered,
            SetOutcome::Investigate => pb::SetOutcome::Investigate,
        } as i32,
        sources: set
            .sources
            .iter()
            .map(|(question, source)| pb::QuestionSource {
                question: question.clone(),
                source: match source {
                    Source::Person => pb::AnswerSource::Person,
                    Source::Recommendation => pb::AnswerSource::Recommendation,
                } as i32,
            })
            .collect(),
        no_stage_ahead: set.no_stage_ahead,
        resumes_after: set
            .resumes_after
            .map(|run| run.0.to_string())
            .unwrap_or_default(),
    }
}

fn message_proto(message: &MessageResponded) -> pb::RespondedMessage {
    pb::RespondedMessage {
        id: message.id.to_string(),
        run: message.run.map(|run| run.0.to_string()).unwrap_or_default(),
        no_stage_ahead: message.no_stage_ahead,
    }
}

/// A stored draft as the Control API serves it.
pub(super) fn item_draft(draft: &StoredDraft) -> pb::ItemDraft {
    pb::ItemDraft {
        number: draft.issue.0,
        reply: Some(reply_proto(&draft.reply)),
        etag: draft.etag(),
        update_time: Some(timestamp(draft.updated_at)),
    }
}

/// A late set as a `RespondRefusalDetail` lists it.
fn late_proto(late: &LateSet) -> pb::LateReplySet {
    let mut set = pb::LateReplySet {
        reference: late.reference.to_string(),
        reason: late.refusal.name().unwrap_or("NOT_ANSWERABLE").to_owned(),
        ..pb::LateReplySet::default()
    };
    match &late.refusal {
        InteractionRefusal::AlreadyAnswered {
            at,
            identity,
            login,
            client,
        } => {
            set.identity = identity
                .as_ref()
                .map(|identity| identity.0.clone())
                .unwrap_or_default();
            set.login = login.clone().unwrap_or_default();
            set.client = client
                .map(|client| client.as_str().to_owned())
                .unwrap_or_default();
            set.end_time = Some(timestamp(*at));
        }
        InteractionRefusal::Ended { reason, at, .. } => {
            set.ending_reason = reason.clone().unwrap_or_default();
            set.end_time = Some(timestamp(*at));
        }
        _ => {}
    }
    set
}

/// A fault as a `RespondRefusalDetail` lists it.
fn fault_proto(fault: &ReplyFault) -> pb::ReplyFaultDetail {
    pb::ReplyFaultDetail {
        reference: fault
            .reference
            .as_ref()
            .map(Reference::to_string)
            .unwrap_or_default(),
        name: fault.name().to_owned(),
    }
}

/// The live runs as a `RUN_ENDED` refusal lists them, the domain's default run marked.
fn live_proto(live: &[LiveRun]) -> Vec<pb::AttentionRun> {
    let default = default_run(live).map(|run| run.run);
    live.iter()
        .map(|run| pb::AttentionRun {
            run: run.run.0.to_string(),
            pipeline: run.pipeline.clone(),
            admitted_at: Some(timestamp(run.admitted_at)),
            default_run: Some(run.run) == default,
        })
        .collect()
}

/// The longest leading part of `entries` whose encoded list, as one repeated field of a detail,
/// is within [`DETAIL_MAX_BYTES`]; the first entry is always kept.
pub(super) fn budgeted<M: Message>(entries: Vec<M>) -> Vec<M> {
    let mut total = 0;
    let kept = entries
        .iter()
        .take_while(|entry| {
            let len = entry.encoded_len();
            total += 1 + prost::length_delimiter_len(len) + len;
            total <= DETAIL_MAX_BYTES
        })
        .count()
        .max(1);
    let mut entries = entries;
    entries.truncate(kept);
    entries
}

/// The status of a refused reply for `target`, with its detail within the budget.
pub(super) fn respond_refused(refusal: &RespondRefusal, target: &str) -> Status {
    let mut detail = pb::RespondRefusalDetail::default();
    let (code, message) = match refusal {
        RespondRefusal::Late(sets) => {
            detail.late_sets = budgeted(sets.iter().map(late_proto).collect());
            (
                Code::FailedPrecondition,
                "a named question set takes no answer",
            )
        }
        RespondRefusal::Invalid(faults) => {
            detail.faults = budgeted(faults.iter().map(fault_proto).collect());
            (Code::InvalidArgument, "the reply has faults")
        }
        RespondRefusal::RunEnded(live) => {
            detail.live_runs = budgeted(live_proto(live));
            (
                Code::InvalidArgument,
                "the message's run is no live run of the item",
            )
        }
        RespondRefusal::ItemEnded => (Code::FailedPrecondition, "the item has no work item"),
    };
    error_with_detail(
        code,
        refusal.name(),
        message,
        &[("target", target.to_owned())],
        &detail,
    )
}

/// `FAILED_PRECONDITION` with `ITEM_ENDED`: the issue of `target` has no work item.
fn item_ended(target: &str) -> Status {
    error(
        Code::FailedPrecondition,
        ITEM_ENDED,
        "the item has no work item",
        &[("target", target.to_owned())],
    )
}

/// `ABORTED` with `ETAG_STALE`: the etag is not the revision the draft of `target` holds.
fn etag_stale(target: &str) -> Status {
    error(
        Code::Aborted,
        ETAG_STALE,
        "the draft has changed since the etag was read",
        &[("target", target.to_owned())],
    )
}

/// The status of a refused permission answer for `interaction`.
pub(super) fn answer_refused(refused: &AnswerRefused, interaction: &str) -> Status {
    let metadata = [("interaction", interaction.to_owned())];
    let failed =
        |reason: &str, message: &str| error(Code::FailedPrecondition, reason, message, &metadata);
    match refused {
        AnswerRefused::Interaction(InteractionRefusal::NotFound) => error(
            Code::NotFound,
            "INTERACTION_NOT_FOUND",
            "no such interaction in the project",
            &metadata,
        ),
        AnswerRefused::Interaction(InteractionRefusal::StaleSubject) => error(
            Code::Aborted,
            "STALE_SUBJECT",
            "the request has changed since its subject was read",
            &metadata,
        ),
        AnswerRefused::Interaction(refusal) => failed(
            refusal.name().unwrap_or("NOT_ANSWERABLE"),
            "the interaction takes no answer",
        ),
        AnswerRefused::NotPermission => failed(
            "NOT_PERMISSION_REQUEST",
            "the interaction is not a permission request",
        ),
        AnswerRefused::NoPolicy => failed("NO_POLICY", "the work item has no pinned policy"),
        AnswerRefused::UnknownAgent => failed(
            "UNKNOWN_AGENT",
            "the pinned policy does not hold the asking agent",
        ),
        AnswerRefused::Rule(refusal) => {
            let reason = match refusal {
                RuleRefusal::RawAllowRefused(_) => "RAW_ALLOW_REFUSED",
                RuleRefusal::SimilarNotOffered => "SIMILAR_NOT_OFFERED",
                RuleRefusal::Narrowing(_) => "NARROWING_REFUSED",
            };
            failed(reason, &refusal.to_string())
        }
    }
}

/// `UNIMPLEMENTED` with `ANSWER_UNIMPLEMENTED`: `Answer` is not served yet (#1966).
fn answer_unimplemented() -> Status {
    error(
        Code::Unimplemented,
        "ANSWER_UNIMPLEMENTED",
        "Answer is not served yet",
        &[],
    )
}

/// The person's answer of `request`: a decision is given, a `message` comes only with a reject,
/// and a `prefix` only with an allow similar, which needs one that reads as a prefix matcher.
pub(super) fn person_answer(
    decision: i32,
    message: Option<String>,
    prefix: Vec<String>,
) -> Result<PersonAnswer, Status> {
    let decision = PermissionDecision::try_from(decision)
        .ok()
        .filter(|decision| *decision != PermissionDecision::Unspecified)
        .ok_or_else(|| invalid_request("decision"))?;
    if message.is_some() && decision != PermissionDecision::Reject {
        return Err(invalid_request("message"));
    }
    if !prefix.is_empty() && decision != PermissionDecision::AllowSimilar {
        return Err(invalid_request("prefix"));
    }
    Ok(match decision {
        PermissionDecision::Allow => PersonAnswer::Allow,
        PermissionDecision::Reject => PersonAnswer::Reject {
            message: message
                .map(|message| stored_text(message, "message"))
                .transpose()?,
        },
        PermissionDecision::AllowSimilar | PermissionDecision::Unspecified => {
            PersonAnswer::AllowSimilar {
                prefix: ShellMatcher::from_tokens(prefix, false)
                    .map_err(|_| invalid_request("prefix"))?,
            }
        }
    })
}

/// A store error of the item rules, as the queue's.
fn rules_error(error: ItemRulesError) -> PgJobQueueError {
    match error {
        ItemRulesError::Queue(error) => error,
        ItemRulesError::OutOfRange(what) => PgJobQueueError::OutOfRange(what),
    }
}

/// Whether `project` exists, read on `client`.
async fn project_exists(
    client: &LimitedClient,
    project: &ProjectId,
) -> Result<bool, PgJobQueueError> {
    let rows = query(client, sql::PROJECT_EXISTS, &[&project.0]).await?;
    rows.first().map_or(Ok(false), |row| column(row, 0))
}

/// The stored answer of `key`, decoded as `M`, when the request id was answered before.
async fn replayed<M: Message + Default>(
    tx: &LockedTx,
    key: &ActionKey<'_>,
) -> Result<Option<Result<M, Status>>, PgJobQueueError> {
    Ok(PgJobQueue::replay_in(tx, key)
        .await?
        .map(|stored| decode::<M>(&stored)))
}

impl AttentionService {
    /// `Respond`: applies one person's reply to an item, or a message to a pull request.
    pub async fn respond(
        &self,
        request: Request<pb::RespondRequest>,
    ) -> Result<Response<pb::RespondResponse>, Status> {
        let client = answerer_client(request.metadata())?;
        let request = request.into_inner();
        let project = project_of(request.project)?;
        let number = number_of(request.number)?;
        let (target, target_name) = match (request.owner.is_empty(), request.repo.is_empty()) {
            (true, true) => (
                ReplyTarget::Issue(IssueNumber(number)),
                format!("projects/{}/items/{number}", project.0),
            ),
            (false, false) => {
                let owner = stored_text(request.owner, "owner")?.to_ascii_lowercase();
                let repo = stored_text(request.repo, "repo")?.to_ascii_lowercase();
                let name = format!("projects/{}/pulls/{owner}/{repo}/{number}", project.0);
                (
                    ReplyTarget::Pull {
                        repository: format!("{owner}/{repo}"),
                        pull: PrNumber(number),
                    },
                    name,
                )
            }
            (true, false) => return Err(invalid_request("owner")),
            (false, true) => return Err(invalid_request("repo")),
        };
        let session = uuid_field(&request.session, "session")?;
        let request_id = uuid_field(&request.request_id, "request_id")?;
        let reply = reply_of(request.reply.unwrap_or_default())?;
        let identity = session_identity(session);
        let respond = Respond {
            project,
            target,
            reply,
            answerer: Answerer::Identity {
                identity: IdentityId(identity.clone()),
                client,
            },
            source_url: None,
            action: ActionRecord {
                identity,
                rpc: RESPOND_RPC.to_owned(),
                target: target_name,
                request_id,
            },
        };
        let action = &respond.action;
        let key = ActionKey {
            identity: &action.identity,
            rpc: &action.rpc,
            target: &action.target,
            request_id: &action.request_id,
        };
        let answer = locked(&self.queue, async |tx| {
            if let Some(stored) = replayed::<pb::RespondResponse>(tx, &key).await? {
                return Ok(End::Rollback(stored));
            }
            if !project_exists(tx.client(), &respond.project).await? {
                return Ok(End::Rollback(Err(project_not_found(&respond.project))));
            }
            let outcome = self
                .replies
                .respond_in(tx, &respond, |answer| {
                    responded_proto(answer).encode_to_vec()
                })
                .await
                .map_err(replies_error)?;
            Ok(match outcome {
                RespondOutcome::Replayed(stored) => End::Rollback(decode(&stored)),
                RespondOutcome::Accepted { encoded, .. } => End::Commit(decode(&encoded)),
                RespondOutcome::Refused(refusal) => {
                    End::Rollback(Err(respond_refused(&refusal, &action.target)))
                }
            })
        })
        .await?;
        Ok(Response::new(answer))
    }

    /// `SaveDraft`: stores the caller's draft for an item, checked against its etag.
    pub async fn save_draft(
        &self,
        request: Request<pb::SaveDraftRequest>,
    ) -> Result<Response<pb::ItemDraft>, Status> {
        let client = client_of(request.metadata());
        let request = request.into_inner();
        let project = project_of(request.project)?;
        let number = number_of(request.number)?;
        let session = uuid_field(&request.session, "session")?;
        let request_id = uuid_field(&request.request_id, "request_id")?;
        let etag = Some(request.etag).filter(|etag| !etag.is_empty());
        let reply = reply_of(request.reply.unwrap_or_default())?;
        let identity = session_identity(session);
        let target = format!("projects/{}/items/{number}", project.0);
        let key = ActionKey {
            identity: &identity,
            rpc: SAVE_DRAFT_RPC,
            target: &target,
            request_id: &request_id,
        };
        let draft = locked(&self.queue, async |tx| {
            if let Some(stored) = replayed::<pb::ItemDraft>(tx, &key).await? {
                return Ok(End::Rollback(stored));
            }
            if !project_exists(tx.client(), &project).await? {
                return Ok(End::Rollback(Err(project_not_found(&project))));
            }
            let saved = PgReplies::<PgBlobs>::save_draft_in(
                tx,
                &project,
                &IssueNumber(number),
                &IdentityId(identity.clone()),
                etag.as_deref(),
                &reply,
            )
            .await
            .map_err(replies_error)?;
            let stored = match saved {
                DraftSaved::Saved(stored) => stored,
                DraftSaved::ItemEnded => return Ok(End::Rollback(Err(item_ended(&target)))),
                DraftSaved::EtagStale => return Ok(End::Rollback(Err(etag_stale(&target)))),
            };
            let answer = item_draft(&stored);
            PgJobQueue::record_action_in(tx, &key, client.as_deref(), &answer.encode_to_vec())
                .await?;
            Ok(End::Commit(Ok(answer)))
        })
        .await?;
        Ok(Response::new(draft))
    }

    /// `ListDrafts`: a page of a session's drafts in a project, by issue.
    pub async fn list_drafts(
        &self,
        request: Request<pb::ListDraftsRequest>,
    ) -> Result<Response<pb::ListDraftsResponse>, Status> {
        let request = request.into_inner();
        let project = project_of(request.project)?;
        let session = uuid_field(&request.session, "session")?;
        let size = page_size(request.page_size)?;
        let form = page_token::drafts_filter_form(&session);
        let start = match after(&request.page_token, Rpc::Drafts, &project.0, &form)? {
            None => None,
            Some(After::Draft(issue)) => Some(i64::try_from(issue.0).map_err(|_| invalid_token())?),
            Some(_) => return Err(invalid_token()),
        };
        let identity = IdentityId(session_identity(session));
        let limit = i64::try_from(size + 1).unwrap_or(i64::MAX);
        let snapshot = self
            .queue
            .begin_snapshot()
            .await
            .map_err(|failure| jobs_error(failure.into()))?;
        let result = async {
            if !project_exists(snapshot.client(), &project).await? {
                return Ok(None);
            }
            reply::drafts_in(snapshot.client(), &project, &identity, start, Some(limit))
                .await
                .map(Some)
                .map_err(replies_error)
        }
        .await;
        let Some(mut drafts) = snapshot.end(result).await.map_err(jobs_error)? else {
            return Err(project_not_found(&project));
        };
        let more = drafts.len() > size;
        drafts.truncate(size);
        let next_page_token = match drafts.last() {
            Some(last) if more => page_token::encode(
                Rpc::Drafts,
                &project.0,
                &form,
                &After::Draft(last.issue.clone()),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListDraftsResponse {
            drafts: drafts.iter().map(item_draft).collect(),
            next_page_token,
        }))
    }

    /// `AnswerPermission`: answers a permission request with the item rule it becomes.
    pub async fn answer_permission(
        &self,
        request: Request<pb::AnswerPermissionRequest>,
    ) -> Result<Response<pb::AnswerPermissionResponse>, Status> {
        let client = answerer_client(request.metadata())?;
        let request = request.into_inner();
        let project = project_of(request.project)?;
        let interaction = uuid_field(&request.interaction, "interaction")?;
        let session = uuid_field(&request.session, "session")?;
        let request_id = uuid_field(&request.request_id, "request_id")?;
        let answer = person_answer(request.decision, request.message, request.prefix)?;
        if request.subject_sha256.is_empty() {
            return Err(invalid_request("subject_sha256"));
        }
        let subject_sha256 = stored_text(request.subject_sha256, "subject_sha256")?;
        let identity = session_identity(session);
        let answerer = Answerer::Identity {
            identity: IdentityId(identity.clone()),
            client,
        };
        let target = format!("projects/{}/interactions/{interaction}", project.0);
        let key = ActionKey {
            identity: &identity,
            rpc: ANSWER_PERMISSION_RPC,
            target: &target,
            request_id: &request_id,
        };
        let id = InteractionId(interaction.clone());
        let answered = locked(&self.queue, async |tx| {
            if let Some(stored) = replayed::<pb::AnswerPermissionResponse>(tx, &key).await? {
                return Ok(End::Rollback(stored));
            }
            if !project_exists(tx.client(), &project).await? {
                return Ok(End::Rollback(Err(project_not_found(&project))));
            }
            let outcome = PgItemRules::answer_in(
                tx,
                &id,
                &answer,
                &answerer,
                None,
                Some(&project),
                Some(&subject_sha256),
            )
            .await
            .map_err(rules_error)?;
            let answered = match outcome {
                AnswerOutcome::Accepted(answered) => answered,
                AnswerOutcome::Refused(refused) => {
                    return Ok(End::Rollback(Err(answer_refused(&refused, &interaction))));
                }
            };
            let response = pb::AnswerPermissionResponse {
                rule_id: answered.rule_id.to_string(),
                answer: Some(wire_answer(&answered.rule)),
                ended: answered.ended.into_iter().map(|ended| ended.0).collect(),
            };
            PgJobQueue::record_action_in(
                tx,
                &key,
                Some(client.as_str()),
                &response.encode_to_vec(),
            )
            .await?;
            Ok(End::Commit(Ok(response)))
        })
        .await?;
        Ok(Response::new(answered))
    }

    /// `Answer`: not served yet, so answered `UNIMPLEMENTED` before anything of the request is
    /// read or recorded (#1966).
    pub async fn answer(
        &self,
        _: Request<pb::AnswerRequest>,
    ) -> Result<Response<pb::AnswerResponse>, Status> {
        Err(answer_unimplemented())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use mintswarm_domain::ids::IdentityId;
    use mintswarm_domain::interaction::reply::{FaultKind, Reference, ReplyFault};
    use mintswarm_domain::interaction::{AnswerRefusal as InteractionRefusal, InteractionEnding};
    use mintswarm_domain::ownership::Client;
    use mintswarm_domain::permissions::{AnswerRefusal as RuleRefusal, NarrowRefusal};
    use mintswarm_proto::control::v1 as pb;
    use prost::{Message, Name};
    use tonic::Code;
    use tonic::metadata::MetadataMap;
    use tonic_types::StatusExt;
    use uuid::Uuid;

    use super::{
        answer_refused, answer_unimplemented, answerer_client, budgeted, person_answer, reply_of,
        reply_proto, respond_refused,
    };
    use crate::api_write::CLIENT_HEADER;
    use crate::intake::DETAIL_MAX_BYTES;
    use crate::permissions::AnswerRefused;
    use crate::reply::{LateSet, LiveRun, RespondRefusal};
    use crate::runs::RunId;

    fn reason(status: &tonic::Status) -> String {
        status
            .get_details_error_info()
            .map(|info| info.reason)
            .unwrap_or_default()
    }

    fn field(status: &tonic::Status) -> Option<String> {
        status
            .get_details_error_info()
            .and_then(|info| info.metadata.get("field").cloned())
    }

    /// The `RespondRefusalDetail` a status carries.
    fn detail(status: &tonic::Status) -> pb::RespondRefusalDetail {
        let decoded = tonic_types::pb::Status::decode(status.details()).expect("a Status");
        let url = format!(
            "type.googleapis.com/{}",
            pb::RespondRefusalDetail::full_name()
        );
        let any = decoded
            .details
            .iter()
            .find(|any| any.type_url == url)
            .expect("a RespondRefusalDetail");
        pb::RespondRefusalDetail::decode(&any.value[..]).expect("the detail")
    }

    #[test]
    fn answer_is_unimplemented() {
        let status = answer_unimplemented();
        assert_eq!(status.code(), Code::Unimplemented);
        assert_eq!(reason(&status), "ANSWER_UNIMPLEMENTED");
    }

    fn at() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    #[test]
    fn respond_refusals_map_to_their_codes_and_carry_their_list() {
        let late = RespondRefusal::Late(vec![LateSet {
            reference: Reference::Set(2),
            refusal: InteractionRefusal::AlreadyAnswered {
                at: at(),
                identity: Some(IdentityId("session:x".to_owned())),
                login: Some("ann".to_owned()),
                client: Some(Client::Cli),
            },
        }]);
        let status = respond_refused(&late, "projects/p/items/1");
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(reason(&status), "ALREADY_RESOLVED");
        let sets = detail(&status).late_sets;
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].reference, "s2");
        assert_eq!(sets[0].identity, "session:x");
        assert_eq!(sets[0].login, "ann");
        assert_eq!(sets[0].client, "cli");
        assert!(sets[0].end_time.is_some());

        let withdrawn = RespondRefusal::Late(vec![LateSet {
            reference: Reference::Set(1),
            refusal: InteractionRefusal::Ended {
                ending: InteractionEnding::Withdrawn,
                reason: Some("dropped".to_owned()),
                at: at(),
            },
        }]);
        let status = respond_refused(&withdrawn, "t");
        assert_eq!(reason(&status), "INTERACTION_WITHDRAWN");
        assert_eq!(detail(&status).late_sets[0].ending_reason, "dropped");

        let invalid = RespondRefusal::Invalid(vec![ReplyFault::at(
            Reference::Question(1, "q1".to_owned()),
            FaultKind::UnknownLabel,
        )]);
        let status = respond_refused(&invalid, "t");
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(reason(&status), "REPLY_INVALID");
        let faults = detail(&status).faults;
        assert_eq!(faults[0].reference, "s1/q1");
        assert_eq!(faults[0].name, FaultKind::UnknownLabel.name());

        let run = Uuid::now_v7();
        let ended = RespondRefusal::RunEnded(vec![LiveRun {
            run: RunId(run),
            pipeline: "p".to_owned(),
            admitted_at: at(),
        }]);
        let status = respond_refused(&ended, "t");
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(reason(&status), "RUN_ENDED");
        let live = detail(&status).live_runs;
        assert_eq!(live[0].run, run.to_string());
        assert!(live[0].default_run);

        let status = respond_refused(&RespondRefusal::ItemEnded, "t");
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(reason(&status), "ITEM_ENDED");
        assert_eq!(detail(&status), pb::RespondRefusalDetail::default());
    }

    #[test]
    fn permission_refusals_map_to_their_codes() {
        let cases = [
            (
                AnswerRefused::Interaction(InteractionRefusal::NotFound),
                Code::NotFound,
                "INTERACTION_NOT_FOUND",
            ),
            (
                AnswerRefused::Interaction(InteractionRefusal::StaleSubject),
                Code::Aborted,
                "STALE_SUBJECT",
            ),
            (
                AnswerRefused::Interaction(InteractionRefusal::Held),
                Code::FailedPrecondition,
                "INTERACTION_HELD",
            ),
            (
                AnswerRefused::Interaction(InteractionRefusal::Blocked),
                Code::FailedPrecondition,
                "NOT_ANSWERABLE",
            ),
            (
                AnswerRefused::Interaction(InteractionRefusal::Ended {
                    ending: InteractionEnding::Answered,
                    reason: None,
                    at: at(),
                }),
                Code::FailedPrecondition,
                "ALREADY_RESOLVED",
            ),
            (
                AnswerRefused::Interaction(InteractionRefusal::Ended {
                    ending: InteractionEnding::Withdrawn,
                    reason: Some("gone".to_owned()),
                    at: at(),
                }),
                Code::FailedPrecondition,
                "INTERACTION_WITHDRAWN",
            ),
            (
                AnswerRefused::NotPermission,
                Code::FailedPrecondition,
                "NOT_PERMISSION_REQUEST",
            ),
            (
                AnswerRefused::NoPolicy,
                Code::FailedPrecondition,
                "NO_POLICY",
            ),
            (
                AnswerRefused::UnknownAgent,
                Code::FailedPrecondition,
                "UNKNOWN_AGENT",
            ),
            (
                AnswerRefused::Rule(RuleRefusal::SimilarNotOffered),
                Code::FailedPrecondition,
                "SIMILAR_NOT_OFFERED",
            ),
            (
                AnswerRefused::Rule(RuleRefusal::Narrowing(NarrowRefusal::NotCovered)),
                Code::FailedPrecondition,
                "NARROWING_REFUSED",
            ),
        ];
        for (refused, code, name) in cases {
            let status = answer_refused(&refused, "i");
            assert_eq!(status.code(), code, "{refused:?}");
            assert_eq!(reason(&status), name, "{refused:?}");
            let info = status.get_details_error_info().expect("an ErrorInfo");
            assert_eq!(
                info.metadata.get("interaction").map(String::as_str),
                Some("i")
            );
        }
    }

    #[test]
    fn the_answerer_client_is_one_of_the_closed_set() {
        let mut metadata = MetadataMap::new();
        let status = answerer_client(&metadata).expect_err("no client");
        assert_eq!(reason(&status), "REQUEST_INVALID");
        assert_eq!(field(&status).as_deref(), Some(CLIENT_HEADER));
        metadata.insert(CLIENT_HEADER, "browser".parse().expect("a value"));
        assert!(answerer_client(&metadata).is_err());
        metadata.insert(CLIENT_HEADER, "console-mcp".parse().expect("a value"));
        assert_eq!(answerer_client(&metadata).ok(), Some(Client::ConsoleMcp));
    }

    #[test]
    fn a_reply_reads_and_serves_the_same() {
        let run = Uuid::now_v7();
        let reply = pb::Reply {
            entries: vec![
                pb::ReplyEntry {
                    set: 1,
                    kind: Some(pb::reply_entry::Kind::Answer(pb::ReplyAnswer {
                        question: "q1".to_owned(),
                        labels: vec!["Option a".to_owned()],
                        text: Some("Because.".to_owned()),
                    })),
                },
                pb::ReplyEntry {
                    set: 2,
                    kind: Some(pb::reply_entry::Kind::Investigate(pb::ReplyInvestigate {
                        text: None,
                    })),
                },
            ],
            message: Some("Soon.".to_owned()),
            run: run.to_string(),
        };
        let read = reply_of(reply.clone()).expect("a reply");
        assert_eq!(read.entries.len(), 2);
        assert_eq!(reply_proto(&read), reply);
        let upper = pb::Reply {
            run: run.to_string().to_uppercase(),
            ..reply.clone()
        };
        assert_eq!(
            reply_of(upper).expect("a reply").run.map(|run| run.0),
            Some(run.to_string())
        );
    }

    #[test]
    fn a_malformed_reply_is_refused_naming_its_field() {
        let cases = [
            (
                pb::Reply {
                    entries: vec![pb::ReplyEntry { set: 1, kind: None }],
                    ..pb::Reply::default()
                },
                "reply.entries",
            ),
            (
                pb::Reply {
                    run: "not-a-run".to_owned(),
                    ..pb::Reply::default()
                },
                "reply.run",
            ),
            (
                pb::Reply {
                    message: Some("a\0b".to_owned()),
                    ..pb::Reply::default()
                },
                "reply.message",
            ),
        ];
        for (reply, name) in cases {
            let status = reply_of(reply).expect_err("refused");
            assert_eq!(status.code(), Code::InvalidArgument);
            assert_eq!(reason(&status), "REQUEST_INVALID");
            assert_eq!(field(&status).as_deref(), Some(name));
        }
    }

    #[test]
    fn a_permission_answer_takes_only_its_decisions_fields() {
        use mintswarm_proto::job::v1::PermissionDecision as D;
        let words = || vec!["cargo".to_owned(), "test".to_owned()];
        for (decision, message, prefix, refused) in [
            (D::Unspecified as i32, None, vec![], Some("decision")),
            (42, None, vec![], Some("decision")),
            (
                D::Allow as i32,
                Some("no".to_owned()),
                vec![],
                Some("message"),
            ),
            (D::Allow as i32, None, words(), Some("prefix")),
            (D::Reject as i32, None, words(), Some("prefix")),
            (D::AllowSimilar as i32, None, vec![], Some("prefix")),
            (
                D::AllowSimilar as i32,
                Some("no".to_owned()),
                words(),
                Some("message"),
            ),
            (D::Allow as i32, None, vec![], None),
            (D::Reject as i32, Some("no".to_owned()), vec![], None),
            (D::AllowSimilar as i32, None, words(), None),
        ] {
            let result = person_answer(decision, message, prefix);
            match refused {
                Some(name) => {
                    let status = result.expect_err("refused");
                    assert_eq!(field(&status).as_deref(), Some(name), "{decision}");
                }
                None => assert!(result.is_ok(), "{decision}"),
            }
        }
    }

    /// A detail at its budget leaves the whole status a little over [`DETAIL_MAX_BYTES`], so the
    /// `grpc-status-details-bin` trailer, in base64, stays under 16 KiB; a small detail keeps
    /// every entry.
    #[test]
    fn a_status_beside_a_full_detail_stays_near_the_budget() {
        let faults: Vec<ReplyFault> = (0..500)
            .map(|at| {
                ReplyFault::at(
                    Reference::Question(1, format!("{at:03}{}", "q".repeat(197))),
                    FaultKind::UnknownLabel,
                )
            })
            .collect();
        let late: Vec<LateSet> = (0..500)
            .map(|at| LateSet {
                reference: Reference::Set(at + 1),
                refusal: InteractionRefusal::Ended {
                    ending: InteractionEnding::Withdrawn,
                    reason: Some(format!("{at:03}{}", "r".repeat(197))),
                    at: super::tests::at(),
                },
            })
            .collect();
        for refusal in [RespondRefusal::Invalid(faults), RespondRefusal::Late(late)] {
            let status =
                respond_refused(&refusal, &format!("projects/{}/items/1", "p".repeat(100)));
            let carried = detail(&status);
            let encoded_detail = carried.encoded_len();
            assert!(encoded_detail <= DETAIL_MAX_BYTES, "{encoded_detail}");
            assert!(
                encoded_detail > DETAIL_MAX_BYTES - 300,
                "a full detail: {encoded_detail}"
            );
            let encoded = status.details().len();
            assert!(encoded > encoded_detail, "{encoded}");
            assert!(encoded <= DETAIL_MAX_BYTES + 512, "{encoded}");
            let base64 = encoded.div_ceil(3) * 4;
            assert!(base64 < 16 * 1024, "{base64}");
        }
        let small = RespondRefusal::Invalid(vec![
            ReplyFault::at(Reference::Set(1), FaultKind::RepeatedEntry),
            ReplyFault::at(Reference::Set(2), FaultKind::RepeatedEntry),
        ]);
        assert_eq!(detail(&respond_refused(&small, "t")).faults.len(), 2);
    }

    #[test]
    fn the_budget_keeps_the_first_entry_whatever_its_size() {
        let huge = pb::ReplyFaultDetail {
            reference: "s".repeat(DETAIL_MAX_BYTES * 2),
            name: "X".to_owned(),
        };
        let kept = budgeted(vec![huge.clone(), huge]);
        assert_eq!(kept.len(), 1);
    }
}
