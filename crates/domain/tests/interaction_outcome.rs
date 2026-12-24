//! What an answer by an outcome gets: the outcomes each interaction offers, the subject digest,
//! and the text rules, in the order `interaction::outcome::decide` checks them.

#![cfg(test)]

use mintswarm_domain::interaction::AnswerRefusal;
use mintswarm_domain::interaction::outcome::{
    Asked, Decided, Given, decide, offered, subject_sha256,
};
use mintswarm_domain::pipeline::Outcome;
use mintswarm_domain::pipeline::action::Action;
use serde_json::{Value, json};

/// The action that `value` declares.
fn action(value: Value) -> Action {
    serde_json::from_value(value).expect("the action reads")
}

/// The pack's `approve`: it approves by `approve` and takes text through its `steer` output.
fn approve() -> Action {
    action(json!({
        "impl": {
            "kind": "human",
            "who": { "action": "approve" },
            "approves": ["approve"],
            "prompt": "This waits for your approval: {$in.subject}",
        },
        "inputs": { "subject": { "kind": ["plan"] } },
        "outputs": {
            "steer": { "kind": "steer", "optional": true },
            "record": "approval_record",
        },
        "outcomes": ["approve", "change", "reject"],
    }))
}

/// The pack's `approve_pr`: it approves by `approve` and has no `steer` output.
fn approve_pr() -> Action {
    action(json!({
        "impl": {
            "kind": "human",
            "who": { "action": "approve_pr" },
            "approves": ["approve"],
            "prompt": "The PR is ready for your review.",
        },
        "inputs": { "candidate": "candidate" },
        "outputs": { "record": "approval_record" },
        "outcomes": ["approve", "change_request"],
    }))
}

/// The pack's `review_cap`: no `approves` and no `steer` output.
fn review_cap() -> Action {
    action(json!({
        "impl": {
            "kind": "human",
            "who": { "action": "approve_pr" },
            "prompt": "The review reached its round limit with open findings: {$in.findings}",
        },
        "inputs": { "findings": "review_result" },
        "outcomes": ["continue", "accept", "stop"],
    }))
}

fn outcomes(names: &[&str]) -> Vec<Outcome> {
    names
        .iter()
        .map(|name| Outcome::parse(name).expect("an outcome"))
        .collect()
}

fn subject() -> Value {
    json!({ "prompt": "Approve the plan.", "inputs": { "subject": { "sha256": "ab12" } } })
}

/// `outcome` with `text`, and nothing else.
fn given<'a>(outcome: &'a str, text: Option<&'a str>) -> Given<'a> {
    Given {
        outcome,
        text,
        ..Given::default()
    }
}

fn decided(outcome: &str, text: Option<&str>, steer: bool) -> Result<Decided, AnswerRefusal> {
    Ok(Decided {
        outcome: Outcome::parse(outcome).expect("an outcome"),
        text: text.map(str::to_owned),
        steer,
    })
}

#[test]
fn every_kind_offers_its_outcomes_in_its_order() {
    let (approve, approve_pr, review_cap) = (approve(), approve_pr(), review_cap());
    for (asked, names) in [
        (
            Asked::HumanCall(&approve),
            &["approve", "change", "reject"][..],
        ),
        (
            Asked::HumanCall(&approve_pr),
            &["approve", "change_request"],
        ),
        (
            Asked::HumanCall(&review_cap),
            &["continue", "accept", "stop"],
        ),
        (Asked::Escalation, &["continue", "steer", "cancel"]),
        (Asked::Cancelled, &["resume", "drop"]),
    ] {
        assert_eq!(offered(asked), outcomes(names), "{asked:?}");
    }
}

#[test]
fn an_outcome_not_offered_is_refused_with_those_offered() {
    let approve = approve();
    for (asked, outcome, names) in [
        (
            Asked::HumanCall(&approve),
            "maybe",
            &["approve", "change", "reject"][..],
        ),
        (
            Asked::Escalation,
            "accept",
            &["continue", "steer", "cancel"],
        ),
        (
            Asked::Escalation,
            "replan",
            &["continue", "steer", "cancel"],
        ),
        (Asked::Cancelled, "continue", &["resume", "drop"]),
    ] {
        let refused = decide(asked, &subject(), given(outcome, None));
        assert_eq!(
            refused,
            Err(AnswerRefusal::NotOffered {
                offered: outcomes(names)
            }),
            "{outcome}"
        );
        assert_eq!(
            refused.expect_err("refused").name(),
            Some("OUTCOME_NOT_OFFERED")
        );
    }
}

#[test]
fn a_stale_digest_is_refused_and_a_matching_or_absent_one_is_not() {
    let approve = approve();
    let digest = subject_sha256(&subject());
    assert_eq!(digest.len(), 64);
    let with = |subject_sha256| Given {
        subject_sha256,
        ..given("approve", None)
    };
    assert_eq!(
        decide(Asked::HumanCall(&approve), &subject(), with(Some("0000"))),
        Err(AnswerRefusal::StaleSubject)
    );
    assert_eq!(AnswerRefusal::StaleSubject.name(), Some("STALE_SUBJECT"));
    for given in [with(Some(&digest)), with(None)] {
        assert_eq!(
            decide(Asked::HumanCall(&approve), &subject(), given),
            decided("approve", None, false)
        );
    }
}

#[test]
fn the_digest_is_of_the_canonical_subject() {
    let reordered =
        json!({ "inputs": { "subject": { "sha256": "ab12" } }, "prompt": "Approve the plan." });
    assert_eq!(subject_sha256(&reordered), subject_sha256(&subject()));
    assert_ne!(
        subject_sha256(&json!({ "prompt": "Approve the design." })),
        subject_sha256(&subject())
    );
}

#[test]
fn a_stale_digest_is_refused_before_an_outcome_not_offered() {
    let given = Given {
        subject_sha256: Some("0000"),
        ..given("maybe", None)
    };
    assert_eq!(
        decide(Asked::Escalation, &subject(), given),
        Err(AnswerRefusal::StaleSubject)
    );
}

#[test]
fn change_with_text_on_approve_becomes_the_steer_and_without_text_is_refused() {
    let approve = approve();
    let asked = Asked::HumanCall(&approve);
    assert_eq!(
        decide(asked, &subject(), given("change", Some("Split step 3."))),
        decided("change", Some("Split step 3."), true)
    );
    for text in [None, Some(""), Some(" \n")] {
        let refused = decide(asked, &subject(), given("change", text));
        assert_eq!(refused, Err(AnswerRefusal::TextRequired), "{text:?}");
        assert_eq!(refused.expect_err("refused").name(), Some("TEXT_REQUIRED"));
    }
    assert_eq!(
        decide(asked, &subject(), given("reject", None)),
        Err(AnswerRefusal::TextRequired)
    );
}

#[test]
fn an_approving_outcome_takes_text_and_needs_none() {
    let approve = approve();
    let asked = Asked::HumanCall(&approve);
    assert_eq!(
        decide(asked, &subject(), given("approve", None)),
        decided("approve", None, false)
    );
    assert_eq!(
        decide(asked, &subject(), given("approve", Some("Go ahead."))),
        decided("approve", Some("Go ahead."), true)
    );
}

#[test]
fn continue_at_the_review_cap_takes_no_text() {
    let review_cap = review_cap();
    let asked = Asked::HumanCall(&review_cap);
    let refused = decide(
        asked,
        &subject(),
        given("continue", Some("One more round.")),
    );
    assert_eq!(
        refused,
        Err(AnswerRefusal::TextNotTaken { without_text: true })
    );
    assert_eq!(refused.expect_err("refused").name(), Some("TEXT_NOT_TAKEN"));
    assert_eq!(
        decide(asked, &subject(), given("continue", None)),
        decided("continue", None, false)
    );
}

#[test]
fn text_on_an_action_without_a_steer_output_is_refused() {
    let approve_pr = approve_pr();
    assert_eq!(
        decide(
            Asked::HumanCall(&approve_pr),
            &subject(),
            given("change_request", Some("Fix the test."))
        ),
        Err(AnswerRefusal::TextNotTaken { without_text: true })
    );
}

#[test]
fn steer_at_an_escalation_is_nothing_without_a_message() {
    let review = Given {
        review_url: Some("https://github.com/mintswarm/mintswarm/pull/1#pullrequestreview-1"),
        ..given("steer", Some("Try the other reader."))
    };
    for given in [
        given("steer", None),
        given("steer", Some("Try the other reader.")),
        review,
    ] {
        assert_eq!(
            decide(Asked::Escalation, &subject(), given),
            Err(AnswerRefusal::TextNotTaken {
                without_text: false
            }),
            "{given:?}"
        );
    }
}

#[test]
fn an_escalation_takes_continue_and_cancel_without_text_only() {
    for outcome in ["continue", "cancel"] {
        assert_eq!(
            decide(Asked::Escalation, &subject(), given(outcome, None)),
            decided(outcome, None, false)
        );
    }
    assert_eq!(
        decide(
            Asked::Escalation,
            &subject(),
            given("continue", Some("Carry on."))
        ),
        Err(AnswerRefusal::TextNotTaken { without_text: true })
    );
    let review = Given {
        review_url: Some("https://github.com/mintswarm/mintswarm/pull/1#pullrequestreview-1"),
        ..given("continue", Some("Carry on."))
    };
    assert_eq!(
        decide(Asked::Escalation, &subject(), review),
        Err(AnswerRefusal::TextNotTaken { without_text: true })
    );
}

#[test]
fn a_cancelled_interaction_takes_resume_and_drop_without_text() {
    for outcome in ["resume", "drop"] {
        assert_eq!(
            decide(Asked::Cancelled, &subject(), given(outcome, None)),
            decided(outcome, None, false)
        );
    }
    assert_eq!(
        decide(
            Asked::Cancelled,
            &subject(),
            given("resume", Some("Try again."))
        ),
        Err(AnswerRefusal::TextNotTaken { without_text: true })
    );
}

#[test]
fn a_review_at_approve_pr_is_recorded_with_or_without_a_body() {
    let approve_pr = approve_pr();
    let url = "https://github.com/mintswarm/mintswarm/pull/1#pullrequestreview-1";
    for outcome in ["approve", "change_request"] {
        for body in [Some("Looks right."), None] {
            let review = Given {
                review_url: Some(url),
                ..given(outcome, body)
            };
            assert_eq!(
                decide(Asked::HumanCall(&approve_pr), &subject(), review),
                decided(outcome, body, false),
                "{outcome} {body:?}"
            );
        }
    }
}

#[test]
fn a_review_on_an_action_with_a_steer_output_is_only_recorded() {
    let approve = approve();
    let review = Given {
        review_url: Some("https://github.com/mintswarm/mintswarm/pull/1#pullrequestreview-1"),
        ..given("change", None)
    };
    assert_eq!(
        decide(Asked::HumanCall(&approve), &subject(), review),
        decided("change", None, false)
    );
}
