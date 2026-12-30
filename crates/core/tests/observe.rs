//! `ObserveService`'s project, item and pull reads over a seeded `MemoryItemDag`: the order and
//! rows of `ListItems` and each of its filters, the views of `GetItem`, the item fields, paging
//! and page tokens, `NOT_FOUND` for unknown resources, the filters of `ListPulls`, and URLs on
//! the configured git host. Its job reads over a seeded `FakeJobs`: the order and filters of
//! `ListJobs`, readiness by the queue's rule, each class's repository, number and pull, `GetJob`
//! of a plane-wide, unknown or malformed job, and paging. Its directive read over the same
//! fake: the pending directives in claim order with 1-based ranks, then the session's held
//! ones, the session's canonical text, the offer rule's exclusions, paging, and `ListStageRuns`
//! of a run a console session holds. Its warnings read over the same fake: the order with equal
//! times, both filters, paging across the two kinds, and the errors.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mintswarm_config::{PrioritySettings, Trust, TrustPermission};
use mintswarm_core::field_maps::DriftEntry;
use mintswarm_core::item_dag::{
    Bookkeeping, ItemDag, ItemWrite, LockedItems, Mark, MemoryItemDag, ProjectView, PullWrite,
    TrackedItems,
};
use mintswarm_core::observe::{ERROR_DOMAIN, ObserveService, PAGE_SIZE_DEFAULT, PAGE_SIZE_MAX};
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::queue::{
    DirectiveQuery, DirectiveRow, JobReads, JobSelect, ListedBudget, ListedDirectives, ListedJob,
    ListedJobs, ListedRuns, PgJobQueueError, RunQuery, RunRow,
};
use mintswarm_core::runs::{LogPage, LogQuery, PgRunsError, ReviewLogReads};
use mintswarm_core::testing::item_dag::{PROJECT, full_row, key, project_view};
use mintswarm_core::warnings::{OpenDrift, OpenOutage, OpenWarnings, WarningReads, WarningsError};
use mintswarm_core::watch::{AdmissionSettings, ComponentLabels, ProjectActions, ProjectAdmission};
use mintswarm_domain::field::FieldFinding;
use mintswarm_domain::hosting::{GitHost, Host};
use mintswarm_domain::ids::{
    AttemptId, ConsoleSessionId, IssueNumber, JobId, LeaseEpoch, PrNumber, ProjectId, RevId,
    RunnerId, WorkItemId,
};
use mintswarm_domain::item_dag::pull::PullPhase;
use mintswarm_domain::item_dag::pull::{PullFacts, PullKey, PullRow, PullRowWrite, PullState};
use mintswarm_domain::item_dag::{Edge, EdgeKind, ItemKey, ItemRow, ItemState, NodeKind, RowWrite};
use mintswarm_domain::queue::Retries;
use mintswarm_domain::tracker::{Assignee, Kinds, Login};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::executor_of;
use mintswarm_proto::job::queue::{Holder, Job, JobScope, Lease, RetrySettings, ServiceScope};
use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, JobStatus};
use mintswarm_proto::prost_types::Timestamp;
use serde_json::{Value, json};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// A full row of `issue` in the tracker repository, updated at `seconds`, or never.
fn row(issue: u64, seconds: Option<u64>) -> ItemRow {
    let mut row = full_row(key(issue));
    if let Some(tracker) = &mut row.tracker {
        tracker.updated_at = seconds.map(at);
    }
    row
}

fn insert(row: ItemRow, edges: impl IntoIterator<Item = Edge>) -> ItemWrite {
    ItemWrite::new(row.key.clone(), RowWrite::Insert(row), None)
        .with_edges(edges.into_iter().collect())
}

fn parent(issue: u64) -> Edge {
    Edge {
        kind: EdgeKind::Parent,
        to: key(issue),
    }
}

fn blocked_by(issue: u64) -> Edge {
    Edge {
        kind: EdgeKind::BlockedBy,
        to: key(issue),
    }
}

async fn seed(dag: &MemoryItemDag, writes: impl IntoIterator<Item = ItemWrite>) {
    let mut tx = dag.begin().await.expect("begin");
    for write in writes {
        tx.write(write).await.expect("a seed write");
    }
    tx.commit().await.expect("commit of a seed");
}

/// The facts of an open pull request on `branch`, with no review requested.
fn facts(branch: &str, seconds: Option<u64>) -> PullFacts {
    PullFacts {
        title: "A pull".to_owned(),
        head_branch: branch.to_owned(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        state: PullState::Open,
        draft: false,
        requested_reviewers: Vec::new(),
        requested_teams: Vec::new(),
        approved_by: Vec::new(),
        changes_requested_by: Vec::new(),
        created_at: Some(at(1_000)),
        updated_at: seconds.map(at),
        merged_at: None,
        closed_at: None,
    }
}

fn pull_key(repository: &str, number: u64) -> PullKey {
    PullKey::new(ProjectId(PROJECT.to_owned()), repository, PrNumber(number))
}

async fn seed_pulls(dag: &MemoryItemDag, rows: impl IntoIterator<Item = PullRow>) {
    let mut tx = dag.begin().await.expect("begin");
    for row in rows {
        tx.write_pull(PullWrite {
            key: row.key.clone(),
            row: PullRowWrite::Insert(row),
            expected: None,
            phase_since: Mark::Now,
            ready_at: Mark::Keep,
        })
        .await
        .expect("a pull insert");
    }
    tx.commit().await.expect("commit of the pulls");
}

/// The project's admission settings, with `tracker.components` in labels mode as
/// `component:{name}` and `svc:station` for `station`, and the components `core`, `docs` and
/// `station`.
fn settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login("zmij".to_owned())],
            ..Trust::default()
        },
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        short_title: None,
        actions: ProjectActions::default(),
        components: ComponentLabels::from_block(Some(&serde_json::json!({
            "source": "labels",
            "label": "component:{name}",
            "labels": { "station": "svc:station" },
        })))
        .ok(),
        component_names: ["core", "docs", "station"].map(str::to_owned).into(),
        settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
    }
}

/// The store with the project, and the service over it on `github.com`.
fn service() -> (MemoryItemDag, ObserveService<MemoryItemDag, FakeJobs>) {
    service_on(GitHost::default())
}

fn service_on(git: GitHost) -> (MemoryItemDag, ObserveService<MemoryItemDag, FakeJobs>) {
    let dag = MemoryItemDag::new().with_project(project_view());
    let admission = ProjectAdmission::default();
    admission.set(&ProjectId(PROJECT.to_owned()), settings());
    admission.record_verdict(&ProjectId(PROJECT.to_owned()), ProbeVerdict::Passed);
    (
        dag.clone(),
        ObserveService::new(dag, FakeJobs::default(), retries(), admission, git),
    )
}

fn items_request() -> pb::ListItemsRequest {
    pb::ListItemsRequest {
        project: PROJECT.to_owned(),
        ..Default::default()
    }
}

async fn list_items(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    request: pb::ListItemsRequest,
) -> pb::ListItemsResponse {
    service
        .list_items(Request::new(request))
        .await
        .expect("a ListItems answer")
        .into_inner()
}

fn numbers(response: &pb::ListItemsResponse) -> Vec<u64> {
    response.items.iter().map(|item| item.number).collect()
}

async fn get_item(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    number: u64,
    view: pb::ItemView,
) -> Result<pb::Item, Status> {
    service
        .get_item(Request::new(pb::GetItemRequest {
            project: PROJECT.to_owned(),
            number,
            view: view as i32,
        }))
        .await
        .map(tonic::Response::into_inner)
}

fn pulls_request() -> pb::ListPullsRequest {
    pb::ListPullsRequest {
        project: PROJECT.to_owned(),
        ..Default::default()
    }
}

async fn list_pulls(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    request: pb::ListPullsRequest,
) -> Result<pb::ListPullsResponse, Status> {
    service
        .list_pulls(Request::new(request))
        .await
        .map(tonic::Response::into_inner)
}

fn pull_keys(response: &pb::ListPullsResponse) -> Vec<(String, u64)> {
    response
        .pulls
        .iter()
        .map(|pull| (pull.repository.clone(), pull.number))
        .collect()
}

/// Panics unless `result` is an error of `code` whose `ErrorInfo` has `reason` in the service's
/// domain, and gives its metadata.
fn assert_status<T: std::fmt::Debug>(
    result: Result<T, Status>,
    code: Code,
    reason: &str,
) -> BTreeMap<String, String> {
    let status = result.expect_err("an error");
    assert_eq!(status.code(), code, "{status:?}");
    let details = status.get_error_details();
    let info = details.error_info().expect("an ErrorInfo");
    assert_eq!(info.reason, reason);
    assert_eq!(info.domain, ERROR_DOMAIN);
    info.metadata
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

#[tokio::test]
async fn list_items_newest_first_full_rows_only() {
    let (dag, service) = service();
    let mut other = full_row(ItemKey::new(
        ProjectId(PROJECT.to_owned()),
        "o/other",
        mintswarm_domain::ids::IssueNumber(8),
    ));
    other.tracker = row(8, Some(900)).tracker;
    seed(
        &dag,
        [
            insert(row(1, Some(100)), [blocked_by(9)]),
            insert(row(2, Some(300)), []),
            insert(row(3, None), []),
            insert(row(4, Some(200)), []),
            insert(other, []),
        ],
    )
    .await;
    let response = list_items(&service, items_request()).await;
    assert_eq!(numbers(&response), [2, 4, 1, 3]);
    assert!(response.next_page_token.is_empty());
    let first = &response.items[2];
    assert_eq!(first.project, PROJECT);
    assert_eq!(first.repository, "o/r");
    assert_eq!(
        first.title.as_ref().map(|title| title.text.as_str()),
        Some("A title")
    );
    assert_eq!(first.labels, ["a", "mintswarm"]);
    assert_eq!(first.blockers.len(), 1);
    assert!(first.blockers[0].stub);
    assert_eq!(first.kind, pb::ItemKind::Implementation as i32);
    assert_eq!(first.issue_type, "Task");
    assert_eq!(first.owner, "zmij");
    assert_eq!(first.updated_at, Some(Timestamp::from(at(100))));
}

/// The numbers `ListItems` gives with `change` applied to the request.
async fn filtered(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    change: impl FnOnce(&mut pb::ListItemsRequest),
) -> Vec<u64> {
    let mut request = items_request();
    change(&mut request);
    numbers(&list_items(service, request).await)
}

#[tokio::test]
async fn each_list_items_filter_narrows() {
    let (dag, service) = service();
    let item = |issue: u64,
                seconds: u64,
                msw_state: &str,
                state: ItemState,
                kind: NodeKind,
                assignee: (&str, bool),
                admitted: bool| {
        let mut row = row(issue, Some(seconds));
        row.state = state;
        row.kind = Some(kind);
        row.admitted = admitted;
        if let Some(tracker) = &mut row.tracker {
            tracker.msw_state = Some(msw_state.to_owned());
            tracker.assignees = vec![Assignee {
                login: Login(assignee.0.to_owned()),
                bot: assignee.1,
            }];
        }
        row
    };
    let waiting = |mut write: ItemWrite| {
        write.bookkeeping = Bookkeeping {
            waiting_since: Mark::Now,
            ..Bookkeeping::default()
        };
        write
    };
    seed(
        &dag,
        [
            waiting(insert(
                item(
                    1,
                    100,
                    "queued",
                    ItemState::Open,
                    NodeKind::Implementation,
                    ("zmij", false),
                    true,
                ),
                [],
            )),
            insert(
                item(
                    2,
                    200,
                    "done",
                    ItemState::Closed,
                    NodeKind::Plan,
                    ("bee[bot]", true),
                    false,
                ),
                [parent(1)],
            ),
            waiting(insert(
                item(
                    3,
                    300,
                    "planning",
                    ItemState::Unknown,
                    NodeKind::Design,
                    ("alice", false),
                    false,
                ),
                [parent(1)],
            )),
        ],
    )
    .await;
    let ts = |seconds| Some(Timestamp::from(at(seconds)));
    assert_eq!(filtered(&service, |_| {}).await, [3, 2, 1]);
    assert_eq!(
        filtered(&service, |r| r.states = vec!["queued".into()]).await,
        [1]
    );
    assert_eq!(
        filtered(&service, |r| r.states =
            vec!["queued".into(), "done".into()])
        .await,
        [2, 1]
    );
    assert_eq!(filtered(&service, |r| r.open = Some(true)).await, [3, 1]);
    assert_eq!(filtered(&service, |r| r.open = Some(false)).await, [2]);
    assert_eq!(
        filtered(&service, |r| r.kinds = vec![pb::ItemKind::Plan as i32]).await,
        [2]
    );
    assert_eq!(
        filtered(&service, |r| {
            r.kinds = vec![pb::ItemKind::Plan as i32, pb::ItemKind::Design as i32]
        })
        .await,
        [3, 2]
    );
    assert_eq!(
        filtered(&service, |r| r.waiting_on = "ALICE".into()).await,
        [3]
    );
    assert_eq!(
        filtered(&service, |r| r.waiting_on = "bee[bot]".into()).await,
        Vec::<u64>::new()
    );
    assert_eq!(filtered(&service, |r| r.waiting = Some(true)).await, [3, 1]);
    assert_eq!(filtered(&service, |r| r.waiting = Some(false)).await, [2]);
    assert_eq!(filtered(&service, |r| r.admitted = Some(true)).await, [1]);
    assert_eq!(filtered(&service, |r| r.parent = 1).await, [3, 2]);
    assert_eq!(
        filtered(&service, |r| r.updated_after = ts(150)).await,
        [3, 2]
    );
    assert_eq!(
        filtered(&service, |r| {
            r.open = Some(true);
            r.parent = 1;
        })
        .await,
        [3]
    );
    assert_eq!(
        filtered(&service, |r| {
            r.states = vec!["queued".into(), "done".into()];
            r.admitted = Some(false);
        })
        .await,
        [2]
    );
    let mut unset = items_request();
    unset.kinds = vec![pb::ItemKind::Unspecified as i32];
    assert_status(
        service.list_items(Request::new(unset)).await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
}

#[tokio::test]
async fn get_item_full_and_basic_views() {
    let (dag, service) = service();
    let mut main = insert(row(1, Some(100)), [parent(2)]);
    main.stub_states = [(key(2), ItemState::Closed)].into();
    let closed = ItemRow {
        state: ItemState::Closed,
        ..row(4, Some(100))
    };
    seed(
        &dag,
        [
            main,
            insert(row(3, Some(100)), [parent(1)]),
            insert(closed, [blocked_by(1)]),
        ],
    )
    .await;
    seed_pulls(
        &dag,
        [PullRow::new(
            pull_key("o/r", 7),
            facts("feat/1-x", Some(100)),
            Some(key(1)),
        )],
    )
    .await;
    let reference = |number, state: pb::ItemState, stub| pb::ItemRef {
        repository: "o/r".to_owned(),
        number,
        open_state: state as i32,
        stub,
    };
    let pulls = vec![pb::PullRef {
        repository: "o/r".to_owned(),
        number: 7,
        phase: pb::PullPhase::Ready as i32,
    }];
    for view in [pb::ItemView::Full, pb::ItemView::Unspecified] {
        let full = get_item(&service, 1, view).await.expect("the item");
        assert_eq!(full.parent, Some(reference(2, pb::ItemState::Closed, true)));
        assert_eq!(full.children, [reference(3, pb::ItemState::Open, false)]);
        assert_eq!(full.blocking, [reference(4, pb::ItemState::Closed, false)]);
        assert_eq!(full.pulls, pulls);
    }
    let basic = get_item(&service, 1, pb::ItemView::Basic)
        .await
        .expect("the item");
    assert_eq!(
        basic.parent,
        Some(reference(2, pb::ItemState::Closed, true))
    );
    assert!(basic.children.is_empty() && basic.blocking.is_empty());
    assert_eq!(basic.pulls, pulls);
    // ListItems is BASIC unless it asks for FULL.
    let listed = list_items(&service, items_request()).await;
    let first = listed
        .items
        .iter()
        .find(|item| item.number == 1)
        .expect("#1");
    assert!(first.children.is_empty());
    assert_eq!(first.pulls, pulls);
    let mut request = items_request();
    request.view = pb::ItemView::Full as i32;
    let listed = list_items(&service, request).await;
    let first = listed
        .items
        .iter()
        .find(|item| item.number == 1)
        .expect("#1");
    assert_eq!(first.children.len(), 1);
}

#[tokio::test]
async fn item_state_waiting_on_and_reconciled_at() {
    let (dag, service) = service();
    let mut item = row(1, Some(100));
    item.labels = vec![
        "component:docs".to_owned(),
        "component:core".to_owned(),
        "mintswarm".to_owned(),
    ];
    if let Some(tracker) = &mut item.tracker {
        tracker.msw_state = Some("awaiting approval".to_owned());
        tracker.assignees = vec![
            Assignee {
                login: Login("bee[bot]".to_owned()),
                bot: true,
            },
            Assignee {
                login: Login("zmij".to_owned()),
                bot: false,
            },
        ];
    }
    let mut write = insert(item, []);
    write.bookkeeping = Bookkeeping {
        msw_state_since: Mark::Now,
        waiting_since: Mark::Now,
        ..Bookkeeping::default()
    };
    seed(&dag, [write]).await;
    let stored = dag.item(&key(1)).await.unwrap().expect("the row");
    let got = get_item(&service, 1, pb::ItemView::Full)
        .await
        .expect("the item");
    assert_eq!(
        got.state,
        Some(pb::LifecycleState {
            value: "awaiting approval".to_owned(),
            source: pb::StateSource::Tracker as i32,
            since: stored.msw_state_since.map(Timestamp::from),
        })
    );
    assert_eq!(got.waiting_on, ["zmij"]);
    assert_eq!(got.assignees.len(), 2);
    assert_eq!(got.waiting_since, stored.waiting_since.map(Timestamp::from));
    assert_eq!(
        got.reconciled_at,
        Some(Timestamp::from(stored.reconciled_at))
    );
    assert_eq!(got.components, ["docs", "core"]);
}

#[tokio::test]
async fn components_are_the_declared_ones_the_labels_name() {
    let (dag, service) = service();
    let mut item = row(1, Some(100));
    item.labels = [
        "svc:station",
        "component:gone",
        "bug",
        "component:core",
        "station",
    ]
    .map(str::to_owned)
    .into();
    seed(&dag, [insert(item, [])]).await;
    let got = get_item(&service, 1, pb::ItemView::Full)
        .await
        .expect("the item");
    assert_eq!(got.components, ["station", "core"]);
}

#[tokio::test]
async fn page_size_defaults_to_50_and_caps_at_200() {
    let (dag, service) = service();
    seed(
        &dag,
        (1..=250).map(|issue| insert(row(issue, Some(issue)), [])),
    )
    .await;
    let sized = |size| {
        let mut request = items_request();
        request.page_size = size;
        request
    };
    let default = list_items(&service, sized(0)).await;
    assert_eq!(default.items.len(), PAGE_SIZE_DEFAULT);
    assert_eq!(PAGE_SIZE_DEFAULT, 50);
    assert!(!default.next_page_token.is_empty());
    let capped = list_items(&service, sized(1_000)).await;
    assert_eq!(capped.items.len(), PAGE_SIZE_MAX);
    assert_eq!(PAGE_SIZE_MAX, 200);
    let mut rest = sized(1_000);
    rest.page_token = capped.next_page_token;
    let rest = list_items(&service, rest).await;
    assert_eq!(rest.items.len(), 50);
    assert!(rest.next_page_token.is_empty());
    assert_status(
        service.list_items(Request::new(sized(-1))).await,
        Code::InvalidArgument,
        "PAGE_SIZE_INVALID",
    );
}

#[tokio::test]
async fn paging_under_inserts_repeats_no_row() {
    let (dag, service) = service();
    seed(
        &dag,
        (1..=9).map(|issue| insert(row(issue, Some(100 * issue)), [])),
    )
    .await;
    let mut inserted = (10..).map(|issue| {
        [
            (issue, Some(10_000)),
            (issue + 100, Some(450)),
            (issue + 200, None),
        ]
    });
    let mut seen = Vec::new();
    let mut token = String::new();
    for _ in 0..30 {
        let mut request = items_request();
        request.page_size = 2;
        request.page_token = token;
        let page = list_items(&service, request).await;
        seen.extend(numbers(&page));
        token = page.next_page_token;
        if token.is_empty() {
            break;
        }
        let rows = inserted.next().expect("more rows");
        seed(
            &dag,
            rows.map(|(issue, seconds)| insert(row(issue, seconds), [])),
        )
        .await;
    }
    assert!(token.is_empty(), "the pages end");
    let unique: BTreeSet<u64> = seen.iter().copied().collect();
    assert_eq!(unique.len(), seen.len(), "a row came twice: {seen:?}");
    assert!((1..=9).all(|issue| unique.contains(&issue)), "{seen:?}");
}

#[tokio::test]
async fn malformed_and_foreign_tokens_are_invalid_argument() {
    let (dag, service) = service();
    seed(
        &dag,
        (1..=3).map(|issue| insert(row(issue, Some(issue)), [])),
    )
    .await;
    seed_pulls(
        &dag,
        (1..=3)
            .map(|number| PullRow::new(pull_key("o/r", number), facts("main", Some(number)), None)),
    )
    .await;
    let mut request = items_request();
    request.page_size = 1;
    let token = list_items(&service, request.clone()).await.next_page_token;
    assert!(!token.is_empty());
    let mut pulls = pulls_request();
    pulls.page_size = 1;
    let pull_token = list_pulls(&service, pulls.clone())
        .await
        .unwrap()
        .next_page_token;
    let projects_token = {
        let other = MemoryItemDag::new()
            .with_project(project_view())
            .with_project(ProjectView {
                project: ProjectId("q".to_owned()),
                tracker_locator: String::new(),
                repositories: Vec::new(),
            });
        let service = ObserveService::new(
            other,
            FakeJobs::default(),
            retries(),
            ProjectAdmission::default(),
            GitHost::default(),
        );
        service
            .list_projects(Request::new(pb::ListProjectsRequest {
                page_size: 1,
                page_token: String::new(),
            }))
            .await
            .unwrap()
            .into_inner()
            .next_page_token
    };
    assert!(!projects_token.is_empty());

    let with = |token: &str, change: &dyn Fn(&mut pb::ListItemsRequest)| {
        let mut request = request.clone();
        request.page_token = token.to_owned();
        change(&mut request);
        request
    };
    let refused = [
        ("not base64", with("%%%", &|_| {})),
        ("not JSON", with("e30x", &|_| {})),
        ("a pulls token", with(&pull_token, &|_| {})),
        ("a projects token", with(&projects_token, &|_| {})),
        ("another filter", with(&token, &|r| r.open = Some(true))),
        (
            "another project",
            with(&token, &|r| r.project = "q".to_owned()),
        ),
    ];
    for (what, request) in refused {
        let result = service.list_items(Request::new(request)).await;
        assert!(result.is_err(), "{what}");
        assert_status(result, Code::InvalidArgument, "PAGE_TOKEN_INVALID");
    }
    // The page size and the view are not bound.
    let accepted = with(&token, &|r| {
        r.page_size = 5;
        r.view = pb::ItemView::Full as i32;
    });
    assert_eq!(numbers(&list_items(&service, accepted).await), [2, 1]);
    let mut foreign = pulls;
    foreign.page_token = token;
    assert_status(
        list_pulls(&service, foreign).await,
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
    );
}

#[tokio::test]
async fn unknown_resources_are_not_found() {
    let (dag, service) = service();
    seed(&dag, [insert(row(1, Some(100)), [blocked_by(2)])]).await;
    seed_pulls(
        &dag,
        [PullRow::new(
            pull_key("o/code", 7),
            facts("feat/1-x", Some(100)),
            Some(key(1)),
        )],
    )
    .await;
    let nowhere = "nowhere".to_owned();
    let project_missing = |metadata: BTreeMap<String, String>| {
        assert_eq!(metadata.get("project"), Some(&nowhere));
    };
    project_missing(assert_status(
        service
            .list_items(Request::new(pb::ListItemsRequest {
                project: nowhere.clone(),
                ..Default::default()
            }))
            .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    ));
    project_missing(assert_status(
        service
            .get_item(Request::new(pb::GetItemRequest {
                project: nowhere.clone(),
                number: 1,
                view: 0,
            }))
            .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    ));
    project_missing(assert_status(
        list_pulls(
            &service,
            pb::ListPullsRequest {
                project: nowhere.clone(),
                ..Default::default()
            },
        )
        .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    ));
    project_missing(assert_status(
        service
            .get_pull(Request::new(pb::GetPullRequest {
                project: nowhere.clone(),
                owner: "o".to_owned(),
                repo: "code".to_owned(),
                number: 7,
            }))
            .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    ));
    for number in [99, 2] {
        let metadata = assert_status(
            get_item(&service, number, pb::ItemView::Full).await,
            Code::NotFound,
            "ITEM_NOT_FOUND",
        );
        assert_eq!(
            metadata.get("number"),
            Some(&number.to_string()),
            "#{number}"
        );
    }
    let get_pull = |owner: &str, repo: &str, number| pb::GetPullRequest {
        project: PROJECT.to_owned(),
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        number,
    };
    let metadata = assert_status(
        service
            .get_pull(Request::new(get_pull("o", "code", 8)))
            .await,
        Code::NotFound,
        "PULL_NOT_FOUND",
    );
    assert_eq!(metadata.get("repository"), Some(&"o/code".to_owned()));
    let found = service
        .get_pull(Request::new(get_pull("O", "Code", 7)))
        .await
        .expect("the pull, in any case")
        .into_inner();
    assert_eq!((found.repository.as_str(), found.number), ("o/code", 7));
    assert_eq!(
        found.item,
        Some(pb::ItemRef {
            repository: "o/r".to_owned(),
            number: 1,
            open_state: pb::ItemState::Open as i32,
            stub: false,
        })
    );
    assert_eq!(found.head_item, 1);
}

#[tokio::test]
async fn each_list_pulls_filter_narrows() {
    let (dag, service) = service();
    seed(&dag, [insert(row(12, Some(100)), [])]).await;
    let mut draft = facts("feat/13-x", Some(200));
    draft.draft = true;
    let mut closed = facts("feat/12-y", Some(200));
    closed.state = PullState::Closed;
    seed_pulls(
        &dag,
        [
            PullRow::new(
                pull_key("o/r", 1),
                facts("feat/12-x", Some(300)),
                Some(key(12)),
            ),
            PullRow::new(pull_key("o/r", 2), draft, None),
            PullRow::new(pull_key("o/code", 1), closed, Some(key(12))),
            PullRow::new(pull_key("o/code", 2), facts("main", None), None),
        ],
    )
    .await;
    let keys = |pairs: &[(&str, u64)]| -> Vec<(String, u64)> {
        pairs.iter().map(|(r, n)| ((*r).to_owned(), *n)).collect()
    };
    let filtered = async |change: &dyn Fn(&mut pb::ListPullsRequest)| {
        let mut request = pulls_request();
        change(&mut request);
        pull_keys(
            &list_pulls(&service, request)
                .await
                .expect("a ListPulls answer"),
        )
    };
    assert_eq!(
        filtered(&|_| {}).await,
        keys(&[("o/r", 1), ("o/code", 1), ("o/r", 2), ("o/code", 2)])
    );
    assert_eq!(
        filtered(&|r| r.repositories = vec!["O/Code".into()]).await,
        keys(&[("o/code", 1), ("o/code", 2)])
    );
    assert_eq!(
        filtered(&|r| r.phases = vec![pb::PullPhase::Draft as i32]).await,
        keys(&[("o/r", 2)])
    );
    assert_eq!(
        filtered(&|r| r.phases = vec![pb::PullPhase::Draft as i32, pb::PullPhase::Closed as i32])
            .await,
        keys(&[("o/code", 1), ("o/r", 2)])
    );
    assert_eq!(
        filtered(&|r| r.item = 12).await,
        keys(&[("o/r", 1), ("o/code", 1)])
    );
    assert_eq!(
        filtered(&|r| r.linked = Some(false)).await,
        keys(&[("o/r", 2), ("o/code", 2)])
    );
    assert_eq!(
        filtered(&|r| r.open = Some(false)).await,
        keys(&[("o/code", 1)])
    );
    assert_eq!(
        filtered(&|r| r.updated_after = Some(Timestamp::from(at(250)))).await,
        keys(&[("o/r", 1)])
    );
    assert_eq!(
        filtered(&|r| {
            r.linked = Some(true);
            r.open = Some(true);
        })
        .await,
        keys(&[("o/r", 1)])
    );
    let all = list_pulls(&service, pulls_request()).await.unwrap();
    let draft = all
        .pulls
        .iter()
        .find(|pull| pull.number == 2 && pull.repository == "o/r");
    let draft = draft.expect("the draft");
    assert_eq!(draft.phase, pb::PullPhase::Draft as i32);
    assert_eq!(draft.state, pb::PullState::Open as i32);
    assert!(draft.draft);
    assert_eq!(draft.head_item, 13);
    assert_eq!(draft.item, None);
}

#[tokio::test]
async fn item_and_pull_urls_use_the_git_host() {
    let host = GitHost::parse("git.example.com:8443").expect("a git host");
    for (git, base) in [
        (host, "https://git.example.com:8443"),
        (GitHost::default(), "https://github.com"),
    ] {
        let (dag, service) = service_on(git);
        seed(&dag, [insert(row(7, Some(100)), [])]).await;
        seed_pulls(
            &dag,
            [PullRow::new(pull_key("o/r", 9), facts("main", None), None)],
        )
        .await;
        let item = get_item(&service, 7, pb::ItemView::Basic)
            .await
            .expect("the item");
        assert_eq!(item.url, format!("{base}/o/r/issues/7"));
        let pulls = list_pulls(&service, pulls_request()).await.unwrap();
        assert_eq!(pulls.pulls[0].url, format!("{base}/o/r/pull/9"));
    }
}

#[tokio::test]
async fn project_without_decision_tracker_lists_no_items() {
    let dag = MemoryItemDag::new().with_project(ProjectView {
        project: ProjectId(PROJECT.to_owned()),
        tracker_locator: String::new(),
        repositories: vec![(Host::Github, "O/Code".to_owned())],
    });
    seed(&dag, [insert(row(1, Some(100)), [])]).await;
    let service = ObserveService::new(
        dag,
        FakeJobs::default(),
        retries(),
        ProjectAdmission::default(),
        GitHost::default(),
    );
    let projects = service
        .list_projects(Request::new(pb::ListProjectsRequest::default()))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        projects.projects,
        [pb::Project {
            project: PROJECT.to_owned(),
            tracker_repository: String::new(),
            repositories: vec!["o/code".to_owned()],
        }]
    );
    let items = list_items(&service, items_request()).await;
    assert!(items.items.is_empty());
    assert!(items.next_page_token.is_empty());
}

#[tokio::test]
async fn list_projects_pages_by_id() {
    let dag = MemoryItemDag::new()
        .with_project(project_view())
        .with_project(ProjectView {
            project: ProjectId("a".to_owned()),
            tracker_locator: "A/Tracker".to_owned(),
            repositories: Vec::new(),
        });
    let service = ObserveService::new(
        dag,
        FakeJobs::default(),
        retries(),
        ProjectAdmission::default(),
        GitHost::default(),
    );
    let first = service
        .list_projects(Request::new(pb::ListProjectsRequest {
            page_size: 1,
            page_token: String::new(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(first.projects.len(), 1);
    assert_eq!(first.projects[0].project, "a");
    assert_eq!(first.projects[0].tracker_repository, "a/tracker");
    let second = service
        .list_projects(Request::new(pb::ListProjectsRequest {
            page_size: 1,
            page_token: first.next_page_token,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(second.projects[0].project, PROJECT);
    assert_eq!(second.projects[0].repositories, ["o/r"]);
    assert!(second.next_page_token.is_empty());
}

/// `token` with its cursor's `field` set to `value`.
fn with_cursor(token: &str, field: &str, value: serde_json::Value) -> String {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let bytes = URL_SAFE_NO_PAD.decode(token).expect("a token is base64");
    let mut record: serde_json::Value = serde_json::from_slice(&bytes).expect("a token is JSON");
    record["after"][field] = value;
    URL_SAFE_NO_PAD.encode(record.to_string())
}

#[tokio::test]
async fn numbers_and_times_beyond_the_store_are_refused() {
    let (dag, service) = service();
    seed(
        &dag,
        (1..=3).map(|issue| insert(row(issue, Some(issue)), [])),
    )
    .await;
    seed_pulls(
        &dag,
        (1..=3)
            .map(|number| PullRow::new(pull_key("o/r", number), facts("main", Some(number)), None)),
    )
    .await;
    let huge = u64::MAX;
    assert_status(
        get_item(&service, huge, pb::ItemView::Full).await,
        Code::NotFound,
        "ITEM_NOT_FOUND",
    );
    let pull = service
        .get_pull(Request::new(pb::GetPullRequest {
            project: PROJECT.to_owned(),
            owner: "o".to_owned(),
            repo: "r".to_owned(),
            number: huge,
        }))
        .await;
    assert_status(pull, Code::NotFound, "PULL_NOT_FOUND");

    let mut parent = items_request();
    parent.parent = huge;
    let metadata = assert_status(
        service.list_items(Request::new(parent)).await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
    assert_eq!(metadata.get("field"), Some(&"parent".to_owned()));
    let mut item = pulls_request();
    item.item = huge;
    let metadata = assert_status(
        list_pulls(&service, item).await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
    assert_eq!(metadata.get("field"), Some(&"item".to_owned()));
    let mut early = items_request();
    early.updated_after = Some(Timestamp {
        seconds: -300_000_000_000_000,
        nanos: 0,
    });
    assert_status(
        service.list_items(Request::new(early)).await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
    // Just under `i64::MAX` microseconds: a timestamptz, but beyond what the store takes.
    let mut late = items_request();
    late.updated_after = Some(Timestamp {
        seconds: 9_223_372_036_854,
        nanos: 775_000_000,
    });
    assert_status(
        service.list_items(Request::new(late)).await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );

    let mut first = items_request();
    first.page_size = 1;
    let token = list_items(&service, first.clone()).await.next_page_token;
    let mut pulls = pulls_request();
    pulls.page_size = 1;
    let pull_token = list_pulls(&service, pulls.clone())
        .await
        .unwrap()
        .next_page_token;
    let refused = [
        (
            "an issue above a bigint",
            with_cursor(&token, "i", huge.into()),
        ),
        (
            "a time before any timestamptz",
            with_cursor(&token, "u", i64::MIN.into()),
        ),
        (
            "a time beyond what the store takes",
            with_cursor(&token, "u", (i64::MAX - 1).into()),
        ),
    ];
    for (what, token) in refused {
        let mut request = first.clone();
        request.page_token = token;
        let result = service.list_items(Request::new(request)).await;
        assert!(result.is_err(), "{what}");
        assert_status(result, Code::InvalidArgument, "PAGE_TOKEN_INVALID");
    }
    pulls.page_token = with_cursor(&pull_token, "n", huge.into());
    assert_status(
        list_pulls(&service, pulls).await,
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
    );
    // The untouched token still reads its next page.
    first.page_token = token;
    assert_eq!(numbers(&list_items(&service, first).await), [2]);
}

/// The retry settings the job tests judge readiness under: 3 attempts, 5 for `implement`.
fn retries() -> RetrySettings {
    let three = Retries {
        max_attempts: 3,
        backoff_seconds: 30,
    };
    RetrySettings {
        default: three,
        by_kind: BTreeMap::from([(
            JobKind::Implement,
            Retries {
                max_attempts: 5,
                ..three
            },
        )]),
    }
}

/// The store clock the fake job store reads.
const NOW: u64 = 10_000;

/// A job store of seeded rows: the projects it knows, and the live jobs, each with its project;
/// the directive rows its directive read selects from; the stage runs it serves; and the
/// warnings open for every project it knows.
#[derive(Clone, Default)]
struct FakeJobs {
    state: Arc<Mutex<(BTreeSet<String>, Vec<ListedJob>)>>,
    directives: Arc<Mutex<Vec<DirectiveRow>>>,
    runs: Arc<Mutex<Vec<RunRow>>>,
    warnings: Arc<Mutex<OpenWarnings>>,
}

impl FakeJobs {
    fn with(projects: &[&str], rows: impl IntoIterator<Item = ListedJob>) -> Self {
        let jobs = Self::default();
        {
            let mut state = jobs.state.lock().unwrap();
            state.0 = projects
                .iter()
                .map(|project| (*project).to_owned())
                .collect();
            state.1 = rows.into_iter().collect();
        }
        jobs
    }

    fn push(&self, row: ListedJob) {
        self.state.lock().unwrap().1.push(row);
    }

    /// The store with `rows` as the directive rows of [`PROJECT`].
    fn with_directives(rows: impl IntoIterator<Item = DirectiveRow>) -> Self {
        let jobs = Self::with(&[PROJECT], []);
        *jobs.directives.lock().unwrap() = rows.into_iter().collect();
        jobs
    }
}

impl JobReads for FakeJobs {
    async fn jobs(&self, select: &JobSelect) -> Result<ListedJobs, PgJobQueueError> {
        let state = self.state.lock().unwrap();
        let (known, rows) = match select {
            JobSelect::Project(project) => (
                state.0.contains(&project.0),
                state
                    .1
                    .iter()
                    .filter(|row| row.project.as_ref() == Some(project))
                    .cloned()
                    .collect(),
            ),
            JobSelect::One(id) => (
                true,
                state
                    .1
                    .iter()
                    .filter(|row| row.job.id.0 == id.to_string())
                    .cloned()
                    .collect(),
            ),
        };
        Ok(ListedJobs {
            known,
            now: at(NOW),
            rows,
        })
    }

    /// No runner reports anything here: `tests/budget.rs` covers the budget read.
    async fn budget(
        &self,
        project: &ProjectId,
        _liveness: Duration,
    ) -> Result<ListedBudget, PgJobQueueError> {
        Ok(ListedBudget {
            known: self.state.lock().unwrap().0.contains(&project.0),
            now: at(NOW),
            rows: Vec::new(),
        })
    }

    async fn stage_runs(&self, query: &RunQuery) -> Result<ListedRuns, PgJobQueueError> {
        Ok(ListedRuns {
            known: self.state.lock().unwrap().0.contains(&query.project.0),
            rows: self.runs.lock().unwrap().clone(),
            more: false,
        })
    }

    /// The rows the Postgres read selects: the project's open and failed jobs, and those the
    /// query's holder leases.
    async fn directives(
        &self,
        query: &DirectiveQuery,
    ) -> Result<ListedDirectives, PgJobQueueError> {
        let settings = PrioritySettings::default();
        let rows = self
            .directives
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.listed.project.as_ref() == Some(&query.project))
            .filter(|row| match row.listed.job.status {
                JobStatus::Open | JobStatus::Failed => true,
                JobStatus::Leased => row
                    .listed
                    .job
                    .lease
                    .as_ref()
                    .is_some_and(|lease| Some(&lease.holder) == query.holder.as_ref()),
                _ => false,
            })
            .cloned()
            .collect();
        Ok(ListedDirectives {
            known: self.state.lock().unwrap().0.contains(&query.project.0),
            now: at(NOW),
            rows,
            share: settings.share_state(),
            guard: settings.phase2_guard,
        })
    }
}

impl WarningReads for FakeJobs {
    async fn open_warnings(&self, project: &ProjectId) -> Result<OpenWarnings, WarningsError> {
        if !self.state.lock().unwrap().0.contains(&project.0) {
            return Ok(OpenWarnings::default());
        }
        Ok(OpenWarnings {
            known: true,
            ..self.warnings.lock().unwrap().clone()
        })
    }
}

/// The review log is read over its own fake in `tests/review_log.rs`; this one knows the projects
/// only.
impl ReviewLogReads for FakeJobs {
    async fn review_log(&self, query: &LogQuery) -> Result<LogPage, PgRunsError> {
        Ok(LogPage {
            known: self.state.lock().unwrap().0.contains(&query.project.0),
            ..LogPage::default()
        })
    }

    async fn stored_document(&self, _sha256: &str) -> Result<Option<Vec<u8>>, PgRunsError> {
        Ok(None)
    }
}

/// An open job `id` of `kind` in `scope`, ready at once.
fn queued(id: u64, kind: Kind, scope: JobScope) -> Job {
    Job {
        id: JobId(id.to_string()),
        scope,
        kind,
        executor: executor_of(kind),
        status: JobStatus::Open,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        not_before: at(1_000),
        open_since: at(1_000),
        created_at: at(900),
        attempts: 0,
        gate_rounds: 0,
        coalesce_key: None,
        rerun: false,
        assigned_runner: None,
        assigned_at: None,
        last_executor: None,
        lease: None,
        lease_epoch: LeaseEpoch(0),
        refused_at: None,
    }
}

/// `job` listed in [`PROJECT`], whose tracker repository is `o/r`, with number `issue`.
fn listed(job: Job, issue: Option<u64>) -> ListedJob {
    let project = match &job.scope {
        JobScope::Plane => None,
        JobScope::Service(scope) => Some(scope.project.clone()),
        JobScope::Item(_) => Some(ProjectId(PROJECT.to_owned())),
    };
    ListedJob {
        job,
        project,
        issue: issue.map(IssueNumber),
        paused: false,
        blocked_by: Vec::new(),
        tracker_repository: "o/r".to_owned(),
        pull_phase: None,
    }
}

/// A work-item job `id` of `kind` for issue `issue`.
fn item_job(id: u64, kind: Kind, issue: u64) -> ListedJob {
    listed(
        queued(id, kind, JobScope::Item(WorkItemId(issue.to_string()))),
        Some(issue),
    )
}

/// A service job `id` of `kind` in [`PROJECT`] with number `issue` and `payload`.
fn service_job(id: u64, kind: JobKind, issue: Option<u64>, payload: Value) -> ListedJob {
    let mut job = queued(
        id,
        Kind::Job(kind),
        JobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.to_owned()),
            issue: issue.map(IssueNumber),
        }),
    );
    job.payload = payload;
    listed(job, issue)
}

fn stage(kind: JobKind) -> Kind {
    Kind::Job(kind)
}

fn jobs_service(jobs: FakeJobs) -> ObserveService<MemoryItemDag, FakeJobs> {
    ObserveService::new(
        MemoryItemDag::new().with_project(project_view()),
        jobs,
        retries(),
        ProjectAdmission::default(),
        GitHost::default(),
    )
}

fn jobs_request() -> pb::ListJobsRequest {
    pb::ListJobsRequest {
        project: PROJECT.to_owned(),
        ..pb::ListJobsRequest::default()
    }
}

async fn list_jobs(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    request: pb::ListJobsRequest,
) -> pb::ListJobsResponse {
    service
        .list_jobs(Request::new(request))
        .await
        .expect("a job list")
        .into_inner()
}

fn ids(response: &pb::ListJobsResponse) -> Vec<u64> {
    response
        .jobs
        .iter()
        .map(|job| job.job.parse().expect("a decimal id"))
        .collect()
}

/// The ids `request`, with its filters, lists.
async fn filtered_jobs(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    request: pb::ListJobsRequest,
) -> Vec<u64> {
    ids(&list_jobs(service, request).await)
}

#[tokio::test]
async fn list_jobs_serves_only_the_projects_jobs_newest_first() {
    let mut other = queued(
        3,
        Kind::Job(JobKind::Sweep),
        JobScope::Service(ServiceScope {
            project: ProjectId("q".to_owned()),
            issue: None,
        }),
    );
    other.priority = 5;
    let mut leased = item_job(2, stage(JobKind::Review), 10);
    leased.job.status = JobStatus::Leased;
    leased.job.attempts = 1;
    leased.job.assigned_runner = Some(RunnerId("r1".to_owned()));
    leased.job.lease = Some(Lease {
        holder: Holder::Runner(RunnerId("r1".to_owned())),
        attempt: AttemptId("a1".to_owned()),
        expires_at: at(NOW + 60),
    });
    let jobs = FakeJobs::with(
        &[PROJECT, "q"],
        [
            item_job(1, stage(JobKind::Plan), 10),
            leased,
            listed(other, None),
            listed(
                queued(4, Kind::Job(JobKind::PruneAttempts), JobScope::Plane),
                None,
            ),
        ],
    );
    let service = jobs_service(jobs);
    let listed = list_jobs(&service, jobs_request()).await;
    assert_eq!(ids(&listed), [2, 1]);
    assert!(listed.next_page_token.is_empty());
    let review = &listed.jobs[0];
    assert_eq!(review.project, PROJECT);
    assert_eq!(
        review.kind,
        Some(pb::JobKindRef {
            kind: Some(pb::job_kind_ref::Kind::JobKind(JobKind::Review as i32)),
        })
    );
    assert_eq!(review.executor, Executor::Runner as i32);
    assert_eq!(review.status, JobStatus::Leased as i32);
    assert_eq!(review.attempts, 1);
    assert_eq!(review.assigned_runner, "r1");
    assert_eq!(review.lease_holder, "r1");
    assert_eq!(review.lease_expires_at, Some(Timestamp::from(at(NOW + 60))));
    assert_eq!(review.open_since, Some(Timestamp::from(at(1_000))));
    assert_eq!(review.created_at, Some(Timestamp::from(at(900))));
    assert!(!review.ready);
    assert_eq!(listed.jobs[1].lease_holder, "");
    assert_eq!(listed.jobs[1].lease_expires_at, None);
    assert_status(
        service
            .list_jobs(Request::new(pb::ListJobsRequest {
                project: "nobody".to_owned(),
                ..pb::ListJobsRequest::default()
            }))
            .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    );
}

/// The jobs the filter tests list: a stage, a leased step, a blocked interaction, a
/// `reconcile` of another repository, a `reconcile_pull` and a `sweep`.
fn filter_jobs() -> FakeJobs {
    let mut step = item_job(2, stage(JobKind::Gates), 11);
    step.job.status = JobStatus::Leased;
    step.job.lease = Some(Lease {
        holder: Holder::Runner(RunnerId("r1".to_owned())),
        attempt: AttemptId("a1".to_owned()),
        expires_at: at(NOW + 60),
    });
    let mut question = item_job(3, Kind::Interaction(InteractionKind::Answer), 10);
    question.blocked_by = vec![JobId("1".to_owned())];
    let mut pull = service_job(
        5,
        JobKind::ReconcilePull,
        Some(7),
        json!({ "repository": "O/Code" }),
    );
    pull.pull_phase = Some(PullPhase::Ready);
    FakeJobs::with(
        &[PROJECT],
        [
            item_job(1, stage(JobKind::Implement), 10),
            step,
            question,
            service_job(
                4,
                JobKind::Reconcile,
                Some(12),
                json!({ "repository": "O/Other" }),
            ),
            pull,
            service_job(6, JobKind::Sweep, None, json!({})),
        ],
    )
}

#[tokio::test]
async fn each_list_jobs_filter_narrows_the_jobs() {
    let service = jobs_service(filter_jobs());
    let all = vec![6, 5, 4, 3, 2, 1];
    let cases: Vec<(&str, pb::ListJobsRequest, Vec<u64>)> = vec![
        ("no filter", jobs_request(), all.clone()),
        (
            "repository in another case",
            pb::ListJobsRequest {
                repository: "O/R".to_owned(),
                ..jobs_request()
            },
            vec![3, 2, 1],
        ),
        (
            "a payload's repository",
            pb::ListJobsRequest {
                repository: "o/other".to_owned(),
                ..jobs_request()
            },
            vec![4],
        ),
        (
            "number",
            pb::ListJobsRequest {
                number: 10,
                ..jobs_request()
            },
            vec![3, 1],
        ),
        (
            "pull with both parts",
            pb::ListJobsRequest {
                pull_repository: "o/CODE".to_owned(),
                pull_number: 7,
                ..jobs_request()
            },
            vec![5],
        ),
        (
            "pull with the repository only",
            pb::ListJobsRequest {
                pull_repository: "o/code".to_owned(),
                ..jobs_request()
            },
            all.clone(),
        ),
        (
            "pull with the number only",
            pb::ListJobsRequest {
                pull_number: 7,
                ..jobs_request()
            },
            all.clone(),
        ),
        (
            "statuses",
            pb::ListJobsRequest {
                statuses: vec![JobStatus::Leased as i32],
                ..jobs_request()
            },
            vec![2],
        ),
        (
            "statuses OR",
            pb::ListJobsRequest {
                statuses: vec![JobStatus::Leased as i32, JobStatus::Open as i32],
                ..jobs_request()
            },
            all.clone(),
        ),
        (
            "executors",
            pb::ListJobsRequest {
                executors: vec![Executor::Interactive as i32],
                ..jobs_request()
            },
            vec![3],
        ),
        (
            "executors OR",
            pb::ListJobsRequest {
                executors: vec![Executor::Interactive as i32, Executor::Plane as i32],
                ..jobs_request()
            },
            vec![6, 5, 4, 3],
        ),
        (
            "class stage",
            pb::ListJobsRequest {
                class: pb::JobClass::Stage as i32,
                ..jobs_request()
            },
            vec![1],
        ),
        (
            "class step",
            pb::ListJobsRequest {
                class: pb::JobClass::Step as i32,
                ..jobs_request()
            },
            vec![2],
        ),
        (
            "class interaction",
            pb::ListJobsRequest {
                class: pb::JobClass::Interaction as i32,
                ..jobs_request()
            },
            vec![3],
        ),
        (
            "class service",
            pb::ListJobsRequest {
                class: pb::JobClass::Service as i32,
                ..jobs_request()
            },
            vec![6, 5, 4],
        ),
        (
            "class unset",
            pb::ListJobsRequest {
                class: pb::JobClass::Unspecified as i32,
                ..jobs_request()
            },
            all.clone(),
        ),
        (
            "ready",
            pb::ListJobsRequest {
                ready: Some(true),
                ..jobs_request()
            },
            vec![6, 5, 4, 1],
        ),
        (
            "not ready",
            pb::ListJobsRequest {
                ready: Some(false),
                ..jobs_request()
            },
            vec![3, 2],
        ),
        (
            "AND across filters",
            pb::ListJobsRequest {
                repository: "o/r".to_owned(),
                ready: Some(true),
                ..jobs_request()
            },
            vec![1],
        ),
    ];
    for (what, request, expected) in cases {
        assert_eq!(filtered_jobs(&service, request).await, expected, "{what}");
    }
}

#[tokio::test]
async fn ready_follows_the_queues_rule() {
    let base = |id: u64, kind: JobKind| item_job(id, stage(kind), 10);
    let mut blocked = base(2, JobKind::Plan);
    blocked.blocked_by = vec![JobId("1".to_owned())];
    let mut ahead = base(3, JobKind::Plan);
    ahead.job.not_before = at(NOW + 5);
    let mut behind = base(4, JobKind::Plan);
    behind.job.not_before = at(NOW - 5);
    let mut leased = base(5, JobKind::Plan);
    leased.job.status = JobStatus::Leased;
    let mut refused = base(6, JobKind::Plan);
    refused.job.status = JobStatus::Failed;
    refused.job.refused_at = Some(at(2_000));
    let mut exhausted = base(7, JobKind::Plan);
    exhausted.job.status = JobStatus::Failed;
    exhausted.job.attempts = 3;
    let mut overridden = base(8, JobKind::Implement);
    overridden.job.status = JobStatus::Failed;
    overridden.job.attempts = 3;
    let mut paused = base(9, JobKind::Plan);
    paused.paused = true;
    let mut retried = base(10, JobKind::Plan);
    retried.job.status = JobStatus::Failed;
    retried.job.attempts = 2;
    let service = jobs_service(FakeJobs::with(
        &[PROJECT],
        [
            base(1, JobKind::Plan),
            blocked,
            ahead,
            behind,
            leased,
            refused,
            exhausted,
            overridden,
            paused,
            retried,
        ],
    ));
    let listed = list_jobs(&service, jobs_request()).await;
    let ready: BTreeMap<u64, (bool, Option<Timestamp>)> = listed
        .jobs
        .iter()
        .map(|job| (job.job.parse().unwrap(), (job.ready, job.not_before)))
        .collect();
    let expected = BTreeMap::from([
        (1, (true, None)),
        (2, (false, None)),
        (3, (false, Some(Timestamp::from(at(NOW + 5))))),
        (4, (true, None)),
        (5, (false, None)),
        (6, (false, None)),
        (7, (false, None)),
        (8, (true, None)),
        (9, (false, None)),
        (10, (true, None)),
    ]);
    assert_eq!(ready, expected);
}

#[tokio::test]
async fn a_job_filter_of_an_unknown_value_is_invalid() {
    let service = jobs_service(filter_jobs());
    let cases: Vec<(&str, pb::ListJobsRequest)> = vec![
        (
            "statuses",
            pb::ListJobsRequest {
                statuses: vec![JobStatus::Unspecified as i32],
                ..jobs_request()
            },
        ),
        (
            "statuses",
            pb::ListJobsRequest {
                statuses: vec![JobStatus::Open as i32, 999],
                ..jobs_request()
            },
        ),
        (
            "executors",
            pb::ListJobsRequest {
                executors: vec![Executor::Unspecified as i32],
                ..jobs_request()
            },
        ),
        (
            "executors",
            pb::ListJobsRequest {
                executors: vec![999],
                ..jobs_request()
            },
        ),
        (
            "class",
            pb::ListJobsRequest {
                class: 99,
                ..jobs_request()
            },
        ),
        (
            "number",
            pb::ListJobsRequest {
                number: u64::MAX,
                ..jobs_request()
            },
        ),
        (
            "pull_number",
            pb::ListJobsRequest {
                pull_repository: "o/code".to_owned(),
                pull_number: i64::MAX as u64 + 1,
                ..jobs_request()
            },
        ),
    ];
    for (field, request) in cases {
        let metadata = assert_status(
            service.list_jobs(Request::new(request)).await,
            Code::InvalidArgument,
            "FILTER_INVALID",
        );
        assert_eq!(metadata.get("field").map(String::as_str), Some(field));
    }
}

/// A job id with the class, project, repository, number and pull it is served with.
type Placed = (
    u64,
    pb::JobClass,
    &'static str,
    &'static str,
    u64,
    Option<pb::PullRef>,
);

#[tokio::test]
async fn each_job_class_carries_its_repository_number_and_pull() {
    let mut pull = service_job(
        9,
        JobKind::ReconcilePull,
        Some(7),
        json!({ "repository": "O/Code" }),
    );
    pull.pull_phase = Some(PullPhase::Approved);
    let mut unread_pull = service_job(
        10,
        JobKind::ReconcilePull,
        Some(8),
        json!({ "repository": "o/code" }),
    );
    unread_pull.pull_phase = None;
    let mut built_in = item_job(17, stage(JobKind::BuiltinCall), 20);
    built_in.job.executor = Executor::Plane;
    let rows = [
        item_job(1, stage(JobKind::Analyse), 10),
        item_job(2, stage(JobKind::Push), 11),
        item_job(3, Kind::Interaction(InteractionKind::ApprovePlan), 12),
        item_job(4, stage(JobKind::Effect), 13),
        service_job(
            5,
            JobKind::Reconcile,
            Some(14),
            json!({ "repository": "O/R" }),
        ),
        service_job(
            6,
            JobKind::Replan,
            Some(15),
            json!({ "repository": "o/other" }),
        ),
        service_job(7, JobKind::Evaluate, Some(16), json!({})),
        service_job(8, JobKind::Sweep, None, json!({})),
        pull,
        unread_pull,
        service_job(11, JobKind::SweepCommit, None, json!({})),
        service_job(12, JobKind::Reconcile, Some(17), json!({})),
        service_job(13, JobKind::ReconcilePull, Some(9), json!({})),
        listed(
            queued(14, Kind::Job(JobKind::PruneAttempts), JobScope::Plane),
            None,
        ),
        item_job(15, stage(JobKind::AgentCall), 18),
        item_job(16, stage(JobKind::CommandCall), 19),
        built_in,
        service_job(
            18,
            JobKind::Effect,
            Some(21),
            json!({ "action": "sync_assignment" }),
        ),
        item_job(19, stage(JobKind::EventWait), 22),
    ];
    let service = jobs_service(FakeJobs::with(&[PROJECT], rows));
    let pull_ref = |number: u64, phase: pb::PullPhase| {
        Some(pb::PullRef {
            repository: "o/code".to_owned(),
            number,
            phase: phase as i32,
        })
    };
    let expected: Vec<Placed> = vec![
        (1, pb::JobClass::Stage, PROJECT, "o/r", 10, None),
        (2, pb::JobClass::Step, PROJECT, "o/r", 11, None),
        (3, pb::JobClass::Interaction, PROJECT, "o/r", 12, None),
        (4, pb::JobClass::Service, PROJECT, "o/r", 13, None),
        (5, pb::JobClass::Service, PROJECT, "o/r", 14, None),
        (6, pb::JobClass::Service, PROJECT, "o/other", 15, None),
        (7, pb::JobClass::Service, PROJECT, "o/r", 16, None),
        (8, pb::JobClass::Service, PROJECT, "", 0, None),
        (
            9,
            pb::JobClass::Service,
            PROJECT,
            "",
            0,
            pull_ref(7, pb::PullPhase::Approved),
        ),
        (
            10,
            pb::JobClass::Service,
            PROJECT,
            "",
            0,
            pull_ref(8, pb::PullPhase::Unspecified),
        ),
        (11, pb::JobClass::Service, PROJECT, "", 0, None),
        (12, pb::JobClass::Service, PROJECT, "", 0, None),
        (13, pb::JobClass::Service, PROJECT, "", 0, None),
        (14, pb::JobClass::Service, "", "", 0, None),
        (15, pb::JobClass::Step, PROJECT, "o/r", 18, None),
        (16, pb::JobClass::Step, PROJECT, "o/r", 19, None),
        (17, pb::JobClass::Step, PROJECT, "o/r", 20, None),
        (18, pb::JobClass::Service, PROJECT, "o/r", 21, None),
        (19, pb::JobClass::Step, PROJECT, "o/r", 22, None),
    ];
    for (id, class, project, repository, number, pull) in expected {
        let job = service
            .get_job(Request::new(pb::GetJobRequest {
                job: id.to_string(),
            }))
            .await
            .unwrap_or_else(|status| panic!("job {id}: {status:?}"))
            .into_inner();
        assert_eq!(
            (
                job.project.as_str(),
                job.repository.as_str(),
                job.number,
                job.pull
            ),
            (project, repository, number, pull),
            "job {id}"
        );
        let classed = filtered_jobs(
            &service,
            pb::ListJobsRequest {
                class: class as i32,
                ..jobs_request()
            },
        )
        .await;
        assert_eq!(
            classed.contains(&id),
            id != 14,
            "job {id} is a {class:?} job of the project"
        );
    }
}

#[tokio::test]
async fn the_number_filter_never_matches_a_reconcile_pull_job() {
    let service = jobs_service(FakeJobs::with(
        &[PROJECT],
        [
            service_job(
                1,
                JobKind::ReconcilePull,
                Some(7),
                json!({ "repository": "o/r" }),
            ),
            item_job(2, stage(JobKind::Plan), 8),
        ],
    ));
    let by_number = |number: u64| pb::ListJobsRequest {
        number,
        ..jobs_request()
    };
    assert!(filtered_jobs(&service, by_number(7)).await.is_empty());
    assert_eq!(filtered_jobs(&service, by_number(8)).await, [2]);
    assert_eq!(
        filtered_jobs(
            &service,
            pb::ListJobsRequest {
                repository: "o/r".to_owned(),
                ..jobs_request()
            },
        )
        .await,
        [2]
    );
    assert_eq!(
        filtered_jobs(
            &service,
            pb::ListJobsRequest {
                pull_repository: "o/r".to_owned(),
                pull_number: 7,
                ..jobs_request()
            },
        )
        .await,
        [1]
    );
}

#[tokio::test]
async fn get_job_serves_a_plane_wide_job() {
    let service = jobs_service(FakeJobs::with(
        &[PROJECT],
        [listed(
            queued(5, Kind::Job(JobKind::GithubStatusPoll), JobScope::Plane),
            None,
        )],
    ));
    let job = service
        .get_job(Request::new(pb::GetJobRequest {
            job: "5".to_owned(),
        }))
        .await
        .expect("a plane-wide job")
        .into_inner();
    assert_eq!(job.job, "5");
    assert_eq!(job.project, "");
    assert_eq!((job.repository.as_str(), job.number), ("", 0));
    assert_eq!(job.executor, Executor::Plane as i32);
    assert!(job.ready);
    let through_the_trait = pb::observe_service_server::ObserveService::get_job(
        &service,
        Request::new(pb::GetJobRequest {
            job: "5".to_owned(),
        }),
    )
    .await
    .expect("the generated trait forwards to the handler")
    .into_inner();
    assert_eq!(through_the_trait, job);
}

#[tokio::test]
async fn get_job_of_an_unknown_or_malformed_id_is_not_found() {
    let service = jobs_service(FakeJobs::with(
        &[PROJECT],
        [item_job(5, stage(JobKind::Plan), 10)],
    ));
    for id in [
        "6",
        "abc",
        "+5",
        "05",
        "-5",
        "",
        " 5",
        "9223372036854775808",
    ] {
        let metadata = assert_status(
            service
                .get_job(Request::new(pb::GetJobRequest { job: id.to_owned() }))
                .await,
            Code::NotFound,
            "JOB_NOT_FOUND",
        );
        assert_eq!(metadata.get("job").map(String::as_str), Some(id), "{id:?}");
    }
}

#[tokio::test]
async fn list_jobs_pages_and_refuses_foreign_tokens() {
    let jobs = FakeJobs::with(
        &[PROJECT],
        (1..=250).map(|id| item_job(id, stage(JobKind::Plan), id)),
    );
    let service = jobs_service(jobs.clone());
    let sized = |page_size: i32| pb::ListJobsRequest {
        page_size,
        ..jobs_request()
    };
    let first = list_jobs(&service, sized(0)).await;
    assert_eq!(first.jobs.len(), PAGE_SIZE_DEFAULT);
    assert_eq!(ids(&first)[0], 250);
    assert_eq!(
        list_jobs(&service, sized(1_000)).await.jobs.len(),
        PAGE_SIZE_MAX
    );
    assert_status(
        service.list_jobs(Request::new(sized(-1))).await,
        Code::InvalidArgument,
        "PAGE_SIZE_INVALID",
    );
    let mut seen = Vec::new();
    let mut token = String::new();
    let mut pages = 0;
    loop {
        let page = list_jobs(
            &service,
            pb::ListJobsRequest {
                page_size: 30,
                page_token: token.clone(),
                ..jobs_request()
            },
        )
        .await;
        seen.extend(ids(&page));
        pages += 1;
        if pages == 1 {
            // A job inserted while the client pages comes in front and is never served.
            jobs.push(item_job(1_000, stage(JobKind::Plan), 1_000));
        }
        if page.next_page_token.is_empty() {
            break;
        }
        token = page.next_page_token;
    }
    assert_eq!(seen, (1..=250).rev().collect::<Vec<_>>());
    let token = list_jobs(&service, sized(1)).await.next_page_token;
    assert_status(
        service
            .list_jobs(Request::new(pb::ListJobsRequest {
                ready: Some(true),
                page_token: token.clone(),
                ..jobs_request()
            }))
            .await,
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
    );
    let (dag, items) = self::service();
    seed(
        &dag,
        [insert(row(1, Some(100)), []), insert(row(2, Some(200)), [])],
    )
    .await;
    let foreign = list_items(
        &items,
        pb::ListItemsRequest {
            page_size: 1,
            ..items_request()
        },
    )
    .await
    .next_page_token;
    assert!(!foreign.is_empty(), "a ListItems token");
    for bad in [
        foreign,
        "%%%".to_owned(),
        with_cursor(&token, "j", json!(-1)),
    ] {
        assert_status(
            service
                .list_jobs(Request::new(pb::ListJobsRequest {
                    page_token: bad,
                    ..jobs_request()
                }))
                .await,
            Code::InvalidArgument,
            "PAGE_TOKEN_INVALID",
        );
    }
}

/// A console session id in its canonical text.
const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";

fn session() -> Holder {
    Holder::Session(ConsoleSessionId(SESSION.to_owned()))
}

/// A runner job `id` of `kind` for issue `issue`, blocked only by its `capacity` job, of
/// `priority`, open since `since`.
fn offered_row(id: u64, kind: JobKind, issue: u64, priority: i32, since: u64) -> DirectiveRow {
    let mut listed = item_job(id, Kind::Job(kind), issue);
    listed.job.priority = priority;
    listed.job.open_since = at(since);
    listed.blocked_by = vec![JobId((id + 10_000).to_string())];
    DirectiveRow {
        listed,
        capacity: Some(JobId((id + 10_000).to_string())),
        other_edges: 0,
        phase2_ready_at: None,
        item_started: false,
        home_runner: None,
        granted_at: None,
    }
}

/// `row` leased by `holder` under attempt `attempt`, epoch 4, granted at 9 000.
fn held_row(mut row: DirectiveRow, holder: Holder, attempt: &str) -> DirectiveRow {
    row.listed.job.status = JobStatus::Leased;
    row.listed.job.lease = Some(Lease {
        holder: holder.clone(),
        attempt: AttemptId(attempt.to_owned()),
        expires_at: at(NOW + 60),
    });
    row.listed.job.last_executor = Some(holder);
    row.listed.job.lease_epoch = LeaseEpoch(4);
    row.listed.blocked_by = Vec::new();
    row.capacity = None;
    row.granted_at = Some(at(9_000));
    row
}

fn directives_request() -> pb::ListDirectivesRequest {
    pb::ListDirectivesRequest {
        project: PROJECT.to_owned(),
        session: SESSION.to_owned(),
        ..pb::ListDirectivesRequest::default()
    }
}

async fn list_directives(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    request: pb::ListDirectivesRequest,
) -> pb::ListDirectivesResponse {
    service
        .list_directives(Request::new(request))
        .await
        .expect("a directive list")
        .into_inner()
}

/// Each directive's job id, state and rank.
fn served(response: &pb::ListDirectivesResponse) -> Vec<(u64, pb::DirectiveState, u32)> {
    response
        .directives
        .iter()
        .map(|directive| {
            (
                directive
                    .job
                    .as_ref()
                    .expect("a job")
                    .job
                    .parse()
                    .expect("a decimal id"),
                directive.state(),
                directive.rank,
            )
        })
        .collect()
}

/// The pending directives' order: a continuation, then the phase-1 stages by score and then
/// readiness, then the phase-2 entry; the session's held directives follow, by id.
fn ranked_rows() -> Vec<DirectiveRow> {
    let mut continuation = offered_row(1, JobKind::Review, 11, 0, 1_000);
    continuation.item_started = true;
    let entry = offered_row(2, JobKind::Implement, 12, 3, 1_000);
    let low = offered_row(3, JobKind::Plan, 13, 0, 1_000);
    let urgent_late = offered_row(4, JobKind::Analyse, 14, 3, 2_000);
    let urgent_early = offered_row(5, JobKind::Design, 15, 3, 1_500);
    let held_later = held_row(
        offered_row(9, JobKind::Plan, 19, 0, 1_000),
        session(),
        "a-9",
    );
    let held_first = held_row(
        offered_row(8, JobKind::Analyse, 18, 0, 1_000),
        session(),
        "a-8",
    );
    let foreign = held_row(
        offered_row(7, JobKind::Plan, 17, 0, 1_000),
        Holder::Session(ConsoleSessionId(
            "0193b6f0-7c3e-7a52-9c1d-000000000000".to_owned(),
        )),
        "a-7",
    );
    vec![
        entry,
        low,
        held_later,
        urgent_late,
        foreign,
        continuation,
        held_first,
        urgent_early,
    ]
}

#[tokio::test]
async fn pending_directives_go_in_claim_order_then_the_sessions_held_ones() {
    let service = jobs_service(FakeJobs::with_directives(ranked_rows()));
    let response = list_directives(&service, directives_request()).await;
    use pb::DirectiveState::{Held, Pending};
    assert_eq!(
        served(&response),
        [
            (1, Pending, 1),
            (5, Pending, 2),
            (4, Pending, 3),
            (3, Pending, 4),
            (2, Pending, 5),
            (8, Held, 0),
            (9, Held, 0),
        ]
    );
    assert!(response.next_page_token.is_empty());
    let pending = &response.directives[0];
    assert_eq!(pending.url, "https://github.com/o/r/issues/11");
    assert_eq!(pending.attempt, "");
    assert_eq!(pending.lease_epoch, 0);
    assert_eq!(pending.granted_at, None);
    assert_eq!(pending.model, "");
    let held = &response.directives[5];
    assert_eq!(held.attempt, "a-8");
    assert_eq!(held.lease_epoch, 4);
    assert_eq!(held.granted_at, Some(Timestamp::from(at(9_000))));
    assert_eq!(
        held.job.as_ref().map(|job| job.lease_holder.as_str()),
        Some(format!("session:{SESSION}").as_str())
    );
    assert!(
        response
            .directives
            .iter()
            .all(|directive| !directive.continued)
    );

    let only_held = list_directives(
        &service,
        pb::ListDirectivesRequest {
            states: vec![Held as i32],
            ..directives_request()
        },
    )
    .await;
    assert_eq!(served(&only_held), [(8, Held, 0), (9, Held, 0)]);
    let no_session = list_directives(
        &service,
        pb::ListDirectivesRequest {
            session: String::new(),
            ..directives_request()
        },
    )
    .await;
    assert_eq!(
        served(&no_session).len(),
        5,
        "no held directive without a session"
    );
}

#[tokio::test]
async fn a_session_matches_in_its_canonical_text_and_must_be_a_uuid() {
    let service = jobs_service(FakeJobs::with_directives(ranked_rows()));
    for form in [
        SESSION.to_uppercase(),
        format!("{{{SESSION}}}"),
        SESSION.replace('-', ""),
    ] {
        let response = list_directives(
            &service,
            pb::ListDirectivesRequest {
                session: form.clone(),
                states: vec![pb::DirectiveState::Held as i32],
                ..directives_request()
            },
        )
        .await;
        assert_eq!(
            served(&response),
            [
                (8, pb::DirectiveState::Held, 0),
                (9, pb::DirectiveState::Held, 0)
            ],
            "{form}"
        );
    }
    for bad in ["not-a-uuid", "session:0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d"] {
        let metadata = assert_status(
            service
                .list_directives(Request::new(pb::ListDirectivesRequest {
                    session: bad.to_owned(),
                    ..directives_request()
                }))
                .await,
            Code::InvalidArgument,
            "FILTER_INVALID",
        );
        assert_eq!(metadata.get("field").map(String::as_str), Some("session"));
    }
    assert_status(
        service
            .list_directives(Request::new(pb::ListDirectivesRequest {
                states: vec![pb::DirectiveState::Unspecified as i32],
                ..directives_request()
            }))
            .await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
    assert_status(
        service
            .list_directives(Request::new(pb::ListDirectivesRequest {
                project: "nowhere".to_owned(),
                ..directives_request()
            }))
            .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    );
}

#[tokio::test]
async fn the_offer_rule_leaves_out_what_a_session_cannot_take() {
    let mut paused = offered_row(1, JobKind::Plan, 11, 0, 1_000);
    paused.listed.paused = true;
    let mut waiting = offered_row(2, JobKind::Plan, 12, 0, 1_000);
    waiting.listed.job.not_before = at(NOW + 1);
    let mut refused = offered_row(3, JobKind::Plan, 13, 0, 1_000);
    refused.listed.job.refused_at = Some(at(5_000));
    let mut exhausted = offered_row(4, JobKind::Plan, 14, 0, 1_000);
    exhausted.listed.job.status = JobStatus::Failed;
    exhausted.listed.job.attempts = 3;
    let mut probes = offered_row(5, JobKind::Plan, 15, 0, 1_000);
    probes.listed.job.requirements = json!({ "probes": ["gpu"] });
    let mut codex = offered_row(6, JobKind::Plan, 16, 0, 1_000);
    codex.listed.job.requirements = json!({ "harness": "codex" });
    let mut blocked = offered_row(7, JobKind::Plan, 17, 0, 1_000);
    blocked.other_edges = 1;
    let mut uncapped = offered_row(8, JobKind::Plan, 18, 0, 1_000);
    uncapped.capacity = None;
    let mut model = offered_row(9, JobKind::Plan, 19, 0, 1_000);
    model.listed.job.requirements = json!({ "harness": "claude", "model": "opus" });
    let service = jobs_service(FakeJobs::with_directives([
        paused, waiting, refused, exhausted, probes, codex, blocked, uncapped, model,
    ]));
    let response = list_directives(&service, directives_request()).await;
    assert_eq!(served(&response), [(9, pb::DirectiveState::Pending, 1)]);
    assert_eq!(response.directives[0].model, "opus");
}

#[tokio::test]
async fn directives_page_by_rank_then_by_job() {
    let mut rows: Vec<DirectiveRow> = (1..=5)
        .map(|id| offered_row(id, JobKind::Plan, id, 0, 1_000 + id))
        .collect();
    rows.extend((6..=8).map(|id| {
        held_row(
            offered_row(id, JobKind::Plan, id, 0, 1_000),
            session(),
            &format!("a-{id}"),
        )
    }));
    let service = jobs_service(FakeJobs::with_directives(rows));
    let mut seen = Vec::new();
    let mut token = String::new();
    let mut pages = 0;
    loop {
        let page = list_directives(
            &service,
            pb::ListDirectivesRequest {
                page_size: 3,
                page_token: token.clone(),
                ..directives_request()
            },
        )
        .await;
        seen.extend(served(&page));
        pages += 1;
        if page.next_page_token.is_empty() {
            break;
        }
        token = page.next_page_token;
    }
    use pb::DirectiveState::{Held, Pending};
    assert_eq!(pages, 3);
    assert_eq!(
        seen,
        [
            (1, Pending, 1),
            (2, Pending, 2),
            (3, Pending, 3),
            (4, Pending, 4),
            (5, Pending, 5),
            (6, Held, 0),
            (7, Held, 0),
            (8, Held, 0),
        ]
    );
    let first = list_directives(
        &service,
        pb::ListDirectivesRequest {
            page_size: 1,
            ..directives_request()
        },
    )
    .await;
    assert_status(
        service
            .list_directives(Request::new(pb::ListDirectivesRequest {
                session: String::new(),
                page_token: first.next_page_token,
                ..directives_request()
            }))
            .await,
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
    );
}

#[tokio::test]
async fn a_stage_run_held_by_a_session_serves_no_runner() {
    let jobs = FakeJobs::with(&[PROJECT], []);
    jobs.runs.lock().unwrap().push(RunRow {
        attempt: AttemptId("a-1".to_owned()),
        job: JobId("1".to_owned()),
        project: ProjectId(PROJECT.to_owned()),
        item: Some(IssueNumber(7)),
        kind: JobKind::Plan,
        holder: session(),
        started_at: at(9_000),
        ended: None,
    });
    let service = jobs_service(jobs);
    let runs = service
        .list_stage_runs(Request::new(pb::ListStageRunsRequest {
            project: PROJECT.to_owned(),
            ..pb::ListStageRunsRequest::default()
        }))
        .await
        .expect("a stage-run list")
        .into_inner();
    assert_eq!(runs.stage_runs.len(), 1);
    assert_eq!(runs.stage_runs[0].attempt, "a-1");
    assert_eq!(runs.stage_runs[0].runner, "");
}

/// Pages one directive list `page_size` at a time, calling `between` after each page with the
/// store, and gives every directive served.
async fn page_through(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    jobs: &FakeJobs,
    page_size: i32,
    mut between: impl FnMut(&FakeJobs, usize),
) -> Vec<(u64, pb::DirectiveState, u32)> {
    let mut seen = Vec::new();
    let mut token = String::new();
    for page_number in 1.. {
        let page = list_directives(
            service,
            pb::ListDirectivesRequest {
                page_size,
                page_token: token.clone(),
                ..directives_request()
            },
        )
        .await;
        seen.extend(served(&page));
        between(jobs, page_number);
        if page.next_page_token.is_empty() {
            break;
        }
        token = page.next_page_token;
    }
    seen
}

/// Leases job `id` of the store to another runner, as a take between pages would.
fn take_between(jobs: &FakeJobs, id: u64) {
    let mut rows = jobs.directives.lock().unwrap();
    let row = rows
        .iter_mut()
        .find(|row| row.listed.job.id.0 == id.to_string())
        .expect("the row");
    *row = held_row(
        row.clone(),
        Holder::Runner(RunnerId("r1".to_owned())),
        "a-r",
    );
}

#[tokio::test]
async fn a_directive_taken_between_pages_skips_no_other() {
    use pb::DirectiveState::Pending;
    let rows = || -> Vec<DirectiveRow> {
        (1..=5)
            .map(|id| offered_row(id, JobKind::Plan, id, 0, 1_000 + id))
            .collect()
    };
    // An earlier-ranked directive is taken after the first page.
    let jobs = FakeJobs::with_directives(rows());
    let service = jobs_service(jobs.clone());
    let seen = page_through(&service, &jobs, 2, |jobs, page| {
        if page == 1 {
            take_between(jobs, 1);
        }
    })
    .await;
    assert_eq!(
        seen,
        [
            (1, Pending, 1),
            (2, Pending, 2),
            (3, Pending, 2),
            (4, Pending, 3),
            (5, Pending, 4),
        ],
        "3 is served at its new rank, not skipped"
    );
    // The cursor's own directive is taken after the first page.
    let jobs = FakeJobs::with_directives(rows());
    let service = jobs_service(jobs.clone());
    let seen = page_through(&service, &jobs, 2, |jobs, page| {
        if page == 1 {
            take_between(jobs, 2);
        }
    })
    .await;
    assert_eq!(
        seen,
        [
            (1, Pending, 1),
            (2, Pending, 2),
            (3, Pending, 2),
            (4, Pending, 3),
            (5, Pending, 4),
        ],
        "the page resumes from the cursor's rank"
    );
}

/// Open drift of `role` whose field went missing at `seconds`.
fn open_drift(role: &str, seconds: u64) -> OpenDrift {
    OpenDrift {
        tracker: "issues".to_owned(),
        role: role.to_owned(),
        config_sha256: "a".repeat(64),
        checked_at: None,
        entry: DriftEntry {
            finding: FieldFinding::FieldMissing,
            option: None,
            issue: None,
            issues: Vec::new(),
            since_revision: 1,
            reported_at: at(1),
            opened_at: at(seconds),
            cleared_at: None,
        },
    }
}

/// Outage `id`, begun at `seconds`.
fn open_outage(id: i64, seconds: u64) -> OpenOutage {
    OpenOutage {
        id,
        component: format!("Component {id}"),
        began_at: at(seconds),
        status: Some("major_outage".to_owned()),
        status_since: Some(at(seconds)),
        last_polled_at: at(NOW),
        unreachable_since: None,
    }
}

/// A service whose store has `drift` and `outages` open for [`PROJECT`].
fn warnings_service(
    drift: impl IntoIterator<Item = OpenDrift>,
    outages: impl IntoIterator<Item = OpenOutage>,
) -> ObserveService<MemoryItemDag, FakeJobs> {
    let jobs = FakeJobs::with(&[PROJECT], []);
    *jobs.warnings.lock().unwrap() = OpenWarnings {
        known: true,
        drift: drift.into_iter().collect(),
        outages: outages.into_iter().collect(),
    };
    jobs_service(jobs)
}

fn warnings_request() -> pb::ListWarningsRequest {
    pb::ListWarningsRequest {
        project: PROJECT.to_owned(),
        ..Default::default()
    }
}

async fn list_warnings(
    service: &ObserveService<MemoryItemDag, FakeJobs>,
    request: pb::ListWarningsRequest,
) -> Result<pb::ListWarningsResponse, Status> {
    service
        .list_warnings(Request::new(request))
        .await
        .map(tonic::Response::into_inner)
}

/// What each warning listed is about: its role, or its outage's component.
fn subjects(response: &pb::ListWarningsResponse) -> Vec<String> {
    response
        .warnings
        .iter()
        .map(|warning| match &warning.details {
            Some(pb::warning::Details::FieldDrift(drift)) => drift.role.clone(),
            Some(pb::warning::Details::GithubOutage(outage)) => outage.component.clone(),
            None => panic!("{warning:?} has no details"),
        })
        .collect()
}

#[tokio::test]
async fn warnings_go_newest_first_then_by_id_bytewise() {
    let service = warnings_service(
        [open_drift("size", 300), open_drift("priority", 100)],
        [
            open_outage(9, 200),
            open_outage(10, 200),
            open_outage(2, 300),
        ],
    );
    let response = list_warnings(&service, warnings_request()).await.unwrap();
    // Of equal times, `field_drift:` sorts before `github_outage:`, and 10 before 9.
    assert_eq!(
        subjects(&response),
        [
            "size",
            "Component 2",
            "Component 10",
            "Component 9",
            "priority"
        ]
    );
    assert!(response.next_page_token.is_empty());
    let ids: BTreeSet<&str> = response.warnings.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids.len(), 5, "each warning has an id of its own");
    assert_eq!(response.warnings[2].id, "github_outage:10");
}

#[tokio::test]
async fn each_list_warnings_filter_narrows() {
    use pb::WarningKind::{FieldDrift, GithubOutage};
    let service = warnings_service([open_drift("size", 1)], [open_outage(1, 2)]);
    for (kinds, plane_wide, expected) in [
        (vec![], None, &["Component 1", "size"][..]),
        (vec![FieldDrift], None, &["size"][..]),
        (vec![GithubOutage], None, &["Component 1"][..]),
        (
            vec![GithubOutage, FieldDrift, GithubOutage],
            None,
            &["Component 1", "size"][..],
        ),
        (vec![], Some(true), &["Component 1"][..]),
        (vec![], Some(false), &["size"][..]),
        (vec![FieldDrift], Some(true), &[][..]),
        (vec![GithubOutage], Some(true), &["Component 1"][..]),
    ] {
        let request = pb::ListWarningsRequest {
            kinds: kinds.iter().map(|kind| *kind as i32).collect(),
            plane_wide,
            ..warnings_request()
        };
        let response = list_warnings(&service, request).await.unwrap();
        assert_eq!(subjects(&response), expected, "{kinds:?} {plane_wide:?}");
    }
}

#[tokio::test]
async fn warnings_page_across_the_kinds() {
    let service = warnings_service(
        [open_drift("size", 30), open_drift("priority", 10)],
        [open_outage(1, 20), open_outage(2, 10)],
    );
    let page = |page_token: String, kinds: Vec<i32>| pb::ListWarningsRequest {
        page_size: 1,
        page_token,
        kinds,
        ..warnings_request()
    };
    let mut seen = Vec::new();
    let mut token = String::new();
    loop {
        let response = list_warnings(&service, page(token, Vec::new()))
            .await
            .unwrap();
        assert_eq!(response.warnings.len(), 1);
        seen.extend(subjects(&response));
        token = response.next_page_token;
        if token.is_empty() {
            break;
        }
    }
    assert_eq!(seen, ["size", "Component 1", "priority", "Component 2"]);
    // A token is bound to its read, project and filters.
    let first = list_warnings(&service, page(String::new(), Vec::new()))
        .await
        .unwrap()
        .next_page_token;
    let kinds = vec![pb::WarningKind::GithubOutage as i32];
    assert_status(
        list_warnings(&service, page(first.clone(), kinds)).await,
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
    );
    let jobs = service
        .list_jobs(Request::new(pb::ListJobsRequest {
            page_token: first,
            ..jobs_request()
        }))
        .await;
    assert_status(jobs, Code::InvalidArgument, "PAGE_TOKEN_INVALID");
}

#[tokio::test]
async fn a_warnings_page_holds_at_most_200() {
    let service = warnings_service([], (0..=200).map(|id| open_outage(id, 1)));
    for (page_size, listed) in [(0, PAGE_SIZE_DEFAULT), (1_000, PAGE_SIZE_MAX)] {
        let request = pb::ListWarningsRequest {
            page_size,
            ..warnings_request()
        };
        let response = list_warnings(&service, request).await.unwrap();
        assert_eq!(response.warnings.len(), listed);
        assert!(!response.next_page_token.is_empty());
    }
}

#[tokio::test]
async fn a_malformed_warnings_request_is_refused() {
    let service = warnings_service([], [open_outage(1, 1)]);
    for kind in [pb::WarningKind::Unspecified as i32, 99] {
        let request = pb::ListWarningsRequest {
            kinds: vec![kind],
            ..warnings_request()
        };
        let metadata = assert_status(
            list_warnings(&service, request).await,
            Code::InvalidArgument,
            "FILTER_INVALID",
        );
        assert_eq!(metadata["field"], "kinds");
    }
    let request = pb::ListWarningsRequest {
        page_size: -1,
        ..warnings_request()
    };
    assert_status(
        list_warnings(&service, request).await,
        Code::InvalidArgument,
        "PAGE_SIZE_INVALID",
    );
    let request = pb::ListWarningsRequest {
        page_token: "nope".to_owned(),
        ..warnings_request()
    };
    assert_status(
        list_warnings(&service, request).await,
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
    );
    let request = pb::ListWarningsRequest {
        project: "elsewhere".to_owned(),
        ..Default::default()
    };
    let metadata = assert_status(
        list_warnings(&service, request).await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    );
    assert_eq!(metadata["project"], "elsewhere");
}
