//! The approvals' plane facts through `Evaluator::run` over the fake tracker, with an in-memory
//! reader of the item's stored facts: a person's approve, changes or reject on a plan, design or
//! decomposition package stores one `decision_taken` on the request's run with its `human` wait,
//! or, without the request, on the latest started run or the placeholder run; a `plan approved`
//! label's record stores its own; an approved decomposition stores its `decomposed` root; each
//! value the approvals write stores a `state_changed` with cause `approval`; a judged-80 record
//! stores none; a facts read that fails writes nothing and asks for a retry; and a record posted
//! in an evaluation that state-sync's failure retries keeps its facts. The decision's, the
//! wait's and the root's ids equal the ones `tool fact decision` and `tool fact root` derive for
//! the same record.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use mintswarm_config::{
    AWAITING_APPROVAL, Action, ActionTable, ActionTrust, PLAN_APPROVED, PLANNING, People,
    REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode, Trust,
};
use mintswarm_core::approvals::trigger::{ApprovalCause, Sender};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::facts::ItemFacts;
use mintswarm_core::facts::plane::plane_origin;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::state_sync::queue::{Entry, Evaluated, Evaluator, FactWriter};
use mintswarm_core::testing::handles::{tracker_key, tracking_handles};
use mintswarm_core::testing::tracker::{FakeCall, FakeTracker, FakeWrite};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::facts::catalogue::{
    ActorKind, Band, Decision, DecisionKind, DecisionVerdict, DecisionWhere, Harness, ItemOutcome,
    Judge, LinkKind, ProvenanceSource, Run, Stage, StateCause, Trigger, WaitKind,
};
use mintswarm_domain::facts::ids::{FactId, ItemKey, SpanId, SpanKind};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanRef, kinds};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, MappingName, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::records::Json;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Artifact, Comment, Issue, IssueType, Link, Login, RepoRole};
use mintswarm_proto::otlp;
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{BindingEntry, PackageKind, binding_list};
use mintswarm_rules::decision_facts::{
    self, DecisionInput, REQUEST_UNRECORDED, RUN_UNRECORDED, placeholder, provenance,
};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{self as records, JudgedRecord, PENDING_DECISION};
use mintswarm_rules::render::message::Messages;
use mintswarm_rules::root_fact::item_root;
use serde_json::Value;

const REPO: &str = "mintswarm/mintswarm";
const BOT: &str = "bee[bot]";
const KEEPER: &str = "keeper[bot]";
const MAINTAINER: &str = "maintainer";
/// The main artefact's body on every issue, whatever the package's kind.
const MAIN_BODY: &str = "# Main\n";
/// The sha256 of [`MAIN_BODY`], the digest every package binds.
const SHA: &str = "3f81d490fecff0e6614b0e887b18b80cca52a9c51b6ddbb8557d4d416fabc909";
const WAITING: &str = "Waiting";
const IN_PROGRESS: &str = "In progress";
const PLAN_ARTIFACT: u64 = 2;
const DECISION_ARTIFACT: u64 = 3;
const SHADOW: u64 = 9;
const PACKAGE: u64 = 10;
const COMMAND: u64 = 11;
const PARENT: u64 = 2;
const CREATED_AT: &str = "2026-11-20T09:00:00Z";
const STARTED_AT: &str = "2026-11-24T09:00:00Z";
const REQUESTED_AT: &str = "2026-11-24T10:01:00Z";
const NOW: &str = "2026-11-24T11:00:00Z";

fn nanos(text: &str) -> u64 {
    parse_utc_seconds(text).unwrap() * 1_000_000_000
}

fn time(minute: u32) -> String {
    format!("2026-11-24T10:{minute:02}:00Z")
}

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn labels_source() -> FieldSource {
    FieldSource::Labels {
        label: "msw-state:{option}".to_owned(),
    }
}

/// The settings with `source`, every approval row trusting the issue's owner.
fn settings(source: &FieldSource) -> Settings {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    Settings {
        repository: REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: vec![Login(KEEPER.to_owned())],
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login(MAINTAINER.to_owned())],
            ..Trust::default()
        }
        .into(),
        state: StateSettings {
            source: source.clone(),
            status: StatusMode::IssueStatus,
            options: REQUIRED_OPTIONS
                .iter()
                .chain(&[PLAN_APPROVED])
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: match *name {
                        AWAITING_APPROVAL => Some(WAITING.to_owned()),
                        PLAN_APPROVED | PLANNING => Some(IN_PROGRESS.to_owned()),
                        _ => None,
                    },
                })
                .collect(),
        },
        actions: ActionTable::default()
            .with(Action::ApprovePlan, owner.clone())
            .with(Action::ApproveDesign, owner.clone())
            .with(Action::ApproveDecomposition, owner),
        commands_since: None,
        sources: Default::default(),
    }
}

fn comment_url(number: u64, id: u64) -> String {
    format!("https://github.com/{REPO}/issues/{number}#issuecomment-{id}")
}

fn artifact_url(number: u64, artifact: u64) -> String {
    format!("https://github.com/{REPO}/issues/{number}/artifacts/{artifact}")
}

fn comment_on(id: u64, number: u64, login: &str, minute: u32, body: &str) -> Comment {
    Comment {
        id,
        author: Login(login.to_owned()),
        author_is_bot: login.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: time(minute),
        updated_at: time(minute),
        url: comment_url(number, id),
    }
}

/// A decision record in Python's disk form.
fn decision_body() -> String {
    let tree = Json::Object(vec![
        (
            "tool".to_owned(),
            Json::String("mintswarm-approval-decision".to_owned()),
        ),
        ("version".to_owned(), Json::Int(3)),
        ("decision".to_owned(), Json::String("human".to_owned())),
    ]);
    json::to_file_text(&tree, Style::DISK)
}

fn entries(kind: PackageKind) -> Vec<BindingEntry> {
    let mut entries = vec![BindingEntry {
        kind: kind.artefact_kind(),
        sha256: SHA.to_owned(),
        number: PLAN_ARTIFACT,
    }];
    if kind == PackageKind::Plan {
        entries.push(BindingEntry {
            kind: ArtefactKind::Decision,
            sha256: digest(canonical(&decision_body()).as_bytes()),
            number: DECISION_ARTIFACT,
        });
    }
    entries
}

fn package(number: u64, kind: PackageKind) -> Comment {
    let mut body = format!(
        "{}\n{}\n{}\n",
        kind.marker(),
        kind.digest_line(SHA),
        binding_list(&entries(kind))
    );
    if kind == PackageKind::Plan {
        body.push_str(&format!(
            "- **Mode `shadow`:** decision **human**, `judged_decision` **auto** \
             ([decision]({}), [shadow record]({})).\n",
            artifact_url(number, DECISION_ARTIFACT),
            comment_url(number, SHADOW)
        ));
    }
    comment_on(PACKAGE, number, BOT, 1, &body)
}

/// The issue type a package of `kind` sits on.
fn issue_type(kind: PackageKind) -> IssueType {
    match kind {
        PackageKind::Plan => IssueType::Implementation,
        PackageKind::Design | PackageKind::Decomposition => IssueType::Plan,
    }
}

fn open_issue(number: u64, kind: IssueType) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned(), "component:core".to_owned()],
        issue_type: Some(kind),
        type_name: None,
        author: Login(MAINTAINER.to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// A fake with an issue `number` at `value` under `source`, created at [`CREATED_AT`], with a
/// `kind` package and its artefacts.
fn issue_in(number: u64, value: &str, kind: PackageKind, source: &FieldSource) -> Arc<FakeTracker> {
    let fake = FakeTracker::new(Login(BOT.to_owned()))
        .with_own_logins(vec![Login(BOT.to_owned()), Login(KEEPER.to_owned())]);
    fake.add_issue(open_issue(number, issue_type(kind)));
    fake.set_created_at(&IssueNumber(number), CREATED_AT);
    fake.put_field(&IssueNumber(number), source.clone(), value);
    fake.put_status(&IssueNumber(number), WAITING);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.set_now(NOW);
    fake.add_artifact(
        &IssueNumber(number),
        PLAN_ARTIFACT,
        Artifact {
            name: "Main".to_owned(),
            body: MAIN_BODY.to_owned(),
        },
    );
    if kind == PackageKind::Plan {
        let shadow = format!("## Shadow record\n\n{PENDING_DECISION}\n- **Reason:** none\n");
        fake.add_comment(
            &IssueNumber(number),
            comment_on(SHADOW, number, BOT, 0, &shadow),
        );
        fake.add_artifact(
            &IssueNumber(number),
            DECISION_ARTIFACT,
            Artifact {
                name: "Plan approval decision".to_owned(),
                body: decision_body(),
            },
        );
    }
    fake.add_comment(&IssueNumber(number), package(number, kind));
    Arc::new(fake)
}

fn issue(number: u64, value: &str, kind: PackageKind) -> Arc<FakeTracker> {
    issue_in(number, value, kind, &field_source())
}

fn command(fake: &FakeTracker, number: u64, body: &str) {
    fake.add_comment(
        &IssueNumber(number),
        comment_on(COMMAND, number, MAINTAINER, 5, body),
    );
}

/// Gives issue `number` the parent [`PARENT`].
fn with_parent(fake: &FakeTracker, number: u64) {
    fake.add_issue(open_issue(PARENT, IssueType::Plan));
    fake.set_links(
        &IssueNumber(number),
        vec![Link {
            kind: mintswarm_domain::tracker::LinkKind::Parent,
            number: PARENT,
        }],
    );
}

/// The item's stored facts, as the facts table would give them; `None` fails the read.
struct Stored(Option<Vec<Fact>>);

impl ItemFacts for Stored {
    fn item_facts<'a>(
        &'a self,
        key: &'a ItemKey,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Fact>, String>> + Send + 'a>> {
        let read = match &self.0 {
            Some(facts) => Ok(facts
                .iter()
                .filter(|fact| fact.item().key() == key)
                .cloned()
                .collect()),
            None => Err("the facts table is down".to_owned()),
        };
        Box::pin(async move { read })
    }
}

fn writer() -> FactWriter {
    FactWriter {
        origin: plane_origin("0190a9b8-0000-7000-8000-000000000002", "plane-host"),
        tracker: Tracker {
            tracker_key: TrackerKey::new("issues").unwrap(),
            kind: Host::Github,
            locator: REPO.to_owned(),
            field_account: None,
            installation_id: None,
            role: TrackerRole::Tracking,
            mapping: MappingName::new("default").unwrap(),
            target: None,
        },
        components: None,
        component_names: BTreeSet::new(),
    }
}

/// One evaluation of `entry` on `number` with `source`, its approvals line and state-sync's,
/// when it ran.
async fn evaluate_in(
    fake: &Arc<FakeTracker>,
    number: u64,
    entry: &Entry,
    stored: Option<Stored>,
    source: &FieldSource,
) -> (Evaluated, Value, Option<Value>) {
    let fake = Arc::clone(fake);
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = Arc::clone(&lines);
    let evaluator = Evaluator::new(
        tracking_handles(fake),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        settings(source),
    )
    .with_approvals()
    .with_facts(writer())
    .with_sink(Arc::new(move |line: &str| {
        sink.lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    let evaluator = match stored {
        Some(stored) => evaluator.with_item_facts(Arc::new(stored)),
        None => evaluator,
    };
    let evaluated = evaluator.run(IssueNumber(number), entry).await.unwrap();
    let lines = lines.lock().unwrap();
    let line = |name: &str| lines.iter().find(|line| line["evaluator"] == name).cloned();
    (evaluated, line("approvals").unwrap(), line("state_sync"))
}

async fn evaluate(
    fake: &Arc<FakeTracker>,
    number: u64,
    entry: &Entry,
    stored: Option<Stored>,
) -> (Evaluated, Value) {
    let (evaluated, line, _) = evaluate_in(fake, number, entry, stored, &field_source()).await;
    (evaluated, line)
}

fn triggered() -> Entry {
    Entry::approvals(ApprovalCause::Triggered)
}

fn decoded(evaluated: &Evaluated) -> Vec<Fact> {
    evaluated
        .facts
        .iter()
        .map(|export| otlp::decode(export).unwrap())
        .collect()
}

/// The issue as the journal's facts name it.
fn journal_item(number: u64, kind: IssueType) -> Item {
    Item::new(
        format!("github.com/{REPO}#{number}").parse().unwrap(),
        kind,
        vec!["core".to_owned()],
    )
}

fn run_span(id: &str) -> SpanRef {
    SpanRef {
        span: SpanKind::StageRun,
        local: vec![id.to_owned()],
    }
}

fn stage_of(kind: PackageKind) -> Stage {
    match kind {
        PackageKind::Plan => Stage::Plan,
        PackageKind::Design => Stage::Design,
        PackageKind::Decomposition => Stage::Decompose,
    }
}

fn decision_kind(kind: PackageKind) -> DecisionKind {
    match kind {
        PackageKind::Plan => DecisionKind::PlanApproval,
        PackageKind::Design => DecisionKind::DesignApproval,
        PackageKind::Decomposition => DecisionKind::DecompositionApproval,
    }
}

fn started(number: u64, kind: PackageKind, id: &str, at: &str) -> Fact {
    Fact::StageRunStarted(LogFact {
        item: journal_item(number, issue_type(kind)),
        time: nanos(at),
        concerns: Some(run_span(id)),
        attributes: kinds::StageRunStarted {
            provenance: provenance(ProvenanceSource::Session, Vec::new()),
            run: Run {
                stage: stage_of(kind),
                harness: Harness::Claude,
                effort: None,
                round: 1,
                id: id.to_owned(),
                trigger: Trigger::Pipeline,
            },
        },
    })
}

/// The package's request as `package-request.sh` or `plan-package.sh` records it.
fn requested(number: u64, kind: PackageKind, run: &str) -> Fact {
    Fact::DecisionRequested(LogFact {
        item: journal_item(number, issue_type(kind)),
        time: nanos(REQUESTED_AT),
        concerns: Some(run_span(run)),
        attributes: kinds::DecisionRequested {
            provenance: provenance(ProvenanceSource::Tool, Vec::new()),
            decision: Decision {
                kind: decision_kind(kind),
                required: true,
                place: DecisionWhere::Github,
                url: Some(comment_url(number, PACKAGE)),
            },
        },
    })
}

fn scored(number: u64, kind: PackageKind, judge: Judge, run: &str, at: &str) -> Fact {
    Fact::ConfidenceScored(LogFact {
        item: journal_item(number, issue_type(kind)),
        time: nanos(at),
        concerns: Some(run_span(run)),
        attributes: kinds::ConfidenceScored {
            provenance: provenance(ProvenanceSource::Session, Vec::new()),
            judge,
            value: 0.9,
            band: Band::Safe,
            threshold: 0.8,
            hard_triggers: None,
        },
    })
}

/// The judge whose scores a decision on `kind` follows; the plan judge stands in for a design,
/// which no judge follows.
fn judge_of(kind: PackageKind) -> Judge {
    match kind {
        PackageKind::Plan | PackageKind::Design => Judge::Plan,
        PackageKind::Decomposition => Judge::Decomposition,
    }
}

/// The other judge, whose later score a decision never names.
fn other_judge(kind: PackageKind) -> Judge {
    match kind {
        PackageKind::Decomposition => Judge::Plan,
        PackageKind::Plan | PackageKind::Design => Judge::Decomposition,
    }
}

/// A journal with the stage's run, two scores of the matching judge, a later one of another
/// judge, and the package's request.
fn journal(number: u64, kind: PackageKind) -> Vec<Fact> {
    vec![
        started(number, kind, "run-1", STARTED_AT),
        scored(
            number,
            kind,
            judge_of(kind),
            "run-1",
            "2026-11-24T09:30:00Z",
        ),
        scored(
            number,
            kind,
            judge_of(kind),
            "run-1",
            "2026-11-24T09:45:00Z",
        ),
        scored(
            number,
            kind,
            other_judge(kind),
            "run-1",
            "2026-11-24T09:50:00Z",
        ),
        requested(number, kind, "run-1"),
    ]
}

fn taken(facts: &[Fact]) -> Vec<&LogFact<kinds::DecisionTaken>> {
    facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::DecisionTaken(log) => Some(log),
            _ => None,
        })
        .collect()
}

fn waits(facts: &[Fact]) -> Vec<&Fact> {
    facts
        .iter()
        .filter(|fact| matches!(fact, Fact::Wait(_)))
        .collect()
}

fn roots(facts: &[Fact]) -> Vec<&Fact> {
    facts
        .iter()
        .filter(|fact| matches!(fact, Fact::ItemRoot(_)))
        .collect()
}

fn changes(facts: &[Fact]) -> Vec<&LogFact<kinds::StateChanged>> {
    facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::StateChanged(log) => Some(log),
            _ => None,
        })
        .collect()
}

/// The decision `tool fact decision` builds over `journal` for the same record: source `tool`,
/// no item given, the package as the request URL.
fn tool_decision(
    journal: &[Fact],
    number: u64,
    kind: PackageKind,
    url: &str,
    at: &str,
    verdict: DecisionVerdict,
) -> Vec<Fact> {
    decision_facts::decision(
        journal,
        &DecisionInput {
            kind: decision_kind(kind),
            stages: &[stage_of(kind)],
            url: Some(url.to_owned()),
            place: DecisionWhere::Github,
            request_url: Some(&comment_url(number, PACKAGE)),
            time: nanos(at),
            actor_kind: ActorKind::Human,
            actor: MAINTAINER.to_owned(),
            verdict,
            source: ProvenanceSource::Tool,
            item: None,
        },
    )
    .unwrap()
}

fn ids(facts: &[Fact]) -> Vec<(Option<FactId>, SpanId)> {
    facts
        .iter()
        .map(|fact| (fact.fact_id(), fact.span_id()))
        .collect()
}

const COMMANDS: [(&str, DecisionVerdict); 3] = [
    ("approve", DecisionVerdict::Approved),
    (
        "changes\nSplit the reader.",
        DecisionVerdict::ChangesRequested,
    ),
    ("reject", DecisionVerdict::Rejected),
];

#[tokio::test]
async fn a_command_with_its_request_stores_one_decision_on_the_requests_run() {
    for kind in PackageKind::ALL {
        for (body, verdict) in COMMANDS {
            let number = 4;
            let fake = issue(number, AWAITING_APPROVAL, kind);
            command(&fake, number, body);
            let journal = journal(number, kind);
            let (evaluated, line) = evaluate(
                &fake,
                number,
                &triggered(),
                Some(Stored(Some(journal.clone()))),
            )
            .await;
            let case = format!("{kind:?} {body:?}: {line}");
            assert_eq!(line["outcome"], "judged", "{case}");
            assert_eq!(line["facts"]["decision"], "built", "{case}");
            assert_eq!(line["facts"]["wait"], "built", "{case}");
            assert!(!evaluated.retry, "{case}");
            let facts = decoded(&evaluated);
            let taken = taken(&facts);
            assert_eq!(taken.len(), 1, "{case}");
            let log = taken[0];
            assert_eq!(log.item.key().number(), number);
            assert_eq!(log.time, nanos(&time(5)), "{case}");
            assert_eq!(log.concerns, Some(run_span("run-1")), "{case}");
            assert_eq!(log.attributes.provenance.source, ProvenanceSource::Plane);
            assert_eq!(log.attributes.provenance.gaps, None, "{case}");
            assert_eq!(log.attributes.actor.kind, ActorKind::Human);
            assert_eq!(log.attributes.actor.id.as_deref(), Some(MAINTAINER));
            assert_eq!(log.attributes.decision.kind, decision_kind(kind));
            assert_eq!(log.attributes.decision.place, DecisionWhere::Github);
            assert_eq!(
                log.attributes.decision.url.as_deref(),
                Some(comment_url(number, COMMAND).as_str()),
                "{case}"
            );
            assert_eq!(log.attributes.verdict, verdict, "{case}");
            let expected = match kind {
                PackageKind::Design => None,
                PackageKind::Plan | PackageKind::Decomposition => journal[2].fact_id(),
            };
            assert_eq!(log.attributes.confidence_fact, expected, "{case}");
            let tool = tool_decision(
                &journal,
                number,
                kind,
                &comment_url(number, COMMAND),
                &time(5),
                verdict,
            );
            let plane: Vec<Fact> = facts
                .iter()
                .filter(|fact| matches!(fact, Fact::DecisionTaken(_) | Fact::Wait(_)))
                .cloned()
                .collect();
            assert_eq!(ids(&plane), ids(&tool), "{case}");
        }
    }
}

#[tokio::test]
async fn a_decision_with_its_request_stores_the_human_wait() {
    let number = 4;
    let fake = issue(number, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, number, "approve");
    let journal = journal(number, PackageKind::Plan);
    let (evaluated, _) = evaluate(
        &fake,
        number,
        &triggered(),
        Some(Stored(Some(journal.clone()))),
    )
    .await;
    let facts = decoded(&evaluated);
    let waits = waits(&facts);
    assert_eq!(waits.len(), 1);
    let Fact::Wait(wait) = waits[0] else {
        unreachable!()
    };
    assert_eq!(
        (wait.start, wait.end),
        (nanos(REQUESTED_AT), nanos(&time(5)))
    );
    assert_eq!(wait.attributes.wait.kind, WaitKind::Human);
    assert_eq!(
        wait.concerns.local,
        [
            "human".to_owned(),
            journal[4].fact_id().unwrap().to_string()
        ]
    );
    let tool = tool_decision(
        &journal,
        number,
        PackageKind::Plan,
        &comment_url(number, COMMAND),
        &time(5),
        DecisionVerdict::Approved,
    );
    assert_eq!(waits[0].span_id(), tool[1].span_id());
}

#[tokio::test]
async fn a_decision_without_its_request_goes_on_the_latest_run_or_the_placeholder() {
    for kind in PackageKind::ALL {
        let number = 5;
        let two_runs = vec![
            started(number, kind, "run-1", STARTED_AT),
            started(number, kind, "run-2", "2026-11-24T09:20:00Z"),
            scored(
                number,
                kind,
                judge_of(kind),
                "run-2",
                "2026-11-24T09:30:00Z",
            ),
        ];
        let no_run = vec![scored(
            number,
            kind,
            judge_of(kind),
            "run-1",
            "2026-11-24T09:30:00Z",
        )];
        for (journal, run, gaps) in [
            (
                two_runs,
                run_span("run-2"),
                vec![REQUEST_UNRECORDED.to_owned()],
            ),
            (
                no_run,
                placeholder(stage_of(kind)),
                vec![REQUEST_UNRECORDED.to_owned(), RUN_UNRECORDED.to_owned()],
            ),
        ] {
            let fake = issue(number, AWAITING_APPROVAL, kind);
            command(&fake, number, "reject");
            let (evaluated, line) = evaluate(
                &fake,
                number,
                &triggered(),
                Some(Stored(Some(journal.clone()))),
            )
            .await;
            assert_eq!(line["facts"]["decision"], "built", "{line}");
            assert!(line["facts"]["wait"].is_null(), "{line}");
            let facts = decoded(&evaluated);
            let taken = taken(&facts);
            assert_eq!(taken.len(), 1, "{kind:?}");
            assert_eq!(taken[0].concerns, Some(run.clone()), "{kind:?}");
            assert_eq!(taken[0].attributes.provenance.gaps, Some(gaps), "{kind:?}");
            let expected = match kind {
                PackageKind::Design => None,
                _ => journal.last().unwrap().fact_id(),
            };
            assert_eq!(taken[0].attributes.confidence_fact, expected, "{kind:?}");
            assert!(waits(&facts).is_empty(), "{kind:?}");
            let tool = tool_decision(
                &journal,
                number,
                kind,
                &comment_url(number, COMMAND),
                &time(5),
                DecisionVerdict::Rejected,
            );
            assert_eq!(ids(&facts[..1]), ids(&tool), "{kind:?}");
        }
    }
}

#[tokio::test]
async fn a_labels_record_stores_its_decision_at_the_records_url_and_time() {
    let number = 6;
    let fake = issue(number, PLAN_APPROVED, PackageKind::Plan);
    let sender = Sender {
        login: Login(MAINTAINER.to_owned()),
        is_bot: false,
        at: time(5),
    };
    let entry = Entry {
        label: Some(sender),
        ..triggered()
    };
    let journal = journal(number, PackageKind::Plan);
    let (evaluated, line) =
        evaluate(&fake, number, &entry, Some(Stored(Some(journal.clone())))).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    let record = fake
        .comments(&IssueNumber(number))
        .into_iter()
        .find(|comment| records::read(&comment.body).is_some() && comment.id != PACKAGE)
        .expect("the label's record");
    let facts = decoded(&evaluated);
    let taken = taken(&facts);
    assert_eq!(taken.len(), 1, "{line}");
    assert_eq!(
        taken[0].attributes.decision.url.as_deref(),
        Some(record.url.as_str())
    );
    assert_eq!(taken[0].time, nanos(&record.created_at));
    assert_eq!(taken[0].attributes.actor.id.as_deref(), Some(MAINTAINER));
    assert_eq!(taken[0].attributes.actor.kind, ActorKind::Human);
    let tool = tool_decision(
        &journal,
        number,
        PackageKind::Plan,
        &record.url,
        &record.created_at,
        DecisionVerdict::Approved,
    );
    assert_eq!(
        Fact::DecisionTaken(taken[0].clone()).fact_id(),
        tool[0].fact_id()
    );
}

#[tokio::test]
async fn an_approved_decomposition_stores_its_decomposed_root() {
    let number = 7;
    for parented in [true, false] {
        let fake = issue(number, AWAITING_APPROVAL, PackageKind::Decomposition);
        if parented {
            with_parent(&fake, number);
        }
        command(&fake, number, "approve");
        let journal = journal(number, PackageKind::Decomposition);
        let (evaluated, line) =
            evaluate(&fake, number, &triggered(), Some(Stored(Some(journal)))).await;
        assert_eq!(line["facts"]["root"], "built", "{line}");
        let facts = decoded(&evaluated);
        let roots = roots(&facts);
        assert_eq!(roots.len(), 1, "{line}");
        let Fact::ItemRoot(root) = roots[0] else {
            unreachable!()
        };
        assert_eq!(root.attributes.outcome, ItemOutcome::Decomposed);
        assert_eq!(root.attributes.landed_by, None);
        assert_eq!((root.start, root.end), (nanos(CREATED_AT), nanos(&time(5))));
        let parent_key: ItemKey = format!("github.com/{REPO}#{PARENT}").parse().unwrap();
        if parented {
            assert_eq!(root.links.len(), 1);
            assert_eq!(root.links[0].linked.kind, LinkKind::Parent);
            assert_eq!(root.links[0].target.item, parent_key);
        } else {
            assert!(root.links.is_empty());
        }
        let tool = item_root(
            journal_item(number, IssueType::Plan),
            nanos(CREATED_AT),
            nanos(&time(5)),
            ItemOutcome::Decomposed,
            None,
            parented.then_some(parent_key),
            provenance(ProvenanceSource::Tool, Vec::new()),
        );
        let Fact::ItemRoot(tool_root) = &tool else {
            unreachable!()
        };
        assert_eq!(roots[0].span_id(), tool.span_id());
        assert_eq!(
            (root.start, root.end, &root.links, root.attributes.outcome),
            (
                tool_root.start,
                tool_root.end,
                &tool_root.links,
                tool_root.attributes.outcome
            )
        );
    }
}

#[tokio::test]
async fn only_an_approved_decomposition_stores_a_root() {
    for (kind, body) in [
        (PackageKind::Decomposition, "reject"),
        (PackageKind::Decomposition, "changes"),
        (PackageKind::Design, "approve"),
        (PackageKind::Plan, "approve"),
    ] {
        let number = 8;
        let fake = issue(number, AWAITING_APPROVAL, kind);
        command(&fake, number, body);
        let (evaluated, line) = evaluate(
            &fake,
            number,
            &triggered(),
            Some(Stored(Some(journal(number, kind)))),
        )
        .await;
        assert_eq!(line["facts"]["root"], "skipped", "{kind:?} {body}: {line}");
        assert!(roots(&decoded(&evaluated)).is_empty());
    }
}

#[tokio::test]
async fn each_value_the_approvals_write_stores_a_state_changed() {
    let number = 9;
    // A decision's target.
    let fake = issue(number, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, number, "approve");
    let (evaluated, line) =
        evaluate(&fake, number, &triggered(), Some(Stored(Some(Vec::new())))).await;
    assert_eq!(line["facts"]["state_changed"], 1, "{line}");
    let facts = decoded(&evaluated);
    let changed = changes(&facts);
    assert_eq!(changed.len(), 1);
    assert_eq!(
        (
            changed[0].attributes.from.as_str(),
            changed[0].attributes.to.as_str()
        ),
        (AWAITING_APPROVAL, PLAN_APPROVED)
    );
    assert_eq!(changed[0].attributes.cause, Some(StateCause::Approval));
    assert_eq!(changed[0].attributes.delivery, None);
    assert_eq!(
        changed[0].attributes.provenance.source,
        ProvenanceSource::Plane
    );
    assert_eq!(changed[0].item.key().number(), number);

    // Opening the wait.
    let fake = issue(number, PLANNING, PackageKind::Plan);
    let (evaluated, line) = evaluate(
        &fake,
        number,
        &Entry::approvals(ApprovalCause::Opened),
        Some(Stored(Some(Vec::new()))),
    )
    .await;
    let facts = decoded(&evaluated);
    let changed = changes(&facts);
    assert_eq!(changed.len(), 1, "{line}");
    assert_eq!(
        (
            changed[0].attributes.from.as_str(),
            changed[0].attributes.to.as_str()
        ),
        (PLANNING, AWAITING_APPROVAL)
    );
    assert_eq!(changed[0].attributes.cause, Some(StateCause::Approval));
    assert!(line["facts"]["decision"].is_null(), "{line}");

    // A set-back of a hand-set `plan approved`.
    let fake = issue(number, PLAN_APPROVED, PackageKind::Plan);
    let (evaluated, line) = evaluate(&fake, number, &triggered(), None).await;
    let facts = decoded(&evaluated);
    let changed = changes(&facts);
    assert_eq!(changed.len(), 1, "{line}");
    assert_eq!(
        (
            changed[0].attributes.from.as_str(),
            changed[0].attributes.to.as_str()
        ),
        (PLAN_APPROVED, AWAITING_APPROVAL)
    );
}

#[tokio::test]
async fn a_labels_pair_repair_to_the_same_value_stores_no_state_changed() {
    let number = 10;
    let source = labels_source();
    let fake = issue_in(number, AWAITING_APPROVAL, PackageKind::Plan, &source);
    fake.put_conflict(
        &IssueNumber(number),
        source.clone(),
        &[PLAN_APPROVED, AWAITING_APPROVAL],
    );
    let sender = Sender {
        login: Login(MAINTAINER.to_owned()),
        is_bot: false,
        at: time(5),
    };
    let entry = Entry {
        label: Some(sender),
        ..triggered()
    };
    let (evaluated, line, _) = evaluate_in(
        &fake,
        number,
        &entry,
        Some(Stored(Some(Vec::new()))),
        &source,
    )
    .await;
    assert!(
        fake.writes().iter().any(|write| matches!(
            write,
            FakeWrite::SetField { option: Some(value), .. } if value == PLAN_APPROVED
        )),
        "{line}"
    );
    assert_eq!(line["facts"]["state_changed"], 0, "{line}");
    let facts = decoded(&evaluated);
    assert!(changes(&facts).is_empty(), "{facts:?}");
    assert_eq!(taken(&facts).len(), 1, "the label's decision: {line}");
}

#[tokio::test]
async fn a_judged_record_stores_no_fact() {
    let number = 11;
    let fake = issue(number, AWAITING_APPROVAL, PackageKind::Plan);
    let judged = records::judged_record(
        &Messages::builtin(),
        &JudgedRecord {
            kind: PackageKind::Plan,
            keeper: KEEPER,
            time: &time(6),
            package_url: &comment_url(number, PACKAGE),
            sha256: SHA,
            confidence: "Safe · 92",
            assessment_url: &artifact_url(number, 5),
            shadow_url: Some(&comment_url(number, SHADOW)),
            exemption: false,
        },
    )
    .unwrap()
    .text;
    fake.add_comment(
        &IssueNumber(number),
        comment_on(12, number, KEEPER, 6, &judged),
    );
    let (evaluated, line) = evaluate(
        &fake,
        number,
        &triggered(),
        Some(Stored(Some(journal(number, PackageKind::Plan)))),
    )
    .await;
    assert!(
        fake.writes().iter().any(|write| matches!(
            write,
            FakeWrite::SetField { option: Some(value), .. } if value == PLAN_APPROVED
        )),
        "the completion pass writes the value: {line}"
    );
    assert!(evaluated.facts.is_empty(), "{line}");
    assert_eq!(line["facts"]["state_changed"], 0, "{line}");
    assert!(line["facts"]["decision"].is_null(), "{line}");
}

#[tokio::test]
async fn a_failed_facts_read_writes_nothing_and_asks_for_a_retry() {
    let number = 12;
    for kind in PackageKind::ALL {
        let fake = issue(number, AWAITING_APPROVAL, kind);
        command(&fake, number, "approve");
        let (evaluated, line) = evaluate(&fake, number, &triggered(), Some(Stored(None))).await;
        assert!(fake.writes().is_empty(), "{kind:?}: {line}");
        assert_eq!(line["outcome"], "failed", "{line}");
        assert_eq!(line["retry"], true, "{line}");
        assert!(evaluated.retry);
        assert!(evaluated.facts.is_empty(), "{line}");
    }
}

#[tokio::test]
async fn a_failed_parent_read_of_an_approved_decomposition_writes_nothing_and_asks_for_a_retry() {
    let number = 17;
    let fake = issue(number, AWAITING_APPROVAL, PackageKind::Decomposition);
    with_parent(&fake, number);
    command(&fake, number, "approve");
    fake.fail_next_call(FakeCall::ReadParent);
    let journal = journal(number, PackageKind::Decomposition);
    let (evaluated, line) = evaluate(
        &fake,
        number,
        &triggered(),
        Some(Stored(Some(journal.clone()))),
    )
    .await;
    assert!(fake.writes().is_empty(), "{line}");
    assert_eq!(line["outcome"], "failed", "{line}");
    assert_eq!(line["retry"], true, "{line}");
    assert!(
        line["detail"].as_str().unwrap().contains("parent read"),
        "{line}"
    );
    assert!(evaluated.retry);
    assert!(evaluated.facts.is_empty(), "{line}");
    // The retry reads the parent and records the root with its link.
    let (evaluated, line) =
        evaluate(&fake, number, &triggered(), Some(Stored(Some(journal)))).await;
    assert_eq!(line["facts"]["root"], "built", "{line}");
    let facts = decoded(&evaluated);
    let roots = roots(&facts);
    let Fact::ItemRoot(root) = roots[0] else {
        unreachable!()
    };
    assert_eq!(root.links.len(), 1, "{line}");
}

#[tokio::test]
async fn a_record_whose_facts_were_lost_gets_them_from_the_next_evaluation_once() {
    let number = 18;
    for kind in PackageKind::ALL {
        let fake = issue(number, AWAITING_APPROVAL, kind);
        command(&fake, number, "approve");
        let journal = journal(number, kind);
        let (first, line) = evaluate(
            &fake,
            number,
            &triggered(),
            Some(Stored(Some(journal.clone()))),
        )
        .await;
        assert_eq!(line["facts"]["decision"], "built", "{kind:?}: {line}");
        let lost = decoded(&first);
        // The first evaluation's facts never reach the table, as after a crash or a lapsed lease:
        // the next evaluation finds the record and builds them again, with the same ids.
        let (again, line) = evaluate(
            &fake,
            number,
            &triggered(),
            Some(Stored(Some(journal.clone()))),
        )
        .await;
        assert_eq!(line["outcome"], "judged", "{kind:?}: {line}");
        assert_eq!(line["facts"]["decision"], "built", "{kind:?}: {line}");
        let rebuilt = decoded(&again);
        let ids = |facts: &[Fact]| -> Vec<Option<FactId>> {
            facts
                .iter()
                .filter(|fact| matches!(fact, Fact::DecisionTaken(_)))
                .map(Fact::fact_id)
                .collect()
        };
        assert_eq!(ids(&rebuilt), ids(&lost), "{kind:?}: {line}");
        assert_eq!(taken(&rebuilt).len(), 1, "{kind:?}: {line}");
        assert_eq!(
            waits(&rebuilt).len(),
            waits(&lost).len(),
            "{kind:?}: {line}"
        );
        assert_eq!(
            roots(&rebuilt)
                .iter()
                .map(|root| root.span_id())
                .collect::<Vec<_>>(),
            roots(&lost)
                .iter()
                .map(|root| root.span_id())
                .collect::<Vec<_>>(),
            "{kind:?}: {line}"
        );
        // Once they are stored, a further evaluation adds nothing.
        let mut stored = journal;
        stored.extend(rebuilt);
        let (third, line) = evaluate(&fake, number, &triggered(), Some(Stored(Some(stored)))).await;
        assert_eq!(line["facts"]["decision"], "stored", "{kind:?}: {line}");
        let third = decoded(&third);
        assert!(taken(&third).is_empty(), "{kind:?}: {line}");
        assert!(
            waits(&third).is_empty() && roots(&third).is_empty(),
            "{kind:?}: {line}"
        );
    }
}

#[tokio::test]
async fn a_failed_facts_read_beside_a_completed_record_fails_nothing() {
    let number = 19;
    for kind in PackageKind::ALL {
        let fake = issue(number, AWAITING_APPROVAL, kind);
        command(&fake, number, "approve");
        let journal = journal(number, kind);
        let (_, line) = evaluate(&fake, number, &triggered(), Some(Stored(Some(journal)))).await;
        assert_eq!(line["facts"]["decision"], "built", "{kind:?}: {line}");
        // The facts table is down when the next evaluation finds the completed record: the
        // evaluation finishes as before, and only the recovery waits for a later one.
        let (evaluated, line) = evaluate(&fake, number, &triggered(), Some(Stored(None))).await;
        assert_eq!(line["outcome"], "judged", "{kind:?}: {line}");
        assert_eq!(line["retry"], false, "{kind:?}: {line}");
        assert!(!evaluated.retry, "{kind:?}: {line}");
        assert_eq!(line["facts"]["decision"], "unrecorded", "{kind:?}: {line}");
        assert!(
            line["facts"]["decision_error"]
                .as_str()
                .is_some_and(|error| error.contains("the facts table is down")),
            "{kind:?}: {line}"
        );
        let root = if kind == PackageKind::Decomposition {
            "unrecorded"
        } else {
            "skipped"
        };
        assert_eq!(line["facts"]["root"], root, "{kind:?}: {line}");
        let facts = decoded(&evaluated);
        assert!(taken(&facts).is_empty(), "{kind:?}: {line}");
        assert!(roots(&facts).is_empty(), "{kind:?}: {line}");
    }
}

#[tokio::test]
async fn a_recovered_decomposition_whose_parent_read_fails_stores_its_root_once_later() {
    let number = 20;
    let fake = issue(number, AWAITING_APPROVAL, PackageKind::Decomposition);
    with_parent(&fake, number);
    command(&fake, number, "approve");
    let journal = journal(number, PackageKind::Decomposition);
    // The first evaluation's facts are lost, as after a crash or a lapsed lease.
    let (_, line) = evaluate(
        &fake,
        number,
        &triggered(),
        Some(Stored(Some(journal.clone()))),
    )
    .await;
    assert_eq!(line["facts"]["root"], "built", "{line}");
    // The completion pass reads the facts but not the parent: it builds neither the decision nor
    // the root, and fails nothing.
    fake.fail_next_call(FakeCall::ReadParent);
    let (evaluated, line) = evaluate(
        &fake,
        number,
        &triggered(),
        Some(Stored(Some(journal.clone()))),
    )
    .await;
    assert_eq!(
        (&line["outcome"], &line["retry"]),
        (&"judged".into(), &false.into()),
        "{line}"
    );
    assert_eq!(line["facts"]["decision"], "unrecorded", "{line}");
    assert_eq!(line["facts"]["root"], "unrecorded", "{line}");
    let facts = decoded(&evaluated);
    assert!(
        taken(&facts).is_empty() && roots(&facts).is_empty(),
        "{line}"
    );
    // The next one reads both and builds both.
    let (evaluated, line) = evaluate(
        &fake,
        number,
        &triggered(),
        Some(Stored(Some(journal.clone()))),
    )
    .await;
    assert_eq!(line["facts"]["decision"], "built", "{line}");
    assert_eq!(line["facts"]["root"], "built", "{line}");
    let built = decoded(&evaluated);
    assert_eq!((taken(&built).len(), roots(&built).len()), (1, 1), "{line}");
    let Fact::ItemRoot(root) = roots(&built)[0] else {
        unreachable!()
    };
    assert_eq!(root.links.len(), 1, "{line}");
    // Once both are stored, nothing more is built.
    let mut stored = journal.clone();
    stored.extend(built.iter().cloned());
    let (evaluated, line) = evaluate(&fake, number, &triggered(), Some(Stored(Some(stored)))).await;
    assert_eq!(line["facts"]["decision"], "stored", "{line}");
    assert_eq!(line["facts"]["root"], "stored", "{line}");
    assert!(roots(&decoded(&evaluated)).is_empty(), "{line}");
    // A stored decision without its root gets the root alone.
    let mut stored = journal;
    stored.extend(
        built
            .iter()
            .filter(|fact| !matches!(fact, Fact::ItemRoot(_)))
            .cloned(),
    );
    let (evaluated, line) = evaluate(&fake, number, &triggered(), Some(Stored(Some(stored)))).await;
    assert_eq!(line["facts"]["decision"], "stored", "{line}");
    assert_eq!(line["facts"]["root"], "built", "{line}");
    let facts = decoded(&evaluated);
    assert!(taken(&facts).is_empty(), "{line}");
    assert_eq!(
        roots(&facts)
            .iter()
            .map(|root| root.span_id())
            .collect::<Vec<_>>(),
        roots(&built)
            .iter()
            .map(|root| root.span_id())
            .collect::<Vec<_>>(),
        "{line}"
    );
}

#[tokio::test]
async fn without_a_reader_the_decision_is_unrecorded() {
    let number = 13;
    let fake = issue(number, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, number, "approve");
    let (evaluated, line) = evaluate(&fake, number, &triggered(), None).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(line["facts"]["decision"], "unrecorded", "{line}");
    assert_eq!(
        line["facts"]["decision_error"], "no item facts reader",
        "{line}"
    );
    let facts = decoded(&evaluated);
    assert!(taken(&facts).is_empty());
    assert_eq!(changes(&facts).len(), 1, "the value's write still counts");
}

#[tokio::test]
async fn a_record_posted_before_state_syncs_failure_keeps_its_facts() {
    let number = 14;
    let fake = issue(number, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, number, "approve");
    fake.fail_blocked_by_reads(&IssueNumber(number), 1);
    let (evaluated, line, sync) = evaluate_in(
        &fake,
        number,
        &Entry::swept(),
        Some(Stored(Some(journal(number, PackageKind::Plan)))),
        &field_source(),
    )
    .await;
    let sync = sync.expect("state-sync's line");
    assert_eq!(sync["outcome"], "failed", "{sync}");
    assert!(
        sync["detail"]
            .as_str()
            .is_some_and(|detail| detail.starts_with("blocker read")),
        "{sync}"
    );
    assert!(evaluated.retry, "state-sync asks for the retry");
    assert!(
        line["wrote"]
            .as_array()
            .unwrap()
            .contains(&Value::from("record")),
        "{line}"
    );
    let facts = decoded(&evaluated);
    assert_eq!(taken(&facts).len(), 1, "{line}");
    let changed = changes(&facts);
    assert_eq!(changed.len(), 1, "{line}");
    assert_eq!(changed[0].attributes.cause, Some(StateCause::Approval));
}
