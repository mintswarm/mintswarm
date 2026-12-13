//! The project, item and pull reads of the Control API's `ObserveService` (design #578, §6 and
//! §11), served from the work-item DAG's lock-free reads.
//!
//! [`ObserveService`] holds a DAG store, the projects' loaded [`ProjectAdmission`] settings and
//! the [`GitHost`] its URLs name. Each handler is one store read, so each answer is one snapshot
//! of the DAG and its project tables:
//!
//! - `ListProjects` pages the projects by id;
//! - `ListItems` pages a project's full rows in its tracker repository, newest
//!   `tracker_updated_at` first, under the request's filters (AND across filters, OR within
//!   one), `BASIC` by default;
//! - `GetItem` reads one row, `FULL` by default, with its linked pulls;
//! - `ListPulls` and `GetPull` read the project's pull rows.
//!
//! Paging: `page_size` 0 reads as [`PAGE_SIZE_DEFAULT`], a larger size is capped at
//! [`PAGE_SIZE_MAX`], and a negative one is `INVALID_ARGUMENT`. `page_token` is the keyset
//! cursor `page_token.rs` encodes, bound to its read, project and filters, so a page never
//! repeats a row inserted while a client pages. A row updated meanwhile moves to the front of
//! the order and can be missed on that pass.
//!
//! Errors are `google.rpc.Status` with an `ErrorInfo` in [`ERROR_DOMAIN`]: `NOT_FOUND` with
//! `PROJECT_NOT_FOUND`, `ITEM_NOT_FOUND` (a stub too) or `PULL_NOT_FOUND`, `INVALID_ARGUMENT`
//! with `PAGE_TOKEN_INVALID`, `PAGE_SIZE_INVALID` or `FILTER_INVALID`, `UNAVAILABLE` with
//! `DATABASE_UNAVAILABLE` when no connection could be had or it closed, and `INTERNAL` with
//! `DATABASE_FAILED` for any other store error. Numbers and times are checked against what the
//! store holds (a `bigint`, a `timestamptz`) before it is read, so both stores answer alike: a
//! number above a `bigint` is no item or pull, and a filter or cursor beyond either is
//! invalid.
//!
//! An item's lifecycle state is its `msw-state` as read, source `TRACKER`, and its components
//! come from its labels under the project's `tracker.components` pattern, none while the
//! project's settings have not loaded. The handlers are inherent: the generated
//! `ObserveService` trait also needs the job reads, and `serve` hosts the service.

mod page_token;

pub use page_token::{TIMESTAMPTZ_MAX_MICROS, TIMESTAMPTZ_MIN_MICROS};

use std::collections::HashMap;
use std::time::SystemTime;

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{PullKey, PullPhase, PullState};
use mintswarm_domain::item_dag::{Depth, ItemState, NodeKind};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::prost_types::Timestamp;
use tonic::{Code, Request, Response, Status};
use tonic_types::{ErrorDetails, StatusExt};

use crate::item_dag::{
    ItemCursor, ItemDag, ItemFilter, ItemQuery, ItemSelect, ListedItem, ListedPull, NodeRef,
    ProjectQuery, ProjectView, PullCursor, PullFilter, PullQuery, TrackedItemsError, micros,
};
use crate::watch::{AdmissionLookup, ComponentLabels, ProjectAdmission, untrusted};
use page_token::{After, Rpc};

/// The page size of a request that gives none.
pub const PAGE_SIZE_DEFAULT: usize = 50;

/// The largest page size; a larger request is capped to it.
pub const PAGE_SIZE_MAX: usize = 200;

/// The `ErrorInfo` domain of every error the service gives.
pub const ERROR_DOMAIN: &str = "mintswarm.dev";

/// The Control API's project, item and pull reads over a DAG store `D`.
#[derive(Debug, Clone)]
pub struct ObserveService<D> {
    dag: D,
    admission: ProjectAdmission,
    git: GitHost,
}

/// A `google.rpc.Status` of `code` with an `ErrorInfo` of `reason` and `metadata`.
fn error(code: Code, reason: &str, message: &str, metadata: &[(&str, String)]) -> Status {
    let metadata: HashMap<String, String> = metadata
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    Status::with_error_details(
        code,
        message,
        ErrorDetails::with_error_info(reason, ERROR_DOMAIN, metadata),
    )
}

fn project_not_found(project: &ProjectId) -> Status {
    error(
        Code::NotFound,
        "PROJECT_NOT_FOUND",
        "no such project",
        &[("project", project.0.clone())],
    )
}

fn invalid_token() -> Status {
    error(
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
        "the page token is malformed or belongs to another read",
        &[],
    )
}

fn invalid_filter(field: &str) -> Status {
    error(
        Code::InvalidArgument,
        "FILTER_INVALID",
        "a filter value is not valid",
        &[("field", field.to_owned())],
    )
}

/// A store error: `UNAVAILABLE` when no connection could be had or the connection closed,
/// `INTERNAL` for any other, a refused statement or a column that does not convert included.
fn store_error(failure: TrackedItemsError) -> Status {
    let unreachable = match &failure {
        TrackedItemsError::Pool(_) => true,
        TrackedItemsError::Postgres(error) => error.is_closed(),
        _ => false,
    };
    tracing::warn!(error = %failure, "an observe read failed");
    if unreachable {
        error(
            Code::Unavailable,
            "DATABASE_UNAVAILABLE",
            "the database is unreachable",
            &[],
        )
    } else {
        error(Code::Internal, "DATABASE_FAILED", "the read failed", &[])
    }
}

/// The page size `size` asks for.
fn page_size(size: i32) -> Result<usize, Status> {
    match usize::try_from(size) {
        Ok(0) => Ok(PAGE_SIZE_DEFAULT),
        Ok(size) => Ok(size.min(PAGE_SIZE_MAX)),
        Err(_) => Err(error(
            Code::InvalidArgument,
            "PAGE_SIZE_INVALID",
            "the page size is negative",
            &[],
        )),
    }
}

/// The cursor `token` holds for `rpc` over `project` under `form`; `None` for an empty token.
fn after(
    token: &str,
    rpc: Rpc,
    project: &str,
    form: &serde_json::Value,
) -> Result<Option<After>, Status> {
    if token.is_empty() {
        return Ok(None);
    }
    page_token::decode(token, rpc, project, form)
        .map(Some)
        .map_err(|_| invalid_token())
}

fn timestamp(at: SystemTime) -> Timestamp {
    Timestamp::from(at)
}

/// The largest number the store holds: a `bigint`.
const NUMBER_MAX: u64 = i64::MAX as u64;

/// A request's time bound, `None` when unset; one a `timestamptz` cannot hold is
/// `FILTER_INVALID`.
fn time_bound(at: Option<&Timestamp>, field: &str) -> Result<Option<SystemTime>, Status> {
    at.map(|at| {
        SystemTime::try_from(*at)
            .ok()
            .filter(|at| page_token::timestamptz_holds(micros(*at)))
            .ok_or_else(|| invalid_filter(field))
    })
    .transpose()
}

/// A request's issue number filter, `None` when 0; one above a `bigint` is `FILTER_INVALID`.
fn number_filter(number: u64, field: &str) -> Result<Option<IssueNumber>, Status> {
    match number {
        0 => Ok(None),
        number if number > NUMBER_MAX => Err(invalid_filter(field)),
        number => Ok(Some(IssueNumber(number))),
    }
}

fn item_state(state: ItemState) -> pb::ItemState {
    match state {
        ItemState::Open => pb::ItemState::Open,
        ItemState::Closed => pb::ItemState::Closed,
        ItemState::Gone => pb::ItemState::Gone,
        ItemState::Unknown => pb::ItemState::Unknown,
    }
}

fn item_kind(kind: NodeKind) -> pb::ItemKind {
    match kind {
        NodeKind::Design => pb::ItemKind::Design,
        NodeKind::Plan => pb::ItemKind::Plan,
        NodeKind::Implementation => pb::ItemKind::Implementation,
        NodeKind::Goal => pb::ItemKind::Goal,
        NodeKind::Idea => pb::ItemKind::Idea,
    }
}

/// The node kind a request's kind value names; `None` for an unset or unknown value.
fn node_kind(value: i32) -> Option<NodeKind> {
    match pb::ItemKind::try_from(value).ok()? {
        pb::ItemKind::Unspecified => None,
        pb::ItemKind::Design => Some(NodeKind::Design),
        pb::ItemKind::Plan => Some(NodeKind::Plan),
        pb::ItemKind::Implementation => Some(NodeKind::Implementation),
        pb::ItemKind::Goal => Some(NodeKind::Goal),
        pb::ItemKind::Idea => Some(NodeKind::Idea),
    }
}

fn pull_phase(phase: PullPhase) -> pb::PullPhase {
    match phase {
        PullPhase::Merged => pb::PullPhase::Merged,
        PullPhase::Closed => pb::PullPhase::Closed,
        PullPhase::Draft => pb::PullPhase::Draft,
        PullPhase::AwaitingApproval => pb::PullPhase::AwaitingApproval,
        PullPhase::ChangesRequested => pb::PullPhase::ChangesRequested,
        PullPhase::Approved => pb::PullPhase::Approved,
        PullPhase::Ready => pb::PullPhase::Ready,
    }
}

/// The phase a request's phase value names; `None` for an unset or unknown value.
fn phase_of(value: i32) -> Option<PullPhase> {
    match pb::PullPhase::try_from(value).ok()? {
        pb::PullPhase::Unspecified => None,
        pb::PullPhase::Draft => Some(PullPhase::Draft),
        pb::PullPhase::Ready => Some(PullPhase::Ready),
        pb::PullPhase::AwaitingApproval => Some(PullPhase::AwaitingApproval),
        pb::PullPhase::ChangesRequested => Some(PullPhase::ChangesRequested),
        pb::PullPhase::Approved => Some(PullPhase::Approved),
        pb::PullPhase::Merged => Some(PullPhase::Merged),
        pb::PullPhase::Closed => Some(PullPhase::Closed),
    }
}

fn pull_state(state: PullState) -> pb::PullState {
    match state {
        PullState::Open => pb::PullState::Open,
        PullState::Closed => pb::PullState::Closed,
        PullState::Merged => pb::PullState::Merged,
    }
}

fn item_ref(node: &NodeRef) -> pb::ItemRef {
    pb::ItemRef {
        repository: node.key.repository().to_owned(),
        number: node.key.issue().0,
        open_state: item_state(node.state) as i32,
        stub: node.depth == Depth::Stub,
    }
}

fn project_proto(view: &ProjectView) -> pb::Project {
    pb::Project {
        project: view.project.0.clone(),
        tracker_repository: view.tracker_repository(),
        repositories: view
            .repositories
            .iter()
            .map(|(_, repository)| repository.to_ascii_lowercase())
            .collect(),
    }
}

/// Whether a request's view asks for the children and the rows an item blocks; `full` when it
/// leaves the view unset.
fn full_view(view: i32, full: bool) -> bool {
    match pb::ItemView::try_from(view) {
        Ok(pb::ItemView::Full) => true,
        Ok(pb::ItemView::Basic) => false,
        Ok(pb::ItemView::Unspecified) | Err(_) => full,
    }
}

impl<D: ItemDag> ObserveService<D> {
    /// The service over `dag`, with components from `admission` and URLs on `git`
    /// (`GitHost::default()`, `github.com`, when none is configured).
    pub fn new(dag: D, admission: ProjectAdmission, git: GitHost) -> Self {
        Self {
            dag,
            admission,
            git,
        }
    }

    /// The project's `tracker.components` pattern, when its settings have loaded and it has
    /// one.
    fn components(&self, project: &ProjectId) -> Option<ComponentLabels> {
        match self.admission.get(project) {
            AdmissionLookup::Loaded(settings) => settings.components.clone(),
            AdmissionLookup::NotLoaded => None,
        }
    }

    fn item_proto(
        &self,
        listed: &ListedItem,
        full: bool,
        components: Option<&ComponentLabels>,
    ) -> pb::Item {
        let stored = &listed.stored;
        let row = &stored.item.row;
        let tracker = row.tracker.as_ref();
        let repository = row.key.repository();
        let number = row.key.issue().0;
        let assignees = tracker
            .map(|tracker| tracker.assignees.as_slice())
            .unwrap_or_default();
        pb::Item {
            project: row.key.project().0.clone(),
            repository: repository.to_owned(),
            number,
            url: format!("https://{}/{repository}/issues/{number}", self.git),
            kind: row.kind.map_or(pb::ItemKind::Unspecified, item_kind) as i32,
            title: tracker.map(|tracker| untrusted(&tracker.title)),
            short_title: tracker
                .and_then(|tracker| tracker.short_title.clone())
                .unwrap_or_default(),
            open_state: item_state(row.state) as i32,
            labels: row.labels.clone(),
            components: components
                .map(|pattern| pattern.of(&row.labels))
                .unwrap_or_default(),
            state: Some(pb::LifecycleState {
                value: tracker
                    .and_then(|tracker| tracker.msw_state.clone())
                    .unwrap_or_default(),
                source: pb::StateSource::Tracker as i32,
                since: stored.msw_state_since.map(timestamp),
            }),
            assignees: assignees
                .iter()
                .map(|assignee| pb::Person {
                    login: assignee.login.0.clone(),
                    bot: assignee.bot,
                })
                .collect(),
            waiting_on: assignees
                .iter()
                .filter(|assignee| !assignee.bot)
                .map(|assignee| assignee.login.0.clone())
                .collect(),
            waiting_since: stored.waiting_since.map(timestamp),
            admissible: row.admissible,
            admitted: row.admitted,
            owner: row
                .provenance
                .as_ref()
                .and_then(|provenance| provenance.owner.as_ref())
                .map(|owner| owner.0.clone())
                .unwrap_or_default(),
            parent: listed.parent.as_ref().map(item_ref),
            blockers: stored
                .item
                .blockers
                .iter()
                .map(|blocker| {
                    item_ref(&NodeRef {
                        key: blocker.key.clone(),
                        state: blocker.state,
                        depth: blocker.depth,
                    })
                })
                .collect(),
            unread_blockers: row.unread_blockers,
            children: if full {
                listed.children.iter().map(item_ref).collect()
            } else {
                Vec::new()
            },
            blocking: if full {
                listed.blocking.iter().map(item_ref).collect()
            } else {
                Vec::new()
            },
            pulls: listed
                .pulls
                .iter()
                .map(|pull| pb::PullRef {
                    repository: pull.row.key.repository().to_owned(),
                    number: pull.row.key.number().0,
                    phase: pull_phase(pull.row.phase) as i32,
                })
                .collect(),
            updated_at: tracker
                .and_then(|tracker| tracker.updated_at)
                .map(timestamp),
            closed_at: tracker.and_then(|tracker| tracker.closed_at).map(timestamp),
            reconciled_at: Some(timestamp(stored.reconciled_at)),
            issue_type: row.issue_type.clone().unwrap_or_default(),
        }
    }

    fn pull_proto(&self, listed: &ListedPull) -> pb::Pull {
        let stored = &listed.stored;
        let row = &stored.row;
        let facts = &row.facts;
        let repository = row.key.repository();
        let number = row.key.number().0;
        let logins = |logins: &[mintswarm_domain::tracker::Login]| {
            logins.iter().map(|login| login.0.clone()).collect()
        };
        pb::Pull {
            project: row.key.project().0.clone(),
            repository: repository.to_owned(),
            number,
            url: format!("https://{}/{repository}/pull/{number}", self.git),
            title: Some(untrusted(&facts.title)),
            item: listed.item.as_ref().map(item_ref),
            head_item: row.head_item.as_ref().map_or(0, |issue| issue.0),
            head_branch: facts.head_branch.clone(),
            head_sha: facts.head_sha.clone(),
            state: pull_state(facts.state) as i32,
            draft: facts.draft,
            phase: pull_phase(row.phase) as i32,
            requested_reviewers: facts
                .requested_reviewers
                .iter()
                .map(|reviewer| pb::Person {
                    login: reviewer.login.0.clone(),
                    bot: reviewer.bot,
                })
                .collect(),
            requested_teams: facts.requested_teams.clone(),
            approved_by: logins(&facts.approved_by),
            changes_requested_by: logins(&facts.changes_requested_by),
            phase_since: Some(timestamp(stored.phase_since)),
            ready_at: stored.ready_at.map(timestamp),
            created_at: facts.created_at.map(timestamp),
            updated_at: facts.updated_at.map(timestamp),
            merged_at: facts.merged_at.map(timestamp),
            closed_at: facts.closed_at.map(timestamp),
            reconciled_at: Some(timestamp(stored.reconciled_at)),
        }
    }

    /// `ListProjects`: a page of the projects, by id.
    pub async fn list_projects(
        &self,
        request: Request<pb::ListProjectsRequest>,
    ) -> Result<Response<pb::ListProjectsResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let form = serde_json::Value::Object(serde_json::Map::new());
        let after = match after(&request.page_token, Rpc::Projects, "", &form)? {
            Some(After::Project(project)) => Some(project),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let listed = self
            .dag
            .projects(&ProjectQuery { after, limit })
            .await
            .map_err(store_error)?;
        let next_page_token = match listed.rows.last() {
            Some(last) if listed.more => page_token::encode(
                Rpc::Projects,
                "",
                &form,
                &After::Project(last.project.clone()),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListProjectsResponse {
            projects: listed.rows.iter().map(project_proto).collect(),
            next_page_token,
        }))
    }

    /// `ListItems`: a page of the project's items, newest `tracker_updated_at` first.
    pub async fn list_items(
        &self,
        request: Request<pb::ListItemsRequest>,
    ) -> Result<Response<pb::ListItemsResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let kinds = request
            .kinds
            .iter()
            .map(|kind| node_kind(*kind).ok_or_else(|| invalid_filter("kinds")))
            .collect::<Result<Vec<_>, _>>()?;
        let filter = ItemFilter {
            states: request.states.clone(),
            open: request.open,
            kinds,
            waiting_on: (!request.waiting_on.is_empty())
                .then(|| request.waiting_on.to_ascii_lowercase()),
            waiting: request.waiting,
            admitted: request.admitted,
            parent: number_filter(request.parent, "parent")?,
            updated_after: time_bound(request.updated_after.as_ref(), "updated_after")?,
        };
        let form = page_token::item_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::Items, &request.project, &form)? {
            Some(After::Item(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let full = full_view(request.view, false);
        let listed = self
            .dag
            .list(&ItemQuery {
                project: project.clone(),
                select: ItemSelect::Page {
                    filter,
                    after,
                    limit,
                },
                incoming: full,
            })
            .await
            .map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let components = self.components(&project);
        let next_page_token = match listed.rows.last() {
            Some(last) if listed.more => page_token::encode(
                Rpc::Items,
                &request.project,
                &form,
                &After::Item(ItemCursor::of(&last.stored)),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListItemsResponse {
            items: listed
                .rows
                .iter()
                .map(|item| self.item_proto(item, full, components.as_ref()))
                .collect(),
            next_page_token,
        }))
    }

    /// `GetItem`: one item with its linked pulls, `FULL` by default; a stub is not an item.
    pub async fn get_item(
        &self,
        request: Request<pb::GetItemRequest>,
    ) -> Result<Response<pb::Item>, Status> {
        let request = request.into_inner();
        let project = ProjectId(request.project.clone());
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
        // No row holds a number above a `bigint`.
        if request.number > NUMBER_MAX {
            return Err(not_found());
        }
        let full = full_view(request.view, true);
        let listed = self
            .dag
            .list(&ItemQuery {
                project: project.clone(),
                select: ItemSelect::One(IssueNumber(request.number)),
                incoming: full,
            })
            .await
            .map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let item = listed
            .rows
            .first()
            .filter(|item| item.stored.item.row.depth == Depth::Full)
            .ok_or_else(not_found)?;
        let components = self.components(&project);
        Ok(Response::new(self.item_proto(
            item,
            full,
            components.as_ref(),
        )))
    }

    /// `ListPulls`: a page of the project's pull requests, newest `updated_at` first.
    pub async fn list_pulls(
        &self,
        request: Request<pb::ListPullsRequest>,
    ) -> Result<Response<pb::ListPullsResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let phases = request
            .phases
            .iter()
            .map(|phase| phase_of(*phase).ok_or_else(|| invalid_filter("phases")))
            .collect::<Result<Vec<_>, _>>()?;
        let filter = PullFilter {
            repositories: request
                .repositories
                .iter()
                .map(|repository| repository.to_ascii_lowercase())
                .collect(),
            phases,
            item: number_filter(request.item, "item")?,
            linked: request.linked,
            open: request.open,
            updated_after: time_bound(request.updated_after.as_ref(), "updated_after")?,
        };
        let form = page_token::pull_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::Pulls, &request.project, &form)? {
            Some(After::Pull(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let listed = self
            .dag
            .pulls(&PullQuery {
                project: project.clone(),
                filter,
                after,
                limit,
            })
            .await
            .map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let next_page_token = match listed.rows.last() {
            Some(last) if listed.more => page_token::encode(
                Rpc::Pulls,
                &request.project,
                &form,
                &After::Pull(PullCursor::of(&last.stored)),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListPullsResponse {
            pulls: listed
                .rows
                .iter()
                .map(|pull| self.pull_proto(pull))
                .collect(),
            next_page_token,
        }))
    }

    /// `GetPull`: one pull request, its `owner/repo` compared in ASCII lower case.
    pub async fn get_pull(
        &self,
        request: Request<pb::GetPullRequest>,
    ) -> Result<Response<pb::Pull>, Status> {
        let request = request.into_inner();
        let project = ProjectId(request.project.clone());
        let key = PullKey::new(
            project.clone(),
            format!("{}/{}", request.owner, request.repo),
            PrNumber(request.number),
        );
        let not_found = || {
            error(
                Code::NotFound,
                "PULL_NOT_FOUND",
                "no such pull request",
                &[
                    ("project", project.0.clone()),
                    ("repository", key.repository().to_owned()),
                    ("number", request.number.to_string()),
                ],
            )
        };
        // No row holds a number above a `bigint`.
        if request.number > NUMBER_MAX {
            return Err(not_found());
        }
        let listed = self.dag.pull(&key).await.map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let pull = listed.rows.first().ok_or_else(not_found)?;
        Ok(Response::new(self.pull_proto(pull)))
    }
}
