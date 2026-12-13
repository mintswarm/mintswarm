//! `ObserveService`'s project, item and pull reads over a seeded `MemoryItemDag`: the order and
//! rows of `ListItems` and each of its filters, the views of `GetItem`, the item fields, paging
//! and page tokens, `NOT_FOUND` for unknown resources, the filters of `ListPulls`, and URLs on
//! the configured git host.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use mintswarm_config::{ActionTable, Trust, TrustMatch};
use mintswarm_core::item_dag::{
    Bookkeeping, ItemDag, ItemWrite, LockedItems, Mark, MemoryItemDag, ProjectView, PullWrite,
    TrackedItems,
};
use mintswarm_core::observe::{ERROR_DOMAIN, ObserveService, PAGE_SIZE_DEFAULT, PAGE_SIZE_MAX};
use mintswarm_core::testing::item_dag::{PROJECT, full_row, key, project_view};
use mintswarm_core::watch::{AdmissionSettings, ComponentLabels, ProjectAdmission};
use mintswarm_domain::hosting::{GitHost, Host};
use mintswarm_domain::ids::{PrNumber, ProjectId, RevId};
use mintswarm_domain::item_dag::pull::{PullFacts, PullKey, PullRow, PullRowWrite, PullState};
use mintswarm_domain::item_dag::{Edge, EdgeKind, ItemKey, ItemRow, ItemState, NodeKind, RowWrite};
use mintswarm_domain::tracker::{Assignee, Kinds, Login};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::prost_types::Timestamp;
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

/// The project's admission settings, with `tracker.components` as `component:{name}`.
fn settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust {
            labels: Vec::new(),
            authors: vec![Login("zmij".to_owned())],
            r#match: TrustMatch::Any,
        },
        kinds: Kinds::issue_types([]),
        grace: Duration::from_secs(600),
        state: None,
        short_title: None,
        actions: ActionTable::default(),
        components: ComponentLabels::parse("component:{name}"),
        commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
    }
}

/// The store with the project, and the service over it on `github.com`.
fn service() -> (MemoryItemDag, ObserveService<MemoryItemDag>) {
    service_on(GitHost::default())
}

fn service_on(git: GitHost) -> (MemoryItemDag, ObserveService<MemoryItemDag>) {
    let dag = MemoryItemDag::new().with_project(project_view());
    let admission = ProjectAdmission::default();
    admission.set(&ProjectId(PROJECT.to_owned()), settings());
    (dag.clone(), ObserveService::new(dag, admission, git))
}

fn items_request() -> pb::ListItemsRequest {
    pb::ListItemsRequest {
        project: PROJECT.to_owned(),
        ..Default::default()
    }
}

async fn list_items(
    service: &ObserveService<MemoryItemDag>,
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
    service: &ObserveService<MemoryItemDag>,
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
    service: &ObserveService<MemoryItemDag>,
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
    service: &ObserveService<MemoryItemDag>,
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
        let service = ObserveService::new(other, ProjectAdmission::default(), GitHost::default());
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
    let service = ObserveService::new(dag, ProjectAdmission::default(), GitHost::default());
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
    let service = ObserveService::new(dag, ProjectAdmission::default(), GitHost::default());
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
