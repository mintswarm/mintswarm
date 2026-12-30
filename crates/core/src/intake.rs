//! The Control API's `IntakeService` (design #578, §6): a client drafts a ticket over several
//! calls and checks it before it is filed in the project's tracker repository, and searches the
//! project's tickets for one that already exists.
//!
//! [`IntakeService`] holds a [`PgJobQueue`], whose locked transaction, snapshot and action
//! records it uses, the projects' loaded [`ProjectAdmission`] settings, the [`GitHost`] its
//! URLs name, the [`TicketFilers`] a submit files through ([`KeeperFilers`] in `serve`) and the
//! pause between a submit's listing reads. The caller's identity is `session:<uuid>`, and its
//! client the `x-mintswarm-client` metadata, NULL when absent.
//!
//! - `DraftTicket` first checks the request itself: exactly one of `parent` and `name` is set and
//!   well formed, `session` and `request_id` are UUIDs, an update has an `etag`, no text holds a
//!   NUL character, no issue number is above a `bigint`, the kind, components, labels and
//!   blockers are within the plane's caps of [`ENTRIES_MAX`] entries and [`NAME_MAX_CHARS`] code
//!   points a name, and the title and body are within the tracker's limits. Then, in one locked
//!   transaction, it looks up a replay, checks that the project exists (a create) or that the
//!   draft exists, is still a draft and has the request's etag (an update), writes the draft and
//!   records the action. The action's target is the project for a create and the draft for an
//!   update. A refusal and a replay roll back.
//! - `ValidateTicket` reads the draft and the issue numbers it names that the work-item DAG holds
//!   in one snapshot, then the project's settings, and answers the draft with its findings,
//!   judged against the project's kinds, component names and trusted labels. An unknown draft is
//!   refused before the settings are looked up, since a project the plane does not know has none
//!   loaded either.
//! - `SearchTickets` reads, in one snapshot, the project's tracker repository and a page of its
//!   full rows there, never a stub, whose title or short title holds the query, case folded in
//!   the database under ICU, in the order and with the page tokens of `ObserveService`'s
//!   `ListItems`. The kind, state, open and components filters combine with AND, and the values
//!   of one with OR. The request is checked first: `parent`, the page size, the kinds and a NUL
//!   character in the query, states or components, then the page token. A components filter is
//!   resolved from the project's loaded settings before the read, but an unknown project is
//!   `PROJECT_NOT_FOUND` before settings that have not loaded are
//!   `PROJECT_SETTINGS_UNAVAILABLE`, since a project the plane does not know has none loaded.
//! - `SubmitTicket` files a valid draft as an issue in the project's tracker repository, as the
//!   keeper, and answers the submitted draft with its number. It claims the draft, looks a
//!   resumed or taken-over claim's issue up by its attribution line, creates the issue with no
//!   parent when none is found, links it, closes the issues of taken-over claimers as
//!   duplicates and commits under fences, each draft change in its own locked transaction and
//!   no tracker call while one is held; a create the tracker refuses outright releases the
//!   draft. Its flow is `intake/submit.rs`.
//!
//! The rules a ticket is judged by are pure functions in `intake/ticket.rs`, with the
//! [`attribution_line`] a submit ends the filed body with and the findings [`budgeted`] into a
//! `TICKET_INVALID` detail. The drafts' store is `intake/drafts.rs`, the search's reads
//! `intake/search.rs`, the filers `intake/filer.rs`, and the SQL texts `intake/sql.rs`. The replay, the identity and client
//! fields and the store errors follow the rules every Control API write shares, in
//! `api_write.rs`.

mod drafts;
mod filer;
mod search;
mod sql;
mod submit;
mod ticket;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{ConsoleSessionId, ProjectId};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::queue::Holder;
use prost::Message;
use tonic::{Code, Request, Response, Status};
use uuid::Uuid;

use crate::api_write::{End, client_of, decode, invalid_request, locked, uuid_field};
use crate::observe::page_token::{self, After, Rpc};
use crate::observe::{
    after, error, invalid_filter, invalid_token, item_kind, item_state, jobs_error, node_kind,
    page_size, project_not_found, timestamp,
};
use crate::queue::{ActionKey, PgJobQueue, PgJobQueueError};
use crate::watch::{AdmissionLookup, AdmissionSettings, ProjectAdmission, untrusted};
use drafts::DraftKey;
use search::{Components, TicketRow};
use submit::Pause;

pub(crate) use search::TicketFilter;

pub use filer::{KeeperFilers, TicketFiler, TicketFilers};

pub use ticket::{
    BODY_MAX_CHARS, BODY_RESERVE_CHARS, DETAIL_MAX_BYTES, ENTRIES_MAX, NAME_MAX_CHARS,
    TITLE_MAX_CHARS, TicketContent, attribution_line, budgeted, findings, over_cap, over_limit,
    render_body,
};

/// The full method name of `DraftTicket`, as an action record's `rpc`.
pub const DRAFT_TICKET_RPC: &str = "/mintswarm.control.v1.IntakeService/DraftTicket";

/// The full method name of `SubmitTicket`, as an action record's `rpc`.
pub const SUBMIT_TICKET_RPC: &str = "/mintswarm.control.v1.IntakeService/SubmitTicket";

/// The Control API's ticket drafts, ticket search and ticket submits over the Postgres job
/// queue's database, filing through the filers `F`.
pub struct IntakeService<F = KeeperFilers> {
    queue: PgJobQueue,
    admission: ProjectAdmission,
    git: GitHost,
    filers: Arc<F>,
    /// The pause between a submit's listing reads.
    pause: Pause,
}

impl<F> Clone for IntakeService<F> {
    fn clone(&self) -> Self {
        Self {
            queue: self.queue.clone(),
            admission: self.admission.clone(),
            git: self.git.clone(),
            filers: Arc::clone(&self.filers),
            pause: Arc::clone(&self.pause),
        }
    }
}

impl<F> fmt::Debug for IntakeService<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntakeService")
            .field("queue", &self.queue)
            .field("admission", &self.admission)
            .field("git", &self.git)
            .finish_non_exhaustive()
    }
}

/// What a `DraftTicket` writes: a new draft of a project, or the draft of a key, whose etag the
/// request gave.
enum Target {
    Create(ProjectId),
    Update(DraftKey, String),
}

impl Target {
    /// The resource name the action record is kept under.
    fn name(&self) -> String {
        match self {
            Self::Create(project) => format!("projects/{}", project.0),
            Self::Update(key, _) => key.name(),
        }
    }
}

/// Whether `segment` can be a project's id: not empty and without a NUL character, which the
/// database cannot store.
fn is_project(segment: &str) -> bool {
    !segment.is_empty() && !segment.contains('\0')
}

/// The project `parent` names, `projects/{project}`; any other text is `REQUEST_INVALID` naming
/// `parent`.
fn project_field(parent: &str) -> Result<ProjectId, Status> {
    match parent.split('/').collect::<Vec<_>>()[..] {
        ["projects", project] if is_project(project) => Ok(ProjectId(project.to_owned())),
        _ => Err(invalid_request("parent")),
    }
}

/// The draft `name` names, `projects/{project}/ticketDrafts/{draft}` with a UUID as its last
/// part; any other text is `REQUEST_INVALID` naming `name`.
fn draft_field(name: &str) -> Result<DraftKey, Status> {
    if let ["projects", project, "ticketDrafts", draft] = name.split('/').collect::<Vec<_>>()[..]
        && is_project(project)
        && let Ok(id) = Uuid::parse_str(draft)
    {
        return Ok(DraftKey {
            project: project.to_owned(),
            id,
        });
    }
    Err(invalid_request("name"))
}

/// The content of `request`, which the store can hold and the tracker accepts: a NUL character,
/// a number above a `bigint` or a list or a name over the plane's caps is `REQUEST_INVALID`
/// naming its field, and text over the tracker's limits `REQUEST_INVALID` naming `title` or
/// `body`.
fn content_of(request: pb::DraftTicketRequest) -> Result<TicketContent, Status> {
    let one = std::slice::from_ref;
    for (field, texts) in [
        ("kind", one(&request.kind)),
        ("title", one(&request.title)),
        ("problem", one(&request.problem)),
        ("suggested_approach", one(&request.suggested_approach)),
        ("non_goals", one(&request.non_goals)),
        ("acceptance_criteria", &request.acceptance_criteria[..]),
        ("components", &request.components[..]),
        ("labels", &request.labels[..]),
    ] {
        if texts.iter().any(|text| text.contains('\0')) {
            return Err(invalid_request(field));
        }
    }
    for (field, numbers) in [
        ("parent_issue", request.parent_issue.as_slice()),
        ("blocked_by", request.blocked_by.as_slice()),
    ] {
        if numbers.iter().any(|number| i64::try_from(*number).is_err()) {
            return Err(invalid_request(field));
        }
    }
    let content = TicketContent {
        kind: request.kind,
        title: request.title,
        problem: request.problem,
        suggested_approach: request.suggested_approach,
        non_goals: request.non_goals,
        acceptance_criteria: request.acceptance_criteria,
        components: request.components,
        parent: request.parent_issue,
        blocked_by: request.blocked_by,
        labels: request.labels,
        mintswarm_label: request.mintswarm_label,
    };
    match over_cap(&content).or_else(|| over_limit(&content)) {
        Some(field) => Err(invalid_request(field)),
        None => Ok(content),
    }
}

/// `NOT_FOUND` with `DRAFT_NOT_FOUND`.
fn draft_not_found(key: &DraftKey) -> Status {
    error(
        Code::NotFound,
        "DRAFT_NOT_FOUND",
        "no such ticket draft",
        &[("name", key.name())],
    )
}

/// `ABORTED` with `ETAG_STALE`: the request's etag is not draft `key`'s current one.
fn etag_stale(key: &DraftKey) -> Status {
    error(
        Code::Aborted,
        "ETAG_STALE",
        "the draft has changed since the etag was read",
        &[("name", key.name())],
    )
}

/// `UNAVAILABLE` with `PROJECT_SETTINGS_UNAVAILABLE`: `project`'s settings have not loaded.
fn settings_unavailable(project: ProjectId) -> Status {
    error(
        Code::Unavailable,
        "PROJECT_SETTINGS_UNAVAILABLE",
        "the project's settings have not loaded yet",
        &[("project", project.0)],
    )
}

/// The search's filters of `request`, after its page size: an unset or unknown kind is
/// `FILTER_INVALID` naming `kinds`, and a NUL character, which no stored text holds,
/// `FILTER_INVALID` naming its field.
fn ticket_filter(request: pb::SearchTicketsRequest) -> Result<TicketFilter, Status> {
    let kinds = request
        .kinds
        .iter()
        .map(|kind| node_kind(*kind).ok_or_else(|| invalid_filter("kinds")))
        .collect::<Result<Vec<_>, _>>()?;
    for (field, texts) in [
        ("query", std::slice::from_ref(&request.query)),
        ("states", &request.states[..]),
        ("components", &request.components[..]),
    ] {
        if texts.iter().any(|text| text.contains('\0')) {
            return Err(invalid_filter(field));
        }
    }
    Ok(TicketFilter {
        query: request.query,
        kinds,
        states: request.states,
        open: request.open,
        components: request.components,
    })
}

/// The refusal of an update of the draft `key` in `state`; `None` while it is still a draft.
fn unchangeable(state: pb::TicketDraftState, key: &DraftKey) -> Option<Status> {
    let (reason, message) = match state {
        pb::TicketDraftState::Draft => return None,
        pb::TicketDraftState::Submitted => ("DRAFT_SUBMITTED", "the draft has been filed"),
        pb::TicketDraftState::Submitting | pb::TicketDraftState::Unspecified => {
            ("DRAFT_SUBMITTING", "a submit holds the draft")
        }
    };
    Some(error(
        Code::FailedPrecondition,
        reason,
        message,
        &[("name", key.name())],
    ))
}

impl<F: TicketFilers> IntakeService<F> {
    /// The service over `queue`'s database, checking drafts against the settings of
    /// `admission`, naming tickets' components under them, naming tickets' URLs on `git`, and
    /// filing submitted tickets through `filers`. A submit's listing reads pause with
    /// `tokio::time::sleep` until [`with_pause`](Self::with_pause) gives another pause.
    pub fn new(queue: PgJobQueue, admission: ProjectAdmission, git: GitHost, filers: F) -> Self {
        Self {
            queue,
            admission,
            git,
            filers: Arc::new(filers),
            pause: Arc::new(|wait| Box::pin(tokio::time::sleep(wait))),
        }
    }

    /// The service pausing between a submit's listing reads with `pause`.
    #[must_use]
    pub fn with_pause(
        mut self,
        pause: impl Fn(Duration) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.pause = Arc::new(pause);
        self
    }

    /// `DraftTicket`: stores a new draft, or replaces a draft's whole content, and answers it, or
    /// replays a stored answer.
    pub async fn draft_ticket(
        &self,
        request: Request<pb::DraftTicketRequest>,
    ) -> Result<Response<pb::TicketDraft>, Status> {
        let client = client_of(request.metadata());
        let request = request.into_inner();
        let target = match (request.parent.is_empty(), request.name.is_empty()) {
            (true, true) => return Err(invalid_request("parent")),
            (false, false) => return Err(invalid_request("name")),
            (false, true) => Target::Create(project_field(&request.parent)?),
            (true, false) => Target::Update(draft_field(&request.name)?, request.etag.clone()),
        };
        let session = uuid_field(&request.session, "session")?;
        let request_id = uuid_field(&request.request_id, "request_id")?;
        if matches!(&target, Target::Update(_, etag) if etag.is_empty()) {
            return Err(invalid_request("etag"));
        }
        let content = content_of(request)?;
        let identity = Holder::Session(ConsoleSessionId(session)).to_string();
        let target_name = target.name();
        let key = ActionKey {
            identity: &identity,
            rpc: DRAFT_TICKET_RPC,
            target: &target_name,
            request_id: &request_id,
        };
        let draft = locked(&self.queue, async |tx| {
            if let Some(stored) = PgJobQueue::replay_in(tx, &key).await? {
                return Ok(End::Rollback(decode::<pb::TicketDraft>(&stored)));
            }
            let written = match &target {
                Target::Create(project) => {
                    if !drafts::project_exists(tx, &project.0).await? {
                        return Ok(End::Rollback(Err(project_not_found(project))));
                    }
                    let new = DraftKey {
                        project: project.0.clone(),
                        id: Uuid::now_v7(),
                    };
                    drafts::insert(tx, &new, &content, &identity).await?
                }
                Target::Update(draft, etag) => {
                    let Some(stored) = drafts::draft(tx.client(), draft).await? else {
                        return Ok(End::Rollback(Err(draft_not_found(draft))));
                    };
                    if let Some(refusal) = unchangeable(stored.state, draft) {
                        return Ok(End::Rollback(Err(refusal)));
                    }
                    if stored.etag() != *etag {
                        return Ok(End::Rollback(Err(etag_stale(draft))));
                    }
                    drafts::update(tx, draft, &content).await?
                }
            };
            let answer = written.resource();
            PgJobQueue::record_action_in(tx, &key, client.as_deref(), &answer.encode_to_vec())
                .await?;
            Ok(End::Commit(Ok(answer)))
        })
        .await?;
        Ok(Response::new(draft))
    }

    /// `ValidateTicket`: answers a draft, in any state, with what keeps it from being filed.
    pub async fn validate_ticket(
        &self,
        request: Request<pb::ValidateTicketRequest>,
    ) -> Result<Response<pb::ValidateTicketResponse>, Status> {
        let key = draft_field(&request.into_inner().name)?;
        let snapshot = self
            .queue
            .begin_snapshot()
            .await
            .map_err(|failure| jobs_error(failure.into()))?;
        let read = async {
            let Some(draft) = drafts::draft(snapshot.client(), &key).await? else {
                return Ok(None);
            };
            let known =
                drafts::known_issues(snapshot.client(), &key.project, &draft.content).await?;
            Ok::<_, PgJobQueueError>(Some((draft, known)))
        }
        .await;
        let (draft, known) = snapshot
            .end(read)
            .await
            .map_err(jobs_error)?
            .ok_or_else(|| draft_not_found(&key))?;
        let project = ProjectId(key.project);
        let AdmissionLookup::Loaded(settings) = self.admission.get(&project) else {
            return Err(settings_unavailable(project));
        };
        Ok(Response::new(pb::ValidateTicketResponse {
            findings: findings(
                &draft.content,
                &settings.kinds,
                &settings.component_names,
                &known,
                &settings.trust.labels,
            ),
            draft: Some(draft.resource()),
        }))
    }

    /// `SearchTickets`: a page of the project's tickets whose title or short title holds the
    /// query, newest `tracker_updated_at` first.
    pub async fn search_tickets(
        &self,
        request: Request<pb::SearchTicketsRequest>,
    ) -> Result<Response<pb::SearchTicketsResponse>, Status> {
        let mut request = request.into_inner();
        let project = project_field(&request.parent)?;
        let limit = page_size(request.page_size)?;
        let token = std::mem::take(&mut request.page_token);
        let filter = ticket_filter(request)?;
        let form = page_token::ticket_filter_form(&filter);
        let after = match after(&token, Rpc::Tickets, &project.0, &form)? {
            Some(After::Item(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let lookup = self.admission.get(&project);
        let components = Components::resolve(&filter.components, &lookup);
        let snapshot = self
            .queue
            .begin_snapshot()
            .await
            .map_err(|failure| jobs_error(failure.into()))?;
        let read = async {
            let Some(repository) = search::project(snapshot.client(), &project.0).await? else {
                return Ok(Err(project_not_found(&project)));
            };
            if components == Components::Unavailable {
                return Ok(Err(settings_unavailable(project.clone())));
            }
            let page = search::page(
                snapshot.client(),
                &project.0,
                &repository,
                &filter,
                &components,
                after.as_ref(),
                limit,
            )
            .await?;
            Ok::<_, PgJobQueueError>(Ok((repository, page)))
        }
        .await;
        let (repository, page) = snapshot.end(read).await.map_err(jobs_error)??;
        let settings = match &lookup {
            AdmissionLookup::Loaded(settings) => Some(settings.as_ref()),
            AdmissionLookup::NotLoaded => None,
        };
        let next_page_token = match page.rows.last() {
            Some(last) if page.more => page_token::encode(
                Rpc::Tickets,
                &project.0,
                &form,
                &After::Item(last.cursor.clone()),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::SearchTicketsResponse {
            tickets: page
                .rows
                .into_iter()
                .map(|row| self.ticket(row, &repository, settings))
                .collect(),
            next_page_token,
        }))
    }

    /// The ticket of `row`, an issue of `repository`, its components the declared ones its
    /// labels name under `settings`, none when they have not loaded.
    fn ticket(
        &self,
        row: TicketRow,
        repository: &str,
        settings: Option<&AdmissionSettings>,
    ) -> pb::Ticket {
        let number = row.issue.0;
        pb::Ticket {
            number,
            kind: row.kind.map_or(pb::ItemKind::Unspecified, item_kind) as i32,
            open_state: item_state(row.state) as i32,
            state: Some(pb::LifecycleState {
                value: row.msw_state.unwrap_or_default(),
                source: pb::StateSource::Tracker as i32,
                since: row.msw_state_since.map(timestamp),
            }),
            title: row.title.as_deref().map(untrusted),
            short_title: row.short_title.unwrap_or_default(),
            components: settings
                .map(|settings| settings.components_of(&row.labels))
                .unwrap_or_default(),
            url: format!("https://{}/{repository}/issues/{number}", self.git),
        }
    }

    /// `SubmitTicket`: files the draft as an issue in the project's tracker repository and
    /// answers the submitted draft, or replays a stored answer.
    pub async fn submit_ticket(
        &self,
        request: Request<pb::SubmitTicketRequest>,
    ) -> Result<Response<pb::TicketDraft>, Status> {
        submit::submit_ticket(self, request)
            .await
            .map(Response::new)
    }
}

#[tonic::async_trait]
impl<F: TicketFilers + 'static> pb::intake_service_server::IntakeService for IntakeService<F> {
    async fn draft_ticket(
        &self,
        request: Request<pb::DraftTicketRequest>,
    ) -> Result<Response<pb::TicketDraft>, Status> {
        Self::draft_ticket(self, request).await
    }

    async fn validate_ticket(
        &self,
        request: Request<pb::ValidateTicketRequest>,
    ) -> Result<Response<pb::ValidateTicketResponse>, Status> {
        Self::validate_ticket(self, request).await
    }

    async fn search_tickets(
        &self,
        request: Request<pb::SearchTicketsRequest>,
    ) -> Result<Response<pb::SearchTicketsResponse>, Status> {
        Self::search_tickets(self, request).await
    }

    async fn submit_ticket(
        &self,
        request: Request<pb::SubmitTicketRequest>,
    ) -> Result<Response<pb::TicketDraft>, Status> {
        Self::submit_ticket(self, request).await
    }
}
