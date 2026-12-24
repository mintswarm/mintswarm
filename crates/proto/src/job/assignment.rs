//! The assigner pass's pure rules: which runners fit a runner job ([`fits`] and [`misfit`]), how
//! the fitting ones rank ([`score`]), what one pass decides ([`decide`]) from facts a store
//! read under the queue's lock, when a bound job's home is away ([`home_away`]), which swept
//! stamps a pass clears ([`unstamp_swept`]), and which runs have lost their home
//! ([`lost_homes`]).
//!
//! No rule here reads a clock. A store computes every time-dependent fact against its own clock
//! and passes it in as a flag: a runner's liveness (a runner the store did not return is not
//! live), its throttle and budget, a candidate's staleness and whether its affinity grace has
//! passed. [`seen_within`] and [`grace_passed`] are the mirrors of the store's liveness window
//! and of its grace, for the store's parity checks.
//! `docs/architecture/job-queue.md`, "Assignment", describes the pass as a whole.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{Fence, IssueNumber, JobId, ProjectId, RunId, RunnerId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::job::kind::Kind;
use crate::job::queue::{AssignedJob, Holder, Job, MoveReason};
use crate::runner::v1::{
    Harness, RunnerMode, RunnerState, StageJob, StepJob, StepKind, assignment::Work,
};
use crate::serde_naming::{self, Read};

/// The full name of the generated step kind enum.
const STEP_KIND: &str = "mintswarm.runner.v1.StepKind";

/// The full name of the generated runner state enum.
const RUNNER_STATE: &str = "mintswarm.runner.v1.RunnerState";

/// The serde name of the value numbered `number` of the enum `enum_full_name`, such as
/// `keep_round`; the number itself for one the enum cannot write.
fn enum_name(enum_full_name: &str, number: i32) -> String {
    match serde_naming::enum_to_value(enum_full_name, number) {
        Ok(Value::String(name)) => name,
        _ => number.to_string(),
    }
}

/// Writes a generated enum's value by its serde name, as the domain enums' serde did.
fn serialize_enum<S: Serializer>(
    enum_full_name: &str,
    number: i32,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde_naming::enum_to_value(enum_full_name, number)
        .map_err(serde::ser::Error::custom)?
        .serialize(serializer)
}

/// Writes a step kind by its serde name, such as `keep_round`.
fn serialize_step_kind<S: Serializer>(step: &StepKind, serializer: S) -> Result<S::Ok, S::Error> {
    serialize_enum(STEP_KIND, i32::from(*step), serializer)
}

/// Reads a step kind from its serde name; `unspecified` and an unknown name are refused.
fn deserialize_step_kind<'de, D: Deserializer<'de>>(deserializer: D) -> Result<StepKind, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let number =
        serde_naming::enum_from_value(STEP_KIND, &value).map_err(serde::de::Error::custom)?;
    StepKind::try_from(number).map_err(serde::de::Error::custom)
}

/// Writes a runner state by its serde name, such as `draining`.
fn serialize_runner_state<S: Serializer>(
    state: &RunnerState,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serialize_enum(RUNNER_STATE, i32::from(*state), serializer)
}

/// A capability probe's result as the plane keeps it: whether the probe passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeSummary {
    /// The probe's id.
    pub id: String,
    /// Whether it passed.
    pub passed: bool,
}

/// The work a runner job asks for, by kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkRequirement {
    /// A stage, by its name; any runner with a harness can run one.
    Stage {
        /// The stage's name.
        stage: String,
    },
    /// A step of this kind, which the runner must list among its step kinds.
    Step {
        /// The step kind.
        #[serde(
            serialize_with = "serialize_step_kind",
            deserialize_with = "deserialize_step_kind"
        )]
        step: StepKind,
    },
}

/// A runner job's capability filters, read from its `requirements`. An empty object asks for
/// nothing, so every worker runner of the job's project fits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    /// The stage or step the job runs.
    #[serde(default)]
    pub work: Option<WorkRequirement>,
    /// The harness it must run on.
    #[serde(default)]
    pub harness: Option<String>,
    /// The model it must run on, on the required harness when one is named.
    #[serde(default)]
    pub model: Option<String>,
    /// The capability probes the runner must have passed.
    #[serde(default)]
    pub probes: Vec<String>,
}

impl Requirements {
    /// The requirements `value` holds, or `None` when it does not read as them: an unknown key,
    /// a value of the wrong type, or anything but an object or null. Null asks for nothing.
    pub fn read(value: &Value) -> Option<Self> {
        match value {
            Value::Null => Some(Self::default()),
            Value::Object(_) => serde_json::from_value(value.clone()).ok(),
            _ => None,
        }
    }
}

/// A live runner as its presence row and the store's clock describe it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunnerPresence {
    /// The runner.
    pub runner: RunnerId,
    /// The project it registered to; `None` until its `Hello` names one.
    pub project: Option<ProjectId>,
    /// Whether it takes work or only watches.
    pub mode: RunnerMode,
    /// Its latest reported state.
    pub state: RunnerState,
    /// Its free workers, as its latest heartbeat reports.
    pub workers_free: u32,
    /// Its workers in all.
    pub workers_total: u32,
    /// Its load, as its latest heartbeat reports.
    pub load: f64,
    /// The jobs whose kept worker it still holds.
    pub suspended_kept: Vec<JobId>,
    /// The harnesses it can drive, with their models; a harness with no models fits any model.
    pub harnesses: Vec<Harness>,
    /// Its capability probes' results.
    pub probes: Vec<ProbeSummary>,
    /// The step kinds it can execute.
    pub step_kinds: Vec<StepKind>,
    /// Whether its harness account is throttled at the store's clock.
    pub throttled: bool,
    /// Whether one of its budget limits is used up and not reset by the store's clock.
    pub budget_exhausted: bool,
}

/// Whether a runner last seen at `last_seen` is live at `now`: seen after `now − window`. The
/// mirror of the store's liveness window.
pub fn seen_within(last_seen: SystemTime, now: SystemTime, window: Duration) -> bool {
    now.checked_sub(window).is_none_or(|cut| last_seen > cut)
}

/// Whether the affinity grace `grace` of a bound job stamped at `stamp` has passed at `now`: the
/// stamp is before `now − grace`. The mirror of the store's `past_grace` flag.
pub fn grace_passed(stamp: SystemTime, now: SystemTime, grace: Duration) -> bool {
    now.checked_sub(grace).is_some_and(|cut| stamp < cut)
}

/// Why a live runner does not fit a runner job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "misfit", rename_all = "snake_case")]
pub enum Misfit {
    /// The runner only watches.
    Observer,
    /// The runner is draining or paused.
    NotOnline {
        /// Its state.
        #[serde(serialize_with = "serialize_runner_state")]
        state: RunnerState,
    },
    /// The runner belongs to another project, or to none yet.
    OtherProject,
    /// The runner's harness account is throttled.
    Throttled,
    /// One of the runner's budget limits is used up.
    BudgetExhausted,
    /// The job's requirements do not read as [`Requirements`], so no runner fits it.
    UnreadableRequirements,
    /// The runner cannot execute the step kind.
    MissingStep {
        /// The step kind.
        #[serde(serialize_with = "serialize_step_kind")]
        step: StepKind,
    },
    /// The runner lacks the harness, or any harness for a stage.
    MissingHarness {
        /// The harness asked for; `None` for any.
        harness: Option<String>,
    },
    /// The runner lacks the model.
    MissingModel {
        /// The model asked for.
        model: String,
    },
    /// The runner has not passed the probe.
    MissingProbe {
        /// The probe asked for.
        probe: String,
    },
}

impl fmt::Display for Misfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Observer => f.write_str("the runner only watches"),
            Self::NotOnline { state } => {
                write!(
                    f,
                    "the runner is {}",
                    enum_name(RUNNER_STATE, i32::from(*state))
                )
            }
            Self::OtherProject => f.write_str("the runner belongs to another project"),
            Self::Throttled => f.write_str("the runner is throttled"),
            Self::BudgetExhausted => f.write_str("the runner's budget is used up"),
            Self::UnreadableRequirements => f.write_str("the job's requirements do not read"),
            Self::MissingStep { step } => write!(f, "the runner cannot run step {step:?}"),
            Self::MissingHarness { harness: Some(id) } => {
                write!(f, "the runner lacks harness {id}")
            }
            Self::MissingHarness { harness: None } => f.write_str("the runner has no harness"),
            Self::MissingModel { model } => write!(f, "the runner lacks model {model}"),
            Self::MissingProbe { probe } => write!(f, "the runner has not passed probe {probe}"),
        }
    }
}

/// Why the live `runner` does not fit a job of `project` with `requirements`, `None` when the
/// requirements did not read; `None` when it fits. The checks a store can see without the
/// requirements come first: mode, state, project, throttle and budget. A harness whose model
/// list is empty has unknown models and fits any model.
pub fn misfit(
    requirements: Option<&Requirements>,
    project: Option<&ProjectId>,
    runner: &RunnerPresence,
) -> Option<Misfit> {
    if runner.mode != RunnerMode::Worker {
        return Some(Misfit::Observer);
    }
    if runner.state != RunnerState::Online {
        return Some(Misfit::NotOnline {
            state: runner.state,
        });
    }
    if runner.project.as_ref() != project {
        return Some(Misfit::OtherProject);
    }
    if runner.throttled {
        return Some(Misfit::Throttled);
    }
    if runner.budget_exhausted {
        return Some(Misfit::BudgetExhausted);
    }
    let Some(requirements) = requirements else {
        return Some(Misfit::UnreadableRequirements);
    };
    match &requirements.work {
        Some(WorkRequirement::Step { step }) if !runner.step_kinds.contains(step) => {
            return Some(Misfit::MissingStep { step: *step });
        }
        Some(WorkRequirement::Stage { .. }) if runner.harnesses.is_empty() => {
            return Some(Misfit::MissingHarness { harness: None });
        }
        _ => {}
    }
    let harnesses: Vec<&Harness> = match &requirements.harness {
        Some(id) => {
            let named: Vec<&Harness> = runner.harnesses.iter().filter(|h| &h.id == id).collect();
            if named.is_empty() {
                return Some(Misfit::MissingHarness {
                    harness: Some(id.clone()),
                });
            }
            named
        }
        None => runner.harnesses.iter().collect(),
    };
    // An empty model list means the harness's models are unknown, which reads as any model.
    if let Some(model) = &requirements.model
        && !harnesses
            .iter()
            .any(|h| h.models.is_empty() || h.models.contains(model))
    {
        return Some(Misfit::MissingModel {
            model: model.clone(),
        });
    }
    if let Some(probe) = requirements
        .probes
        .iter()
        .find(|probe| !runner.probes.iter().any(|p| p.passed && &p.id == *probe))
    {
        return Some(Misfit::MissingProbe {
            probe: probe.clone(),
        });
    }
    None
}

/// Whether the live `runner` fits a job of `project` with `requirements`: [`misfit`] finds
/// nothing.
pub fn fits(
    requirements: Option<&Requirements>,
    project: Option<&ProjectId>,
    runner: &RunnerPresence,
) -> bool {
    misfit(requirements, project, runner).is_none()
}

/// One runner's record on one job kind, from the attempt log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RunnerStats {
    /// Its logged attempts of the kind.
    pub attempts: u64,
    /// Those that succeeded.
    pub successes: u64,
    /// The mean length of a successful attempt, in seconds.
    pub mean_success_seconds: Option<f64>,
}

impl RunnerStats {
    /// The success rate smoothed towards one half: `(successes + 1) / (attempts + 2)`.
    pub fn smoothed_success(&self) -> f64 {
        (self.successes as f64 + 1.0) / (self.attempts as f64 + 2.0)
    }
}

/// The statistics a pass reads, by runner and job kind.
pub type StatsTable = HashMap<(RunnerId, Kind), RunnerStats>;

/// How well one fitting runner suits one job; a greater score is better, and two runners never
/// score equal.
#[derive(Clone, Debug)]
pub struct Score {
    kept: bool,
    free: u32,
    load: f64,
    success: f64,
    mean: Option<f64>,
    runner: RunnerId,
}

impl Ord for Score {
    /// In order: a kept last executor first, then more free capacity, then lower load, then the
    /// better smoothed success rate, then the shorter mean success duration (a known one before
    /// none), then the lower runner id.
    fn cmp(&self, other: &Self) -> Ordering {
        self.kept
            .cmp(&other.kept)
            .then(self.free.cmp(&other.free))
            .then(other.load.total_cmp(&self.load))
            .then(self.success.total_cmp(&other.success))
            .then(match (self.mean, other.mean) {
                (Some(a), Some(b)) => b.total_cmp(&a),
                (Some(_), None) => Ordering::Greater,
                (None, Some(_)) => Ordering::Less,
                (None, None) => Ordering::Equal,
            })
            .then(other.runner.cmp(&self.runner))
    }
}

impl PartialOrd for Score {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Score {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Score {}

/// The score of `runner`, with `free` workers left in this pass, for `job`, under its
/// statistics on the job's kind. The runner is a kept last executor when it last held the
/// job's lease and still lists the job in `suspended_kept`.
pub fn score(job: &Job, runner: &RunnerPresence, free: u32, stats: Option<&RunnerStats>) -> Score {
    let kept = job.last_executor == Some(Holder::Runner(runner.runner.clone()))
        && runner.suspended_kept.contains(&job.id);
    let stats = stats.copied().unwrap_or_default();
    Score {
        kept,
        free,
        load: runner.load,
        success: stats.smoothed_success(),
        mean: stats.mean_success_seconds,
        runner: runner.runner.clone(),
    }
}

/// A runner job the pass may assign, with what the store computed for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// The job.
    pub job: Job,
    /// Its project, its own or its work item's.
    pub project: Option<ProjectId>,
    /// Its tracker number, its own or its work item's.
    pub issue: Option<IssueNumber>,
    /// Whether its assignment is stale under the assignment timeout ([`Job::stale`]).
    pub stale: bool,
    /// The `capacity` job that blocks it, if any.
    pub capacity: Option<JobId>,
    /// The home runner of the active run the job is bound to, while it has one.
    pub home: Option<RunnerId>,
    /// The active run with a home that the job is bound to, while it has one.
    pub run: Option<RunId>,
    /// Whether the job holds a stamp: a pass found its home away and its home has not been
    /// found back since.
    pub stamped: bool,
    /// Whether the job is stamped and its project's affinity grace has passed since the stamp,
    /// at the store's clock ([`grace_passed`]).
    pub past_grace: bool,
}

/// A `capacity` job to raise for a job no runner fits.
#[derive(Clone, Debug, PartialEq)]
pub struct CapacityNeed {
    /// The job no runner fits.
    pub job: JobId,
    /// The `capacity` job's payload: the job, its requirements and each live runner's misfit.
    pub payload: Value,
}

/// What one pass decided.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decision {
    /// The jobs to assign or move, each with its new runner and, for a move, the old runner and
    /// the reason.
    pub assign: Vec<AssignedJob>,
    /// The `capacity` jobs to raise.
    pub raise: Vec<CapacityNeed>,
    /// The `capacity` jobs to delete.
    pub delete: Vec<JobId>,
    /// The bound jobs whose home is away, to stamp.
    pub stamp: Vec<JobId>,
    /// The stamped jobs whose home is back, or whose run has no standing home, to unstamp.
    pub unstamp: Vec<JobId>,
}

impl Decision {
    /// Whether the pass decided nothing.
    pub fn is_empty(&self) -> bool {
        self.assign.is_empty()
            && self.raise.is_empty()
            && self.delete.is_empty()
            && self.stamp.is_empty()
            && self.unstamp.is_empty()
    }
}

/// Whether the home runner `home` of a bound job of `project` with `requirements` is away: it is
/// not among the live `runners`, or it does not fit the job for a reason other than its
/// throttle or its budget. A home held back only by its throttle or its budget is present and
/// waited for without limit, as a busy one is.
pub fn home_away(
    requirements: Option<&Requirements>,
    project: Option<&ProjectId>,
    home: &RunnerId,
    runners: &[RunnerPresence],
) -> bool {
    runners
        .iter()
        .find(|runner| &runner.runner == home)
        .is_none_or(|runner| {
            let unlimited = RunnerPresence {
                throttled: false,
                budget_exhausted: false,
                ..runner.clone()
            };
            misfit(requirements, project, &unlimited).is_some()
        })
}

/// A stamped job that is not a candidate, of a run whose home stands and is present as far as
/// SQL sees: what the store's sweep gives the pass to judge.
#[derive(Clone, Debug, PartialEq)]
pub struct Swept {
    /// The job.
    pub job: JobId,
    /// Its project, its own or its work item's.
    pub project: Option<ProjectId>,
    /// Its requirements, as stored.
    pub requirements: Value,
    /// The home runner of the active run it is bound to.
    pub home: RunnerId,
}

/// The swept `jobs` of one project whose stamp the pass clears: those whose home is not
/// [`home_away`] among the project's live `runners`.
pub fn unstamp_swept(jobs: &[Swept], runners: &[RunnerPresence]) -> Vec<JobId> {
    jobs.iter()
        .filter(|swept| {
            let requirements = Requirements::read(&swept.requirements);
            !home_away(
                requirements.as_ref(),
                swept.project.as_ref(),
                &swept.home,
                runners,
            )
        })
        .map(|swept| swept.job.clone())
        .collect()
}

/// A run reported as having lost its home runner, with the bound job that waited for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeLoss {
    /// The job that waited past its grace.
    pub job: JobId,
    /// Its run.
    pub run: RunId,
    /// Its project, its own or its work item's.
    pub project: Option<ProjectId>,
    /// Its tracker number, its own or its work item's.
    pub issue: Option<IssueNumber>,
}

/// The runs that have lost their home, from `candidates` in claim order and the live `runners`:
/// a candidate counts when it is [`past_grace`](Candidate::past_grace), its home is
/// [`home_away`], and a live runner other than the home fits it. Only the first such candidate
/// of each run is kept.
pub fn lost_homes(candidates: &[Candidate], runners: &[RunnerPresence]) -> Vec<HomeLoss> {
    let mut reported = BTreeSet::new();
    let mut losses = Vec::new();
    for candidate in candidates {
        let (Some(home), Some(run)) = (&candidate.home, &candidate.run) else {
            continue;
        };
        if !candidate.past_grace || reported.contains(run) {
            continue;
        }
        let requirements = Requirements::read(&candidate.job.requirements);
        let project = candidate.project.as_ref();
        if !home_away(requirements.as_ref(), project, home, runners) {
            continue;
        }
        let others_fit = runners
            .iter()
            .filter(|runner| &runner.runner != home)
            .any(|runner| fits(requirements.as_ref(), project, runner));
        if !others_fit {
            continue;
        }
        reported.insert(run.clone());
        losses.push(HomeLoss {
            job: candidate.job.id.clone(),
            run: run.clone(),
            project: candidate.project.clone(),
            issue: candidate.issue.clone(),
        });
    }
    losses
}

/// The `capacity` job's coalesce key for `job`.
pub fn capacity_key(job: &JobId) -> String {
    format!("capacity:{}", job.0)
}

/// A job id's place in the store's order: a decimal id by its value, as the store's `bigint`
/// key orders it, so `9` comes before `10`, and before any other id, which goes by its text.
pub(crate) fn id_order(id: &JobId) -> (bool, u64, &str) {
    match id.0.parse::<u64>() {
        Ok(value) if id.0.bytes().all(|b| b.is_ascii_digit()) => (false, value, &id.0),
        _ => (true, 0, &id.0),
    }
}

/// What one assigner pass does with `candidates`, given the live `runners`, each runner's
/// assignments it could claim now in `pending` (those `take` would grant it), and the
/// statistics.
///
/// Candidates go in the order given: the store passes one project's candidates in its claim
/// order ([`claim_order::ranked`](crate::job::claim_order::ranked)), with that project's live
/// runners and their pending assignments, so the free capacity goes to the jobs a claim would
/// serve first. A runner's free capacity starts at its `workers_free` less its pending
/// assignments and goes down by one with each job the pass gives it, and up by one with each
/// claimable one it moves away, one with no `capacity` blocker. The balance may go below zero,
/// so a move away first pays off a backlog, and scoring reads a negative balance as
/// zero. For each candidate:
///
/// - unassigned, it goes to the best-scoring fitting runner;
/// - assigned, it moves to the best-scoring other fitting runner when its runner is not live
///   ([`MoveReason::Unseen`]), is live but does not fit ([`MoveReason::Misfit`]), or has left it
///   stale ([`MoveReason::Timeout`]); with no other fitting runner it stays;
/// - with no fitting runner at all it gets a `capacity` job unless it has one, and with one it
///   loses its `capacity` job;
/// - with a [`home`](Candidate::home), only the home can fit it: assigned elsewhere, it moves
///   to the home when the home fits ([`MoveReason::Home`]), and it never moves away from the
///   home. A move to the home frees no capacity on the runner it leaves, whose pending
///   assignments never counted it. When its home is [`home_away`] it is stamped unless it is,
///   and when its home is not it loses its stamp. It gets a `capacity` job, or keeps one, only
///   when its home is away, its grace has passed and no other live runner fits it; otherwise it
///   loses one it holds;
/// - stamped with no `home`, its run ended or without a home, it loses its stamp.
pub fn decide(
    candidates: &[Candidate],
    runners: &[RunnerPresence],
    pending: &BTreeMap<RunnerId, u32>,
    stats: &StatsTable,
) -> Decision {
    let mut free: HashMap<&RunnerId, i64> = runners
        .iter()
        .map(|runner| {
            let pending = pending.get(&runner.runner).copied().unwrap_or(0);
            let balance = i64::from(runner.workers_free) - i64::from(pending);
            (&runner.runner, balance)
        })
        .collect();
    let mut decision = Decision::default();
    for candidate in candidates {
        let job = &candidate.job;
        let requirements = Requirements::read(&job.requirements);
        let project = candidate.project.as_ref();
        let home = candidate.home.as_ref();
        let fitting: Vec<&RunnerPresence> = runners
            .iter()
            .filter(|runner| home.is_none_or(|home| &runner.runner == home))
            .filter(|runner| fits(requirements.as_ref(), project, runner))
            .collect();
        let current = job.assigned_runner.as_ref();
        let reason = current.and_then(|current| match home {
            Some(home) if current == home => None,
            Some(_) => Some(MoveReason::Home),
            None => match runners.iter().find(|runner| &runner.runner == current) {
                None => Some(MoveReason::Unseen),
                Some(runner) if !fits(requirements.as_ref(), project, runner) => {
                    Some(MoveReason::Misfit)
                }
                Some(_) if candidate.stale => Some(MoveReason::Timeout),
                Some(_) => None,
            },
        });
        let wants_runner = current.is_none() || reason.is_some();
        if wants_runner {
            let free_of = |runner: &RunnerPresence| {
                let balance = free.get(&runner.runner).copied().unwrap_or(0);
                u32::try_from(balance.max(0)).unwrap_or(u32::MAX)
            };
            let score_of = |runner: &RunnerPresence| {
                let stats = stats.get(&(runner.runner.clone(), job.kind));
                score(job, runner, free_of(runner), stats)
            };
            let best = fitting
                .iter()
                .filter(|runner| Some(&runner.runner) != current)
                .max_by(|a, b| score_of(a).cmp(&score_of(b)));
            if let Some(best) = best {
                if let Some(slot) = free.get_mut(&best.runner) {
                    *slot -= 1;
                }
                if let Some(current) = current
                    && candidate.capacity.is_none()
                    && home.is_none()
                    && let Some(slot) = free.get_mut(current)
                {
                    *slot += 1;
                }
                decision.assign.push(AssignedJob {
                    job: job.id.clone(),
                    runner: best.runner.clone(),
                    moved: current.cloned().zip(reason),
                });
            }
        }
        let needs_capacity = match home {
            Some(home) => {
                let away = home_away(requirements.as_ref(), project, home, runners);
                if away && !candidate.stamped {
                    decision.stamp.push(job.id.clone());
                } else if !away && candidate.stamped {
                    decision.unstamp.push(job.id.clone());
                }
                let others_fit = runners
                    .iter()
                    .filter(|runner| &runner.runner != home)
                    .any(|runner| fits(requirements.as_ref(), project, runner));
                away && candidate.past_grace && !others_fit
            }
            None => {
                if candidate.stamped {
                    decision.unstamp.push(job.id.clone());
                }
                fitting.is_empty()
            }
        };
        match (needs_capacity, &candidate.capacity) {
            (true, None) => decision.raise.push(CapacityNeed {
                job: job.id.clone(),
                payload: capacity_payload(job, requirements.as_ref(), project, runners),
            }),
            (false, Some(capacity)) => decision.delete.push(capacity.clone()),
            _ => {}
        }
    }
    decision
}

/// A `capacity` job's payload: the job, its requirements and each live runner's misfit.
fn capacity_payload(
    job: &Job,
    requirements: Option<&Requirements>,
    project: Option<&ProjectId>,
    runners: &[RunnerPresence],
) -> Value {
    let misfits: Vec<Value> = runners
        .iter()
        .filter_map(|runner| {
            misfit(requirements, project, runner).map(|misfit| {
                let mut entry = match serde_json::to_value(&misfit) {
                    Ok(Value::Object(map)) => map,
                    _ => Map::new(),
                };
                entry.insert("runner".to_owned(), Value::String(runner.runner.0.clone()));
                Value::Object(entry)
            })
        })
        .collect();
    json!({
        "job": job.id.0,
        "requirements": job.requirements,
        "misfits": misfits,
    })
}

/// Why a runner job's payload did not give its work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkPayloadError {
    /// The payload has no `work` object with a `job` object inside.
    Missing,
    /// The work does not read as a stage or step job.
    Unreadable(String),
}

impl fmt::Display for WorkPayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("the payload holds no work object"),
            Self::Unreadable(error) => write!(f, "the payload's work does not read: {error}"),
        }
    }
}

impl std::error::Error for WorkPayloadError {}

/// The keys a stored stage job must hold, present and not `null`, as the hand-written stage job
/// its payloads were written from required them.
const STAGE_KEYS: [&str; 10] = [
    "issue",
    "components",
    "stage",
    "harness",
    "model",
    "base",
    "instructions",
    "artefact",
    "round",
    "inputs",
];

/// The keys a stored step job must hold, present and not `null`.
const STEP_KEYS: [&str; 3] = ["step", "base", "inputs"];

/// The keys each stored input must hold, present and not `null`; a missing `size` reads as 0.
const INPUT_KEYS: [&str; 2] = ["path", "sha256"];

/// The first of `keys` that `object` lacks or holds as `null`, with `at` before it.
fn missing_key(object: &Map<String, Value>, keys: &[&str], at: &str) -> Option<String> {
    keys.iter()
        .find(|key| object.get(**key).is_none_or(Value::is_null))
        .map(|key| format!("{at}{key} is missing"))
}

/// Checks that the stored job `body` holds every key of `keys` and that each of its inputs
/// holds its own.
fn check_keys(body: &Map<String, Value>, keys: &[&str]) -> Result<(), WorkPayloadError> {
    if let Some(missing) = missing_key(body, keys, "") {
        return Err(WorkPayloadError::Unreadable(missing));
    }
    if let Some(inputs) = body.get("inputs").and_then(Value::as_array) {
        for (index, input) in inputs.iter().enumerate() {
            if let Some(input) = input.as_object()
                && let Some(missing) = missing_key(input, &INPUT_KEYS, &format!("inputs[{index}]."))
            {
                return Err(WorkPayloadError::Unreadable(missing));
            }
        }
    }
    Ok(())
}

/// The work a claimed runner job asks for: its payload's `work`, `{"kind": "stage" | "step",
/// "job": {…}}`, read leniently in serde naming, with the job's id and the fence's attempt as
/// its `job_id` and `attempt_id`. The stored `job` and `attempt` keys are ignored. A key the
/// stored job must hold ([`STAGE_KEYS`], [`STEP_KEYS`] and each input's `path` and `sha256`)
/// that is missing or `null` makes the work unreadable, as it was for the hand-written jobs the
/// payloads were written from.
pub fn work_from_payload(job: &Job, fence: &Fence) -> Result<Work, WorkPayloadError> {
    let work = job.payload.get("work").ok_or(WorkPayloadError::Missing)?;
    let body = work
        .get("job")
        .and_then(Value::as_object)
        .ok_or(WorkPayloadError::Missing)?;
    let unreadable = |error: serde_naming::Error| WorkPayloadError::Unreadable(error.to_string());
    let value = Value::Object(body.clone());
    match work.get("kind").and_then(Value::as_str) {
        Some("stage") => {
            check_keys(body, &STAGE_KEYS)?;
            let stage: StageJob =
                serde_naming::from_value(&value, Read::Lenient).map_err(unreadable)?;
            Ok(Work::Stage(StageJob {
                job_id: job.id.0.clone(),
                attempt_id: fence.attempt.0.clone(),
                ..stage
            }))
        }
        Some("step") => {
            check_keys(body, &STEP_KEYS)?;
            let step: StepJob =
                serde_naming::from_value(&value, Read::Lenient).map_err(unreadable)?;
            Ok(Work::Step(StepJob {
                job_id: job.id.0.clone(),
                attempt_id: fence.attempt.0.clone(),
                ..step
            }))
        }
        Some(kind) => Err(WorkPayloadError::Unreadable(format!(
            "the work's kind {kind} is neither stage nor step"
        ))),
        None => Err(WorkPayloadError::Unreadable(
            "the work names no kind".to_owned(),
        )),
    }
}
