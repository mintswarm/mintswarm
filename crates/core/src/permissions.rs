//! Item rules (#630 design §10): the shell rules a person adds by answering a permission request,
//! kept for one agent of one work item, in the `item_permission_rules` table.
//!
//! - **Answering.** [`PgItemRules::answer`] turns a person's answer to a permission interaction
//!   into an item rule by the domain's answer table, ends the interaction with it through the
//!   queue's `answer_in`, and ends every other open request of the same item and agent that the
//!   new rule settles, with the same decision and message, all in one locked transaction. A
//!   surface ends a permission interaction only through it, never through the generic answer,
//!   which makes no rule. A surface may name the interaction's project, and an interaction of
//!   another project is then refused as not found, whatever its state; and it may give the
//!   subject digest it served, and a digest other than the record's is refused as a stale
//!   subject. Both are refused before anything is written.
//! - **Reading.** The unrevoked rules of an item and agent are read in the order they were made,
//!   which is the order the decision is given them, so the row that settled a decision is the
//!   first one equal to the rule its trace holds.
//! - **Ending.** A rule references its item's pins row, so clearing the pins or deleting the item
//!   ends it, and an item pinned again after a clear starts with none; [`PgItemRules::end_item`]
//!   ends them for an item that closes. [`PgItemRules::revoke`] stops one at once. A repin
//!   (`PgPins::repin`) updates the pins row in place and keeps the rules, so a rule made under
//!   the old pins goes on answering under the new policy: the repin's caller must end or re-judge
//!   the rules when the ceiling changes.
//!
//! Rules are matched only by digest and argv; no row holds a request's text.

use std::time::SystemTime;

use mintswarm_domain::ids::{InteractionId, ProjectId, WorkItemId};
use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::interaction::attention::{Joined, served_sha256};
use mintswarm_domain::interaction::{AnswerRefusal as InteractionRefusal, Answerer};
use mintswarm_domain::permissions::{
    AnswerRefusal, AskedCommand, Decision, ItemRule, PersonAnswer, Policy, Trace, answer_rule,
};
use mintswarm_proto::job::interaction::{Answer, Answered};
use mintswarm_proto::job::v1::{InteractionKind, PermissionRequest, WorkItemKind};
use mintswarm_proto::serde_naming::{self, Read};
use uuid::Uuid;

use crate::queue::{
    LimitedClient, LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure, tx_error,
};
use crate::watch;

pub(crate) mod convert;
mod sql;

/// Why an item rules call failed.
#[derive(Debug, thiserror::Error)]
pub enum ItemRulesError {
    /// The job queue, or its database, failed.
    #[error("the job queue failed")]
    Queue(#[from] PgJobQueueError),
    /// A stored value does not read.
    #[error("a stored value is out of range: {0}")]
    OutOfRange(String),
}

impl From<TxError> for ItemRulesError {
    fn from(error: TxError) -> Self {
        Self::Queue(error.into())
    }
}

impl TxFailure for ItemRulesError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Queue(error) => error.keeps_session(),
            Self::OutOfRange(_) => true,
        }
    }
}

/// One stored rule: its id, the rule and when it was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRule {
    /// The rule's id, a UUIDv7.
    pub id: Uuid,
    /// The rule.
    pub rule: ItemRule,
    /// When it was made, by the locked clock.
    pub created_at: SystemTime,
}

/// Why an answer made no rule; nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerRefused {
    /// The interaction does not take an answer.
    Interaction(InteractionRefusal),
    /// The interaction is not a permission request.
    NotPermission,
    /// The work item has no pinned policy.
    NoPolicy,
    /// The pinned policy does not hold the asking agent.
    UnknownAgent,
    /// The domain's answer table refuses the answer.
    Rule(AnswerRefusal),
}

/// What an accepted answer did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleAnswered {
    /// The new rule's id.
    pub rule_id: Uuid,
    /// The new rule.
    pub rule: ItemRule,
    /// The other open requests the rule settled and ended, oldest first.
    pub ended: Vec<InteractionId>,
}

/// What became of an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// The answer made a rule and ended the interaction.
    Accepted(RuleAnswered),
    /// The answer made nothing.
    Refused(AnswerRefused),
}

/// The item rules store, on the job queue's database and under its lock.
#[derive(Clone)]
pub struct PgItemRules {
    queue: PgJobQueue,
}

/// The key of work item `item`.
pub(crate) fn item_key(item: &WorkItemId) -> Result<i64, ItemRulesError> {
    item.0
        .parse()
        .map_err(|_| ItemRulesError::OutOfRange(format!("work item {:?}", item.0)))
}

async fn query(
    client: &LimitedClient,
    text: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<Vec<tokio_postgres::Row>, ItemRulesError> {
    let statement = client.prepare_cached(text).await.map_err(tx_error)?;
    let rows = client.query(&statement, params).await.map_err(tx_error)?;
    Ok(rows)
}

fn column<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a tokio_postgres::Row,
    index: usize,
) -> Result<T, ItemRulesError> {
    row.try_get(index)
        .map_err(|error| ItemRulesError::Queue(PgJobQueueError::Postgres(error)))
}

/// The unrevoked rules of item `key` for `agent`, in the order they were made.
pub(crate) async fn rules_in(
    client: &LimitedClient,
    key: i64,
    agent: &str,
) -> Result<Vec<StoredRule>, ItemRulesError> {
    query(client, sql::RULES, &[&key, &agent])
        .await?
        .iter()
        .map(|row| {
            let kind: String = column(row, 1)?;
            let matcher: Option<String> = column(row, 2)?;
            let digest: Option<String> = column(row, 3)?;
            let effect: String = column(row, 4)?;
            let rule = convert::rule_from_columns(
                &kind,
                matcher.as_deref(),
                digest.as_deref(),
                &effect,
                column(row, 5)?,
            )
            .map_err(ItemRulesError::OutOfRange)?;
            Ok(StoredRule {
                id: column(row, 0)?,
                rule,
                created_at: column(row, 6)?,
            })
        })
        .collect()
}

/// The pinned policy's sha256 of item `key`; `None` without pins or without a policy.
pub(crate) async fn pinned_policy_in(
    client: &LimitedClient,
    key: i64,
) -> Result<Option<String>, ItemRulesError> {
    let rows = query(client, sql::PINNED_POLICY, &[&key]).await?;
    match rows.first() {
        None => Ok(None),
        Some(row) => column(row, 0),
    }
}

/// The bytes the blob store holds under `sha256`.
pub(crate) async fn blob_in(
    client: &LimitedClient,
    sha256: &str,
) -> Result<Option<Vec<u8>>, ItemRulesError> {
    let rows = query(client, sql::BLOB, &[&sha256]).await?;
    rows.first().map(|row| column(row, 0)).transpose()
}

/// The pinned policy of item `key`; `None` without pins or without a policy.
pub(crate) async fn policy_in(
    client: &LimitedClient,
    key: i64,
) -> Result<Option<Policy>, ItemRulesError> {
    let Some(sha256) = pinned_policy_in(client, key).await? else {
        return Ok(None);
    };
    let bytes = blob_in(client, &sha256)
        .await?
        .ok_or_else(|| ItemRulesError::OutOfRange(format!("policy blob {sha256} is missing")))?;
    let policy: Policy = serde_json::from_slice(&bytes)
        .map_err(|error| ItemRulesError::OutOfRange(format!("policy blob {sha256}: {error}")))?;
    Ok(Some(policy))
}

/// The id of the stored row that settled a decision whose trace holds `rule`: the first of
/// `rules`, in the order they were given, equal to it.
pub(crate) fn settling_row<'a>(rules: &'a [StoredRule], rule: &ItemRule) -> Option<&'a StoredRule> {
    rules.iter().find(|stored| stored.rule == *rule)
}

/// The item rule of a decision settled by one, if it was.
pub(crate) fn item_trace(decision: &Decision) -> Option<&ItemRule> {
    match decision {
        Decision::Allow(Trace::Item(rule)) | Decision::Deny(Trace::Item(rule)) => Some(rule),
        _ => None,
    }
}

/// Reads a stored request, in its serde naming JSON.
pub(crate) fn stored_request(text: &str) -> Result<PermissionRequest, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    serde_naming::from_value(&value, Read::Lenient).map_err(|error| error.to_string())
}

impl PgItemRules {
    /// The store on `queue`'s database.
    pub fn new(queue: PgJobQueue) -> Self {
        Self { queue }
    }

    /// The unrevoked rules of `item` for `agent`, in the order they were made.
    pub async fn rules(
        &self,
        item: &WorkItemId,
        agent: &str,
    ) -> Result<Vec<StoredRule>, ItemRulesError> {
        let key = item_key(item)?;
        let snapshot = self.queue.begin_snapshot().await?;
        let result = rules_in(snapshot.client(), key, agent).await;
        snapshot.end(result).await
    }

    /// The pinned policy's sha256 of `item` and the unrevoked rules of `agent`, as a stage job
    /// assigned now carries them; `None` when the item has no pinned policy.
    pub async fn assignment(
        &self,
        item: &WorkItemId,
        agent: &str,
    ) -> Result<Option<(String, Vec<ItemRule>)>, ItemRulesError> {
        let key = item_key(item)?;
        let snapshot = self.queue.begin_snapshot().await?;
        let result = async {
            let Some(sha256) = pinned_policy_in(snapshot.client(), key).await? else {
                return Ok(None);
            };
            let rules = rules_in(snapshot.client(), key, agent).await?;
            Ok(Some((
                sha256,
                rules.into_iter().map(|stored| stored.rule).collect(),
            )))
        }
        .await;
        snapshot.end(result).await
    }

    /// Answers the permission `interaction` with `answer` from `answerer`, whose write access the
    /// surface has checked, shown by `source_url`: makes the item rule the answer becomes, ends
    /// the interaction with it, and ends every other open request of the same item and agent
    /// that the rule settles, with the same decision and message, in one locked transaction. A
    /// refusal writes nothing.
    pub async fn answer(
        &self,
        interaction: &InteractionId,
        answer: &PersonAnswer,
        answerer: &Answerer,
        source_url: Option<String>,
    ) -> Result<AnswerOutcome, ItemRulesError> {
        let tx = self.queue.begin_locked().await?;
        let result =
            Self::answer_in(&tx, interaction, answer, answerer, source_url, None, None).await;
        match result {
            Ok(AnswerOutcome::Refused(refused)) => {
                tx.rollback().await?;
                Ok(AnswerOutcome::Refused(refused))
            }
            result => tx.finish(result).await,
        }
    }

    /// [`PgItemRules::answer`] in the caller's locked transaction. With `project`, an
    /// interaction that is not of that project is refused as not found before anything else is
    /// read of it; with `subject_sha256`, a digest other than the one served of the record's
    /// subject is refused as a stale subject. A refusal writes nothing, and the caller rolls back
    /// on it.
    pub(crate) async fn answer_in(
        tx: &LockedTx,
        interaction: &InteractionId,
        answer: &PersonAnswer,
        answerer: &Answerer,
        source_url: Option<String>,
        project: Option<&ProjectId>,
        subject_sha256: Option<&str>,
    ) -> Result<AnswerOutcome, ItemRulesError> {
        let refused = |refused| Ok(AnswerOutcome::Refused(refused));
        let not_found = || refused(AnswerRefused::Interaction(InteractionRefusal::NotFound));
        if let Some(project) = project {
            let Ok(id) = Uuid::parse_str(&interaction.0) else {
                return not_found();
            };
            match PgJobQueue::interaction_in(tx.client(), id).await? {
                Some(record) if record.project == *project => {}
                _ => return not_found(),
            }
        }
        let record = match PgJobQueue::answerable_in(tx, interaction).await? {
            Answered::Accepted(record) => record,
            Answered::Refused(refusal) => return refused(AnswerRefused::Interaction(refusal)),
        };
        if record.kind != InteractionKind::Permission {
            return refused(AnswerRefused::NotPermission);
        }
        if let Some(given) = subject_sha256
            && given != served_sha256(&record.subject, Joined::Nothing)
        {
            return refused(AnswerRefused::Interaction(InteractionRefusal::StaleSubject));
        }
        let id = Uuid::parse_str(&record.id.0)
            .map_err(|_| ItemRulesError::OutOfRange(format!("interaction {}", record.id.0)))?;
        let client = tx.client();
        let rows = query(client, sql::ASK_OF_INTERACTION, &[&id]).await?;
        let row = rows.first().ok_or_else(|| {
            ItemRulesError::OutOfRange(format!("permission interaction {id} has no ask"))
        })?;
        let agent: String = column(row, 0)?;
        let request: String = column(row, 2)?;
        let key: i64 = column(row, 3)?;
        let asked = stored_request(&request)
            .and_then(|request| convert::asked_command(&request))
            .map_err(ItemRulesError::OutOfRange)?;
        let Some(policy) = policy_in(client, key).await? else {
            return refused(AnswerRefused::NoPolicy);
        };
        let Some(agent_policy) = policy.agent(&agent) else {
            return refused(AnswerRefused::UnknownAgent);
        };
        let before = rules_in(client, key, &agent).await?;
        let domain: Vec<ItemRule> = before.iter().map(|stored| stored.rule.clone()).collect();
        let rule = match answer_rule(&asked, answer, agent_policy, &domain) {
            Ok(rule) => rule,
            Err(refusal) => return refused(AnswerRefused::Rule(refusal)),
        };

        let newest: Option<Uuid> = query(client, sql::NEWEST_RULE, &[])
            .await?
            .first()
            .map(|row| column(row, 0))
            .transpose()?;
        let rule_id = watch::next_id(newest)
            .map_err(|error| ItemRulesError::OutOfRange(error.to_string()))?;
        let (identity, login, _) = answerer.clone().into_parts();
        let (matcher, digest) = convert::target_columns(&rule);
        query(
            client,
            sql::INSERT_RULE,
            &[
                &rule_id,
                &key,
                &agent,
                &convert::kind_name(&rule),
                &matcher,
                &digest,
                &rule.effect.as_str(),
                &rule.message,
                &id,
                &identity.map(|identity| identity.0),
                &login,
            ],
        )
        .await?;

        let outcome = convert::answer_outcome(answer);
        let answer_of = || Answer {
            outcome: Some(outcome.to_owned()),
            answer: convert::answer_json(outcome, &rule),
            answerer: answerer.clone(),
            source_url: source_url.clone(),
        };
        let ending = InteractionEnding::Answered;
        match PgJobQueue::answer_in(tx, interaction, answer_of(), ending, Vec::new(), Vec::new())
            .await?
        {
            Answered::Accepted(_) => {}
            Answered::Refused(refusal) => return refused(AnswerRefused::Interaction(refusal)),
        }

        let after = rules_in(client, key, &agent).await?;
        let domain: Vec<ItemRule> = after.iter().map(|stored| stored.rule.clone()).collect();
        let mut ended = Vec::new();
        for row in query(client, sql::OPEN_OF_AGENT, &[&key, &agent, &id]).await? {
            let other: Uuid = column(&row, 0)?;
            let request: String = column(&row, 1)?;
            let Ok(asked) = stored_request(&request).and_then(|r| convert::asked_command(&r))
            else {
                continue;
            };
            if !settles(&policy, &agent, &asked, &after, &domain, rule_id) {
                continue;
            }
            let other = InteractionId(other.to_string());
            match PgJobQueue::answer_in(tx, &other, answer_of(), ending, Vec::new(), Vec::new())
                .await?
            {
                Answered::Accepted(_) => ended.push(other),
                Answered::Refused(_) => {}
            }
        }
        Ok(AnswerOutcome::Accepted(RuleAnswered {
            rule_id,
            rule,
            ended,
        }))
    }

    /// Revokes rule `rule` for `revoker`, once, at the locked clock: it answers nothing more and
    /// is left out of the next assignment. Returns whether it revoked.
    pub async fn revoke(&self, rule: &Uuid, revoker: &Answerer) -> Result<bool, ItemRulesError> {
        let (_, login, _) = revoker.clone().into_parts();
        let tx = self.queue.begin_locked().await?;
        let result = async {
            let rows = query(tx.client(), sql::REVOKE_RULE, &[rule, &login]).await?;
            Ok::<_, ItemRulesError>(!rows.is_empty())
        }
        .await;
        tx.finish(result).await
    }

    /// Ends every rule of `item`, for an item that closes; returns how many there were.
    pub async fn end_item(&self, item: &WorkItemId) -> Result<u64, ItemRulesError> {
        let key = item_key(item)?;
        let tx = self.queue.begin_locked().await?;
        let result = async {
            let statement = tx
                .client()
                .prepare_cached(sql::END_ITEM)
                .await
                .map_err(tx_error)?;
            let ended = tx
                .client()
                .execute(&statement, &[&key])
                .await
                .map_err(tx_error)?;
            Ok::<_, ItemRulesError>(ended)
        }
        .await;
        tx.finish(result).await
    }
}

/// Whether the rule `rule_id` settles `asked` of `agent`: the decision over `domain`, the
/// unrevoked rules in the order of `stored`, is an item rule's, and its settling row is that
/// rule's.
pub(crate) fn settles(
    policy: &Policy,
    agent: &str,
    asked: &AskedCommand,
    stored: &[StoredRule],
    domain: &[ItemRule],
    rule_id: Uuid,
) -> bool {
    let decision = policy.decide_shell(agent, &asked.shell_use(), domain);
    item_trace(&decision)
        .and_then(|rule| settling_row(stored, rule))
        .is_some_and(|row| row.id == rule_id)
}

/// The open permission interaction that job `job` asked under `request_id`, if there is one.
pub(crate) async fn open_of_request_in(
    client: &LimitedClient,
    job: i64,
    request_id: Uuid,
) -> Result<Option<InteractionId>, ItemRulesError> {
    let rows = query(client, sql::OPEN_OF_REQUEST, &[&job, &request_id]).await?;
    rows.first()
        .map(|row| column::<Uuid>(row, 0).map(|id| InteractionId(id.to_string())))
        .transpose()
}

/// The kind of work item `key`, by its stored name.
pub(crate) async fn item_kind_in(
    client: &LimitedClient,
    key: i64,
) -> Result<WorkItemKind, ItemRulesError> {
    let rows = query(client, sql::ITEM_KIND, &[&key]).await?;
    let row = rows
        .first()
        .ok_or_else(|| ItemRulesError::OutOfRange(format!("work item {key} is gone")))?;
    let name: String = column(row, 0)?;
    WorkItemKind::from_str_name(&name)
        .ok_or_else(|| ItemRulesError::OutOfRange(format!("work item kind {name:?}")))
}
