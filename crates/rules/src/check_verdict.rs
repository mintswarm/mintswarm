//! The outcome of the pipeline built-in `check_verdict`: where a judge's verdict sends the work.
//!
//! [`outcome`] decides from the call's approval mode and what it knows about the judgement, as
//! `docs/architecture/pipelines.md`, "The outcomes of check_verdict", describes it. The mode comes
//! first:
//!
//! | Mode | Judge | Outcome |
//! | --- | --- | --- |
//! | `human` | not run | `below_threshold` |
//! | `shadow` | run and recorded | `below_threshold` |
//! | `judged` | run | by the order below |
//! | `dangerously-auto` | not run, so no verdict can be missing | `above_threshold` |
//! | none given | not run | `below_threshold` |
//!
//! In `judged` mode the first line that holds gives the outcome:
//!
//! 1. the verdict is missing or unusable, is on another revision than the one being decided, or
//!    that revision is not known: `below_threshold`;
//! 2. a safety verdict is `unsafe`: `unsafe`, so the work goes back to its maker before its low
//!    confidence or its hard trigger sends it to a person;
//! 3. the band is `blocked`, so the work is broken or cannot be judged: `below_threshold`,
//!    whatever the threshold;
//! 4. a hard trigger is listed that the policy does not waive: `below_threshold`;
//! 5. the confidence is below the threshold, or there is no threshold: `below_threshold`;
//! 6. the subjects that need a safe verdict are not known, or one of them, or a listed waived
//!    trigger, is not covered: `below_threshold`;
//! 7. otherwise: `above_threshold`.
//!
//! A verdict is unusable when its envelope breaks a rule that the approval paths check too and
//! that needs no trigger list: the confidence is over 100 or outside its band's range, the reason
//! is blank, a hard trigger is repeated, there are more than ten doubts or one lacks a text, or
//! the band is `likely-safe` without a doubt or `safe` with one. It is unusable too when
//! [`SafetyVerdict::problem`] refuses one of its safety verdicts. A subject is covered when
//! a safe verdict names it and no unsafe one does. Every absent input fails closed: only a complete
//! [`Judged`], or the mode `dangerously-auto`, gives `above_threshold`.
//!
//! A failed assessment never reaches this rule: its `check_verdict` call ends with the status
//! `failed`, not with an outcome. No job calls the rule yet; the one that will is planned with
//! [#1249](https://github.com/mintswarm/mintswarm/issues/1249).

use mintswarm_domain::records::{Band, Mode};
use mintswarm_domain::{AssessmentEnvelope, SafetyResult, SafetyVerdict, VerdictData};

use crate::plan_decision::envelope::envelope_usable;

/// An outcome of `check_verdict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VerdictOutcome {
    /// The verdict approves: the work goes on without a person.
    AboveThreshold,
    /// The verdict does not approve: a person decides.
    BelowThreshold,
    /// The judge found the work unsafe: it goes back to its maker.
    Unsafe,
}

impl VerdictOutcome {
    /// Every outcome, in the order the built-in catalogue lists them.
    pub const ALL: [Self; 3] = [Self::AboveThreshold, Self::BelowThreshold, Self::Unsafe];

    /// The outcome's name, as the built-in catalogue and a pipeline's routes write it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::AboveThreshold => "above_threshold",
            Self::BelowThreshold => "below_threshold",
            Self::Unsafe => "unsafe",
        }
    }
}

/// What a `check_verdict` call knows about the judgement. Its default knows nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct Judged<'a> {
    /// The call's confidence threshold, when it gives one.
    pub threshold: Option<u32>,
    /// The judge's verdict; `None` for one that is missing or does not read.
    pub verdict: Option<&'a VerdictData>,
    /// The digest of the revision being decided, compared exactly with the verdict's own; `None`
    /// when it is not known.
    pub revision: Option<&'a str>,
    /// The hard triggers the policy waives on a safe verdict.
    pub waived_triggers: &'a [String],
    /// The subjects besides the triggers that need a safe verdict; `None` when they are not known.
    pub subjects: Option<&'a [String]>,
}

/// The outcome of a `check_verdict` call in `mode`, as the module's table and order give it.
pub fn outcome(mode: Option<Mode>, judged: &Judged<'_>) -> VerdictOutcome {
    match mode {
        None | Some(Mode::Human | Mode::Shadow) => VerdictOutcome::BelowThreshold,
        Some(Mode::DangerouslyAuto) => VerdictOutcome::AboveThreshold,
        Some(Mode::Judged) => judged_outcome(judged),
    }
}

/// The outcome in `judged` mode.
fn judged_outcome(judged: &Judged<'_>) -> VerdictOutcome {
    let Some(verdict) = judged
        .verdict
        .filter(|verdict| usable(verdict) && judged.revision == Some(verdict.revision.as_str()))
    else {
        return VerdictOutcome::BelowThreshold;
    };
    let safety = verdict.safety_verdicts.as_slice();
    if safety
        .iter()
        .any(|entry| entry.result == SafetyResult::Unsafe)
    {
        return VerdictOutcome::Unsafe;
    }
    let AssessmentEnvelope {
        confidence,
        band,
        hard_triggers,
        ..
    } = &verdict.envelope;
    let waived = hard_triggers
        .iter()
        .all(|trigger| judged.waived_triggers.contains(trigger));
    let confident = judged
        .threshold
        .is_some_and(|threshold| *confidence >= threshold);
    let all_covered = judged.subjects.is_some_and(|subjects| {
        subjects
            .iter()
            .chain(hard_triggers)
            .all(|subject| covered(subject, safety))
    });
    if *band != Band::Blocked && waived && confident && all_covered {
        VerdictOutcome::AboveThreshold
    } else {
        VerdictOutcome::BelowThreshold
    }
}

/// Whether the envelope keeps its rules and every safety verdict is usable.
fn usable(verdict: &VerdictData) -> bool {
    envelope_usable(&verdict.envelope)
        && verdict
            .safety_verdicts
            .iter()
            .all(|entry| entry.problem().is_none())
}

/// Whether a safe verdict names `subject`. Its caller has refused every unsafe one.
fn covered(subject: &str, verdicts: &[SafetyVerdict]) -> bool {
    verdicts.iter().any(|verdict| {
        verdict.result == SafetyResult::Safe
            && verdict.subjects.iter().any(|named| named == subject)
    })
}
