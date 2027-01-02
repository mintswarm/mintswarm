//! The `file_tickets` built-in on the fake tracker: its fit to the catalogue signature, a full
//! filing with types, labels, sub-issue links and exactly the blocked-by links the decomposition
//! names, restarts after a failure part-way through (inside GitHub's listing lag too), and the
//! refusals before any write.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use mintswarm_core::file_tickets::{
    ApprovedDecomposition, FileTickets, FileTicketsError, FileTicketsOutcome, Filed, LinkAdded,
    TicketState, approved_decomposition, file_tickets,
};
use mintswarm_core::testing::tracker::{FAKE_REPOSITORY, FakeTracker, FakeTrackerError, FakeWrite};
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::pipeline::builtins::{self, Inputs};
use mintswarm_domain::tracker::{Artifact, Comment, Issue, IssueType, Issues, Login};
use mintswarm_proto::job::planner::ChildDependency;
use mintswarm_rules::binding::digest;
use mintswarm_rules::output::canonical;

const KEEPER: &str = "acme-keeper[bot]";
const PARENT: IssueNumber = IssueNumber(50);
const RECORD_ID: u64 = 900;
const RECORD_URL: &str = "https://github.com/o/r/issues/50#issuecomment-900";
const ARTEFACT: u64 = 3;
const WAIT: u64 = 100;
const EXISTING: u64 = 101;

/// Five children to file and one existing: `b` and `c` after `a`, `c` also after #100, `d`
/// after `b` and `c`, `e` after `d`, and `f`, which is #101, after `a`.
const CHILDREN: &str = "children:
  - {key: a, kind: implementation, title: \"feat(core): A\", components: [core], depends_on: []}
  - {key: b, kind: plan, title: \"B\", components: [docs], depends_on: [a]}
  - {key: c, kind: implementation, title: \"feat(core,docs): C\", components: [core, docs], depends_on: [a], external_waits: [100]}
  - {key: d, kind: implementation, title: \"feat(core): D\", components: [core], depends_on: [b, c]}
  - {key: e, kind: implementation, title: \"feat(core): E\", components: [core], depends_on: [d]}
  - {key: f, kind: implementation, title: \"feat(core): F\", components: [core], depends_on: [a], existing: 101}
";

const KEYS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

fn section(key: &str) -> String {
    format!(
        "### {key}\n\n#### Problem\n\nIt is needed.\n\n#### Suggested approach\n\n- Do it.\n\n\
         #### Non-goals\n\n- Nothing else.\n\n#### Acceptance criteria\n\n1. It is done.\n\n"
    )
}

fn decomposition_with(children: &str, keys: &[&str]) -> String {
    let sections: String = keys.iter().map(|key| section(key)).collect();
    canonical(&format!(
        "---\nstatus: complete\nartefact: decomposition\nquestions: []\nreason: \"\"\n{children}\
         related: []\n---\n# Decomposition: An example\n\n## Children\n\n{sections}\
         ## Coverage\n\nNone.\n"
    ))
}

fn decomposition() -> String {
    decomposition_with(CHILDREN, &KEYS)
}

/// A `decomposition approved` record answering comment 899, binding `sha256` alone or, with
/// `listed`, in a binding list naming artefact [`ARTEFACT`].
fn record_body(sha256: &str, listed: bool) -> String {
    let list = if listed {
        format!("<!-- mintswarm: bindings\ndecomposition {sha256} {ARTEFACT}\n-->\n")
    } else {
        String::new()
    };
    format!(
        "<!-- mintswarm: decomposition approved -->\n<!-- mintswarm: steer -->\n\
         <!-- mintswarm: answer 899 -->\n\n**Decomposition approved** by `owner` at \
         `2026-12-10T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/50#issuecomment-898\n\
         - Decomposition sha256: {sha256}\n{list}\nNote: none.\n"
    )
}

fn issue(number: u64, kind: Option<IssueType>, author: &str) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".into(),
        labels: Vec::new(),
        issue_type: kind,
        type_name: None,
        author: Login(author.into()),
        author_is_bot: false,
        url: format!("fake://issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn record(body: &str, author: &str) -> Comment {
    Comment {
        id: RECORD_ID,
        author: Login(author.into()),
        author_is_bot: true,
        body: body.into(),
        created_at: "2026-12-10T10:01:00Z".into(),
        updated_at: "2026-12-10T10:01:00Z".into(),
        url: RECORD_URL.into(),
    }
}

/// The fake with a `kind` parent holding the decomposition `text` as artefact [`ARTEFACT`] and
/// the keeper's record binding it, the external wait and the existing child.
fn seeded_with(kind: Option<IssueType>, text: &str) -> FakeTracker {
    let fake = FakeTracker::new(Login(KEEPER.into())).with_filer(Login(KEEPER.into()));
    // The children are filed after the record, posted at 10:01.
    fake.set_now("2026-12-10T11:00:00Z");
    fake.add_issue(issue(PARENT.0, kind, "owner"));
    fake.add_issue(issue(WAIT, Some(IssueType::Implementation), "owner"));
    fake.add_issue(issue(EXISTING, Some(IssueType::Implementation), "owner"));
    fake.add_artifact(
        &PARENT,
        ARTEFACT,
        Artifact {
            name: "Decomposition 50 r1".into(),
            body: text.into(),
        },
    );
    let body = record_body(&digest(text.as_bytes()), false);
    fake.add_comment(&PARENT, record(&body, KEEPER));
    fake
}

fn seeded() -> FakeTracker {
    seeded_with(Some(IssueType::Plan), &decomposition())
}

fn approved(text: &str) -> ApprovedDecomposition {
    ApprovedDecomposition {
        text: text.to_owned(),
        sha256: digest(text.as_bytes()),
        url: format!("https://github.com/o/r/issues/50/artifacts/{ARTEFACT}"),
    }
}

fn labels() -> Vec<String> {
    vec!["mintswarm".to_owned()]
}

/// One round on `fake` for `decomposition`, with the pauses it asked for, labelling components
/// `component:{name}`.
async fn round(
    fake: &FakeTracker,
    decomposition: &ApprovedDecomposition,
) -> (
    Result<Filed<FakeTrackerError>, FileTicketsError<FakeTrackerError>>,
    Vec<Duration>,
) {
    round_labelled(fake, decomposition, &ComponentLabels::default()).await
}

/// [`round`], labelling components by `components`.
async fn round_labelled(
    fake: &FakeTracker,
    decomposition: &ApprovedDecomposition,
    components: &ComponentLabels,
) -> (
    Result<Filed<FakeTrackerError>, FileTicketsError<FakeTrackerError>>,
    Vec<Duration>,
) {
    let pauses = Mutex::new(Vec::new());
    let filer = Login(KEEPER.into());
    let trusted = labels();
    let input = FileTickets {
        parent: PARENT,
        decomposition,
        record_id: RECORD_ID,
        record_url: RECORD_URL,
        filer: &filer,
        repository: FAKE_REPOSITORY,
        trusted_labels: &trusted,
        component_labels: components,
    };
    let pause = |wait: Duration| {
        pauses.lock().unwrap().push(wait);
        std::future::ready(())
    };
    let result = file_tickets(fake, &input, pause, || 7).await;
    (result, pauses.into_inner().unwrap())
}

fn creates(fake: &FakeTracker) -> Vec<(IssueNumber, String, Vec<String>, Option<IssueType>)> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::CreateIssue {
                issue,
                title,
                labels,
                issue_type,
                ..
            } => Some((issue, title, labels, issue_type)),
            _ => None,
        })
        .collect()
}

fn sub_links(fake: &FakeTracker) -> Vec<IssueNumber> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::LinkSubItem { parent, child } if parent == PARENT => Some(child),
            _ => None,
        })
        .collect()
}

fn edges(fake: &FakeTracker) -> Vec<(u64, u64)> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::LinkBlockedBy { issue, blocker } => Some((issue.0, blocker.0)),
            _ => None,
        })
        .collect()
}

/// The blocked-by links the decomposition names, with a..e filed as 102..106 and f as #101.
fn named_edges() -> BTreeSet<(u64, u64)> {
    [
        (103, 102),
        (104, 102),
        (104, WAIT),
        (105, 103),
        (105, 104),
        (106, 105),
        (EXISTING, 102),
    ]
    .into_iter()
    .collect()
}

fn ticket_numbers(filed: &Filed<FakeTrackerError>) -> Vec<(String, u64)> {
    filed
        .tickets
        .tickets
        .iter()
        .map(|ticket| (ticket.key.clone(), ticket.number.get()))
        .collect()
}

fn all_tickets() -> Vec<(String, u64)> {
    [
        ("a", 102),
        ("b", 103),
        ("c", 104),
        ("d", 105),
        ("e", 106),
        ("f", EXISTING),
    ]
    .into_iter()
    .map(|(key, number)| (key.to_owned(), number))
    .collect()
}

#[test]
fn fits_the_catalogue_signature() {
    let signature = builtins::signature("file_tickets").unwrap();
    let Inputs::Fixed(inputs) = signature.inputs else {
        panic!("file_tickets has fixed inputs");
    };
    assert_eq!(
        inputs.iter().map(|input| input.name).collect::<Vec<_>>(),
        ["decomposition"]
    );
    assert_eq!(signature.outputs.len(), 1);
    assert_eq!(signature.outputs[0].name, "tickets");
    assert_eq!(signature.outputs[0].kind, ArtefactKind::TicketRefs);
    assert_eq!(
        signature.outcomes,
        [
            FileTicketsOutcome::Done.as_str(),
            FileTicketsOutcome::Partial.as_str()
        ]
    );
}

#[tokio::test]
async fn files_every_child_with_type_labels_links_and_edges() {
    let fake = seeded();
    let text = decomposition();
    let (result, _) = round(&fake, &approved(&text)).await;
    let filed = result.unwrap();
    assert_eq!(filed.outcome, FileTicketsOutcome::Done);
    assert!(filed.error.is_none());
    assert!(!filed.tickets.partial);
    assert_eq!(ticket_numbers(&filed), all_tickets());
    let created = creates(&fake);
    assert_eq!(
        created,
        [
            (
                102,
                "feat(core): A",
                vec!["mintswarm", "component:core"],
                IssueType::Implementation
            ),
            (
                103,
                "B",
                vec!["mintswarm", "component:docs"],
                IssueType::Plan
            ),
            (
                104,
                "feat(core,docs): C",
                vec!["mintswarm", "component:core", "component:docs"],
                IssueType::Implementation
            ),
            (
                105,
                "feat(core): D",
                vec!["mintswarm", "component:core"],
                IssueType::Implementation
            ),
            (
                106,
                "feat(core): E",
                vec!["mintswarm", "component:core"],
                IssueType::Implementation
            ),
        ]
        .map(|(number, title, labels, kind)| (
            IssueNumber(number),
            title.to_owned(),
            labels.into_iter().map(str::to_owned).collect(),
            Some(kind)
        ))
    );
    for number in 102..=106 {
        let body = fake
            .read_issue(IssueNumber(number), None)
            .await
            .unwrap()
            .issue
            .body;
        assert!(body.starts_with("Child of #50, key `"), "{body}");
    }
    assert_eq!(
        sub_links(&fake),
        (102..=106).map(IssueNumber).collect::<Vec<_>>()
    );
    let made = edges(&fake);
    assert_eq!(made.len(), named_edges().len());
    assert_eq!(made.into_iter().collect::<BTreeSet<_>>(), named_edges());
    // The existing child is not filed and takes its own blocked-by link on its issue.
    let f = filed.children.iter().find(|c| c.key == "f").unwrap();
    assert_eq!(f.state, TicketState::Existing);
    assert_eq!(f.child.issue, IssueNumber(EXISTING));
    let d = filed.children.iter().find(|c| c.key == "d").unwrap();
    assert_eq!(d.state, TicketState::Filed);
    assert_eq!(
        d.child.blocked_by,
        [ChildDependency::Sibling(1), ChildDependency::Sibling(2)]
    );
    let c = filed.children.iter().find(|c| c.key == "c").unwrap();
    assert_eq!(
        c.child.blocked_by,
        [
            ChildDependency::Sibling(0),
            ChildDependency::Issue(IssueNumber(WAIT))
        ]
    );
    assert_eq!(
        filed
            .links
            .iter()
            .filter(|link| link.kind == LinkAdded::SubIssue)
            .count(),
        5
    );
    assert_eq!(
        filed
            .links
            .iter()
            .filter(|link| link.kind == LinkAdded::BlockedBy)
            .count(),
        7
    );
}

#[tokio::test]
async fn children_carry_the_labels_tracker_components_builds() {
    let fake = seeded();
    let text = decomposition();
    let components = ComponentLabels::from_block(Some(&serde_json::json!({
        "source": "labels",
        "label": "{name}",
        "labels": { "core": "svc:core" },
    })))
    .expect("the block resolves");
    let (result, _) = round_labelled(&fake, &approved(&text), &components).await;
    result.unwrap();
    let labels: Vec<Vec<String>> = creates(&fake)
        .into_iter()
        .map(|(_, _, labels, _)| labels)
        .collect();
    assert_eq!(
        labels[..3],
        [
            vec!["mintswarm".to_owned(), "svc:core".to_owned()],
            vec!["mintswarm".to_owned(), "docs".to_owned()],
            vec![
                "mintswarm".to_owned(),
                "svc:core".to_owned(),
                "docs".to_owned()
            ],
        ]
    );
}

#[tokio::test]
async fn a_second_round_writes_nothing() {
    let fake = seeded();
    let text = decomposition();
    round(&fake, &approved(&text)).await.0.unwrap();
    let before = fake.writes().len();
    let (again, _) = round(&fake, &approved(&text)).await;
    let again = again.unwrap();
    assert_eq!(again.outcome, FileTicketsOutcome::Done);
    assert_eq!(fake.writes().len(), before);
    assert!(again.links.is_empty());
    assert_eq!(ticket_numbers(&again), all_tickets());
    assert!(again.children.iter().all(|c| c.state != TicketState::Filed));
}

#[tokio::test]
async fn each_child_carries_its_type_and_labels() {
    let fake = seeded();
    let mut existing = issue(EXISTING, None, "owner");
    existing.labels = vec!["legacy".to_owned(), "component:core".to_owned()];
    fake.add_issue(existing);
    let text = decomposition();
    let first = round(&fake, &approved(&text)).await.0.unwrap();
    let child = |filed: &Filed<FakeTrackerError>, key: &str| {
        let child = filed.children.iter().find(|c| c.key == key).unwrap();
        (child.state, child.issue_type, child.labels.clone())
    };
    let strings = |labels: &[&str]| labels.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        child(&first, "b"),
        (
            TicketState::Filed,
            Some(IssueType::Plan),
            strings(&["mintswarm", "component:docs"])
        )
    );
    // An existing issue carries what was read: here no mapped type and its own labels.
    assert_eq!(
        child(&first, "f"),
        (
            TicketState::Existing,
            None,
            strings(&["legacy", "component:core"])
        )
    );
    let mut relabelled = fake.read_issue(IssueNumber(103), None).await.unwrap().issue;
    relabelled.labels.push("extra".to_owned());
    fake.add_issue(relabelled);
    let second = round(&fake, &approved(&text)).await.0.unwrap();
    assert_eq!(
        child(&second, "b"),
        (
            TicketState::Found,
            Some(IssueType::Plan),
            strings(&["mintswarm", "component:docs", "extra"])
        )
    );
}

#[tokio::test]
async fn restart_after_the_fourth_child() {
    let fake = seeded();
    let text = decomposition();
    // Each create is a create and a link: the fifth create is the ninth filing write.
    fake.fail_write(9);
    let (first, _) = round(&fake, &approved(&text)).await;
    let first = first.unwrap();
    assert_eq!(first.outcome, FileTicketsOutcome::Partial);
    assert!(first.tickets.partial);
    assert!(matches!(
        first.error,
        Some(FakeTrackerError::WriteFailed(9))
    ));
    let filed: Vec<&str> = first
        .children
        .iter()
        .filter(|c| c.state == TicketState::Filed)
        .map(|c| c.key.as_str())
        .collect();
    assert_eq!(filed, ["a", "b", "c", "d"]);
    let (second, _) = round(&fake, &approved(&text)).await;
    let second = second.unwrap();
    assert_eq!(second.outcome, FileTicketsOutcome::Done);
    assert_eq!(ticket_numbers(&second), all_tickets());
    assert_eq!(creates(&fake).len(), 5);
    assert_eq!(sub_links(&fake).len(), 5);
    let made = edges(&fake);
    assert_eq!(made.len(), named_edges().len());
    assert_eq!(made.into_iter().collect::<BTreeSet<_>>(), named_edges());
}

#[tokio::test]
async fn restart_links_an_unlinked_child() {
    let fake = seeded();
    let text = decomposition();
    // The fourth child's link, after its create.
    fake.fail_write(8);
    let (first, _) = round(&fake, &approved(&text)).await;
    assert_eq!(first.unwrap().outcome, FileTicketsOutcome::Partial);
    let (second, _) = round(&fake, &approved(&text)).await;
    let second = second.unwrap();
    assert_eq!(second.outcome, FileTicketsOutcome::Done);
    let d = second.children.iter().find(|c| c.key == "d").unwrap();
    assert_eq!(d.state, TicketState::Found);
    assert_eq!(creates(&fake).len(), 5);
    assert_eq!(
        sub_links(&fake),
        (102..=106).map(IssueNumber).collect::<Vec<_>>()
    );
    assert_eq!(ticket_numbers(&second), all_tickets());
}

#[tokio::test]
async fn restart_inside_the_listing_lag() {
    let fake = seeded();
    let text = decomposition();
    fake.lag_listings(2);
    fake.fail_write(8);
    let (first, _) = round(&fake, &approved(&text)).await;
    assert_eq!(first.unwrap().outcome, FileTicketsOutcome::Partial);
    let (second, pauses) = round(&fake, &approved(&text)).await;
    let second = second.unwrap();
    assert_eq!(second.outcome, FileTicketsOutcome::Done);
    assert_eq!(pauses, [Duration::from_secs(5), Duration::from_secs(10)]);
    assert_eq!(creates(&fake).len(), 5);
    let d = second.children.iter().find(|c| c.key == "d").unwrap();
    assert_eq!(d.state, TicketState::Found);
}

#[tokio::test]
async fn a_first_round_reads_the_listing_three_times() {
    let fake = seeded();
    let (result, pauses) = round(&fake, &approved(&decomposition())).await;
    assert_eq!(result.unwrap().outcome, FileTicketsOutcome::Done);
    assert_eq!(pauses, [Duration::from_secs(5), Duration::from_secs(10)]);
    assert_eq!(fake.listings().len(), 3);
}

#[tokio::test]
async fn refuses_a_parent_that_is_not_plan_or_design() {
    for kind in [Some(IssueType::Implementation), None] {
        let text = decomposition();
        let fake = seeded_with(kind, &text);
        let (result, _) = round(&fake, &approved(&text)).await;
        assert!(
            matches!(result, Err(FileTicketsError::ParentType { issue: 50, found }) if found == kind),
            "{result:?}"
        );
        assert!(fake.writes().is_empty());
    }
    let text = decomposition();
    let design = seeded_with(Some(IssueType::Design), &text);
    let (result, _) = round(&design, &approved(&text)).await;
    assert_eq!(result.unwrap().outcome, FileTicketsOutcome::Done);
}

#[tokio::test]
async fn refuses_an_unknown_sibling_or_a_cycle() {
    for children in [
        CHILDREN.replace("depends_on: [d]}", "depends_on: [z]}"),
        CHILDREN.replace(
            "key: a, kind: implementation, title: \"feat(core): A\", components: [core], depends_on: []",
            "key: a, kind: implementation, title: \"feat(core): A\", components: [core], depends_on: [e]",
        ),
    ] {
        assert_ne!(children, CHILDREN);
        let text = decomposition_with(&children, &KEYS);
        let fake = seeded_with(Some(IssueType::Plan), &text);
        let (result, _) = round(&fake, &approved(&text)).await;
        assert!(
            matches!(result, Err(FileTicketsError::InputUnusable(_))),
            "{result:?}"
        );
        assert!(fake.writes().is_empty());
        assert!(fake.listings().is_empty());
    }
}

#[tokio::test]
async fn refuses_a_record_that_does_not_bind_the_decomposition() {
    let text = decomposition();
    // By another author.
    let fake = FakeTracker::new(Login(KEEPER.into())).with_filer(Login(KEEPER.into()));
    fake.add_issue(issue(PARENT.0, Some(IssueType::Plan), "owner"));
    fake.add_comment(
        &PARENT,
        record(
            &record_body(&digest(text.as_bytes()), false),
            "acme-bee[bot]",
        ),
    );
    let (result, _) = round(&fake, &approved(&text)).await;
    assert!(
        matches!(result, Err(FileTicketsError::InputUnusable(_))),
        "{result:?}"
    );
    // Binding another digest.
    let fake = FakeTracker::new(Login(KEEPER.into())).with_filer(Login(KEEPER.into()));
    fake.add_issue(issue(PARENT.0, Some(IssueType::Plan), "owner"));
    fake.add_comment(&PARENT, record(&record_body(&"0".repeat(64), true), KEEPER));
    let (result, _) = round(&fake, &approved(&text)).await;
    assert!(
        matches!(result, Err(FileTicketsError::InputUnusable(_))),
        "{result:?}"
    );
    assert!(fake.writes().is_empty());
    // A text that is not the digest given.
    let fake = seeded();
    let mut wrong = approved(&text);
    wrong.sha256 = "0".repeat(64);
    let (result, _) = round(&fake, &wrong).await;
    assert!(
        matches!(result, Err(FileTicketsError::InputUnusable(_))),
        "{result:?}"
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn the_artefact_is_read_and_held_to_the_records_digest() {
    let text = decomposition();
    let sha = digest(text.as_bytes());
    let fake = seeded();
    let listed = record_body(&sha, true);
    let read = approved_decomposition(&fake, PARENT, &listed, RECORD_URL, None)
        .await
        .unwrap();
    assert_eq!(read, approved(&text));
    assert!(
        approved_decomposition(&fake, PARENT, &listed, RECORD_URL, Some(ARTEFACT))
            .await
            .is_ok()
    );
    assert!(matches!(
        approved_decomposition(&fake, PARENT, &listed, RECORD_URL, Some(4)).await,
        Err(FileTicketsError::InputUnusable(_))
    ));
    let digest_only = record_body(&sha, false);
    assert!(matches!(
        approved_decomposition(&fake, PARENT, &digest_only, RECORD_URL, None).await,
        Err(FileTicketsError::InputUnusable(_))
    ));
    assert_eq!(
        approved_decomposition(&fake, PARENT, &digest_only, RECORD_URL, Some(ARTEFACT))
            .await
            .unwrap(),
        approved(&text)
    );
    let other = record_body(&"0".repeat(64), false);
    assert!(matches!(
        approved_decomposition(&fake, PARENT, &other, RECORD_URL, Some(ARTEFACT)).await,
        Err(FileTicketsError::InputUnusable(_))
    ));
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn refuses_two_issues_for_one_key_or_a_found_child_that_differs() {
    let text = decomposition();
    let fake = seeded();
    round(&fake, &approved(&text)).await.0.unwrap();
    // The issue filed for `a`, with a label taken off.
    let mut a = fake.read_issue(IssueNumber(102), None).await.unwrap().issue;
    a.labels.retain(|label| label != "component:core");
    fake.add_issue(a.clone());
    let before = fake.writes().len();
    let (result, _) = round(&fake, &approved(&text)).await;
    assert!(
        matches!(result, Err(FileTicketsError::InputUnusable(_))),
        "{result:?}"
    );
    // A second issue for `a`.
    a.labels.push("component:core".into());
    fake.add_issue(a.clone());
    let mut twin = a;
    twin.number = IssueNumber(107);
    twin.author = Login(KEEPER.into());
    fake.add_issue(twin);
    let (result, _) = round(&fake, &approved(&text)).await;
    assert!(
        matches!(result, Err(FileTicketsError::InputUnusable(_))),
        "{result:?}"
    );
    assert_eq!(fake.writes().len(), before);
}

#[tokio::test]
async fn the_listing_reads_only_issues_updated_since_the_record() {
    let fake = seeded();
    // An issue the keeper filed for `d` long before this approval, last updated before it.
    let mut stale = issue(90, Some(IssueType::Implementation), KEEPER);
    stale.body = "Child of #50, key `d`, after: `b`, `c`. Old. Decomposition: x\n".into();
    stale.labels = vec!["mintswarm".into(), "component:core".into()];
    fake.add_issue(stale);
    fake.set_updated(&IssueNumber(90), "2026-12-01T00:00:00Z");
    let (result, _) = round(&fake, &approved(&decomposition())).await;
    let filed = result.unwrap();
    assert_eq!(filed.outcome, FileTicketsOutcome::Done);
    let d = filed.children.iter().find(|c| c.key == "d").unwrap();
    assert_eq!(d.state, TicketState::Filed);
    assert_ne!(d.child.issue, IssueNumber(90));
    assert_eq!(creates(&fake).len(), 5);
    assert!(
        fake.listings()
            .iter()
            .all(|query| query.since.as_deref() == Some("2026-12-10T10:01:00Z"))
    );
}
