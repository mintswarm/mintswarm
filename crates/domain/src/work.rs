//! What a runner executes: stage jobs and step jobs.

use serde::{Deserialize, Serialize};

use crate::artefact::ArtefactKind;
use crate::ids::{AttemptId, IssueNumber, JobId, RevId};

/// A file written into a job's inputs, bound by its sha256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFile {
    /// The path under `.mintswarm/job/inputs/`.
    pub path: String,
    /// The sha256 of the file's bytes, in lower-case hex.
    pub sha256: String,
}

/// One attempt at a stage, run by a harness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageJob {
    pub job: JobId,
    pub attempt: AttemptId,
    pub issue: IssueNumber,
    /// The issue's components, in the issue's order.
    pub components: Vec<String>,
    /// The stage's name, as in `.mintswarm/pipelines/agents/<stage>.md`.
    pub stage: String,
    pub harness: String,
    pub model: String,
    pub effort: Option<String>,
    /// The commit the stage's tree is materialised from.
    pub base: RevId,
    /// The commit the stage definitions are read from.
    pub instructions: RevId,
    /// The kind of the artefact the stage must return, for example `plan`.
    pub artefact: ArtefactKind,
    /// The stage round: the plane assigns it, a stage's first run for a work item is 1, and
    /// the stage's outcome echoes it.
    pub round: u32,
    pub inputs: Vec<InputFile>,
}

/// A deterministic step that needs the clone, a workspace or credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Prepare,
    Commit,
    Gates,
    Push,
    /// Extract a bound input bundle.
    Bundle,
    KeepRound,
    DependencyInputs,
    LandingFacts,
    /// Send outbox rows.
    TrackerEffects,
    FileChildren,
}

impl StepKind {
    /// Every step, in the order design §5 lists them.
    pub const ALL: [StepKind; 10] = [
        StepKind::Prepare,
        StepKind::Commit,
        StepKind::Gates,
        StepKind::Push,
        StepKind::Bundle,
        StepKind::KeepRound,
        StepKind::DependencyInputs,
        StepKind::LandingFacts,
        StepKind::TrackerEffects,
        StepKind::FileChildren,
    ];
}

/// One attempt at a step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepJob {
    pub job: JobId,
    pub attempt: AttemptId,
    pub step: StepKind,
    pub base: RevId,
    pub head: Option<RevId>,
    pub inputs: Vec<InputFile>,
}

/// What an attempt cost, and how the figure was obtained.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
    /// How the amount was obtained, for example reported by the harness or estimated.
    pub basis: String,
}

/// A usage limit of a harness account, as a poll or the harness stream reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub name: String,
    pub used_percent: f64,
    /// RFC 3339.
    pub resets_at: Option<String>,
    /// When the figure was measured by the runner's clock, RFC 3339. A heartbeat's limits set
    /// it; those of a [`Usage`] may leave it out, since the usage has its own. A stored limit
    /// without the key reads as `None`.
    #[serde(default)]
    pub observed_at: Option<String>,
}

/// Usage of an attempt, normalised into #3's shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub cost: Option<Cost>,
    pub limits: Vec<Limit>,
    /// Where the figures come from, for example the harness's stream.
    pub source: String,
    /// RFC 3339.
    pub observed_at: String,
}
