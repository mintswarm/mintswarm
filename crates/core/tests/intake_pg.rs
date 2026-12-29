//! `IntakeService` over `PgJobQueue` on a real database: `DraftTicket` creates a draft and
//! replaces its content under its etag, replays a `request_id`, and records one action row in
//! the draft's own transaction; its refusals, by field, project, draft, state and etag, store
//! nothing; and `ValidateTicket` answers a draft in any state with its findings, judged with the
//! project's loaded settings and the full rows of its work-item DAG.
//!
//! Every test sets up its own database. Runs only with `--features pg-tests` and a local Postgres
//! or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::control::CLIENT_HEADER;
use mintswarm_core::intake::{
    DRAFT_TICKET_RPC, ENTRIES_MAX, IntakeService, KeeperFilers, NAME_MAX_CHARS,
};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{AdmissionSettings, ProjectActions, ProjectAdmission};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::tracker::{IssueType, Kinds};
use mintswarm_github::RetryPolicy;
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::watch::v1::UntrustedText;
use prost::Message;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;
use uuid::Uuid;

/// The project whose settings are loaded.
const PROJECT: &str = "p";
/// A project whose settings never load.
const UNLOADED: &str = "unloaded";
/// The console session, in its canonical text.
const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";
/// Another console session.
const OTHER_SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-000000000000";
/// The client the calls name.
const CLIENT: &str = "console-mcp";
/// A UUID no draft has.
const NO_DRAFT: &str = "0193b6f0-7c3e-7a52-9c1d-ffffffffffff";

/// A migrated database holding [`PROJECT`] and [`UNLOADED`], each with the decision tracker
/// `O/<project>`, the service with the settings of [`PROJECT`], and an admin connection. [`PROJECT`]'s
/// DAG has full rows of issues 1 and 2 and a stub of issue 3 in `o/p`, and a full row of issue 4
/// in another repository.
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
    for project in [PROJECT, UNLOADED] {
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
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, row_version) VALUES \
             ('{PROJECT}', 'o/p', 1, 'full', 'open', 1), \
             ('{PROJECT}', 'o/p', 2, 'full', 'closed', 1), \
             ('{PROJECT}', 'o/p', 3, 'stub', 'open', 1), \
             ('{PROJECT}', 'o/other', 4, 'full', 'open', 1);"
        ))
        .await
        .expect("the DAG rows are written");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let admission = ProjectAdmission::default();
    admission.set(
        &ProjectId(PROJECT.to_owned()),
        AdmissionSettings {
            trust: Trust {
                labels: vec!["mintswarm".into()],
                ..Trust::default()
            },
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
            components: None,
            component_names: BTreeSet::from(["core".to_owned(), "docs".to_owned()]),
            settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
            definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        },
    );
    admission.record_verdict(&ProjectId(PROJECT.to_owned()), ProbeVerdict::Passed);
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

fn request_id() -> String {
    Uuid::now_v7().to_string()
}

fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// The resource name of `project`.
fn parent(project: &str) -> String {
    format!("projects/{project}")
}

/// A create of a complete ticket in [`PROJECT`], with a `request_id` of its own.
fn create() -> pb::DraftTicketRequest {
    pb::DraftTicketRequest {
        parent: parent(PROJECT),
        request_id: request_id(),
        session: SESSION.to_owned(),
        kind: "implementation".to_owned(),
        title: "feat(core): a title".to_owned(),
        problem: "What is wrong.".to_owned(),
        suggested_approach: "What to do.".to_owned(),
        non_goals: "What to leave.".to_owned(),
        acceptance_criteria: texts(&["It works.", "It is tested."]),
        components: texts(&["docs", "core"]),
        parent_issue: Some(1),
        blocked_by: vec![2, 1],
        labels: texts(&["later"]),
        mintswarm_label: true,
        ..pb::DraftTicketRequest::default()
    }
}

/// An update of `draft` with its etag and the content of [`create`].
fn update(draft: &pb::TicketDraft) -> pb::DraftTicketRequest {
    pb::DraftTicketRequest {
        parent: String::new(),
        name: draft.name.clone(),
        etag: draft.etag.clone(),
        ..create()
    }
}

/// `DraftTicket` of `request` as [`CLIENT`].
async fn draft(
    service: &IntakeService,
    request: &pb::DraftTicketRequest,
) -> Result<pb::TicketDraft, Status> {
    let mut request = Request::new(request.clone());
    request
        .metadata_mut()
        .insert(CLIENT_HEADER, CLIENT.parse().expect("a header value"));
    service
        .draft_ticket(request)
        .await
        .map(tonic::Response::into_inner)
}

async fn validate(
    service: &IntakeService,
    name: &str,
) -> Result<pb::ValidateTicketResponse, Status> {
    service
        .validate_ticket(Request::new(pb::ValidateTicketRequest {
            name: name.to_owned(),
        }))
        .await
        .map(tonic::Response::into_inner)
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

fn refused(code: Code, reason: &str) -> (Code, String, String) {
    (code, reason.to_owned(), String::new())
}

fn invalid(field: &str) -> (Code, String, String) {
    (
        Code::InvalidArgument,
        "REQUEST_INVALID".to_owned(),
        field.to_owned(),
    )
}

/// How many drafts and action rows there are.
async fn counts(admin: &Client) -> (i64, i64) {
    let row = admin
        .query_one(
            "SELECT (SELECT count(*) FROM mintswarm.ticket_drafts), \
             (SELECT count(*) FROM mintswarm.actions)",
            &[],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1))
}

/// Every column of every draft, as text.
async fn stored(admin: &Client) -> Vec<String> {
    admin
        .query(
            "SELECT d::text FROM mintswarm.ticket_drafts d ORDER BY draft_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// Puts every draft into `state`, as a submit would: claimed while submitting, and filed as
/// issue 99 once submitted.
async fn set_state(admin: &Client, state: &str) {
    admin
        .execute(
            "UPDATE mintswarm.ticket_drafts SET state = $1, claim_identity = 'session:other', \
             claim_request_id = 'r', claimed_at = now(), claim_since = '2026-12-01T00:00:00Z', \
             orphans = '{}', issue = CASE WHEN $1 = 'submitted' THEN 99 END",
            &[&state],
        )
        .await
        .expect("the state is written");
}

fn text(value: &str) -> Option<UntrustedText> {
    Some(UntrustedText {
        text: value.to_owned(),
        truncated: false,
        original_length: u32::try_from(value.len()).expect("a short text"),
    })
}

#[tokio::test]
async fn a_create_answers_the_stored_draft_and_an_update_replaces_it_under_its_etag() {
    let (_db, service, admin) = setup().await;
    let created = draft(&service, &create()).await.expect("a draft");
    let id = created
        .name
        .strip_prefix("projects/p/ticketDrafts/")
        .expect("the draft's name");
    assert_eq!(
        Uuid::parse_str(id).map(|id| id.get_version_num()),
        Ok(7),
        "{id}"
    );
    assert!(!created.etag.is_empty());
    assert!(created.created_at.is_some());
    assert_eq!(created.created_at, created.updated_at);
    assert_eq!(
        created,
        pb::TicketDraft {
            name: created.name.clone(),
            etag: created.etag.clone(),
            kind: "implementation".to_owned(),
            title: text("feat(core): a title"),
            problem: text("What is wrong."),
            suggested_approach: text("What to do."),
            non_goals: text("What to leave."),
            acceptance_criteria: ["It works.", "It is tested."]
                .iter()
                .filter_map(|criterion| text(criterion))
                .collect(),
            components: texts(&["docs", "core"]),
            parent: Some(1),
            blocked_by: vec![2, 1],
            labels: texts(&["later"]),
            mintswarm_label: true,
            state: pb::TicketDraftState::Draft.into(),
            issue: 0,
            requester: format!("session:{SESSION}"),
            created_at: created.created_at,
            updated_at: created.updated_at,
        }
    );

    let updated = draft(
        &service,
        &pb::DraftTicketRequest {
            name: created.name.clone(),
            etag: created.etag.clone(),
            request_id: request_id(),
            session: OTHER_SESSION.to_owned(),
            title: "another title".to_owned(),
            ..pb::DraftTicketRequest::default()
        },
    )
    .await
    .expect("the draft is updated");
    assert_ne!(updated.etag, created.etag);
    assert!(
        SystemTime::try_from(updated.updated_at.expect("a time")).expect("a system time")
            > SystemTime::try_from(created.updated_at.expect("a time")).expect("a system time")
    );
    assert_eq!(
        updated,
        pb::TicketDraft {
            name: created.name.clone(),
            etag: updated.etag.clone(),
            title: text("another title"),
            problem: text(""),
            suggested_approach: text(""),
            non_goals: text(""),
            state: pb::TicketDraftState::Draft.into(),
            requester: created.requester.clone(),
            created_at: created.created_at,
            updated_at: updated.updated_at,
            ..pb::TicketDraft::default()
        },
        "an omitted field is cleared; the requester and the creation time stay"
    );

    let before = stored(&admin).await;
    let stale = draft(&service, &update(&created))
        .await
        .expect_err("the first etag is stale");
    assert_eq!(refusal(&stale), refused(Code::Aborted, "ETAG_STALE"));
    assert_eq!(stored(&admin).await, before);
    assert_eq!(counts(&admin).await, (1, 2));
}

#[tokio::test]
async fn a_replayed_request_answers_the_stored_draft_and_changes_nothing() {
    let (_db, service, admin) = setup().await;
    let first = create();
    let created = draft(&service, &first).await.expect("a draft");
    let before = stored(&admin).await;
    assert_eq!(
        draft(&service, &first).await.expect("a replay"),
        created,
        "the same answer"
    );
    let upper = pb::DraftTicketRequest {
        request_id: first.request_id.to_uppercase(),
        session: SESSION.to_uppercase(),
        ..first.clone()
    };
    assert_eq!(draft(&service, &upper).await.expect("a replay"), created);
    assert_eq!(stored(&admin).await, before);
    assert_eq!(counts(&admin).await, (1, 1));

    // The update's etag is stale once it has committed, and the draft is submitted later; the
    // replay is answered before either is checked. An upper-case name is the same draft.
    let second = update(&created);
    let updated = draft(&service, &second).await.expect("an update");
    assert_eq!(draft(&service, &second).await.expect("a replay"), updated);
    set_state(&admin, "submitted").await;
    let (_, id) = created.name.rsplit_once('/').expect("a draft id");
    let shouted = pb::DraftTicketRequest {
        name: format!("projects/{PROJECT}/ticketDrafts/{}", id.to_uppercase()),
        ..second
    };
    assert_eq!(draft(&service, &shouted).await.expect("a replay"), updated);
    assert_eq!(counts(&admin).await, (1, 2));

    // Another session with the same request id is another caller.
    let other = pb::DraftTicketRequest {
        session: OTHER_SESSION.to_owned(),
        ..first.clone()
    };
    let theirs = draft(&service, &other).await.expect("a draft");
    assert_ne!(theirs.name, created.name);

    admin
        .execute(
            "UPDATE mintswarm.actions SET recorded_at = recorded_at - interval '25 hours'",
            &[],
        )
        .await
        .expect("the action rows are aged");
    let again = draft(&service, &first).await.expect("a draft");
    assert_ne!(again.name, created.name, "a day later it is a new call");
    assert_eq!(counts(&admin).await, (3, 4));
}

/// An `actions` row: identity, client, request id, RPC, target and answer.
type ActionRow = (String, Option<String>, String, String, String, Vec<u8>);

#[tokio::test]
async fn each_committed_draft_records_one_action() {
    let (_db, service, admin) = setup().await;
    let first = create();
    let created = draft(&service, &first).await.expect("a draft");
    let second = update(&created);
    let updated = service
        .draft_ticket(Request::new(second.clone()))
        .await
        .expect("an update that names no client")
        .into_inner();
    let rows: Vec<ActionRow> = admin
        .query(
            "SELECT identity, client, request_id, rpc, target, answer \
             FROM mintswarm.actions ORDER BY id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
            )
        })
        .collect();
    let identity = format!("session:{SESSION}");
    assert_eq!(
        rows,
        [
            (
                identity.clone(),
                Some(CLIENT.to_owned()),
                first.request_id,
                DRAFT_TICKET_RPC.to_owned(),
                parent(PROJECT),
                created.encode_to_vec(),
            ),
            (
                identity,
                None,
                second.request_id,
                DRAFT_TICKET_RPC.to_owned(),
                created.name,
                updated.encode_to_vec(),
            ),
        ]
    );
    let shared: i64 = admin
        .query_one(
            "SELECT count(*) FROM mintswarm.actions a \
             JOIN mintswarm.ticket_drafts d ON d.updated_at = a.recorded_at",
            &[],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(
        shared, 1,
        "the draft and its action carry one clock reading"
    );
}

#[tokio::test]
async fn a_draft_whose_action_is_refused_is_not_stored() {
    let (_db, service, admin) = setup().await;
    let created = draft(&service, &create()).await.expect("a draft");
    let before = stored(&admin).await;
    admin
        .batch_execute(
            "ALTER TABLE mintswarm.actions ADD CONSTRAINT no_more CHECK (false) NOT VALID",
        )
        .await
        .expect("the constraint is added");
    for request in [create(), update(&created)] {
        let failed = draft(&service, &request)
            .await
            .expect_err("the action row is refused");
        assert_eq!(refusal(&failed), refused(Code::Internal, "DATABASE_FAILED"));
    }
    assert_eq!(stored(&admin).await, before);
    assert_eq!(counts(&admin).await, (1, 1));
}

#[tokio::test]
async fn a_draft_being_submitted_or_submitted_is_refused_by_its_state() {
    let (_db, service, admin) = setup().await;
    let created = draft(&service, &create()).await.expect("a draft");
    let stale = pb::TicketDraft {
        etag: "0".to_owned(),
        ..created.clone()
    };
    for (state, reason) in [
        ("submitting", "DRAFT_SUBMITTING"),
        ("submitted", "DRAFT_SUBMITTED"),
    ] {
        set_state(&admin, state).await;
        let before = stored(&admin).await;
        for sent in [&created, &stale] {
            let status = draft(&service, &update(sent))
                .await
                .expect_err("the draft cannot be changed");
            assert_eq!(refusal(&status), refused(Code::FailedPrecondition, reason));
        }
        assert_eq!(stored(&admin).await, before);
    }
    assert_eq!(counts(&admin).await, (1, 1));
}

/// Asserts that setting `assignments` on every draft breaks the CHECK `constraint`, and that one
/// only: with it dropped, in a transaction rolled back afterwards, the same update is accepted.
async fn assert_only_check_violated(admin: &mut Client, assignments: &str, constraint: &str) {
    let update = format!("UPDATE mintswarm.ticket_drafts SET {assignments}");
    let error = admin
        .batch_execute(&update)
        .await
        .expect_err(&format!("{assignments} is refused"));
    assert_eq!(
        error.code(),
        Some(&SqlState::CHECK_VIOLATION),
        "{assignments}"
    );
    assert_eq!(
        error.as_db_error().and_then(|db| db.constraint()),
        Some(constraint),
        "{assignments}"
    );
    let tx = admin.transaction().await.expect("a transaction begins");
    tx.batch_execute(&format!(
        "ALTER TABLE mintswarm.ticket_drafts DROP CONSTRAINT {constraint}"
    ))
    .await
    .expect("the constraint is dropped");
    let changed = tx
        .execute(&update, &[])
        .await
        .unwrap_or_else(|error| panic!("{assignments} breaks another constraint too: {error:?}"));
    assert_eq!(changed, 1, "{assignments}");
    tx.rollback().await.expect("the transaction rolls back");
}

/// The rules a submit writes under. Postgres names the table's three unnamed CHECKs over several
/// columns in their order: the issue, the whole claim and the claim while submitting.
#[tokio::test]
async fn the_database_refuses_a_draft_whose_state_issue_and_claim_disagree() {
    let (_db, service, mut admin) = setup().await;
    draft(&service, &create()).await.expect("a draft");
    let before = stored(&admin).await;
    for (assignments, constraint) in [
        ("state = 'submitted'", "ticket_drafts_check"),
        ("issue = 99", "ticket_drafts_check"),
        ("claim_identity = 'session:other'", "ticket_drafts_check1"),
        ("state = 'submitting'", "ticket_drafts_check2"),
        ("state = 'filed'", "ticket_drafts_state_check"),
    ] {
        assert_only_check_violated(&mut admin, assignments, constraint).await;
    }
    assert_eq!(stored(&admin).await, before);
}

#[tokio::test]
async fn an_unknown_project_or_draft_is_not_found_and_runs_again() {
    let (_db, service, admin) = setup().await;
    let nowhere = pb::DraftTicketRequest {
        parent: parent("nowhere"),
        ..create()
    };
    for _ in 0..2 {
        let status = draft(&service, &nowhere).await.expect_err("no project");
        assert_eq!(
            refusal(&status),
            refused(Code::NotFound, "PROJECT_NOT_FOUND")
        );
    }
    for project in [PROJECT, "nowhere"] {
        let missing = pb::TicketDraft {
            name: format!("projects/{project}/ticketDrafts/{NO_DRAFT}"),
            etag: "1".to_owned(),
            ..pb::TicketDraft::default()
        };
        let status = draft(&service, &update(&missing))
            .await
            .expect_err("no draft");
        assert_eq!(refusal(&status), refused(Code::NotFound, "DRAFT_NOT_FOUND"));
    }
    assert_eq!(counts(&admin).await, (0, 0));

    // A draft is its project's only.
    let created = draft(&service, &create()).await.expect("a draft");
    let elsewhere = pb::TicketDraft {
        name: created.name.replace("projects/p/", "projects/unloaded/"),
        ..created
    };
    let status = draft(&service, &update(&elsewhere))
        .await
        .expect_err("another project's draft");
    assert_eq!(refusal(&status), refused(Code::NotFound, "DRAFT_NOT_FOUND"));
}

/// Puts a text into one field of a request.
type SetText = fn(&mut pb::DraftTicketRequest, String);

#[tokio::test]
async fn a_malformed_field_is_named_and_stores_nothing() {
    let (_db, service, admin) = setup().await;
    let created = draft(&service, &create()).await.expect("a draft");
    let before = stored(&admin).await;
    let nul = || "a\0b".to_owned();
    let too_large = u64::try_from(i64::MAX).expect("a positive number") + 1;

    let mut cases: Vec<(&str, pb::DraftTicketRequest)> = Vec::new();
    for sent in [
        "projects",
        "projects/",
        "projects/p/",
        "project/p",
        "/projects/p",
        "projects/p/ticketDrafts/0193b6f0-7c3e-7a52-9c1d-ffffffffffff",
        "projects/\0",
    ] {
        cases.push((
            "parent",
            pb::DraftTicketRequest {
                parent: sent.to_owned(),
                ..create()
            },
        ));
    }
    cases.push((
        "parent",
        pb::DraftTicketRequest {
            parent: String::new(),
            ..create()
        },
    ));
    cases.push((
        "name",
        pb::DraftTicketRequest {
            parent: parent(PROJECT),
            ..update(&created)
        },
    ));
    for sent in [
        "projects/p".to_owned(),
        "projects/p/ticketDrafts/".to_owned(),
        "projects/p/ticketDrafts/mine".to_owned(),
        format!("projects//ticketDrafts/{NO_DRAFT}"),
        format!("projects/\0/ticketDrafts/{NO_DRAFT}"),
        format!("projects/p/tickets/{NO_DRAFT}"),
        format!("{}/more", created.name),
    ] {
        cases.push((
            "name",
            pb::DraftTicketRequest {
                name: sent,
                ..update(&created)
            },
        ));
    }
    let on_create: [(&str, SetText); 8] = [
        ("kind", |request, text| request.kind = text),
        ("title", |request, text| request.title = text),
        ("problem", |request, text| request.problem = text),
        ("suggested_approach", |request, text| {
            request.suggested_approach = text;
        }),
        ("non_goals", |request, text| request.non_goals = text),
        ("acceptance_criteria", |request, text| {
            request.acceptance_criteria.push(text);
        }),
        ("components", |request, text| request.components.push(text)),
        ("labels", |request, text| request.labels.push(text)),
    ];
    for (field, set) in on_create {
        let mut request = create();
        set(&mut request, nul());
        cases.push((field, request));
    }
    cases.extend([
        (
            "session",
            pb::DraftTicketRequest {
                session: "me".to_owned(),
                ..create()
            },
        ),
        (
            "request_id",
            pb::DraftTicketRequest {
                request_id: String::new(),
                ..create()
            },
        ),
        (
            "etag",
            pb::DraftTicketRequest {
                etag: String::new(),
                ..update(&created)
            },
        ),
        (
            "parent_issue",
            pb::DraftTicketRequest {
                parent_issue: Some(too_large),
                ..create()
            },
        ),
        (
            "blocked_by",
            pb::DraftTicketRequest {
                blocked_by: vec![1, too_large],
                ..create()
            },
        ),
        (
            "title",
            pb::DraftTicketRequest {
                title: "x".repeat(257),
                ..create()
            },
        ),
        (
            "body",
            pb::DraftTicketRequest {
                problem: "x".repeat(40_000),
                non_goals: "x".repeat(40_000),
                ..create()
            },
        ),
    ]);
    for (field, request) in &cases {
        let status = draft(&service, request).await.expect_err(field);
        assert_eq!(refusal(&status), invalid(field), "{request:?}");
    }
    for name in ["", "projects/p", "projects/p/ticketDrafts/mine"] {
        let status = validate(&service, name).await.expect_err("a bad name");
        assert_eq!(refusal(&status), invalid("name"), "{name:?}");
    }
    let status = validate(&service, &format!("{}/more", created.name))
        .await
        .expect_err("an extra segment");
    assert_eq!(refusal(&status), invalid("name"));
    assert_eq!(stored(&admin).await, before);
    assert_eq!(counts(&admin).await, (1, 1));
}

/// `count` distinct names of `length` code points each.
fn names(count: usize, length: usize) -> Vec<String> {
    (0..count)
        .map(|at| format!("{at:03}{}", "🐝".repeat(length - 3)))
        .collect()
}

#[tokio::test]
async fn a_draft_over_a_cap_is_refused_by_its_field_and_stores_nothing() {
    let (_db, service, admin) = setup().await;
    let at_caps = pb::DraftTicketRequest {
        kind: "k".repeat(NAME_MAX_CHARS),
        components: names(ENTRIES_MAX, NAME_MAX_CHARS),
        blocked_by: (1..=64).collect(),
        labels: names(ENTRIES_MAX, NAME_MAX_CHARS),
        ..create()
    };
    let stored_at_caps = draft(&service, &at_caps)
        .await
        .expect("a draft at the caps");
    assert_eq!(stored_at_caps.components, at_caps.components);
    assert_eq!(stored_at_caps.labels, at_caps.labels);
    assert_eq!(stored_at_caps.blocked_by.len(), ENTRIES_MAX);
    let before = counts(&admin).await;
    assert_eq!(before, (1, 1));

    let over = NAME_MAX_CHARS + 1;
    for (field, request) in [
        (
            "components",
            pb::DraftTicketRequest {
                components: names(ENTRIES_MAX + 1, 4),
                ..create()
            },
        ),
        (
            "labels",
            pb::DraftTicketRequest {
                labels: names(ENTRIES_MAX + 1, 4),
                ..create()
            },
        ),
        (
            "blocked_by",
            pb::DraftTicketRequest {
                blocked_by: (1..=65).collect(),
                ..create()
            },
        ),
        (
            "kind",
            pb::DraftTicketRequest {
                kind: "k".repeat(over),
                ..create()
            },
        ),
        (
            "components",
            pb::DraftTicketRequest {
                components: names(1, over),
                ..create()
            },
        ),
        (
            "labels",
            pb::DraftTicketRequest {
                labels: names(1, over),
                ..create()
            },
        ),
    ] {
        let status = draft(&service, &request).await.expect_err(field);
        assert_eq!(refusal(&status), invalid(field), "{field}");
    }
    assert_eq!(counts(&admin).await, before, "no draft and no action row");
}

/// The findings of `response`, as field and reason.
fn found(response: &pb::ValidateTicketResponse) -> Vec<(&str, &str)> {
    response
        .findings
        .iter()
        .map(|finding| (finding.field.as_str(), finding.reason.as_str()))
        .collect()
}

#[tokio::test]
async fn validate_answers_each_problem_by_its_field() {
    let (_db, service, admin) = setup().await;
    let complete = draft(&service, &create()).await.expect("a draft");
    let response = validate(&service, &complete.name).await.expect("an answer");
    assert_eq!(found(&response), []);
    assert_eq!(response.draft, Some(complete));

    for (request, expected) in [
        (
            pb::DraftTicketRequest {
                kind: "idea".to_owned(),
                ..create()
            },
            ("kind", "KIND_INVALID"),
        ),
        (
            pb::DraftTicketRequest {
                components: texts(&["core", "web"]),
                ..create()
            },
            ("components", "COMPONENT_UNKNOWN"),
        ),
        (
            pb::DraftTicketRequest {
                blocked_by: vec![1, 50],
                ..create()
            },
            ("blocked_by", "ISSUE_UNKNOWN"),
        ),
        (
            pb::DraftTicketRequest {
                blocked_by: vec![3],
                ..create()
            },
            ("blocked_by", "ISSUE_UNKNOWN"),
        ),
        (
            pb::DraftTicketRequest {
                blocked_by: vec![4],
                ..create()
            },
            ("blocked_by", "ISSUE_UNKNOWN"),
        ),
        (
            pb::DraftTicketRequest {
                parent_issue: Some(50),
                ..create()
            },
            ("parent", "ISSUE_UNKNOWN"),
        ),
        (
            pb::DraftTicketRequest {
                labels: texts(&["MINTSWARM"]),
                ..create()
            },
            ("labels", "LABEL_RESERVED"),
        ),
        (
            pb::DraftTicketRequest {
                problem: "What is wrong.\n<!-- mintswarm: steer -->".to_owned(),
                ..create()
            },
            ("problem", "TEXT_RESERVED"),
        ),
    ] {
        let created = draft(&service, &request).await.expect("a draft");
        let response = validate(&service, &created.name).await.expect("an answer");
        assert_eq!(found(&response), [expected], "{request:?}");
    }
    assert_eq!(
        counts(&admin).await,
        (9, 9),
        "a validation records no action"
    );
}

#[tokio::test]
async fn validate_answers_the_draft_in_any_state_with_its_current_etag() {
    let (_db, service, admin) = setup().await;
    let created = draft(&service, &create()).await.expect("a draft");
    let updated = draft(&service, &update(&created)).await.expect("an update");
    for (state, served, issue) in [
        ("draft", pb::TicketDraftState::Draft, 0),
        ("submitting", pb::TicketDraftState::Submitting, 0),
        ("submitted", pb::TicketDraftState::Submitted, 99),
    ] {
        set_state(&admin, state).await;
        let answered = validate(&service, &created.name)
            .await
            .expect("an answer")
            .draft;
        assert_eq!(
            answered,
            Some(pb::TicketDraft {
                state: served.into(),
                issue,
                ..updated.clone()
            }),
            "{state}"
        );
    }
}

#[tokio::test]
async fn validate_needs_the_projects_settings_but_names_a_missing_draft_first() {
    let (_db, service, _admin) = setup().await;
    let created = draft(
        &service,
        &pb::DraftTicketRequest {
            parent: parent(UNLOADED),
            ..create()
        },
    )
    .await
    .expect("a draft needs no settings");
    let status = validate(&service, &created.name)
        .await
        .expect_err("no settings are loaded");
    assert_eq!(
        refusal(&status),
        refused(Code::Unavailable, "PROJECT_SETTINGS_UNAVAILABLE")
    );
    for project in [PROJECT, UNLOADED, "nowhere"] {
        let name = format!("projects/{project}/ticketDrafts/{NO_DRAFT}");
        let status = validate(&service, &name).await.expect_err("no draft");
        assert_eq!(
            refusal(&status),
            refused(Code::NotFound, "DRAFT_NOT_FOUND"),
            "{project}"
        );
    }
}

#[tokio::test]
async fn a_long_body_within_the_limit_comes_back_whole() {
    let (_db, service, _admin) = setup().await;
    let problem = "ж".repeat(60_000);
    assert!(problem.len() > 65_536, "longer in bytes than the limit");
    let created = draft(
        &service,
        &pb::DraftTicketRequest {
            problem: problem.clone(),
            ..create()
        },
    )
    .await
    .expect("60,000 characters fit");
    assert_eq!(created.problem, text(&problem));
    let read = validate(&service, &created.name)
        .await
        .expect("an answer")
        .draft
        .expect("the draft");
    assert_eq!(read, created);
}
