//! The counters a work item's guards read, the counters a job carries itself, the writes a row
//! makes to them, and the work item and facts the pipeline table's guards are evaluated on.

use crate::job::kind::Step;
use crate::job::v1::{JobKind, WorkItemKind};
use mintswarm_domain::records::{Mode, ReviewCaps, ReviewClear};
use mintswarm_domain::review::Severity;
use serde::{Deserialize, Serialize};

/// The number of failed gate rounds per implement or address step after which the work item
/// escalates instead of running another round (decision 5).
pub const GATE_ROUND_CAP: u32 = 3;

/// The counters a work item's guards read, kept with the work item in `work_items.counters`. Each
/// key the stored object lacks reads as its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemCounters {
    /// The number of the current or last agent review round; 0 before the first.
    pub review_round: u32,
    /// How many times `continue` raised the review cap for this work item.
    pub review_cap_extensions: u32,
    /// The step that produced the change under gates and review.
    pub step: Step,
    /// Whether the current address round was requested by a human from `review_pr`; it does not
    /// count against the review cap.
    pub human_round: bool,
    /// Whether the next plan decision must go to a human, whatever the mode (`replan`, N3).
    pub plan_approval_forced: bool,
    /// The stage that an `answer` interaction resumes when the asking job no longer remains.
    #[serde(with = "job_kind_str_name", skip_serializing_if = "Option::is_none")]
    pub resume: Option<JobKind>,
}

impl ItemCounters {
    /// The review cap in force: the configured `cap` plus the `continue` extensions.
    pub const fn review_cap(&self, cap: u32) -> u32 {
        cap.saturating_add(self.review_cap_extensions)
    }
}

/// An optional [`JobKind`] stored as its generated `as_str_name()`; a `JOB_KIND_UNSPECIFIED` is
/// refused when read.
mod job_kind_str_name {
    use crate::job::v1::JobKind;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(kind: &Option<JobKind>, s: S) -> Result<S::Ok, S::Error> {
        match kind {
            Some(kind) => s.serialize_some(kind.as_str_name()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<JobKind>, D::Error> {
        let Some(name) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        JobKind::from_str_name(&name)
            .filter(|kind| *kind != JobKind::Unspecified)
            .map(Some)
            .ok_or_else(|| D::Error::custom(format!("unknown job kind {name}")))
    }
}

/// The counters a job carries itself: its counted failures and the gate rounds of the change it
/// works on. A new job starts with `attempts` 0 and inherits `gate_rounds` from the job it follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct JobCounters {
    /// Counted failed attempts of the job.
    pub attempts: u32,
    /// Failed gate rounds of the current implement or address step.
    pub gate_rounds: u32,
}

/// How a row changes one job counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CounterWrite {
    /// Leaves it as it is.
    #[default]
    Keep,
    /// Sets it to 0.
    Reset,
    /// Raises it by one.
    Count,
}

impl CounterWrite {
    /// The counter's value after the write.
    pub const fn apply(self, value: u32) -> u32 {
        match self {
            Self::Keep => value,
            Self::Reset => 0,
            Self::Count => value.saturating_add(1),
        }
    }
}

/// How a row changes a job's [`JobCounters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct JobCounterWrite {
    /// The write to `attempts`.
    pub attempts: CounterWrite,
    /// The write to `gate_rounds`.
    pub gate_rounds: CounterWrite,
}

impl JobCounterWrite {
    /// The counters after the write.
    pub const fn apply(self, counters: JobCounters) -> JobCounters {
        JobCounters {
            attempts: self.attempts.apply(counters.attempts),
            gate_rounds: self.gate_rounds.apply(counters.gate_rounds),
        }
    }
}

/// A write a row makes to the work item's release job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReleaseWrite {
    /// The release job is completed without an attempt as soon as it is unblocked, reporting
    /// `children_done`: a decomposed parent's release, which waits on its children's releases and
    /// never runs the release step. The store keeps it as the flag `completes_on_unblock` in the
    /// release job's payload.
    CompletesOnUnblock,
}

/// A work item as the pipeline table sees it: its kind, `paused` flag and counters. Where it
/// stands is its jobs, not a value of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkItem {
    /// The work item's kind; re-classification changes it to `plan`.
    pub kind: WorkItemKind,
    /// Set by the operator or a throttle signal; a paused work item starts nothing new. The caller
    /// clears it on unpause or at the throttle's `resets_at`.
    pub paused: bool,
    /// The counters the guards read.
    pub counters: ItemCounters,
}

impl WorkItem {
    /// A new, unpaused work item of `kind`.
    pub fn new(kind: WorkItemKind) -> Self {
        Self {
            kind,
            paused: false,
            counters: ItemCounters::default(),
        }
    }
}

/// The facts a guard needs that the domain cannot know by itself; the caller evaluates them, and
/// they are what a planning decision records as its guard inputs (§12).
///
/// There is no default: [`Facts::new`] takes the review caps, the clear threshold and both approval
/// modes, so whoever builds the facts reads them from the base config.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Facts {
    /// The review cap of each review stage, `pipeline.<stage>.max_rounds`, read from the base ref
    /// as `RepoConfig::review_caps()`; the code review's guard reads `code`.
    pub review_caps: ReviewCaps,
    /// `pipeline.clear`, read from the base ref as `RepoConfig::review_clear()`: a finding at or
    /// above it must be cleared before the reviewed item is ready.
    pub clear: ReviewClear,
    /// `pipeline.plan.approval.mode`, read from the base ref as `RepoConfig::plan_approval().mode`:
    /// which of `plan_floor`, `assessing` and `deciding` the plan goes through.
    pub plan_mode: Mode,
    /// `pipeline.landing.mode`, read from the base ref as `RepoConfig::landing().mode`: which of
    /// `landing_floor`, `landing_judging` and `landing_deciding` the change goes through.
    pub landing_mode: Mode,
    /// The work item is trusted, the account is not throttled, a worker is free, and the runner has
    /// the required harness, model and probes. Blockers are the job DAG's edges, never a fact.
    pub dispatchable: bool,
    /// The analysis proposes a split (machine-readable, #146).
    pub split_proposed: bool,
    /// The approval refers to the current artefact's sha256.
    pub approval_matches: bool,
    /// The base has not moved since the plan, or the stale-plan check passes.
    pub base_current: bool,
    /// The plan decision's `effective` is `auto`.
    pub decision_auto: bool,
    /// `pipeline.gates.summary: agent`.
    pub gates_summary_agent: bool,
    /// The branch has been pushed before, so the PR exists.
    pub pushed_before: bool,
    /// The heaviest severity among the open findings, `None` when none is open.
    pub heaviest_open_finding: Option<Severity>,
    /// The answer comes from a trusted author, after the question.
    pub trusted_answer: bool,
    /// Approved by a required reviewer, no re-requested reviewer pending, mergeable state clean,
    /// and the head equals the recorded head.
    pub merge_ready: bool,
    /// The merged PR's head equals the recorded head.
    pub merged_head_matches: bool,
    /// The PR's `external_steps` are not empty.
    pub external_steps: bool,
    /// The work item itself was cancelled, so a cancelled attempt is not retried.
    pub item_cancelled: bool,
}

impl Facts {
    /// Facts with every flag false and no open finding, the given review caps, the given clear
    /// threshold and the given plan and landing modes.
    pub fn new(
        review_caps: ReviewCaps,
        clear: ReviewClear,
        plan_mode: Mode,
        landing_mode: Mode,
    ) -> Self {
        Self {
            review_caps,
            clear,
            plan_mode,
            landing_mode,
            dispatchable: false,
            split_proposed: false,
            approval_matches: false,
            base_current: false,
            decision_auto: false,
            gates_summary_agent: false,
            pushed_before: false,
            heaviest_open_finding: None,
            trusted_answer: false,
            merge_ready: false,
            merged_head_matches: false,
            external_steps: false,
            item_cancelled: false,
        }
    }

    /// Whether a finding at or above the clear threshold is open.
    pub fn findings_open_at_clear(&self) -> bool {
        self.heaviest_open_finding
            .is_some_and(|severity| self.clear.must_clear(severity))
    }
}

#[cfg(test)]
mod tests {
    use super::{CounterWrite, ItemCounters, JobCounterWrite, JobCounters};
    use crate::job::kind::Step;
    use crate::job::v1::JobKind;

    #[test]
    fn item_counters_read_missing_keys_as_defaults() {
        let read: ItemCounters = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(read, ItemCounters::default());
        let counters = ItemCounters {
            review_round: 2,
            step: Step::Address,
            resume: Some(JobKind::Plan),
            ..ItemCounters::default()
        };
        let value = serde_json::to_value(counters).unwrap();
        assert_eq!(value["step"], "address");
        assert_eq!(value["resume"], "JOB_KIND_PLAN");
        assert_eq!(
            serde_json::from_value::<ItemCounters>(value).unwrap(),
            counters
        );
        for refused in ["queued", "plan", "JOB_KIND_UNSPECIFIED"] {
            let refused = serde_json::json!({ "resume": refused });
            assert!(serde_json::from_value::<ItemCounters>(refused).is_err());
        }
    }

    #[test]
    fn counter_writes_apply() {
        let counters = JobCounters {
            attempts: 2,
            gate_rounds: 1,
        };
        let write = JobCounterWrite {
            attempts: CounterWrite::Reset,
            gate_rounds: CounterWrite::Count,
        };
        assert_eq!(
            write.apply(counters),
            JobCounters {
                attempts: 0,
                gate_rounds: 2
            }
        );
        assert_eq!(JobCounterWrite::default().apply(counters), counters);
    }
}
