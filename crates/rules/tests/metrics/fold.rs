//! `metrics::fold`: span and log identity, live over reconstructed, and the later write.

use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::{PrAuthor, ProvenanceKind};
use mintswarm_rules::metrics::fold;
use mintswarm_rules::metrics::fold::Identity;
use serde_json::json;

use super::support::{as_provenance, fact, ledger, pr_merged, stage_run};

/// The output tokens of a stage-run fact.
fn output(fact: &Fact) -> u64 {
    match fact {
        Fact::StageRun(run) => run.attributes.tokens.output,
        other => panic!("not a stage run: {other:?}"),
    }
}

#[test]
fn spans_are_one_fact_by_trace_and_span_id() {
    let first = stage_run(1, "review", "run-a", "2026-12-02T10:00:00Z");
    let mut moved = first.clone();
    moved["end"] = json!(first["end"].as_u64().unwrap() + 5);
    let kept = ledger(vec![first.clone(), moved]);
    assert_eq!(kept.facts().len(), 1);
    let other_span = stage_run(1, "review", "run-b", "2026-12-02T10:00:00Z");
    let other_trace = stage_run(2, "review", "run-a", "2026-12-02T10:00:00Z");
    let apart = ledger(vec![first, other_span, other_trace]);
    assert_eq!(apart.facts().len(), 3);
    let ids: Vec<Identity> = apart.facts().iter().map(Identity::of).collect();
    assert!(matches!(ids[0], Identity::Span(..)));
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[0], ids[2]);
}

#[test]
fn logs_are_one_fact_by_fact_id() {
    let merged = pr_merged(1, 531, "2026-12-02T10:00:00Z");
    let mut later = merged.clone();
    later["time"] = json!(merged["time"].as_u64().unwrap() + 1);
    let kept = ledger(vec![merged.clone(), later]);
    assert_eq!(kept.facts().len(), 1);
    let id = fact(merged.clone()).fact_id().unwrap();
    assert_eq!(Identity::of(&kept.facts()[0]), Identity::Log(id));
    let other = pr_merged(1, 532, "2026-12-02T10:00:00Z");
    assert_eq!(ledger(vec![merged, other]).facts().len(), 2);
}

#[test]
fn live_beats_reconstructed_in_either_order() {
    let live = stage_run(1, "review", "run-a", "2026-12-02T10:00:00Z");
    let mut rebuilt = as_provenance(live.clone(), "reconstructed", &["start_unrecorded"]);
    rebuilt["attributes"]["gen_ai.usage.output_tokens"] = json!(99);
    for order in [
        vec![live.clone(), rebuilt.clone()],
        vec![rebuilt.clone(), live.clone()],
    ] {
        let kept = ledger(order);
        assert_eq!(kept.facts().len(), 1);
        assert_eq!(kept.facts()[0].provenance().kind, ProvenanceKind::Live);
        assert_eq!(output(&kept.facts()[0]), 5);
    }
    let log = pr_merged(1, 531, "2026-12-02T10:00:00Z");
    let mut rebuilt_log = as_provenance(log.clone(), "reconstructed", &[]);
    rebuilt_log["attributes"]["mintswarm.pr.authored_by"] = json!("human");
    for order in [
        vec![log.clone(), rebuilt_log.clone()],
        vec![rebuilt_log.clone(), log.clone()],
    ] {
        let kept = ledger(order);
        assert_eq!(kept.facts(), &[fact(log.clone())]);
    }
}

#[test]
fn equal_provenance_keeps_the_later_write_whatever_its_content() {
    for kind in ["live", "reconstructed"] {
        let first = as_provenance(
            stage_run(1, "review", "run-a", "2026-12-02T10:00:00Z"),
            kind,
            &[],
        );
        let mut second = first.clone();
        second["attributes"]["gen_ai.usage.output_tokens"] = json!(77);
        let other = stage_run(2, "plan", "run-b", "2026-12-02T09:00:00Z");
        let kept = ledger(vec![first.clone(), other.clone(), second.clone()]);
        assert_eq!(kept.facts().len(), 2, "{kind}");
        assert_eq!(output(&kept.facts()[0]), 77, "{kind}");
        assert_eq!(kept.facts()[1], fact(other), "{kind}: first-sight order");
        let back = ledger(vec![second, first]);
        assert_eq!(output(&back.facts()[0]), 5, "{kind}");

        let log = as_provenance(pr_merged(1, 531, "2026-12-02T10:00:00Z"), kind, &[]);
        let mut changed = log.clone();
        changed["attributes"]["mintswarm.pr.authored_by"] = json!("human");
        let kept = ledger(vec![log, changed]);
        let Fact::PrMerged(merged) = &kept.facts()[0] else {
            panic!("not a pr_merged");
        };
        assert_eq!(merged.attributes.pr.authored_by, PrAuthor::Human, "{kind}");
    }
}

#[test]
fn ledger_lists_items_in_first_sight_order() {
    let kept = fold::fold(
        [
            stage_run(3, "plan", "a", "2026-12-02T10:00:00Z"),
            stage_run(1, "plan", "b", "2026-12-02T10:00:00Z"),
            stage_run(3, "plan", "c", "2026-12-02T10:00:00Z"),
        ]
        .into_iter()
        .map(fact),
    );
    let keys: Vec<String> = kept.items().iter().map(|k| k.to_string()).collect();
    assert_eq!(
        keys,
        [
            "github.com/mintswarm/mintswarm#3",
            "github.com/mintswarm/mintswarm#1"
        ]
    );
}
