//! `mintswarm_rules::decision_facts`: the request and decision facts over an item's recorded
//! facts, the same ids whatever the provenance source and the item's kind and components.

#![cfg(test)]

use mintswarm_domain::facts::catalogue::{
    ActorKind, Band, Decision, DecisionKind, DecisionVerdict, DecisionWhere, Harness, Judge,
    ProvenanceKind, ProvenanceSource, Run, Stage, Trigger, WaitKind,
};
use mintswarm_domain::facts::ids::SpanKind;
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanRef, kinds};
use mintswarm_domain::tracker::IssueType;
use mintswarm_rules::decision_facts::{
    self, ACTOR_UNKNOWN, DecisionError, DecisionInput, DecisionOrigin, REQUEST_UNRECORDED,
    RUN_UNRECORDED, RequestInput, placeholder, provenance,
};

const SECOND: u64 = 1_000_000_000;
const T0: u64 = 1_796_119_200 * SECOND;
const STAGES: &[Stage] = &[Stage::Landing, Stage::Review, Stage::Address];
const URL: &str = "https://github.com/mintswarm/mintswarm/pull/700#pullrequestreview-1";

fn item_as(kind: IssueType, components: &[&str]) -> Item {
    Item::new(
        "github.com/mintswarm/mintswarm#569".parse().unwrap(),
        kind,
        components.iter().map(|c| (*c).to_owned()).collect(),
    )
}

fn item() -> Item {
    item_as(IssueType::Implementation, &["core"])
}

fn run_span(id: &str) -> SpanRef {
    SpanRef {
        span: SpanKind::StageRun,
        local: vec![id.to_owned()],
    }
}

fn started(stage: Stage, id: &str, time: u64) -> Fact {
    Fact::StageRunStarted(LogFact {
        item: item(),
        time,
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

fn request(run: &str, time: u64) -> Fact {
    Fact::DecisionRequested(LogFact {
        item: item(),
        time,
        concerns: Some(run_span(run)),
        attributes: kinds::DecisionRequested {
            provenance: provenance(ProvenanceSource::Tool, Vec::new()),
            decision: Decision {
                kind: DecisionKind::LandingApproval,
                required: true,
                place: DecisionWhere::Github,
                url: Some("https://github.com/mintswarm/mintswarm/pull/700".to_owned()),
            },
        },
    })
}

fn scored(run: &str, judge: Judge, time: u64) -> Fact {
    Fact::ConfidenceScored(LogFact {
        item: item(),
        time,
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

fn input<'a>(source: ProvenanceSource, item: Option<&'a Item>, time: u64) -> DecisionInput<'a> {
    DecisionInput {
        kind: DecisionKind::LandingApproval,
        stages: STAGES,
        url: Some(URL.to_owned()),
        place: DecisionWhere::Github,
        request_url: None,
        time,
        actor_kind: ActorKind::Human,
        actor: "zmij".to_owned(),
        verdict: DecisionVerdict::Approved,
        source,
        item,
    }
}

fn taken(facts: &[Fact]) -> &LogFact<kinds::DecisionTaken> {
    match &facts[0] {
        Fact::DecisionTaken(log) => log,
        other => panic!("not a decision: {other:?}"),
    }
}

/// The fact ids and span ids of `facts`, in order.
fn ids(facts: &[Fact]) -> Vec<(Option<String>, String)> {
    facts
        .iter()
        .map(|fact| {
            (
                fact.fact_id().map(|id| id.to_string()),
                fact.span_id().to_string(),
            )
        })
        .collect()
}

/// Every item the plane or a journal may give the same issue.
fn items() -> Vec<Item> {
    vec![
        item(),
        item_as(IssueType::Plan, &[]),
        item_as(IssueType::Implementation, &["agents", "docs"]),
    ]
}

/// That `facts` give the same ids built with source `tool` and no item as with source `plane`
/// and each of [`items`].
fn same_ids(facts: &[Fact], time: u64) {
    let tool = decision_facts::decision(facts, &input(ProvenanceSource::Tool, None, time)).unwrap();
    for item in items() {
        let plane =
            decision_facts::decision(facts, &input(ProvenanceSource::Plane, Some(&item), time))
                .unwrap();
        assert_eq!(ids(&tool), ids(&plane), "{item:?}");
        assert!(plane.iter().all(|fact| *fact.item() == item));
    }
}

#[test]
fn placeholder_runs_name_their_stage() {
    assert_eq!(
        placeholder(Stage::Decompose).local,
        ["unrecorded-decompose"]
    );
    assert_eq!(
        placeholder(Stage::AssessDecomposition).local,
        ["unrecorded-assess-decomposition"]
    );
    assert_eq!(placeholder(Stage::Landing).local, ["unrecorded-landing"]);
}

#[test]
fn judges_follow_the_approval_kind() {
    use decision_facts::judge;
    assert_eq!(judge(DecisionKind::PlanApproval), Some(Judge::Plan));
    assert_eq!(
        judge(DecisionKind::DecompositionApproval),
        Some(Judge::Decomposition)
    );
    assert_eq!(judge(DecisionKind::LandingApproval), Some(Judge::Landing));
    assert_eq!(judge(DecisionKind::QuestionRound), None);
    assert_eq!(judge(DecisionKind::DesignApproval), None);
}

#[test]
fn the_latest_is_the_greatest_time_and_the_later_fact_wins_a_tie() {
    let facts = [
        started(Stage::Landing, "a", T0 + SECOND),
        started(Stage::Landing, "b", T0 + 2 * SECOND),
        started(Stage::Landing, "c", T0 + 2 * SECOND),
        started(Stage::Landing, "d", T0),
    ];
    let (_, run) = decision_facts::started_run(&facts, STAGES).unwrap();
    assert_eq!(run, run_span("c"));
    assert_eq!(decision_facts::started_run(&facts, &[Stage::Plan]), None);
}

#[test]
fn a_decision_with_its_request_goes_on_its_run_with_the_human_wait() {
    let facts = [
        started(Stage::Landing, "landing-1", T0),
        request("landing-1", T0 + SECOND),
        started(Stage::Address, "address-1", T0 + 2 * SECOND),
        scored("landing-1", Judge::Landing, T0 + 3 * SECOND),
    ];
    let at = T0 + 10 * SECOND;
    let built = decision_facts::decision(&facts, &input(ProvenanceSource::Tool, None, at)).unwrap();
    assert_eq!(built.len(), 2);
    let log = taken(&built);
    assert_eq!(log.concerns, Some(run_span("landing-1")));
    assert_eq!(log.attributes.provenance.gaps, None);
    assert_eq!(log.attributes.actor.kind, ActorKind::Human);
    assert_eq!(log.attributes.actor.id.as_deref(), Some("zmij"));
    assert_eq!(log.attributes.decision.url.as_deref(), Some(URL));
    assert_eq!(log.attributes.confidence_fact, facts[3].fact_id());
    let Fact::Wait(wait) = &built[1] else {
        panic!("not a wait: {:?}", built[1]);
    };
    assert_eq!((wait.start, wait.end), (T0 + SECOND, at));
    assert_eq!(
        wait.concerns.local,
        ["human".to_owned(), facts[1].fact_id().unwrap().to_string()]
    );
    assert_eq!(wait.attributes.wait.kind, WaitKind::Human);
    same_ids(&facts, at);
}

#[test]
fn a_decision_without_its_request_goes_on_the_latest_started_run() {
    let facts = [
        started(Stage::Landing, "landing-1", T0),
        started(Stage::Review, "review-1", T0 + SECOND),
        started(Stage::Implement, "implement-1", T0 + 2 * SECOND),
        scored("review-1", Judge::Landing, T0 + 3 * SECOND),
        scored("review-1", Judge::Plan, T0 + 4 * SECOND),
    ];
    let at = T0 + 10 * SECOND;
    let built = decision_facts::decision(&facts, &input(ProvenanceSource::Tool, None, at)).unwrap();
    assert_eq!(built.len(), 1, "no wait span");
    let log = taken(&built);
    assert_eq!(log.concerns, Some(run_span("review-1")));
    assert_eq!(
        log.attributes.provenance.gaps,
        Some(vec![REQUEST_UNRECORDED.to_owned()])
    );
    assert_eq!(log.attributes.confidence_fact, facts[3].fact_id());
    same_ids(&facts, at);
}

#[test]
fn a_decision_without_a_request_or_a_run_goes_on_the_placeholder() {
    let facts = [scored("landing-1", Judge::Landing, T0)];
    let at = T0 + SECOND;
    let built = decision_facts::decision(&facts, &input(ProvenanceSource::Tool, None, at)).unwrap();
    assert_eq!(built.len(), 1);
    let log = taken(&built);
    assert_eq!(log.concerns, Some(placeholder(Stage::Landing)));
    assert_eq!(
        log.attributes.provenance.gaps,
        Some(vec![
            REQUEST_UNRECORDED.to_owned(),
            RUN_UNRECORDED.to_owned()
        ])
    );
    assert_eq!(log.attributes.confidence_fact, facts[0].fact_id());
    same_ids(&facts, at);
}

#[test]
fn confidence_is_left_out_without_a_landing_judge_score() {
    let facts = [
        request("landing-1", T0),
        scored("landing-1", Judge::Plan, T0),
    ];
    let built = decision_facts::decision(&facts, &input(ProvenanceSource::Tool, None, T0 + SECOND))
        .unwrap();
    assert_eq!(taken(&built).attributes.confidence_fact, None);
    let built =
        decision_facts::decision(&[], &input(ProvenanceSource::Plane, Some(&item()), T0)).unwrap();
    assert_eq!(taken(&built).attributes.confidence_fact, None);
}

#[test]
fn a_decision_before_its_request_is_refused() {
    let facts = [request("landing-1", T0 + SECOND)];
    for given in [None, Some(&item())] {
        assert_eq!(
            decision_facts::decision(&facts, &input(ProvenanceSource::Tool, given, T0)),
            Err(DecisionError::BeforeRequest {
                request: T0 + SECOND
            })
        );
    }
}

#[test]
fn no_facts_and_no_item_is_no_item() {
    assert_eq!(
        decision_facts::decision(&[], &input(ProvenanceSource::Tool, None, T0)),
        Err(DecisionError::NoItem)
    );
    let given = item();
    let built =
        decision_facts::decision(&[], &input(ProvenanceSource::Plane, Some(&given), T0)).unwrap();
    assert_eq!(*built[0].item(), given);
}

fn request_input(source: ProvenanceSource, item: Option<&Item>) -> RequestInput<'_> {
    RequestInput {
        kind: DecisionKind::LandingApproval,
        stages: STAGES,
        url: Some("https://github.com/mintswarm/mintswarm/pull/700".to_owned()),
        place: DecisionWhere::Github,
        time: T0 + SECOND,
        source,
        item,
    }
}

#[test]
fn a_request_attaches_to_the_latest_started_run_and_opens_its_wait() {
    let facts = [started(Stage::Landing, "landing-1", T0)];
    let tool =
        decision_facts::request(&facts, &request_input(ProvenanceSource::Tool, None)).unwrap();
    let Fact::DecisionRequested(log) = &tool[0] else {
        panic!("not a request: {:?}", tool[0]);
    };
    assert_eq!(log.concerns, Some(run_span("landing-1")));
    let Fact::WaitStarted(wait) = &tool[1] else {
        panic!("not a wait: {:?}", tool[1]);
    };
    assert_eq!(
        wait.concerns.as_ref().unwrap().local,
        ["human".to_owned(), tool[0].fact_id().unwrap().to_string()]
    );
    for given in items() {
        let plane = decision_facts::request(
            &facts,
            &request_input(ProvenanceSource::Plane, Some(&given)),
        )
        .unwrap();
        assert_eq!(ids(&tool), ids(&plane));
    }
    let given = item();
    let placeholder_run =
        decision_facts::request(&[], &request_input(ProvenanceSource::Plane, Some(&given)))
            .unwrap();
    let Fact::DecisionRequested(log) = &placeholder_run[0] else {
        panic!("not a request");
    };
    assert_eq!(
        log.attributes.provenance.gaps,
        Some(vec![RUN_UNRECORDED.to_owned()])
    );
    assert_eq!(
        decision_facts::request(&[], &request_input(ProvenanceSource::Tool, None)),
        Err(DecisionError::NoItem)
    );
}

/// A reconstructed origin, with the actor known or not.
fn reconstructed(actor_known: bool) -> DecisionOrigin {
    DecisionOrigin {
        kind: ProvenanceKind::Reconstructed,
        actor_known,
    }
}

#[test]
fn a_reconstructed_decision_shares_the_live_ids_and_differs_only_in_provenance_and_actor() {
    let facts = [
        started(Stage::Landing, "landing-1", T0),
        request("landing-1", T0 + SECOND),
    ];
    let at = T0 + 2 * SECOND;
    let live = decision_facts::decision(&facts, &input(ProvenanceSource::Plane, None, at)).unwrap();
    let backfilled = decision_facts::decision_with(
        &facts,
        &input(ProvenanceSource::Github, None, at),
        &reconstructed(false),
    )
    .unwrap();
    assert_eq!(live.len(), 2, "the decision and its wait span");
    assert_eq!(ids(&live), ids(&backfilled));
    for fact in &backfilled {
        let provenance = match fact {
            Fact::DecisionTaken(log) => &log.attributes.provenance,
            Fact::Wait(span) => &span.attributes.provenance,
            other => panic!("unexpected fact {other:?}"),
        };
        assert_eq!(provenance.kind, ProvenanceKind::Reconstructed);
        assert_eq!(provenance.source, ProvenanceSource::Github);
    }
    let (live, backfilled) = (taken(&live), taken(&backfilled));
    assert_eq!(live.attributes.actor.id.as_deref(), Some("zmij"));
    assert_eq!(backfilled.attributes.actor.id, None);
    assert_eq!(backfilled.attributes.actor.kind, ActorKind::Human);
    assert_eq!(
        backfilled.attributes.provenance.gaps,
        Some(vec![ACTOR_UNKNOWN.to_owned()])
    );
    let mut same = backfilled.clone();
    same.attributes.provenance = live.attributes.provenance.clone();
    same.attributes.actor = live.attributes.actor.clone();
    assert_eq!(&same, live);
}

#[test]
fn an_unknown_actor_follows_the_run_and_request_gaps() {
    let at = T0 + SECOND;
    let facts = [scored("landing-1", Judge::Landing, T0)];
    let built = decision_facts::decision_with(
        &facts,
        &input(ProvenanceSource::Github, None, at),
        &reconstructed(false),
    )
    .unwrap();
    assert_eq!(
        taken(&built).attributes.provenance.gaps,
        Some(vec![
            REQUEST_UNRECORDED.to_owned(),
            RUN_UNRECORDED.to_owned(),
            ACTOR_UNKNOWN.to_owned(),
        ])
    );
    let known = decision_facts::decision_with(
        &facts,
        &input(ProvenanceSource::Github, None, at),
        &reconstructed(true),
    )
    .unwrap();
    let known = taken(&known);
    assert_eq!(known.attributes.actor.id.as_deref(), Some("zmij"));
    assert_eq!(
        known.attributes.provenance.gaps,
        Some(vec![
            REQUEST_UNRECORDED.to_owned(),
            RUN_UNRECORDED.to_owned()
        ])
    );
}

#[test]
fn the_live_origin_is_what_decision_builds() {
    let facts = [started(Stage::Review, "review-1", T0)];
    let at = T0 + SECOND;
    let input = input(ProvenanceSource::Tool, None, at);
    assert_eq!(
        decision_facts::decision(&facts, &input).unwrap(),
        decision_facts::decision_with(&facts, &input, &DecisionOrigin::LIVE).unwrap()
    );
}
