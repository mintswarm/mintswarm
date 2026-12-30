//! `IntakeService`'s `SearchTickets` over `PgJobQueue` on a real database: a query answers the
//! full rows of the project's tracker repository whose title or short title holds it, whatever
//! the case, and never a stub or a row of another repository; the kind, state, open and
//! components filters combine with AND and their values with OR; components are compared
//! exactly under the project's label pattern, only for names its config has, and need its
//! settings only when given; paging serves every match once, rows without an update time
//! included, while rows are inserted between pages; and a foreign or malformed token, an unknown
//! project and a malformed request are refused with their reasons.
//!
//! Every test sets up its own database. Runs only with `--features pg-tests` and a local Postgres
//! or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::intake::{IntakeService, KeeperFilers};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{AdmissionSettings, ComponentLabels, ProjectActions, ProjectAdmission};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::tracker::{IssueType, Kinds};
use mintswarm_github::RetryPolicy;
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::prost_types::Timestamp;
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

/// The project whose settings are loaded, with the label pattern `component:{name}`.
const PROJECT: &str = "p";
/// Its tracker repository, in lower case as the DAG keys it.
const REPO: &str = "o/p";
/// A project whose settings never load.
const UNLOADED: &str = "unloaded";
/// A project whose components are kept in a field, so its labels name none.
const BARE: &str = "bare";
/// A project with a bare `{name}` template and `svc:station` for its component `station`.
const MIXED: &str = "mixed";

/// The settings of a project, with the `tracker.components` block `block`, `None` for field mode,
/// and the components `core`, `docs` and `station`.
fn settings(block: Option<serde_json::Value>) -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust::default(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([
            (IssueType::Design, "Design".to_owned()),
            (IssueType::Plan, "Plan".to_owned()),
            (IssueType::Implementation, "Task".to_owned()),
        ])
        .with_idea("Idea".to_owned()),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        short_title: None,
        actions: ProjectActions::default(),
        components: Some(ComponentLabels::from_block(block.as_ref()).expect("the block resolves")),
        component_names: BTreeSet::from(["core", "docs", "station"].map(str::to_owned)),
        settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
    }
}

/// A migrated database holding [`PROJECT`], [`UNLOADED`] and [`BARE`], each with the decision
/// tracker `O/<project>`, the service with the settings of [`PROJECT`] and [`BARE`], and an
/// admin connection.
async fn setup() -> (TestDatabase, IntakeService, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    for project in [PROJECT, UNLOADED, BARE, MIXED] {
        admin
            .batch_execute(&format!(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version, decision_tracker) \
                 VALUES ('{project}', '{project}', 1, 1, 'issues'); \
                 INSERT INTO mintswarm.project_trackers \
                 (project_id, tracker_key, kind, locator, role, mapping) \
                 VALUES ('{project}', 'issues', 'github', 'O/{project}', 'tracking', 'default');"
            ))
            .await
            .expect("the projects are written");
    }
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let admission = ProjectAdmission::default();
    admission.set(
        &ProjectId(PROJECT.to_owned()),
        settings(Some(
            serde_json::json!({ "source": "labels", "label": "component:{name}" }),
        )),
    );
    admission.record_verdict(&ProjectId(PROJECT.to_owned()), ProbeVerdict::Passed);
    admission.set(&ProjectId(BARE.to_owned()), settings(None));
    admission.record_verdict(&ProjectId(BARE.to_owned()), ProbeVerdict::Passed);
    admission.set(
        &ProjectId(MIXED.to_owned()),
        settings(Some(serde_json::json!({
            "source": "labels",
            "label": "{name}",
            "labels": { "station": "svc:station" },
        }))),
    );
    admission.record_verdict(&ProjectId(MIXED.to_owned()), ProbeVerdict::Passed);
    (
        db,
        IntakeService::new(
            PgJobQueue::new(pool),
            admission,
            GitHost::default(),
            KeeperFilers::new(
                "http://127.0.0.1:9",
                RetryPolicy::default(),
                BTreeMap::new(),
            ),
        ),
        admin,
    )
}

/// A DAG row to write.
#[derive(Clone, Debug, Default)]
struct Node {
    project: &'static str,
    repository: &'static str,
    issue: i64,
    stub: bool,
    state: &'static str,
    kind: Option<&'static str>,
    title: Option<&'static str>,
    short_title: Option<&'static str>,
    msw_state: Option<&'static str>,
    labels: &'static [&'static str],
    /// `tracker_updated_at` in seconds after [`base`]; `None` for no time.
    updated: Option<i64>,
}

/// The time the rows' update times count from.
fn base() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// When `msw_state` last changed on every row that has one.
fn since() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_micros(1_790_000_000_123_456)
}

/// A full open row of [`PROJECT`] in [`REPO`].
fn node(issue: i64) -> Node {
    Node {
        project: PROJECT,
        repository: REPO,
        issue,
        state: "open",
        ..Node::default()
    }
}

async fn write(admin: &Client, nodes: &[Node]) {
    for node in nodes {
        let updated = node.updated.map(|seconds| {
            let offset = Duration::from_secs(seconds.unsigned_abs());
            if seconds < 0 {
                base() - offset
            } else {
                base() + offset
            }
        });
        let labels: Vec<&str> = node.labels.to_vec();
        let since = node.msw_state.map(|_| since());
        admin
            .execute(
                "INSERT INTO mintswarm.item_dag_nodes (project_id, repository, issue, depth, \
                 state, kind, title, short_title, msw_state, msw_state_since, labels, \
                 tracker_updated_at, row_version) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 1)",
                &[
                    &node.project,
                    &node.repository,
                    &node.issue,
                    &if node.stub { "stub" } else { "full" },
                    &node.state,
                    &node.kind,
                    &node.title,
                    &node.short_title,
                    &node.msw_state,
                    &since,
                    &labels,
                    &updated,
                ],
            )
            .await
            .expect("the DAG row is written");
    }
}

/// The rows of the query and filter tests, in [`REPO`] unless noted, newest the highest issue:
///
/// | issue | depth | state | kind | title | short title | msw-state | labels |
/// | --- | --- | --- | --- | --- | --- | --- | --- |
/// | 1 | full | open | implementation | Search the Tickets | search | queued | component:core, bug |
/// | 2 | full | closed | plan | Привет мир | | done | component:docs |
/// | 3 | full | unknown | design | Äpfel zählen | | queued | component:core, component:docs |
/// | 4 | full | open | | plain | ΣΑΣ σημείωση | | |
/// | 5 | stub | open | | Search stub | | | |
/// | 6 | full | gone | implementation | | | | component:Core |
/// | 7 (`o/other`) | full | open | implementation | Search elsewhere | | queued | component:core |
async fn seed(admin: &Client) {
    write(
        admin,
        &[
            Node {
                kind: Some("implementation"),
                title: Some("Search the Tickets"),
                short_title: Some("search"),
                msw_state: Some("queued"),
                labels: &["component:core", "bug"],
                updated: Some(1),
                ..node(1)
            },
            Node {
                state: "closed",
                kind: Some("plan"),
                title: Some("Привет мир"),
                msw_state: Some("done"),
                labels: &["component:docs"],
                updated: Some(2),
                ..node(2)
            },
            Node {
                state: "unknown",
                kind: Some("design"),
                title: Some("Äpfel zählen"),
                msw_state: Some("queued"),
                labels: &["component:core", "component:docs"],
                updated: Some(3),
                ..node(3)
            },
            Node {
                title: Some("plain"),
                short_title: Some("ΣΑΣ σημείωση"),
                updated: Some(4),
                ..node(4)
            },
            Node {
                stub: true,
                title: Some("Search stub"),
                updated: Some(5),
                ..node(5)
            },
            Node {
                state: "gone",
                kind: Some("implementation"),
                labels: &["component:Core"],
                updated: Some(6),
                ..node(6)
            },
            Node {
                repository: "o/other",
                kind: Some("implementation"),
                title: Some("Search elsewhere"),
                msw_state: Some("queued"),
                labels: &["component:core"],
                updated: Some(7),
                ..node(7)
            },
        ],
    )
    .await;
}

/// A search of `project` for `query`.
fn search(project: &str, query: &str) -> pb::SearchTicketsRequest {
    pb::SearchTicketsRequest {
        parent: format!("projects/{project}"),
        query: query.to_owned(),
        ..pb::SearchTicketsRequest::default()
    }
}

async fn answer(
    service: &IntakeService,
    request: &pb::SearchTicketsRequest,
) -> Result<pb::SearchTicketsResponse, Status> {
    service
        .search_tickets(Request::new(request.clone()))
        .await
        .map(tonic::Response::into_inner)
}

/// The numbers of the tickets `request` answers on its first page.
async fn numbers(service: &IntakeService, request: &pb::SearchTicketsRequest) -> Vec<u64> {
    answer(service, request)
        .await
        .expect("the search is answered")
        .tickets
        .iter()
        .map(|ticket| ticket.number)
        .collect()
}

/// A refusal's code, reason and `field`, empty when it names none.
fn refusal(status: &Status) -> (Code, String, String) {
    let info = status.get_details_error_info().expect("an ErrorInfo");
    (
        status.code(),
        info.reason,
        info.metadata.get("field").cloned().unwrap_or_default(),
    )
}

async fn refused(
    service: &IntakeService,
    request: &pb::SearchTicketsRequest,
) -> (Code, String, String) {
    refusal(
        &answer(service, request)
            .await
            .expect_err("the search is refused"),
    )
}

fn reason(code: Code, reason: &str, field: &str) -> (Code, String, String) {
    (code, reason.to_owned(), field.to_owned())
}

fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[tokio::test]
async fn a_query_answers_full_rows_by_title_or_short_title_whatever_the_case() {
    let (_db, service, admin) = setup().await;
    seed(&admin).await;

    for (query, expected) in [
        ("search the tickets", vec![1]),
        ("SEARCH", vec![1]),
        ("привет", vec![2]),
        ("ПРИВЕТ МИР", vec![2]),
        ("äPFEL ZÄHLEN", vec![3]),
        ("σας", vec![4]),
        ("ΣΗΜΕΊΩΣΗ", vec![4]),
        ("PLAIN", vec![4]),
        ("nowhere", vec![]),
        ("", vec![6, 4, 3, 2, 1]),
    ] {
        assert_eq!(
            numbers(&service, &search(PROJECT, query)).await,
            expected,
            "{query}"
        );
    }

    let answered = answer(&service, &search(PROJECT, "TICKETS"))
        .await
        .expect("the search is answered");
    assert_eq!(answered.next_page_token, "");
    assert_eq!(
        answered.tickets,
        [pb::Ticket {
            number: 1,
            kind: pb::ItemKind::Implementation as i32,
            open_state: pb::ItemState::Open as i32,
            state: Some(pb::LifecycleState {
                value: "queued".to_owned(),
                source: pb::StateSource::Tracker as i32,
                since: Some(Timestamp::from(since())),
            }),
            title: Some(mintswarm_core::watch::untrusted("Search the Tickets")),
            short_title: "search".to_owned(),
            components: texts(&["core"]),
            url: "https://github.com/o/p/issues/1".to_owned(),
        }]
    );

    let all = answer(&service, &search(PROJECT, ""))
        .await
        .expect("the search is answered");
    let untitled = all
        .tickets
        .iter()
        .find(|ticket| ticket.number == 6)
        .expect("the untitled row");
    assert_eq!(
        untitled,
        &pb::Ticket {
            number: 6,
            kind: pb::ItemKind::Implementation as i32,
            open_state: pb::ItemState::Gone as i32,
            state: Some(pb::LifecycleState {
                value: String::new(),
                source: pb::StateSource::Tracker as i32,
                since: None,
            }),
            title: None,
            short_title: String::new(),
            components: texts(&["core"]),
            url: "https://github.com/o/p/issues/6".to_owned(),
        },
        "a row without tracker fields answers none"
    );
    let plain = all
        .tickets
        .iter()
        .find(|ticket| ticket.number == 4)
        .expect("the plain row");
    assert_eq!(plain.kind, pb::ItemKind::Unspecified as i32);
    assert!(plain.components.is_empty());
}

#[tokio::test]
async fn filters_combine_with_and_and_values_with_or() {
    let (_db, service, admin) = setup().await;
    seed(&admin).await;
    use pb::ItemKind::{Design, Implementation, Plan};
    let filtered =
        |kinds: &[pb::ItemKind], states: &[&str], open: Option<bool>, components: &[&str]| {
            pb::SearchTicketsRequest {
                kinds: kinds.iter().map(|kind| *kind as i32).collect(),
                states: texts(states),
                open,
                components: texts(components),
                ..search(PROJECT, "")
            }
        };
    for (what, request, expected) in [
        (
            "one kind",
            filtered(&[Implementation], &[], None, &[]),
            vec![6, 1],
        ),
        (
            "two kinds",
            filtered(&[Implementation, Plan], &[], None, &[]),
            vec![6, 2, 1],
        ),
        (
            "one state",
            filtered(&[], &["queued"], None, &[]),
            vec![3, 1],
        ),
        (
            "two states",
            filtered(&[], &["queued", "done"], None, &[]),
            vec![3, 2, 1],
        ),
        (
            "an unknown state",
            filtered(&[], &["nope"], None, &[]),
            vec![],
        ),
        ("open", filtered(&[], &[], Some(true), &[]), vec![4, 3, 1]),
        ("not open", filtered(&[], &[], Some(false), &[]), vec![6, 2]),
        (
            "one component",
            filtered(&[], &[], None, &["core"]),
            vec![3, 1],
        ),
        (
            "two components",
            filtered(&[], &[], None, &["core", "docs"]),
            vec![3, 2, 1],
        ),
        (
            "kinds and a state",
            filtered(&[Implementation, Design], &["queued"], None, &[]),
            vec![3, 1],
        ),
        (
            "kinds, a state and a component",
            filtered(&[Implementation, Design], &["queued"], None, &["docs"]),
            vec![3],
        ),
        (
            "kinds, a state, a component and not open",
            filtered(
                &[Implementation, Design],
                &["queued"],
                Some(false),
                &["docs"],
            ),
            vec![],
        ),
        (
            "a kind and open",
            filtered(&[Implementation], &[], Some(true), &[]),
            vec![1],
        ),
    ] {
        assert_eq!(numbers(&service, &request).await, expected, "{what}");
    }
    let query_and_kind = pb::SearchTicketsRequest {
        kinds: vec![Plan as i32],
        ..search(PROJECT, "search")
    };
    assert_eq!(numbers(&service, &query_and_kind).await, Vec::<u64>::new());
    let query_and_component = pb::SearchTicketsRequest {
        components: texts(&["core"]),
        ..search(PROJECT, "e")
    };
    assert_eq!(numbers(&service, &query_and_component).await, vec![3, 1]);
}

#[tokio::test]
async fn components_match_exactly_need_the_settings_only_when_given_and_match_nothing_in_field_mode()
 {
    let (_db, service, admin) = setup().await;
    seed(&admin).await;
    let components = |project: &str, names: &[&str]| pb::SearchTicketsRequest {
        components: texts(names),
        ..search(project, "")
    };
    for (names, expected) in [
        (&["core"][..], vec![3, 1]),
        (&["Core"][..], vec![]),
        (&["CORE"][..], vec![]),
        (&["nope"][..], vec![]),
        (&[""][..], vec![]),
        (&["", "docs"][..], vec![3, 2]),
    ] {
        assert_eq!(
            numbers(&service, &components(PROJECT, names)).await,
            expected,
            "{names:?}"
        );
    }

    write(
        &admin,
        &[Node {
            title: Some("Stale"),
            labels: &["component:gone"],
            updated: Some(8),
            ..node(8)
        }],
    )
    .await;
    assert_eq!(
        numbers(&service, &components(PROJECT, &["gone"])).await,
        Vec::<u64>::new(),
        "a label of a name the config does not have is not matched"
    );

    write(
        &admin,
        &[
            Node {
                project: UNLOADED,
                repository: "o/unloaded",
                title: Some("Unloaded"),
                labels: &["component:core"],
                ..node(1)
            },
            Node {
                project: BARE,
                repository: "o/bare",
                title: Some("Bare"),
                labels: &["component:core"],
                ..node(1)
            },
        ],
    )
    .await;
    assert_eq!(
        refused(&service, &components(UNLOADED, &["core"])).await,
        reason(Code::Unavailable, "PROJECT_SETTINGS_UNAVAILABLE", "")
    );
    let unloaded = answer(&service, &components(UNLOADED, &[]))
        .await
        .expect("a search without components needs no settings");
    assert_eq!(
        unloaded
            .tickets
            .iter()
            .map(|ticket| (ticket.number, ticket.components.clone()))
            .collect::<Vec<_>>(),
        [(1, Vec::new())],
        "no settings name no components"
    );
    assert_eq!(
        numbers(&service, &components(BARE, &["core"])).await,
        Vec::<u64>::new(),
        "components kept in a field match no label"
    );
    assert_eq!(numbers(&service, &components(BARE, &[])).await, vec![1]);
}

#[tokio::test]
async fn a_bare_template_and_per_name_labels_name_and_match_components() {
    let (_db, service, admin) = setup().await;
    write(
        &admin,
        &[
            Node {
                project: MIXED,
                repository: "o/mixed",
                title: Some("Station"),
                labels: &["svc:station", "bug", "core"],
                ..node(1)
            },
            Node {
                project: MIXED,
                repository: "o/mixed",
                title: Some("Not a station"),
                labels: &["station", "component:core"],
                ..node(2)
            },
        ],
    )
    .await;
    let components = |names: &[&str]| pb::SearchTicketsRequest {
        components: texts(names),
        ..search(MIXED, "")
    };
    assert_eq!(numbers(&service, &components(&["station"])).await, vec![1]);
    assert_eq!(numbers(&service, &components(&["core"])).await, vec![1]);
    let named: Vec<(u64, Vec<String>)> = answer(&service, &components(&[]))
        .await
        .expect("the search is answered")
        .tickets
        .into_iter()
        .map(|ticket| (ticket.number, ticket.components))
        .collect();
    assert_eq!(
        named,
        [(2, Vec::new()), (1, texts(&["station", "core"]))],
        "only the labels built for declared components name them"
    );
}

#[tokio::test]
async fn paging_serves_every_match_once_with_null_update_times_and_inserts_between_pages() {
    let (_db, service, admin) = setup().await;
    let titled = |issue: i64, updated: Option<i64>| Node {
        title: Some("An item"),
        updated,
        ..node(issue)
    };
    write(
        &admin,
        &[
            titled(20, Some(0)),
            titled(21, Some(0)),
            titled(22, Some(0)),
            titled(23, Some(1)),
            titled(24, Some(-1)),
            titled(25, None),
            titled(26, None),
            Node {
                title: Some("Another thing"),
                updated: Some(0),
                ..node(40)
            },
        ],
    )
    .await;
    let mut request = pb::SearchTicketsRequest {
        page_size: 2,
        ..search(PROJECT, "ITEM")
    };
    let first = answer(&service, &request)
        .await
        .expect("the first page is answered");
    let mut served: Vec<u64> = first.tickets.iter().map(|ticket| ticket.number).collect();
    assert_eq!(served, [23, 22]);
    write(
        &admin,
        &[titled(30, Some(5)), titled(31, Some(-2)), titled(1, None)],
    )
    .await;
    request.page_token = first.next_page_token;
    let mut pages = 1;
    while !request.page_token.is_empty() {
        let page = answer(&service, &request)
            .await
            .expect("a page is answered");
        assert!(page.tickets.len() <= 2);
        served.extend(page.tickets.iter().map(|ticket| ticket.number));
        request.page_token = page.next_page_token;
        pages += 1;
        assert!(pages < 20, "the paging ends");
    }
    assert_eq!(
        served,
        [23, 22, 21, 20, 24, 31, 26, 25, 1],
        "every row once, the rows behind the cursor included and the row ahead of it not"
    );

    let whole = answer(&service, &search(PROJECT, "item"))
        .await
        .expect("one page");
    assert_eq!(whole.tickets.len(), 10);
    assert_eq!(whole.next_page_token, "", "the last page has no token");
}

#[tokio::test]
async fn a_foreign_or_malformed_token_is_invalid_argument() {
    let (_db, service, admin) = setup().await;
    seed(&admin).await;
    let request = pb::SearchTicketsRequest {
        page_size: 1,
        ..search(PROJECT, "e")
    };
    let token = answer(&service, &request)
        .await
        .expect("the first page is answered")
        .next_page_token;
    assert!(!token.is_empty());
    let invalid = reason(Code::InvalidArgument, "PAGE_TOKEN_INVALID", "");
    for (what, request) in [
        (
            "another query",
            pb::SearchTicketsRequest {
                page_token: token.clone(),
                ..search(PROJECT, "a")
            },
        ),
        (
            "a query in another case",
            pb::SearchTicketsRequest {
                page_token: token.clone(),
                query: "E".to_owned(),
                ..request.clone()
            },
        ),
        (
            "another filter",
            pb::SearchTicketsRequest {
                page_token: token.clone(),
                open: Some(true),
                ..request.clone()
            },
        ),
        (
            "another project",
            pb::SearchTicketsRequest {
                page_token: token.clone(),
                ..search(UNLOADED, "e")
            },
        ),
        (
            "garbage",
            pb::SearchTicketsRequest {
                page_token: "not a token!".to_owned(),
                ..request.clone()
            },
        ),
    ] {
        assert_eq!(refused(&service, &request).await, invalid, "{what}");
    }
    let next = pb::SearchTicketsRequest {
        page_token: token,
        page_size: 3,
        ..request
    };
    assert_eq!(
        numbers(&service, &next).await,
        vec![1],
        "the page size is not bound"
    );
}

#[tokio::test]
async fn an_unknown_project_is_not_found_before_its_settings() {
    let (_db, service, _admin) = setup().await;
    let not_found = (
        Code::NotFound,
        "PROJECT_NOT_FOUND".to_owned(),
        String::new(),
    );
    assert_eq!(refused(&service, &search("nope", "")).await, not_found);
    let status = answer(&service, &search("nope", ""))
        .await
        .expect_err("an unknown project");
    let info = status.get_details_error_info().expect("an ErrorInfo");
    assert_eq!(
        info.metadata.get("project").map(String::as_str),
        Some("nope")
    );
    let with_components = pb::SearchTicketsRequest {
        components: texts(&["core"]),
        ..search("nope", "")
    };
    assert_eq!(refused(&service, &with_components).await, not_found);
    for parent in [
        "",
        "nope",
        "projects/",
        "projects/a/b",
        "items/p",
        "projects/a\0b",
    ] {
        let request = pb::SearchTicketsRequest {
            parent: parent.to_owned(),
            ..pb::SearchTicketsRequest::default()
        };
        assert_eq!(
            refused(&service, &request).await,
            reason(Code::InvalidArgument, "REQUEST_INVALID", "parent"),
            "{parent:?}"
        );
    }
}

#[tokio::test]
async fn request_checks_name_their_field() {
    let (_db, service, admin) = setup().await;
    let negative = pb::SearchTicketsRequest {
        page_size: -1,
        ..search(PROJECT, "")
    };
    assert_eq!(
        refused(&service, &negative).await,
        reason(Code::InvalidArgument, "PAGE_SIZE_INVALID", "")
    );
    for kind in [pb::ItemKind::Unspecified as i32, 99] {
        let request = pb::SearchTicketsRequest {
            kinds: vec![pb::ItemKind::Plan as i32, kind],
            ..search(PROJECT, "")
        };
        assert_eq!(
            refused(&service, &request).await,
            reason(Code::InvalidArgument, "FILTER_INVALID", "kinds"),
            "{kind}"
        );
    }
    for (field, request) in [
        ("query", search(PROJECT, "a\0b")),
        (
            "states",
            pb::SearchTicketsRequest {
                states: texts(&["queued", "a\0b"]),
                ..search(PROJECT, "")
            },
        ),
        (
            "components",
            pb::SearchTicketsRequest {
                components: texts(&["a\0b"]),
                ..search(PROJECT, "")
            },
        ),
    ] {
        assert_eq!(
            refused(&service, &request).await,
            reason(Code::InvalidArgument, "FILTER_INVALID", field),
            "{field}"
        );
    }

    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, title, row_version) \
             SELECT '{PROJECT}', '{REPO}', n, 'full', 'open', 'Many', 1 \
             FROM generate_series(1, 205) n"
        ))
        .await
        .expect("the DAG rows are written");
    let default = answer(&service, &search(PROJECT, "many"))
        .await
        .expect("the default page");
    assert_eq!(default.tickets.len(), 50, "the default page size");
    let capped = answer(
        &service,
        &pb::SearchTicketsRequest {
            page_size: 500,
            ..search(PROJECT, "many")
        },
    )
    .await
    .expect("a capped page");
    assert_eq!(capped.tickets.len(), 200, "the page size is capped");
    assert!(!capped.next_page_token.is_empty());
}
