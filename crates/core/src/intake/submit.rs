//! `SubmitTicket`'s flow: a valid draft is claimed and filed as an issue in the project's
//! tracker repository through the project's [`TicketFiler`], with the body ending in the steer
//! marker and the draft's [`attribution_line`], and the draft answers the issue's number.
//!
//! Every change to the draft is one short fenced statement in its own [`LockedTx`], and every
//! tracker call is made between them, never while the job queue's lock is held:
//!
//! 1. The request is checked: the draft's name, `session` and `request_id` as UUIDs, and an
//!    `etag`.
//! 2. The look, in a locked transaction that rolls back: a replay answers the stored draft;
//!    then an unknown draft, settings not loaded, a submitted draft, and a `submitting` draft
//!    whose claim is neither this caller's (a resume) nor stale (a takeover) are refused; then
//!    the etag; then a draft still a `draft` is judged and refused with its findings.
//! 3. The project's filer; none, with no keeper or no tracked repository, is `TRACKER_FAILED`.
//! 4. The body, refused by the marker guard as `TRACKER_FAILED` before anything is claimed.
//! 5. The claim: a fresh claim keeps the tracker's clock from one listing as `since`, a
//!    takeover keeps the held claim's. A fence that misses answers what a new look answers.
//! 6. On a resume or a takeover, the lookup: the filer's own issues updated since `since`, up to
//!    three reads [`LISTING_WAITS`] apart, matched by their last two lines, the steer marker and
//!    the attribution line's stable prefix. The lowest match that is neither an orphan nor closed
//!    as a duplicate is adopted, and the other matches become orphans.
//! 7. The fence before the create: a claim no longer this caller's files nothing.
//! 8. The create, parentless; one the tracker refuses outright releases the draft back to a
//!    `draft` when the claim has no orphans.
//! 9. The links and repair: a found issue gets its missing type and labels, a draft with a
//!    parent the sub-issue link, and every issue its missing blocked-by links.
//! 10. The fenced commit: the orphans other than the issue are closed as duplicates, and the
//!     commit applies only while the claim is this caller's with the orphans it read, in at most
//!     [`COMMIT_ROUNDS`] rounds.
//! 11. A refused commit closes the caller's own issue as a duplicate when the draft is filed as
//!     another or released, leaves it when the draft names it, and makes it an orphan of the
//!     claim that holds the draft; each is `DRAFT_SUBMITTING`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{ConsoleSessionId, IssueNumber, ProjectId};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::tracker::{
    CloseReason, DUPLICATE, Direction, Issue, IssueState as Close, IssueType, Issues, Links,
    SubItem, TrackerBase,
};
use mintswarm_github::{IssueQuery, IssueState, LISTING_WAITS};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::queue::Holder;
use prost::Message;
use tonic::{Code, Request, Status};

use super::drafts::{self, Claim, DraftKey, StoredDraft};
use super::filer::{TicketFiler, TicketFilers};
use super::ticket::{attribution_line, budgeted, findings, render_body, work_kind};
use super::{
    IntakeService, SUBMIT_TICKET_RPC, draft_field, draft_not_found, etag_stale,
    settings_unavailable, unchangeable,
};
use crate::api_write::{
    End, client_of, decode, error_with_detail, invalid_request, locked, uuid_field,
};
use crate::keeper::pr::{key_marker, marker_guard};
use crate::observe::error;
use crate::queue::{ActionKey, LockedTx, PgJobQueue, PgJobQueueError};
use crate::tracker::Listing;
use crate::watch::{AdmissionLookup, AdmissionSettings, ComponentLabels};

/// The pause between the lookup's listing reads, injected so tests do not sleep.
pub(super) type Pause =
    Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// The most rounds the fenced commit closes the orphans and tries again, while other claimers
/// keep adding orphans; then the submit is `TRACKER_UNAVAILABLE` and left to a resume.
const COMMIT_ROUNDS: usize = 8;

/// How far back the fresh claim's listing reads on the plane's clock: it reads only the
/// tracker's clock, so a short window keeps its page small.
const CLAIM_LISTING_WINDOW: Duration = Duration::from_secs(15 * 60);

/// One submit's request, checked.
struct Submit {
    key: DraftKey,
    name: String,
    identity: String,
    request_id: String,
    etag: String,
    client: Option<String>,
}

impl Submit {
    /// The request of `request`, checked as step 1 says.
    fn of(request: Request<pb::SubmitTicketRequest>) -> Result<Self, Status> {
        let client = client_of(request.metadata());
        let request = request.into_inner();
        let key = draft_field(&request.name)?;
        let session = uuid_field(&request.session, "session")?;
        let request_id = uuid_field(&request.request_id, "request_id")?;
        if request.etag.is_empty() {
            return Err(invalid_request("etag"));
        }
        Ok(Self {
            name: key.name(),
            key,
            identity: Holder::Session(ConsoleSessionId(session)).to_string(),
            request_id,
            etag: request.etag,
            client,
        })
    }

    /// The action record's key of the submit.
    fn action(&self) -> ActionKey<'_> {
        ActionKey {
            identity: &self.identity,
            rpc: SUBMIT_TICKET_RPC,
            target: &self.name,
            request_id: &self.request_id,
        }
    }

    /// Whether `draft` is `submitting` under this submit's claim; its claim when it is.
    fn holds<'a>(&self, draft: &'a StoredDraft) -> Option<&'a Claim> {
        draft.claim.as_ref().filter(|claim| {
            draft.state == pb::TicketDraftState::Submitting
                && claim.identity == self.identity
                && claim.request_id == self.request_id
        })
    }
}

/// How a submit goes on from the look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// The draft is a `draft`, to be claimed.
    Fresh,
    /// The draft is under this submit's own claim.
    Resume,
    /// The draft is under a stale claim, to be taken over.
    Takeover,
}

/// What the look answers.
enum Look {
    /// A replayed request's stored answer.
    Replay(Box<pb::TicketDraft>),
    /// The draft to go on with, as `Hold` says, under the project's settings.
    Go(Hold, Box<StoredDraft>, Arc<AdmissionSettings>),
}

/// What a refused commit found the draft to be.
enum Refused {
    /// Filed as the caller's own issue, or gone: nothing to do.
    Kept,
    /// Under another claim, which now holds the caller's issue as an orphan.
    Orphaned,
    /// Filed as another issue, or released: the caller's issue is closed as a duplicate.
    Close,
}

/// `FAILED_PRECONDITION` with `DRAFT_SUBMITTING`: another submit holds the draft `name`.
fn submitting(name: &str) -> Status {
    error(
        Code::FailedPrecondition,
        "DRAFT_SUBMITTING",
        "a submit holds the draft",
        &[("name", name.to_owned())],
    )
}

/// `INTERNAL` with `TRACKER_FAILED`: sending the submit of `name` again does not help until the
/// cause is fixed.
fn tracker_failed(name: &str) -> Status {
    error(
        Code::Internal,
        "TRACKER_FAILED",
        "the tracker refused the submit",
        &[("name", name.to_owned())],
    )
}

/// `UNAVAILABLE` with `TRACKER_UNAVAILABLE`: the submit of `name` may be sent again.
fn tracker_unavailable(name: &str) -> Status {
    error(
        Code::Unavailable,
        "TRACKER_UNAVAILABLE",
        "the tracker could not be reached",
        &[("name", name.to_owned())],
    )
}

/// `time` as RFC 3339 in whole seconds.
fn rfc3339(time: SystemTime) -> String {
    format_utc_seconds(
        time.duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
    )
}

/// The look, step 2, in a locked transaction that rolls back.
async fn look<F>(service: &IntakeService<F>, submit: &Submit) -> Result<Look, Status> {
    let action = submit.action();
    let key = &submit.key;
    locked(&service.queue, async |tx| {
        let refuse = |status| Ok(End::Rollback(Err(status)));
        if let Some(stored) = PgJobQueue::replay_in(tx, &action).await? {
            return Ok(End::Rollback(
                decode(&stored).map(|answer| Look::Replay(Box::new(answer))),
            ));
        }
        let Some(draft) = drafts::draft(tx.client(), key).await? else {
            return refuse(draft_not_found(key));
        };
        let project = ProjectId(key.project.clone());
        let AdmissionLookup::Loaded(settings) = service.admission.get(&project) else {
            return refuse(settings_unavailable(project));
        };
        let submitting_now = draft.state == pb::TicketDraftState::Submitting;
        let hold = if draft.state == pb::TicketDraftState::Draft {
            Hold::Fresh
        } else if submit.holds(&draft).is_some() {
            Hold::Resume
        } else if submitting_now && drafts::stale_claim(tx, key).await? {
            Hold::Takeover
        } else {
            return refuse(
                unchangeable(draft.state, key).unwrap_or_else(|| submitting(&submit.name)),
            );
        };
        if draft.etag() != submit.etag {
            return refuse(etag_stale(key));
        }
        if hold == Hold::Fresh {
            let known = drafts::known_issues(tx.client(), &key.project, &draft.content).await?;
            let found = findings(
                &draft.content,
                &settings.kinds,
                &settings.component_names,
                &known,
                &settings.trust.labels,
            );
            if !found.is_empty() {
                return refuse(error_with_detail(
                    Code::FailedPrecondition,
                    "TICKET_INVALID",
                    "the draft has findings",
                    &[("name", submit.name.clone())],
                    &pb::ValidateTicketResponse {
                        findings: budgeted(found),
                        draft: None,
                    },
                ));
            }
        }
        Ok(End::Rollback(Ok(Look::Go(hold, Box::new(draft), settings))))
    })
    .await
}

/// `SubmitTicket`'s flow for `request` on `service`, as the module doc says.
pub(super) async fn submit_ticket<F: TicketFilers>(
    service: &IntakeService<F>,
    request: Request<pb::SubmitTicketRequest>,
) -> Result<pb::TicketDraft, Status> {
    let submit = Submit::of(request)?;
    let (hold, draft, settings) = match look(service, &submit).await? {
        Look::Replay(answer) => return Ok(*answer),
        Look::Go(hold, draft, settings) => (hold, draft, settings),
    };
    let project = ProjectId(submit.key.project.clone());
    let filer = match service.filers.filer(&project, settings.kinds.clone()) {
        Ok(Some(filer)) => filer,
        Ok(None) => return Err(tracker_failed(&submit.name)),
        Err(failure) => {
            tracing::warn!(error = %failure, "a submit's filer could not be built");
            return Err(tracker_failed(&submit.name));
        }
    };
    Flow {
        service,
        submit: &submit,
        filer: &*filer,
        draft: &draft,
        settings: &settings,
    }
    .run(hold)
    .await
}

/// A submit past its look, with the project's filer.
struct Flow<'a, F: TicketFilers> {
    service: &'a IntakeService<F>,
    submit: &'a Submit,
    filer: &'a F::Filer,
    draft: &'a StoredDraft,
    settings: &'a AdmissionSettings,
}

impl<F: TicketFilers> Flow<'_, F> {
    /// Steps 4 to 11.
    async fn run(&self, hold: Hold) -> Result<pb::TicketDraft, Status> {
        let steer = key_marker("steer");
        let body = format!(
            "{}\n{steer}\n{}\n",
            render_body(&self.draft.content),
            attribution_line(
                &self.draft.requester,
                &self.submit.name,
                self.submit.client.as_deref()
            )
        );
        if let Err(refusal) = marker_guard(&body, Some(&steer)) {
            tracing::warn!(error = %refusal, "a submit's body was refused");
            return Err(tracker_failed(&self.submit.name));
        }
        let claim = match (hold, &self.draft.claim) {
            (Hold::Fresh, _) => {
                let since = self.tracker_clock().await?;
                let (key, submit) = (&self.submit.key, self.submit);
                let version = self.draft.version;
                if !self
                    .fenced(async |tx| {
                        drafts::claim(
                            tx,
                            key,
                            version,
                            &submit.identity,
                            &submit.request_id,
                            &since,
                        )
                        .await
                    })
                    .await?
                {
                    return self.relook().await;
                }
                None
            }
            (Hold::Takeover, Some(held)) => {
                let (key, submit) = (&self.submit.key, self.submit);
                if !self
                    .fenced(async |tx| {
                        drafts::take_over(
                            tx,
                            key,
                            &held.identity,
                            &held.request_id,
                            &submit.identity,
                            &submit.request_id,
                        )
                        .await
                    })
                    .await?
                {
                    return self.relook().await;
                }
                Some(held)
            }
            (Hold::Resume, Some(held)) => Some(held),
            (_, None) => return Err(submitting(&self.submit.name)),
        };
        let found = match claim {
            Some(claim) => self.lookup(claim).await?,
            None => None,
        };
        let number = match found {
            Some(issue) => {
                self.repair(&issue).await?;
                issue.number
            }
            None => {
                self.fence().await?;
                self.create(body).await?
            }
        };
        self.link(&number).await?;
        self.commit(number.0).await
    }

    /// The tracker error `failure` as the submit's answer: `TRACKER_FAILED` when it failed for
    /// good, `TRACKER_UNAVAILABLE` otherwise.
    fn tracker_error(&self, failure: &<F::Filer as TrackerBase>::Error) -> Status {
        tracing::warn!(error = %failure, "a submit's tracker request failed");
        if <F::Filer as TicketFiler>::refused_outright(failure)
            || <F::Filer as TicketFiler>::fails_for_good(failure)
        {
            tracker_failed(&self.submit.name)
        } else {
            tracker_unavailable(&self.submit.name)
        }
    }

    /// Runs the fenced write `body` in one locked transaction, committed when it matched and
    /// rolled back when it did not; answers whether it matched.
    async fn fenced(
        &self,
        body: impl AsyncFnOnce(&LockedTx) -> Result<bool, PgJobQueueError>,
    ) -> Result<bool, Status> {
        locked(&self.service.queue, async |tx| {
            Ok(if body(tx).await? {
                End::Commit(Ok(true))
            } else {
                End::Rollback(Ok(false))
            })
        })
        .await
    }

    /// The draft as it is now, read in a locked transaction that rolls back.
    async fn held(&self) -> Result<Option<StoredDraft>, Status> {
        let key = &self.submit.key;
        locked(&self.service.queue, async |tx| {
            Ok(End::Rollback(Ok(drafts::draft(tx.client(), key).await?)))
        })
        .await
    }

    /// After a claim's fence missed: the answer a new look gives, a refusal or a replay, or
    /// `DRAFT_SUBMITTING`.
    async fn relook(&self) -> Result<pb::TicketDraft, Status> {
        match look(self.service, self.submit).await? {
            Look::Replay(answer) => Ok(*answer),
            Look::Go(..) => Err(submitting(&self.submit.name)),
        }
    }

    /// The tracker's clock, from one listing of the filer's recent open issues.
    async fn tracker_clock(&self) -> Result<String, Status> {
        let since = SystemTime::now()
            .checked_sub(CLAIM_LISTING_WINDOW)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let query = IssueQuery {
            state: IssueState::Open,
            since: Some(rfc3339(since)),
            labels: Vec::new(),
            creator: Some(self.filer.filer_login()),
        };
        let listed = self.filer.list_issues(&query).await;
        Ok(listed.map_err(|failure| self.tracker_error(&failure))?.date)
    }

    /// Whether `issue`'s last two lines that are not blank are the steer marker and a line
    /// opening with the draft's attribution line's stable prefix.
    fn attributed(&self, issue: &Issue) -> bool {
        let line = attribution_line(&self.draft.requester, &self.submit.name, None);
        let prefix = line.strip_suffix('.').unwrap_or(&line);
        let mut lines = issue
            .body
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .rev();
        match (lines.next(), lines.next()) {
            (Some(last), Some(marker)) => marker == key_marker("steer") && last.starts_with(prefix),
            _ => false,
        }
    }

    /// Step 6: the issue a claimer filed for the draft under `claim`, if the filer's listing
    /// shows one; every other match not yet an orphan becomes one.
    async fn lookup(&self, claim: &Claim) -> Result<Option<Issue>, Status> {
        let query = IssueQuery {
            state: IssueState::All,
            since: Some(claim.since.clone()),
            labels: Vec::new(),
            creator: Some(self.filer.filer_login()),
        };
        let adoptable = |issue: &Issue| {
            !claim.orphans.contains(&issue.number.0)
                && !(issue.state.eq_ignore_ascii_case("closed")
                    && issue
                        .state_reason
                        .as_deref()
                        .is_some_and(|reason| reason.eq_ignore_ascii_case(DUPLICATE)))
        };
        let mut waits = LISTING_WAITS.iter();
        let mut matches = loop {
            let listed = self.filer.list_issues(&query).await;
            let listed = listed.map_err(|failure| self.tracker_error(&failure))?;
            let matches: Vec<Issue> = listed
                .issues
                .into_iter()
                .filter(|issue| self.attributed(issue))
                .collect();
            if matches.iter().any(adoptable) {
                break matches;
            }
            let Some(wait) = waits.next() else {
                break matches;
            };
            (self.service.pause)(*wait).await;
        };
        matches.sort_by_key(|issue| issue.number.0);
        let adopted = matches
            .iter()
            .position(adoptable)
            .map(|at| matches.remove(at));
        let others: Vec<u64> = matches
            .iter()
            .map(|issue| issue.number.0)
            .filter(|number| !claim.orphans.contains(number))
            .collect();
        if !others.is_empty() {
            let key = &self.submit.key;
            locked(&self.service.queue, async |tx| {
                for number in &others {
                    drafts::append_orphan(tx, key, *number).await?;
                }
                Ok(End::Commit(Ok(())))
            })
            .await?;
        }
        Ok(adopted)
    }

    /// Step 7: refuses the create with `DRAFT_SUBMITTING` once the claim is no longer this
    /// submit's.
    async fn fence(&self) -> Result<(), Status> {
        match self.held().await? {
            Some(draft) if self.submit.holds(&draft).is_some() => Ok(()),
            _ => Err(submitting(&self.submit.name)),
        }
    }

    /// The work kind the draft is filed as; `None` when the settings no longer map it.
    fn kind(&self) -> Option<IssueType> {
        work_kind(&self.draft.content.kind)
    }

    /// The labels the issue is filed with: each component's label `tracker.components` builds,
    /// in either mode and the default's when the block does not resolve, the extra labels, and
    /// the trusted labels when the draft asks for the `mintswarm` label.
    fn labels(&self) -> Vec<String> {
        let content = &self.draft.content;
        let fallback = ComponentLabels::default();
        let resolver = self.settings.components.as_ref().unwrap_or(&fallback);
        let components = content.components.iter().map(|name| resolver.label(name));
        let trusted = content
            .mintswarm_label
            .then_some(&self.settings.trust.labels)
            .into_iter()
            .flatten()
            .cloned();
        components
            .chain(content.labels.iter().cloned())
            .chain(trusted)
            .collect()
    }

    /// Step 8: files the issue with `body` and no parent, and answers its number. A create
    /// refused outright releases the draft and is `TRACKER_FAILED`, or `DRAFT_SUBMITTING` once
    /// the claim is another's.
    async fn create(&self, body: String) -> Result<IssueNumber, Status> {
        let item = SubItem {
            title: self.draft.content.title.clone(),
            body,
            labels: self.labels(),
            issue_type: self.kind(),
        };
        match self.filer.create_item(item).await {
            Ok(issue) => Ok(issue.number),
            Err(failure) if <F::Filer as TicketFiler>::refused_outright(&failure) => {
                tracing::warn!(error = %failure, "a submit's create was refused");
                Err(self.release().await?)
            }
            Err(failure) => Err(self.tracker_error(&failure)),
        }
    }

    /// Releases the draft after a create refused outright, and answers the refusal: the
    /// release, or a claim still this submit's whose orphans grew, is `TRACKER_FAILED`, and a
    /// claim that is another's `DRAFT_SUBMITTING`.
    async fn release(&self) -> Result<Status, Status> {
        let (key, submit) = (&self.submit.key, self.submit);
        locked(&self.service.queue, async |tx| {
            if drafts::release(tx, key, &submit.identity, &submit.request_id).await? {
                return Ok(End::Commit(Ok(tracker_failed(&submit.name))));
            }
            let held = drafts::draft(tx.client(), key).await?;
            Ok(End::Rollback(Ok(
                if held
                    .as_ref()
                    .and_then(|draft| submit.holds(draft))
                    .is_some()
                {
                    tracker_failed(&submit.name)
                } else {
                    submitting(&submit.name)
                },
            )))
        })
        .await
    }

    /// Step 9 on a found `issue`: its missing type and its missing labels.
    async fn repair(&self, issue: &Issue) -> Result<(), Status> {
        let failed = |failure| self.tracker_error(&failure);
        if let Some(kind) = self.kind()
            && issue.issue_type != Some(kind)
        {
            let set = self.filer.set_issue_type(issue.number.clone(), kind).await;
            set.map_err(failed)?;
        }
        let missing: Vec<String> = self
            .labels()
            .into_iter()
            .filter(|label| !issue.labels.iter().any(|l| l.eq_ignore_ascii_case(label)))
            .collect();
        if !missing.is_empty() {
            let added = self.filer.add_labels(issue.number.clone(), &missing).await;
            added.map_err(failed)?;
        }
        Ok(())
    }

    /// Step 9 on the issue `number`: the sub-issue link under the draft's parent, and each
    /// blocked-by link the tracker does not list yet.
    async fn link(&self, number: &IssueNumber) -> Result<(), Status> {
        let failed = |failure| self.tracker_error(&failure);
        let content = &self.draft.content;
        if let Some(parent) = content.parent {
            let linked = self
                .filer
                .link_sub_item(IssueNumber(parent), number.clone())
                .await;
            linked.map_err(failed)?;
        }
        if content.blocked_by.is_empty() {
            return Ok(());
        }
        let listed = self
            .filer
            .read_dependencies(number.clone(), Direction::BlockedBy)
            .await
            .map_err(failed)?;
        for blocker in &content.blocked_by {
            if listed
                .iter()
                .any(|dependency| dependency.number.0 == *blocker)
            {
                continue;
            }
            let linked = self
                .filer
                .link_dependency(number.clone(), IssueNumber(*blocker))
                .await;
            linked.map_err(failed)?;
        }
        Ok(())
    }

    /// Step 10: closes the claim's orphans but `number` and commits the draft as `number`,
    /// recording the action, while the claim is this submit's with the orphans it read.
    async fn commit(&self, number: u64) -> Result<pb::TicketDraft, Status> {
        let (key, submit) = (&self.submit.key, self.submit);
        let action = submit.action();
        for _ in 0..COMMIT_ROUNDS {
            let held = self.held().await?;
            let Some(claim) = held.as_ref().and_then(|draft| submit.holds(draft)) else {
                return Err(self.refused(number).await?);
            };
            for orphan in claim.orphans.iter().filter(|orphan| **orphan != number) {
                self.close_duplicate(*orphan).await?;
            }
            let orphans = &claim.orphans;
            let committed = locked(&self.service.queue, async |tx| {
                if !drafts::commit(
                    tx,
                    key,
                    &submit.identity,
                    &submit.request_id,
                    orphans,
                    number,
                )
                .await?
                {
                    return Ok(End::Rollback(Ok(None)));
                }
                let Some(stored) = drafts::draft(tx.client(), key).await? else {
                    return Ok(End::Rollback(Err(draft_not_found(key))));
                };
                let answer = stored.resource();
                let encoded = answer.encode_to_vec();
                PgJobQueue::record_action_in(tx, &action, submit.client.as_deref(), &encoded)
                    .await?;
                Ok(End::Commit(Ok(Some(answer))))
            })
            .await?;
            if let Some(answer) = committed {
                return Ok(answer);
            }
        }
        Err(tracker_unavailable(&submit.name))
    }

    /// Step 11: a commit refused because the claim is another's handles the issue `number`
    /// this submit filed or found by the draft's state, and answers `DRAFT_SUBMITTING`.
    async fn refused(&self, number: u64) -> Result<Status, Status> {
        let key = &self.submit.key;
        let found = locked(&self.service.queue, async |tx| {
            let Some(draft) = drafts::draft(tx.client(), key).await? else {
                return Ok(End::Rollback(Ok(Refused::Kept)));
            };
            Ok(match draft.state {
                pb::TicketDraftState::Submitting => {
                    drafts::append_orphan(tx, key, number).await?;
                    End::Commit(Ok(Refused::Orphaned))
                }
                pb::TicketDraftState::Submitted if draft.issue == number => {
                    End::Rollback(Ok(Refused::Kept))
                }
                _ => End::Rollback(Ok(Refused::Close)),
            })
        })
        .await?;
        if matches!(found, Refused::Close) {
            self.close_duplicate(number).await?;
        }
        Ok(submitting(&self.submit.name))
    }

    /// Closes the issue `number` as a duplicate; an issue the tracker answers is gone, deleted
    /// or no longer in the repository, counts as closed, since nothing is left to close.
    async fn close_duplicate(&self, number: u64) -> Result<(), Status> {
        let closed = self
            .filer
            .set_issue_state(IssueNumber(number), Close::Closed(CloseReason::Duplicate))
            .await;
        match closed {
            Err(failure) if !F::Filer::gone(&failure) => Err(self.tracker_error(&failure)),
            _ => Ok(()),
        }
    }
}
