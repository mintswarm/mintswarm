//! `rules::check_verdict`: the outcome names against the built-in catalogue, the mode table, one
//! case per line of the `judged` order, the precedence of an unsafe entry, every input that fails
//! closed when it is absent, a document `read_data` refuses, and a sweep over combinations of the
//! inputs, the threshold 0 among them, which finds `above_threshold` and `unsafe` only where every
//! condition for them holds. The band `blocked` never approves, and an envelope that breaks a rule
//! the approval paths check without a trigger list is unusable.

use mintswarm_domain::pipeline::builtins::signature;
use mintswarm_domain::records::{Band, Doubt, Mode};
use mintswarm_domain::{
    ArtefactKind, AssessmentEnvelope, SafetyResult, SafetyVerdict, VerdictData,
};
use mintswarm_proto::frontmatter::{DataFrontmatter, read_data};
use mintswarm_rules::check_verdict::VerdictOutcome::{AboveThreshold, BelowThreshold, Unsafe};
use mintswarm_rules::check_verdict::{Judged, VerdictOutcome, outcome};
use serde_json::json;

/// The revision being decided.
const HEAD: &str = "3f1c9a0e";
/// A protected path the revision touches.
const PATH: &str = "AGENTS.md";
/// A hard trigger the policy waives.
const WAIVED: &str = "weakens-safeguard";

fn owned(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

fn entry(result: SafetyResult, subjects: &[&str]) -> SafetyVerdict {
    SafetyVerdict {
        subjects: owned(subjects),
        result,
        reason: "Read in full.".to_owned(),
    }
}

fn doubt(statement: &str) -> Doubt {
    Doubt {
        statement: statement.to_owned(),
        consequence: "A guard is lost.".to_owned(),
        resolution: "Read the guard.".to_owned(),
    }
}

/// A verdict on [`HEAD`], with one doubt when its band is `likely-safe`, which needs one.
fn verdict(
    band: Band,
    confidence: u32,
    triggers: &[&str],
    safety_verdicts: Vec<SafetyVerdict>,
) -> VerdictData {
    VerdictData {
        envelope: AssessmentEnvelope {
            confidence,
            band,
            hard_triggers: owned(triggers),
            reason: "The guards hold.".to_owned(),
            doubts: (band == Band::LikelySafe)
                .then(|| doubt("The guard may move."))
                .into_iter()
                .collect(),
        },
        revision: HEAD.to_owned(),
        safety_verdicts,
    }
}

/// The verdict that approves: confident, with a safe entry on [`PATH`] and on its one trigger,
/// [`WAIVED`].
fn approving() -> VerdictData {
    let safe = vec![entry(SafetyResult::Safe, &[PATH, WAIVED])];
    verdict(Band::LikelySafe, 85, &[WAIVED], safe)
}

/// The outcome in `judged` mode of `verdict` under the inputs of an approving call, changed by
/// `change`.
fn judged_with(verdict: &VerdictData, change: impl FnOnce(&mut Judged<'_>)) -> VerdictOutcome {
    let waived = owned(&[WAIVED]);
    let subjects = owned(&[PATH]);
    let mut judged = Judged {
        threshold: Some(80),
        verdict: Some(verdict),
        revision: Some(HEAD),
        waived_triggers: &waived,
        subjects: Some(&subjects),
    };
    change(&mut judged);
    outcome(Some(Mode::Judged), &judged)
}

fn judged(verdict: &VerdictData) -> VerdictOutcome {
    judged_with(verdict, |_| {})
}

#[test]
fn the_names_are_the_catalogues_outcomes() {
    let catalogue = signature("check_verdict").expect("a built-in").outcomes;
    assert_eq!(VerdictOutcome::ALL.map(VerdictOutcome::name), *catalogue);
}

#[test]
fn the_mode_decides_before_the_verdict() {
    let approving = approving();
    let unsafe_ = verdict(
        Band::Safe,
        100,
        &[],
        vec![entry(SafetyResult::Unsafe, &[PATH])],
    );
    let waived = owned(&[WAIVED]);
    let subjects = owned(&[PATH]);
    for (mode, expected) in [
        (None, [BelowThreshold; 3]),
        (Some(Mode::Human), [BelowThreshold; 3]),
        (Some(Mode::Shadow), [BelowThreshold; 3]),
        (Some(Mode::Judged), [AboveThreshold, Unsafe, BelowThreshold]),
        (Some(Mode::DangerouslyAuto), [AboveThreshold; 3]),
    ] {
        let got = [Some(&approving), Some(&unsafe_), None].map(|verdict| {
            let judged = Judged {
                threshold: Some(80),
                verdict,
                revision: Some(HEAD),
                waived_triggers: &waived,
                subjects: Some(&subjects),
            };
            outcome(mode, &judged)
        });
        assert_eq!(got, expected, "{mode:?}");
    }
}

#[test]
fn a_missing_or_unusable_verdict_is_below_the_threshold() {
    assert_eq!(
        judged_with(&approving(), |judged| judged.verdict = None),
        BelowThreshold
    );
    let safe = || vec![entry(SafetyResult::Safe, &[PATH])];
    let mut blank_reason = entry(SafetyResult::Safe, &[PATH]);
    blank_reason.reason = " ".to_owned();
    for (name, verdict) in [
        ("over 100", verdict(Band::Safe, 101, &[], safe())),
        ("above its band", verdict(Band::LikelySafe, 95, &[], safe())),
        ("below its band", verdict(Band::Safe, 94, &[], safe())),
        (
            "an entry without a subject",
            verdict(
                Band::Safe,
                100,
                &[],
                vec![
                    entry(SafetyResult::Safe, &[PATH]),
                    entry(SafetyResult::Unsafe, &[]),
                ],
            ),
        ),
        (
            "an entry with a blank reason",
            verdict(Band::Safe, 100, &[], vec![blank_reason]),
        ),
    ] {
        assert_eq!(judged(&verdict), BelowThreshold, "{name}");
    }
}

/// One break of an envelope rule, applied to a verdict that approves.
type Break = (&'static str, fn(&mut AssessmentEnvelope));

#[test]
fn an_envelope_the_approval_paths_refuse_is_below_the_threshold() {
    let breaks: [Break; 9] = [
        ("no reason", |envelope| envelope.reason.clear()),
        ("a blank reason", |envelope| {
            envelope.reason = " \u{200b}".to_owned();
        }),
        ("a repeated trigger", |envelope| {
            envelope.hard_triggers.push(WAIVED.to_owned());
        }),
        ("likely-safe without a doubt", |envelope| {
            envelope.doubts.clear();
        }),
        ("safe with a doubt", |envelope| {
            envelope.band = Band::Safe;
            envelope.confidence = 100;
        }),
        ("more than ten doubts", |envelope| {
            envelope.doubts = vec![doubt("One of many."); 11];
        }),
        ("a doubt without a statement", |envelope| {
            envelope.doubts[0].statement.clear();
        }),
        ("a doubt without a consequence", |envelope| {
            envelope.doubts[0].consequence.clear();
        }),
        ("a doubt without a resolution", |envelope| {
            envelope.doubts[0].resolution.clear();
        }),
    ];
    for (name, change) in breaks {
        let mut verdict = approving();
        assert_eq!(judged(&verdict), AboveThreshold);
        change(&mut verdict.envelope);
        assert_eq!(judged(&verdict), BelowThreshold, "{name}");
        verdict.safety_verdicts = vec![entry(SafetyResult::Unsafe, &[PATH])];
        assert_eq!(
            judged(&verdict),
            BelowThreshold,
            "{name}, with an unsafe entry"
        );
    }
    let mut ten = approving();
    ten.envelope.doubts = vec![doubt("One of many."); 10];
    assert_eq!(judged(&ten), AboveThreshold, "ten doubts are usable");
}

#[test]
fn the_band_blocked_never_approves() {
    let at_zero = |verdict: &VerdictData| judged_with(verdict, |judged| judged.threshold = Some(0));
    let safe = || vec![entry(SafetyResult::Safe, &[PATH, WAIVED])];
    for triggers in [&[][..], &[WAIVED]] {
        let blocked = verdict(Band::Blocked, 0, triggers, safe());
        assert_eq!(at_zero(&blocked), BelowThreshold, "{triggers:?}");
    }
    assert_eq!(
        at_zero(&verdict(Band::Uncertain, 1, &[], safe())),
        AboveThreshold,
        "a threshold of 0 approves any other band"
    );
    let unsafe_ = vec![entry(SafetyResult::Unsafe, &[PATH])];
    assert_eq!(
        at_zero(&verdict(Band::Blocked, 0, &[], unsafe_)),
        Unsafe,
        "an unsafe entry wins over the band"
    );
}

#[test]
fn a_verdict_on_another_or_an_unknown_revision_is_below_the_threshold() {
    let mut unsafe_ = approving();
    unsafe_
        .safety_verdicts
        .push(entry(SafetyResult::Unsafe, &["Cargo.toml"]));
    for (verdict, here) in [(approving(), AboveThreshold), (unsafe_, Unsafe)] {
        assert_eq!(judged(&verdict), here);
        for revision in [Some("3f1c9a0"), Some("3F1C9A0E"), Some(""), None] {
            assert_eq!(
                judged_with(&verdict, |judged| judged.revision = revision),
                BelowThreshold,
                "{revision:?}"
            );
        }
    }
}

#[test]
fn an_unsafe_entry_wins_over_a_low_confidence_a_trigger_and_a_safe_entry() {
    let bad = || entry(SafetyResult::Unsafe, &[PATH]);
    for (name, verdict) in [
        (
            "a high confidence",
            verdict(Band::Safe, 100, &[], vec![bad()]),
        ),
        (
            "a low confidence",
            verdict(Band::Uncertain, 10, &[], vec![bad()]),
        ),
        (
            "an unwaived trigger",
            verdict(Band::Blocked, 0, &["credentials"], vec![bad()]),
        ),
        (
            "a safe entry on the same subject",
            verdict(
                Band::Safe,
                100,
                &[],
                vec![entry(SafetyResult::Safe, &[PATH]), bad()],
            ),
        ),
        (
            "a subject the call does not know",
            verdict(
                Band::Safe,
                100,
                &[],
                vec![
                    entry(SafetyResult::Safe, &[PATH]),
                    entry(SafetyResult::Unsafe, &["Cargo.toml"]),
                ],
            ),
        ),
    ] {
        assert_eq!(judged(&verdict), Unsafe, "{name}");
        assert_eq!(
            judged_with(&verdict, |judged| {
                judged.threshold = None;
                judged.subjects = None;
            }),
            Unsafe,
            "{name}, with no threshold and no subjects"
        );
    }
}

#[test]
fn an_unwaived_trigger_is_below_the_threshold_even_with_a_safe_entry() {
    let safe = vec![entry(SafetyResult::Safe, &[PATH, WAIVED, "credentials"])];
    let verdict = verdict(Band::Safe, 100, &[WAIVED, "credentials"], safe);
    assert_eq!(judged(&verdict), BelowThreshold);
    assert_eq!(
        judged_with(&approving(), |judged| judged.waived_triggers = &[]),
        BelowThreshold,
        "an empty list waives none"
    );
}

#[test]
fn a_low_confidence_or_no_threshold_is_below_the_threshold() {
    let safe = || vec![entry(SafetyResult::Safe, &[PATH])];
    assert_eq!(
        judged(&verdict(Band::NeedsReview, 79, &[], safe())),
        BelowThreshold
    );
    assert_eq!(
        judged(&verdict(Band::LikelySafe, 80, &[], safe())),
        AboveThreshold
    );
    assert_eq!(
        judged_with(&approving(), |judged| judged.threshold = None),
        BelowThreshold
    );
}

#[test]
fn unknown_or_uncovered_subjects_are_below_the_threshold() {
    assert_eq!(judged(&approving()), AboveThreshold);
    assert_eq!(
        judged_with(&approving(), |judged| judged.subjects = None),
        BelowThreshold
    );
    for (name, named) in [("the path", WAIVED), ("the waived trigger", PATH)] {
        let mut verdict = approving();
        verdict.safety_verdicts = vec![entry(SafetyResult::Safe, &[named])];
        assert_eq!(judged(&verdict), BelowThreshold, "{name} is uncovered");
    }
    let bare = verdict(Band::Safe, 100, &[], Vec::new());
    assert_eq!(judged(&bare), BelowThreshold);
    assert_eq!(
        judged_with(&bare, |judged| judged.subjects = Some(&[])),
        AboveThreshold,
        "no subject needs a safe verdict"
    );
}

#[test]
fn a_document_the_reader_refuses_is_below_the_threshold() {
    let document = json!({
        "envelope": { "confidence": 100, "band": "safe", "reason": "Docs only." },
        "revision": HEAD,
        "safety_verdicts": [{ "subjects": [PATH], "result": "safe", "reason": "Read." }],
    });
    let decide = |document: serde_json::Value| {
        let read = match read_data(ArtefactKind::Verdict, document) {
            Ok(DataFrontmatter::Verdict(data)) => Some(data),
            _ => None,
        };
        let subjects = owned(&[PATH]);
        outcome(
            Some(Mode::Judged),
            &Judged {
                threshold: Some(80),
                verdict: read.as_ref(),
                revision: Some(HEAD),
                waived_triggers: &[],
                subjects: Some(&subjects),
            },
        )
    };
    assert_eq!(decide(document.clone()), AboveThreshold);
    let mut unreadable = document;
    unreadable["safety_verdicts"][0]["result"] = json!("maybe");
    assert_eq!(decide(unreadable), BelowThreshold);
}

#[test]
fn nothing_known_approves_only_in_dangerously_auto() {
    for mode in [None].into_iter().chain(Mode::ALL.map(Some)) {
        let expected = if mode == Some(Mode::DangerouslyAuto) {
            AboveThreshold
        } else {
            BelowThreshold
        };
        assert_eq!(outcome(mode, &Judged::default()), expected, "{mode:?}");
    }
}

#[test]
fn a_sweep_finds_no_other_way_to_approve_or_return() {
    // Each option carries what it means for the outcome, so the expectation below reads no rule.
    let envelopes: [(Band, u32, bool); 6] = [
        // The band, the confidence, and whether the confidence lies in the band.
        (Band::Safe, 100, true),
        (Band::LikelySafe, 80, true),
        (Band::NeedsReview, 79, true),
        (Band::Blocked, 0, true),
        (Band::LikelySafe, 79, false),
        (Band::Safe, 101, false),
    ];
    let thresholds = [None, Some(0), Some(80), Some(101)];
    let revisions = [(None, false), (Some("other"), false), (Some(HEAD), true)];
    let triggers: [&[&str]; 3] = [&[], &[WAIVED], &["credentials"]];
    let waivers: [&[&str]; 2] = [&[], &[WAIVED]];
    let subject_lists: [Option<&[&str]>; 3] = [None, Some(&[]), Some(&[PATH])];
    // The entries, the subjects they cover, and whether they hold an unsafe one.
    let entries: [(Vec<SafetyVerdict>, &[&str], bool); 6] = [
        (vec![], &[], false),
        (vec![entry(SafetyResult::Safe, &[PATH])], &[PATH], false),
        (vec![entry(SafetyResult::Safe, &[WAIVED])], &[WAIVED], false),
        (
            vec![
                entry(SafetyResult::Safe, &[PATH]),
                entry(SafetyResult::Safe, &[WAIVED]),
            ],
            &[PATH, WAIVED],
            false,
        ),
        (
            vec![
                entry(SafetyResult::Safe, &[PATH, WAIVED]),
                entry(SafetyResult::Unsafe, &[PATH]),
            ],
            &[WAIVED],
            true,
        ),
        (
            vec![entry(SafetyResult::Unsafe, &["Cargo.toml"])],
            &[],
            true,
        ),
    ];
    let (mut approved, mut returned, mut held) = (0, 0, 0);
    for mode in [None].into_iter().chain(Mode::ALL.map(Some)) {
        for (band, confidence, in_band) in envelopes {
            for listed in triggers {
                for (safety, covers, bad) in &entries {
                    let verdict = verdict(band, confidence, listed, safety.clone());
                    for present in [false, true] {
                        for threshold in thresholds {
                            for (revision, same) in revisions {
                                for waives in waivers {
                                    for needed in subject_lists {
                                        let waived = owned(waives);
                                        let subjects = needed.map(owned);
                                        let got = outcome(
                                            mode,
                                            &Judged {
                                                threshold,
                                                verdict: present.then_some(&verdict),
                                                revision,
                                                waived_triggers: &waived,
                                                subjects: subjects.as_deref(),
                                            },
                                        );
                                        let read = present && in_band && same;
                                        let approves = read
                                            && !bad
                                            && band != Band::Blocked
                                            && threshold.is_some_and(|t| confidence >= t)
                                            && listed
                                                .iter()
                                                .all(|t| waives.contains(t) && covers.contains(t))
                                            && needed.is_some_and(|subjects| {
                                                subjects.iter().all(|s| covers.contains(s))
                                            });
                                        let expected = match mode {
                                            Some(Mode::DangerouslyAuto) => AboveThreshold,
                                            Some(Mode::Judged) if read && *bad => Unsafe,
                                            Some(Mode::Judged) if approves => AboveThreshold,
                                            _ => BelowThreshold,
                                        };
                                        assert_eq!(
                                            got, expected,
                                            "{mode:?} {band:?} {confidence} {listed:?} \
                                             {safety:?} {present} {threshold:?} {revision:?} \
                                             {waives:?} {needed:?}"
                                        );
                                        match got {
                                            AboveThreshold => approved += 1,
                                            BelowThreshold => held += 1,
                                            Unsafe => returned += 1,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(approved > 0 && returned > 0 && held > 0);
}
