//! The keeper merge's facts through `Evaluator::run` over the fake tracker, with an in-memory
//! reader of the item's stored facts: `pr_merged`, the landing decision with its human wait and
//! the merged root, all on the issue the head branch names and none on the pull request's
//! number; nothing for a refused merge, a completion pass or a merge at another head; the facts
//! kept when the release fails after the merge, with a retry whose completion pass adds none, and
//! when the read-back lags the merge and reads merged on a later read; and the
//! decision's and the root's ids equal to the ones `tool fact decision` and `tool fact root`
//! derive over the journal's facts of the same issue.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use mintswarm_config::{
    AWAITING_MERGE, Action, ActionTable, ActionTrust, People, REQUIRED_OPTIONS, StateOption,
    StateSettings, StatusMode, Trust,
};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::facts::ItemFacts;
use mintswarm_core::facts::plane::plane_origin;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::state_sync::queue::{Entry, Evaluated, Evaluator, FactWriter};
use mintswarm_core::testing::handles::{tracker_key, tracking_handles};
use mintswarm_core::testing::tracker::{FakeCall, FakeChange, FakeMerge, FakeTracker};
use mintswarm_domain::facts::catalogue::{
    ActorKind, Band, Decision, DecisionKind, DecisionVerdict, DecisionWhere, Harness, ItemOutcome,
    Judge, LinkKind, PrAuthor, ProvenanceSource, Run, Stage, Trigger, WaitKind,
};
use mintswarm_domain::facts::ids::{ItemKey, SpanKind};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanRef, kinds};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, MappingName, PrNumber, RevId, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{
    ChangedFile, CheckRun, CheckSuite, CombinedStatus, Issue, IssueType, Link, Login, Merged,
    PullDetail, RepoRole, RequestedReviewers, Review,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::otlp;
use mintswarm_rules::decision_facts::{
    self, DecisionInput, REQUEST_UNRECORDED, RUN_UNRECORDED, placeholder, provenance,
};
use mintswarm_rules::root_fact::item_root;
use serde_json::Value;

const REPO: &str = "mintswarm/mintswarm";
const BOT: &str = "bee[bot]";
const MAINTAINER: &str = "maintainer";
const PR: u64 = 40;
const ISSUE: u64 = 4;
const PARENT: u64 = 2;
const CREATED_AT: &str = "2026-11-20T09:00:00Z";
const STARTED_AT: &str = "2026-11-24T08:00:00Z";
const REQUESTED_AT: &str = "2026-11-24T09:30:00Z";
const REVIEWED_AT: &str = "2026-11-24T10:00:00Z";
const MERGED_AT: &str = "2026-11-24T10:05:00Z";

fn nanos(text: &str) -> u64 {
    parse_utc_seconds(text).unwrap() * 1_000_000_000
}

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

/// The settings of the keeper's evaluation: code owners approve, the keeper's App merges.
fn settings() -> Settings {
    Settings {
        repository: REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: Vec::new(),
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login(MAINTAINER.to_owned())],
            ..Trust::default()
        }
        .into(),
        state: StateSettings {
            source: field_source(),
            status: StatusMode::Off,
            options: REQUIRED_OPTIONS
                .iter()
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: None,
                })
                .collect(),
        },
        actions: ActionTable::default()
            .with(
                Action::ApprovePr,
                ActionTrust {
                    people: People::Codeowners,
                    apps: Vec::new(),
                    required_checks: Vec::new(),
                },
            )
            .with(
                Action::Merge,
                ActionTrust {
                    people: People::None,
                    apps: vec!["bee".to_owned()],
                    required_checks: Vec::new(),
                },
            ),
        commands_since: None,
        sources: Default::default(),
    }
}

fn issue(number: u64, kind: Option<IssueType>, author: &str) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned(), "component:core".to_owned()],
        issue_type: kind,
        type_name: None,
        author: Login(author.to_owned()),
        author_is_bot: author.ends_with("[bot]"),
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn head() -> RevId {
    RevId("a".repeat(40))
}

fn review_url() -> String {
    format!("https://github.com/{REPO}/pull/{PR}#pullrequestreview-1")
}

/// A fake with pull request [`PR`] ready to merge on `mintswarm/<ISSUE>-a-change`, approved by
/// the code owner at [`REVIEWED_AT`], its body closing the issue, the issue an implementation
/// issue created at [`CREATED_AT`], and merges dated [`MERGED_AT`].
fn ready() -> FakeTracker {
    let fake = FakeTracker::new(Login(BOT.to_owned()));
    let base = RevId("f".repeat(40));
    let number = PrNumber(PR);
    fake.add_issue(issue(ISSUE, Some(IssueType::Implementation), MAINTAINER));
    fake.put_field(&IssueNumber(ISSUE), field_source(), AWAITING_MERGE);
    fake.set_created_at(&IssueNumber(ISSUE), CREATED_AT);
    fake.add_issue(Issue {
        url: format!("https://github.com/{REPO}/pull/{PR}"),
        ..issue(PR, None, BOT)
    });
    fake.add_pull(PullDetail {
        number: number.clone(),
        url: format!("https://github.com/{REPO}/pull/{PR}"),
        title: "feat(core): a change".to_owned(),
        state: "open".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName(format!("mintswarm/{ISSUE}-a-change")),
        head: head(),
        head_repo: Some(REPO.to_owned()),
        labels: Vec::new(),
        mergeable: Some(true),
        mergeable_state: Some("clean".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: None,
        body: format!("A change.\n\nCloses #{ISSUE}\n"),
        created_at: "2026-11-24T09:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    });
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.put_file(&base, ".github/CODEOWNERS", &format!("* @{MAINTAINER}\n"));
    fake.set_branch_head(&BranchName("master".to_owned()), base);
    fake.set_changed_files(
        &number,
        vec![ChangedFile {
            path: "file.rs".to_owned(),
            previous_path: None,
            status: "modified".to_owned(),
        }],
    );
    fake.set_reviews(
        &number,
        vec![Review {
            id: 1,
            author: Login(MAINTAINER.to_owned()),
            state: "APPROVED".to_owned(),
            submitted_at: Some(REVIEWED_AT.to_owned()),
            commit: Some(head()),
            url: review_url(),
            author_is_bot: false,
            body: String::new(),
        }],
    );
    fake.set_review_threads(&number, Vec::new());
    fake.set_requested_reviewers(&number, RequestedReviewers::default());
    fake.set_check_runs(
        &head(),
        vec![CheckRun {
            id: 1,
            name: "gates".to_owned(),
            status: "completed".to_owned(),
            conclusion: Some("success".to_owned()),
            app: Some("github-actions".to_owned()),
            suite: Some(7),
        }],
    );
    fake.set_check_suites(
        &head(),
        vec![CheckSuite {
            id: 7,
            app: Some("github-actions".to_owned()),
            status: Some("completed".to_owned()),
            conclusion: Some("success".to_owned()),
            latest_check_runs_count: 1,
        }],
    );
    fake.set_statuses(
        &head(),
        CombinedStatus {
            state: "success".to_owned(),
            total_count: 0,
            statuses: Vec::new(),
        },
    );
    fake.set_now(MERGED_AT);
    fake
}

/// Gives issue [`ISSUE`] the parent [`PARENT`].
fn with_parent(fake: &FakeTracker) {
    fake.add_issue(issue(PARENT, Some(IssueType::Plan), MAINTAINER));
    fake.set_links(
        &IssueNumber(ISSUE),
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

fn issues_tracker() -> Tracker {
    Tracker {
        tracker_key: TrackerKey::new("issues").unwrap(),
        kind: Host::Github,
        locator: REPO.to_owned(),
        field_account: None,
        installation_id: None,
        role: TrackerRole::Tracking,
        mapping: MappingName::new("default").unwrap(),
        target: None,
    }
}

/// The plane writer, with no components, so the plane's item differs from the journal's in its
/// components only.
fn writer() -> FactWriter {
    FactWriter {
        origin: plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host"),
        tracker: issues_tracker(),
        components: None,
        component_names: BTreeSet::new(),
    }
}

/// The keeper's evaluators over `fake`, writing facts, reading the item's facts from `stored`
/// when given.
fn evaluator(
    fake: &Arc<FakeTracker>,
    stored: Option<Stored>,
) -> Evaluator<FakeTracker, MemoryBlobs> {
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(fake)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        settings(),
    )
    .with_keeper(
        BranchName("master".to_owned()),
        vec!["gates".to_owned()],
        Vec::new(),
    )
    .with_facts(writer())
    .with_sink(Arc::new(|_: &str| {}));
    match stored {
        Some(stored) => evaluator.with_item_facts(Arc::new(stored)),
        None => evaluator,
    }
}

/// One evaluation of the PR cause of [`PR`], with the keeper's line.
async fn evaluate(fake: &Arc<FakeTracker>, stored: Option<Stored>) -> (Evaluated, Value) {
    let lines = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let sink = Arc::clone(&lines);
    let evaluator = evaluator(fake, stored).with_sink(Arc::new(move |line: &str| {
        sink.lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    let evaluated = evaluator
        .run(IssueNumber(PR), &Entry::pull())
        .await
        .unwrap();
    let line = lines
        .lock()
        .unwrap()
        .iter()
        .find(|line| line["evaluator"] == "keeper-merge")
        .cloned()
        .unwrap();
    (evaluated, line)
}

fn decoded(evaluated: &Evaluated) -> Vec<Fact> {
    evaluated
        .facts
        .iter()
        .map(|export| otlp::decode(export).unwrap())
        .collect()
}

/// The issue as the journal's facts name it: its kind, and the components the session read.
fn journal_item() -> Item {
    Item::new(
        format!("github.com/{REPO}#{ISSUE}").parse().unwrap(),
        IssueType::Implementation,
        vec!["core".to_owned()],
    )
}

fn run_span(id: &str) -> SpanRef {
    SpanRef {
        span: SpanKind::StageRun,
        local: vec![id.to_owned()],
    }
}

fn started(stage: Stage, id: &str, at: &str) -> Fact {
    Fact::StageRunStarted(LogFact {
        item: journal_item(),
        time: nanos(at),
        concerns: Some(run_span(id)),
        attributes: kinds::StageRunStarted {
            provenance: provenance(ProvenanceSource::Session, Vec::new()),
            run: Run {
                stage,
                harness: Harness::Claude,
                effort: None,
                round: 1,
                id: id.to_owned(),
                trigger: Trigger::Pipeline,
            },
        },
    })
}

/// The landing's request as `pr-ready.sh` records it through `tool fact request`.
fn requested(run: &str) -> Fact {
    Fact::DecisionRequested(LogFact {
        item: journal_item(),
        time: nanos(REQUESTED_AT),
        concerns: Some(run_span(run)),
        attributes: kinds::DecisionRequested {
            provenance: provenance(ProvenanceSource::Tool, Vec::new()),
            decision: Decision {
                kind: DecisionKind::LandingApproval,
                required: true,
                place: DecisionWhere::Github,
                url: Some(format!("https://github.com/{REPO}/pull/{PR}")),
            },
        },
    })
}

fn scored(run: &str, at: &str) -> Fact {
    Fact::ConfidenceScored(LogFact {
        item: journal_item(),
        time: nanos(at),
        concerns: Some(run_span(run)),
        attributes: kinds::ConfidenceScored {
            provenance: provenance(ProvenanceSource::Session, Vec::new()),
            judge: Judge::Landing,
            value: 0.9,
            band: Band::Safe,
            threshold: 0.8,
            hard_triggers: None,
        },
    })
}

/// A journal with the landing run, its request and two landing-judge scores.
fn journal() -> Vec<Fact> {
    vec![
        started(Stage::Landing, "landing-1", STARTED_AT),
        scored("landing-1", "2026-11-24T08:30:00Z"),
        scored("landing-1", "2026-11-24T09:00:00Z"),
        requested("landing-1"),
    ]
}

fn taken(facts: &[Fact]) -> &LogFact<kinds::DecisionTaken> {
    facts
        .iter()
        .find_map(|fact| match fact {
            Fact::DecisionTaken(log) => Some(log),
            _ => None,
        })
        .unwrap()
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

/// The landing decision `tool fact decision` builds over `journal` for the same review: source
/// `tool`, no item given, so the journal's item.
fn tool_decision(journal: &[Fact]) -> Vec<Fact> {
    decision_facts::decision(
        journal,
        &DecisionInput {
            kind: DecisionKind::LandingApproval,
            stages: &[Stage::Landing, Stage::Review, Stage::Address],
            url: Some(review_url()),
            place: DecisionWhere::Github,
            request_url: None,
            time: nanos(REVIEWED_AT),
            actor_kind: ActorKind::Human,
            actor: MAINTAINER.to_owned(),
            verdict: DecisionVerdict::Approved,
            source: ProvenanceSource::Tool,
            item: None,
        },
    )
    .unwrap()
}

#[tokio::test]
async fn a_merge_stores_pr_merged_at_merged_at_on_the_linked_issue() {
    let fake = Arc::new(ready());
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    assert_eq!(line["merge_facts"]["pr_merged"], "built", "{line}");
    assert!(!evaluated.retry);
    let facts = decoded(&evaluated);
    let merged: Vec<_> = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::PrMerged(log) => Some(log),
            _ => None,
        })
        .collect();
    assert_eq!(merged.len(), 1, "{facts:?}");
    assert_eq!(merged[0].time, nanos(MERGED_AT));
    assert_eq!(merged[0].item.key().number(), ISSUE);
    assert_eq!(merged[0].attributes.pr.number, PR);
    assert_eq!(merged[0].attributes.pr.authored_by, PrAuthor::Factory);
    assert_eq!(
        merged[0].attributes.provenance,
        provenance(ProvenanceSource::Plane, Vec::new())
    );
}

#[tokio::test]
async fn a_merge_stores_no_fact_on_the_pr_number() {
    let fake = Arc::new(ready());
    let (evaluated, _) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    let facts = decoded(&evaluated);
    assert_eq!(
        facts.len(),
        4,
        "pr_merged, the decision, its wait, the root: {facts:?}"
    );
    for fact in &facts {
        assert_eq!(fact.item().key().number(), ISSUE, "{fact:?}");
        assert_ne!(fact.item().key().number(), PR);
        assert_eq!(fact.item().kind(), IssueType::Implementation);
        assert_eq!(fact.provenance().source, ProvenanceSource::Plane);
    }
}

#[tokio::test]
async fn a_merge_with_its_request_stores_the_decision_on_the_requests_run() {
    let fake = Arc::new(ready());
    let journal = journal();
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal.clone())))).await;
    assert_eq!(line["merge_facts"]["decision"], "built", "{line}");
    let facts = decoded(&evaluated);
    let log = taken(&facts);
    assert_eq!(log.item.key().number(), ISSUE);
    assert_eq!(log.time, nanos(REVIEWED_AT));
    assert_eq!(log.concerns, Some(run_span("landing-1")));
    assert_eq!(log.attributes.actor.kind, ActorKind::Human);
    assert_eq!(log.attributes.actor.id.as_deref(), Some(MAINTAINER));
    assert_eq!(log.attributes.decision.kind, DecisionKind::LandingApproval);
    assert_eq!(log.attributes.decision.place, DecisionWhere::Github);
    assert_eq!(
        log.attributes.decision.url.as_deref(),
        Some(review_url().as_str())
    );
    assert_eq!(log.attributes.verdict, DecisionVerdict::Approved);
    assert_eq!(log.attributes.provenance.gaps, None);
    assert_eq!(
        log.attributes.confidence_fact,
        journal[2].fact_id(),
        "the latest landing-judge score"
    );
}

#[tokio::test]
async fn a_merge_with_its_request_stores_the_human_wait() {
    let fake = Arc::new(ready());
    let journal = journal();
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal.clone())))).await;
    assert_eq!(line["merge_facts"]["wait"], "built", "{line}");
    let facts = decoded(&evaluated);
    let waits = waits(&facts);
    assert_eq!(waits.len(), 1);
    let Fact::Wait(wait) = waits[0] else {
        unreachable!()
    };
    assert_eq!(
        (wait.start, wait.end),
        (nanos(REQUESTED_AT), nanos(REVIEWED_AT))
    );
    assert_eq!(
        wait.concerns.local,
        [
            "human".to_owned(),
            journal[3].fact_id().unwrap().to_string()
        ]
    );
    assert_eq!(wait.attributes.wait.kind, WaitKind::Human);
    let tool = tool_decision(&journal);
    assert_eq!(waits[0].span_id(), tool[1].span_id());
}

#[tokio::test]
async fn the_plane_decision_has_tool_fact_decisions_ids() {
    for journal in [
        journal(),
        journal()[..3].to_vec(),
        vec![scored("landing-1", "2026-11-24T08:30:00Z")],
    ] {
        let fake = Arc::new(ready());
        let (evaluated, _) = evaluate(&fake, Some(Stored(Some(journal.clone())))).await;
        let plane: Vec<Fact> = decoded(&evaluated)
            .into_iter()
            .filter(|fact| matches!(fact, Fact::DecisionTaken(_) | Fact::Wait(_)))
            .collect();
        let tool = tool_decision(&journal);
        let ids = |facts: &[Fact]| {
            facts
                .iter()
                .map(|fact| (fact.fact_id(), fact.span_id()))
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&plane), ids(&tool), "{journal:?}");
        assert_ne!(plane[0].item(), tool[0].item(), "the components differ");
    }
}

#[tokio::test]
async fn a_merge_without_its_request_goes_on_the_latest_started_run() {
    let fake = Arc::new(ready());
    let journal = vec![
        started(Stage::Landing, "landing-1", STARTED_AT),
        started(Stage::Review, "review-1", "2026-11-24T08:45:00Z"),
        started(Stage::Implement, "implement-2", "2026-11-24T09:00:00Z"),
        scored("landing-1", "2026-11-24T08:30:00Z"),
    ];
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal.clone())))).await;
    assert_eq!(line["merge_facts"]["decision"], "built", "{line}");
    assert!(line["merge_facts"]["wait"].is_null());
    let facts = decoded(&evaluated);
    let log = taken(&facts);
    assert_eq!(log.concerns, Some(run_span("review-1")));
    assert_eq!(
        log.attributes.provenance.gaps,
        Some(vec![REQUEST_UNRECORDED.to_owned()])
    );
    assert_eq!(log.attributes.confidence_fact, journal[3].fact_id());
    assert!(waits(&facts).is_empty());
}

#[tokio::test]
async fn a_merge_without_a_request_or_run_goes_on_unrecorded_landing() {
    let journal = vec![scored("landing-1", "2026-11-24T08:30:00Z")];
    for stored in [journal.clone(), Vec::new()] {
        let (evaluated, _) = evaluate(&fake_again(), Some(Stored(Some(stored.clone())))).await;
        let facts = decoded(&evaluated);
        let log = taken(&facts);
        assert_eq!(log.concerns, Some(placeholder(Stage::Landing)));
        assert_eq!(log.concerns.as_ref().unwrap().local, ["unrecorded-landing"]);
        assert_eq!(
            log.attributes.provenance.gaps,
            Some(vec![
                REQUEST_UNRECORDED.to_owned(),
                RUN_UNRECORDED.to_owned()
            ])
        );
        assert_eq!(
            log.attributes.confidence_fact,
            stored.first().and_then(Fact::fact_id)
        );
        assert!(waits(&facts).is_empty());
    }
}

/// A fresh [`ready`] fake.
fn fake_again() -> Arc<FakeTracker> {
    Arc::new(ready())
}

#[tokio::test]
async fn a_merge_stores_the_root_with_its_parent_link() {
    let fake = Arc::new(ready());
    with_parent(&fake);
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["merge_facts"]["root"], "built", "{line}");
    let facts = decoded(&evaluated);
    let roots = roots(&facts);
    assert_eq!(roots.len(), 1);
    let Fact::ItemRoot(root) = roots[0] else {
        unreachable!()
    };
    assert_eq!(root.item.key().number(), ISSUE);
    assert_eq!(
        (root.start, root.end),
        (nanos(CREATED_AT), nanos(MERGED_AT))
    );
    assert_eq!(root.attributes.outcome, ItemOutcome::Merged);
    assert_eq!(root.attributes.landed_by, Some(PR));
    assert_eq!(root.links.len(), 1);
    assert_eq!(root.links[0].linked.kind, LinkKind::Parent);
    assert_eq!(root.links[0].target.item.number(), PARENT);
    assert_eq!(root.links[0].target.concerns, None);
}

#[tokio::test]
async fn a_merge_stores_the_root_without_a_link_for_a_top_level_issue() {
    let fake = Arc::new(ready());
    let (evaluated, _) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    let facts = decoded(&evaluated);
    let roots = roots(&facts);
    assert_eq!(roots.len(), 1);
    let Fact::ItemRoot(root) = roots[0] else {
        unreachable!()
    };
    assert!(root.links.is_empty());
}

#[tokio::test]
async fn the_plane_root_has_tool_fact_roots_span_id() {
    for parent in [false, true] {
        let fake = Arc::new(ready());
        if parent {
            with_parent(&fake);
        }
        let (evaluated, _) = evaluate(&fake, Some(Stored(Some(journal())))).await;
        let facts = decoded(&evaluated);
        let plane = roots(&facts)[0];
        // `tool fact root`'s path: the issue as the journal names it, source `tool`.
        let tool = item_root(
            journal_item(),
            nanos(CREATED_AT),
            nanos(MERGED_AT),
            ItemOutcome::Merged,
            Some(PR),
            parent.then(|| format!("github.com/{REPO}#{PARENT}").parse().unwrap()),
            provenance(ProvenanceSource::Tool, Vec::new()),
        );
        assert_eq!(plane.span_id(), tool.span_id(), "parent: {parent}");
        let (Fact::ItemRoot(plane), Fact::ItemRoot(tool)) = (plane, &tool) else {
            unreachable!()
        };
        assert_eq!(plane.links, tool.links);
        assert_eq!((plane.start, plane.end), (tool.start, tool.end));
    }
}

#[tokio::test]
async fn a_merge_writes_no_root_for_a_body_without_closes_or_another_kind() {
    // No `Closes #<issue>` line.
    let fake = Arc::new(ready());
    let mut pull = fake.pull(&PrNumber(PR)).unwrap();
    pull.body = format!("Refs #{ISSUE}\n");
    fake.add_pull(pull);
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["merge_facts"]["root"], "skipped", "{line}");
    assert!(roots(&decoded(&evaluated)).is_empty());

    // A plan issue.
    let fake = Arc::new(ready());
    fake.add_issue(issue(ISSUE, Some(IssueType::Plan), MAINTAINER));
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    assert_eq!(line["merge_facts"]["root"], "skipped", "{line}");
    let facts = decoded(&evaluated);
    assert!(roots(&facts).is_empty());
    assert!(facts.iter().any(|fact| matches!(fact, Fact::PrMerged(_))));
}

#[tokio::test]
async fn a_refused_merge_stores_no_fact() {
    // Not ready: a review asks for changes.
    let fake = Arc::new(ready());
    let mut reviews = vec![Review {
        id: 2,
        author: Login(MAINTAINER.to_owned()),
        state: "CHANGES_REQUESTED".to_owned(),
        submitted_at: Some("2026-11-24T10:01:00Z".to_owned()),
        commit: Some(head()),
        url: format!("https://github.com/{REPO}/pull/{PR}#pullrequestreview-2"),
        author_is_bot: false,
        body: String::new(),
    }];
    reviews.insert(0, fake_review());
    fake.set_reviews(&PrNumber(PR), reviews);
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "not_ready", "{line}");
    assert!(line["merge_facts"].is_null());
    assert!(evaluated.facts.is_empty());

    // GitHub refuses the merge.
    let fake = Arc::new(ready());
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "refused", "{line}");
    assert!(evaluated.facts.is_empty());

    // The head moved during the merge.
    let fake = Arc::new(ready());
    fake.script_merge(
        &PrNumber(PR),
        FakeMerge::HeadMoved {
            head: RevId("b".repeat(40)),
        },
    );
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "head_moved", "{line}");
    assert!(evaluated.facts.is_empty());
}

fn fake_review() -> Review {
    Review {
        id: 1,
        author: Login(MAINTAINER.to_owned()),
        state: "APPROVED".to_owned(),
        submitted_at: Some(REVIEWED_AT.to_owned()),
        commit: Some(head()),
        url: review_url(),
        author_is_bot: false,
        body: String::new(),
    }
}

#[tokio::test]
async fn a_completion_pass_or_a_merge_at_another_head_stores_no_fact() {
    // The completion pass: the second evaluation of a merged pull request.
    let fake = Arc::new(ready());
    let (first, _) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert!(!first.facts.is_empty());
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    assert!(line["merge_facts"].is_null());
    assert!(evaluated.facts.is_empty());

    // Merged at another head than the recorded one.
    let fake = Arc::new(ready());
    let moved = PullDetail {
        head: RevId("b".repeat(40)),
        ..fake.pull(&PrNumber(PR)).unwrap()
    };
    // The first read is the evaluation's own and the second the merge's re-read; the head
    // moves after it, so the merge's read-back finds it merged at another head.
    fake.script_reads(
        &PrNumber(PR),
        vec![
            FakeChange::Pull(Box::new(fake.pull(&PrNumber(PR)).unwrap())),
            FakeChange::Pull(Box::new(moved)),
        ],
    );
    fake.script_merge(
        &PrNumber(PR),
        FakeMerge::Merged(Merged {
            sha: RevId("e".repeat(40)),
        }),
    );
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "merged_at_other_head", "{line}");
    assert!(evaluated.facts.is_empty());
}

#[tokio::test]
async fn a_release_that_fails_after_the_merge_keeps_the_facts_and_asks_for_a_retry() {
    let fake = Arc::new(ready());
    fake.fail_next_call(FakeCall::Release);
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    assert_eq!(line["release"], "failed", "{line}");
    assert!(line["release_error"].is_string(), "{line}");
    assert!(evaluated.retry, "the release is tried again");
    assert_eq!(line["merge_facts"]["pr_merged"], "built", "{line}");
    assert_eq!(line["merge_facts"]["decision"], "built", "{line}");
    assert_eq!(line["merge_facts"]["root"], "built", "{line}");
    let facts = decoded(&evaluated);
    assert_eq!(
        facts
            .iter()
            .filter(|fact| matches!(fact, Fact::PrMerged(_)))
            .count(),
        1,
        "{facts:?}"
    );
    assert_eq!(taken(&facts).item.key().number(), ISSUE);
    assert_eq!(waits(&facts).len(), 1, "{facts:?}");
    assert_eq!(roots(&facts).len(), 1, "{facts:?}");

    // The retry is the completion pass: it releases and adds no fact.
    let (again, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    assert!(line.get("release").is_none(), "{line}");
    assert!(!again.retry);
    assert!(again.facts.is_empty());
}

#[tokio::test]
async fn a_read_back_that_lags_the_merge_stores_the_facts_once_it_reads_merged() {
    let fake = Arc::new(ready());
    let open = fake.pull(&PrNumber(PR)).unwrap();
    let merged = PullDetail {
        merged: true,
        state: "closed".into(),
        merge_commit: Some(RevId("e".repeat(40))),
        merged_at: Some(MERGED_AT.to_owned()),
        ..open.clone()
    };
    // The merge's fate is unknown and the pull request is left open; the evaluation's own read
    // and the merge's re-read answer it open, and so does the first read-back, after which it
    // reads merged.
    fake.script_merge(&PrNumber(PR), FakeMerge::Lost { landed: true });
    fake.script_reads(
        &PrNumber(PR),
        vec![
            FakeChange::Pull(Box::new(open.clone())),
            FakeChange::Pull(Box::new(open)),
            FakeChange::Pull(Box::new(merged)),
        ],
    );
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(journal())))).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    assert_eq!(line["merge_facts"]["pr_merged"], "built", "{line}");
    assert_eq!(line["merge_facts"]["decision"], "built", "{line}");
    assert!(!evaluated.retry);
    let facts = decoded(&evaluated);
    assert_eq!(
        facts
            .iter()
            .filter(|fact| matches!(fact, Fact::PrMerged(_)))
            .count(),
        1,
        "{facts:?}"
    );
    assert_eq!(roots(&facts).len(), 1, "{facts:?}");
}

#[tokio::test]
async fn a_facts_read_failure_leaves_pr_merged_and_the_root() {
    for stored in [Some(Stored(None)), None] {
        let fake = Arc::new(ready());
        let (evaluated, line) = evaluate(&fake, stored).await;
        assert_eq!(line["outcome"], "merged", "{line}");
        assert_eq!(line["merge_facts"]["decision"], "unrecorded", "{line}");
        assert!(line["merge_facts"]["decision_error"].is_string(), "{line}");
        assert!(!evaluated.retry, "a facts read failure asks for no retry");
        let facts = decoded(&evaluated);
        assert_eq!(facts.len(), 2, "{facts:?}");
        assert!(matches!(facts[0], Fact::PrMerged(_)));
        assert!(matches!(facts[1], Fact::ItemRoot(_)));
    }
}

#[tokio::test]
async fn a_review_before_its_request_leaves_the_decision_out() {
    let fake = Arc::new(ready());
    let mut late = journal();
    late[3] = match &late[3] {
        Fact::DecisionRequested(log) => Fact::DecisionRequested(LogFact {
            time: nanos("2026-11-24T10:02:00Z"),
            ..log.clone()
        }),
        _ => unreachable!(),
    };
    let (evaluated, line) = evaluate(&fake, Some(Stored(Some(late)))).await;
    assert_eq!(line["merge_facts"]["decision"], "unrecorded", "{line}");
    let facts = decoded(&evaluated);
    assert_eq!(facts.len(), 2, "{facts:?}");
}

#[tokio::test]
async fn without_a_writer_the_merge_facts_are_off() {
    let fake = Arc::new(ready());
    let lines = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let sink = Arc::clone(&lines);
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(&fake)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        settings(),
    )
    .with_keeper(
        BranchName("master".to_owned()),
        vec!["gates".to_owned()],
        Vec::new(),
    )
    .with_sink(Arc::new(move |line: &str| {
        sink.lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    let evaluated = evaluator
        .run(IssueNumber(PR), &Entry::pull())
        .await
        .unwrap();
    assert!(evaluated.facts.is_empty());
    let lines = lines.lock().unwrap();
    assert_eq!(lines[0]["outcome"], "merged");
    assert_eq!(lines[0]["merge_facts"], "off");
}
