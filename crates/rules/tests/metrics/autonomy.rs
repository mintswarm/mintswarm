//! `metrics::autonomy`: the decision share, needed no correction, the drill-downs, the leading
//! signals and the factory share, each known and unknown with its gap.

use mintswarm_domain::facts::catalogue::Stage;
use mintswarm_rules::metrics::figure::{MISSING_KEY, NEVER_RECORDED};
use mintswarm_rules::metrics::{By, Report, Row};
use serde_json::json;

use super::support::{
    asking, decided_by, decision, fact_id, intervention, key, pr_merged, pr_merged_by, report_of,
    root, row, scored, stage_run,
};

/// The one row of `report` in `group` named `figure` of `stage`.
fn staged<'a>(report: &'a Report, group: &str, figure: &str, stage: Stage) -> &'a Row {
    let found: Vec<_> = report
        .rows
        .iter()
        .filter(|r| r.group.to_string() == group && r.figure == figure && r.stage == Some(stage))
        .collect();
    assert_eq!(found.len(), 1, "{group} {figure} {stage:?}");
    found[0]
}

#[test]
fn the_decision_share_counts_judges_and_rules_over_every_decision() {
    let report = report_of(
        vec![
            decided_by(
                decision(1, "a", "plan_approval", "approved", "2026-12-02T10:00:00Z"),
                "judge",
                true,
                json!({ "mintswarm.decision.assumptions.confirmed": 3 }),
            ),
            decided_by(
                decision(
                    1,
                    "b",
                    "landing_approval",
                    "approved",
                    "2026-12-03T10:00:00Z",
                ),
                "rule",
                true,
                json!({}),
            ),
            decided_by(
                decision(
                    1,
                    "c",
                    "landing_approval",
                    "approved",
                    "2026-12-04T10:00:00Z",
                ),
                "delegated",
                true,
                json!({}),
            ),
            decision(1, "d", "question_round", "answered", "2026-12-05T10:00:00Z"),
            decision(1, "e", "round_cap", "continue", "2026-12-06T10:00:00Z"),
            decided_by(
                decision(1, "f", "question_round", "answered", "2026-12-07T10:00:00Z"),
                "rule",
                false,
                json!({}),
            ),
        ],
        By::Stage,
    );
    let required = &row(&report, "all", "decision_share_required").value;
    assert_eq!(required.numerator, Some(2.0), "judge and rule only");
    assert_eq!(
        required.denominator,
        Some(5.0),
        "each approval, round and stop once, delegated and human in the denominator"
    );
    assert_eq!(required.value, Some(0.4));
    let discretionary = &row(&report, "all", "decision_share_discretionary").value;
    assert_eq!(discretionary.denominator, Some(1.0));
    assert_eq!(discretionary.value, Some(1.0));
}

#[test]
fn a_delegated_judged_approval_counts_in_the_denominator_only() {
    let report = report_of(
        vec![decided_by(
            decision(
                1,
                "a",
                "landing_approval",
                "approved",
                "2026-12-02T10:00:00Z",
            ),
            "delegated",
            true,
            json!({}),
        )],
        By::Stage,
    );
    let share = &row(&report, "all", "decision_share_required").value;
    assert_eq!((share.numerator, share.denominator), (Some(0.0), Some(1.0)));
    let discretionary = &row(&report, "all", "decision_share_discretionary").value;
    assert_eq!(discretionary.value, None, "no decision is discretionary");
    assert!(discretionary.coverage.gaps.is_empty());
}

#[test]
fn an_answered_question_round_is_no_correction_and_a_steer_is() {
    let facts = vec![
        decision(1, "a", "question_round", "answered", "2026-12-02T10:00:00Z"),
        root(1, "merged", "2026-12-03T10:00:00Z", None),
        intervention(2, "2026-12-02T10:00:00Z"),
        root(2, "merged", "2026-12-03T11:00:00Z", None),
        intervention(3, "2026-12-02T12:00:00Z"),
    ];
    let report = report_of(facts.clone(), By::Item);
    assert_eq!(
        row(&report, &key(1), "needed_no_correction").value.value,
        Some(1.0)
    );
    assert_eq!(
        row(&report, &key(2), "needed_no_correction").value.value,
        Some(0.0)
    );
    let by_stage = report_of(facts, By::Stage);
    let all = &row(&by_stage, "all", "needed_no_correction").value;
    assert_eq!(all.denominator, Some(2.0), "an item in flight is left out");
    assert_eq!(all.value, Some(0.5));

    let none = report_of(
        vec![root(1, "merged", "2026-12-03T10:00:00Z", None)],
        By::Item,
    );
    let figure = &row(&none, &key(1), "needed_no_correction").value;
    assert_eq!(figure.value, None);
    assert_eq!(figure.coverage.gaps[NEVER_RECORDED], 1);
}

#[test]
fn questions_count_only_runs_that_asked_and_add_up_per_item() {
    let report = report_of(
        vec![
            asking(stage_run(1, "plan", "a", "2026-12-02T10:00:00Z"), 2, 0, 2),
            asking(stage_run(1, "plan", "b", "2026-12-03T10:00:00Z"), 3, 1, 1),
            asking(
                stage_run(1, "implement", "c", "2026-12-04T10:00:00Z"),
                5,
                2,
                1,
            ),
            root(1, "merged", "2026-12-05T10:00:00Z", None),
        ],
        By::Item,
    );
    let item = key(1);
    let plan = &staged(&report, &item, "questions_per_round", Stage::Plan).value;
    assert_eq!(
        (plan.value, plan.denominator),
        (Some(2.0), Some(1.0)),
        "an assumption-only run is no question round"
    );
    let implement = &staged(&report, &item, "questions_per_round", Stage::Implement).value;
    assert_eq!(implement.value, Some(4.0));
    let must = &staged(&report, &item, "must_decide_per_round", Stage::Plan).value;
    assert_eq!(must.value, Some(1.0));
    assert_eq!(
        row(&report, &item, "questions_per_item").value.value,
        Some(6.0),
        "0 + 2 + 4"
    );
    assert_eq!(
        row(&report, &item, "must_decide_per_item").value.value,
        Some(3.0)
    );

    let partial = report_of(
        vec![
            asking(stage_run(1, "plan", "a", "2026-12-02T10:00:00Z"), 3, 1, 1),
            stage_run(1, "plan", "b", "2026-12-03T10:00:00Z"),
            root(1, "merged", "2026-12-05T10:00:00Z", None),
        ],
        By::Item,
    );
    for figure in [
        &staged(&partial, &item, "questions_per_round", Stage::Plan).value,
        &row(&partial, &item, "questions_per_item").value,
        &row(&partial, &item, "must_decide_per_item").value,
    ] {
        assert_eq!(figure.value, None);
        assert_eq!(figure.coverage.gaps[MISSING_KEY], 1);
    }
}

#[test]
fn answers_by_kind_and_the_recommendation_share() {
    let answered = |run, time, counts: [u32; 3]| {
        decided_by(
            decision(1, run, "question_round", "answered", time),
            "human",
            true,
            json!({
                "mintswarm.decision.answers.recommended": counts[0],
                "mintswarm.decision.answers.other_option": counts[1],
                "mintswarm.decision.answers.free_text": counts[2],
            }),
        )
    };
    let report = report_of(
        vec![
            answered("a", "2026-12-02T10:00:00Z", [2, 1, 1]),
            answered("b", "2026-12-03T10:00:00Z", [1, 0, 0]),
        ],
        By::Stage,
    );
    for (figure, expected) in [
        ("answers_recommended", 3.0),
        ("answers_other_option", 1.0),
        ("answers_free_text", 1.0),
    ] {
        assert_eq!(
            row(&report, "all", figure).value.value,
            Some(expected),
            "{figure}"
        );
    }
    let taken = &row(&report, "all", "recommendation_taken").value;
    assert_eq!((taken.numerator, taken.denominator), (Some(3.0), Some(5.0)));
    assert_eq!(taken.value, Some(0.6));

    let partial = report_of(
        vec![
            answered("a", "2026-12-02T10:00:00Z", [2, 1, 1]),
            decision(1, "b", "question_round", "answered", "2026-12-03T10:00:00Z"),
        ],
        By::Stage,
    );
    for figure in ["answers_free_text", "recommendation_taken"] {
        let value = &row(&partial, "all", figure).value;
        assert_eq!(value.value, None, "{figure}");
        assert_eq!(value.coverage.gaps[MISSING_KEY], 1, "{figure}");
    }
}

#[test]
fn assumptions_per_approved_plan_and_pr_by_fate() {
    let approval = |run, kind, verdict, time, counts: Option<[u32; 3]>| {
        let extra = counts.map_or(json!({}), |c| {
            json!({
                "mintswarm.decision.assumptions.confirmed": c[0],
                "mintswarm.decision.assumptions.overruled": c[1],
                "mintswarm.decision.assumptions.silent": c[2],
            })
        });
        decided_by(decision(1, run, kind, verdict, time), "human", true, extra)
    };
    let report = report_of(
        vec![
            approval(
                "a",
                "plan_approval",
                "approved",
                "2026-12-02T10:00:00Z",
                Some([2, 1, 0]),
            ),
            approval(
                "b",
                "plan_approval",
                "approved",
                "2026-12-03T10:00:00Z",
                Some([0, 0, 3]),
            ),
            approval(
                "c",
                "plan_approval",
                "changes_requested",
                "2026-12-04T10:00:00Z",
                Some([9, 9, 9]),
            ),
            approval(
                "d",
                "landing_approval",
                "approved",
                "2026-12-05T10:00:00Z",
                None,
            ),
        ],
        By::Stage,
    );
    for (figure, expected) in [
        ("assumptions_plan_confirmed", 1.0),
        ("assumptions_plan_overruled", 0.5),
        ("assumptions_plan_silent", 1.5),
    ] {
        let value = &row(&report, "all", figure).value;
        assert_eq!(value.denominator, Some(2.0), "{figure}: approvals only");
        assert_eq!(value.value, Some(expected), "{figure}");
    }
    for figure in [
        "assumptions_pr_confirmed",
        "assumptions_pr_overruled",
        "assumptions_pr_silent",
    ] {
        let value = &row(&report, "all", figure).value;
        assert_eq!(value.value, None, "{figure}");
        assert_eq!(value.coverage.gaps[MISSING_KEY], 1, "{figure}");
    }
}

#[test]
fn shadow_agreement_follows_the_confidence_link_to_human_decisions() {
    let safe = scored(
        1,
        "p1",
        "plan",
        (0.9, "safe", 0.8),
        &[],
        "2026-12-02T09:00:00Z",
    );
    let triggered = scored(
        2,
        "p2",
        "plan",
        (0.9, "safe", 0.8),
        &["credentials"],
        "2026-12-02T09:00:00Z",
    );
    let low = scored(
        4,
        "p4",
        "plan",
        (0.5, "uncertain", 0.8),
        &[],
        "2026-12-02T09:00:00Z",
    );
    let linked = |number, run, verdict, actor, score: &serde_json::Value| {
        decided_by(
            decision(
                number,
                run,
                "plan_approval",
                verdict,
                "2026-12-02T10:00:00Z",
            ),
            actor,
            true,
            json!({ "mintswarm.decision.confidence_fact": fact_id(score) }),
        )
    };
    let report = report_of(
        vec![
            linked(1, "p1", "approved", "human", &safe),
            linked(2, "p2", "approved", "human", &triggered),
            linked(4, "p4", "changes_requested", "human", &low),
            linked(5, "p5", "approved", "judge", &safe),
            decision(3, "p3", "plan_approval", "approved", "2026-12-02T10:00:00Z"),
            safe,
            triggered,
            low,
        ],
        By::Stage,
    );
    let agreement = &row(&report, "all", "shadow_agreement_plan").value;
    assert_eq!(
        agreement.denominator,
        Some(3.0),
        "unlinked and non-human decisions are left out"
    );
    assert_eq!(
        agreement.numerator,
        Some(2.0),
        "the triggered score disagrees"
    );
    let landing = &row(&report, "all", "shadow_agreement_landing").value;
    assert_eq!((landing.value, landing.denominator), (None, Some(0.0)));
}

#[test]
fn the_factory_share_is_over_merged_prs_at_their_merge() {
    let report = report_of(
        vec![
            pr_merged(1, 501, "2026-12-02T10:00:00Z"),
            pr_merged_by(2, 502, "2026-12-03T10:00:00Z", "human"),
            pr_merged_by(3, 503, "2026-11-30T10:00:00Z", "human"),
        ],
        By::Stage,
    );
    let share = &row(&report, "all", "factory_share").value;
    assert_eq!((share.denominator, share.value), (Some(2.0), Some(0.5)));
}
