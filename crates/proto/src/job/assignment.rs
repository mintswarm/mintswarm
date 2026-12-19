//! The assigner pass's pure rules: which runners fit a runner job ([`fits`] and [`misfit`]), how
//! the fitting ones rank ([`score`]), and what one pass decides ([`decide`]) from facts a store
//! read under the queue's lock.
//!
//! No rule here reads a clock. A store computes every time-dependent fact against its own clock
//! and passes it in as a flag: a runner's liveness (a runner the store did not return is not
//! live), its throttle and budget, and a candidate's staleness. [`seen_within`] is the mirror of
//! the store's liveness window, for the store's parity checks.
//! `docs/architecture/job-queue.md`, "Assignment", describes the pass as a whole.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::plane::{Fence, HarnessInfo, ProbeSummary, RunnerMode, RunnerState, Work};
use mintswarm_domain::work::StepKind;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::job::kind::Kind;
use crate::job::queue::{AssignedJob, Holder, Job, MoveReason};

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
    pub harnesses: Vec<HarnessInfo>,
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

/// Why a live runner does not fit a runner job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "misfit", rename_all = "snake_case")]
pub enum Misfit {
    /// The runner only watches.
    Observer,
    /// The runner is draining or paused.
    NotOnline {
        /// Its state.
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
            Self::NotOnline { state } => write!(f, "the runner is {}", state.as_str()),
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
    let harnesses: Vec<&HarnessInfo> = match &requirements.harness {
        Some(id) => {
            let named: Vec<&HarnessInfo> =
                runner.harnesses.iter().filter(|h| &h.id == id).collect();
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
}

impl Decision {
    /// Whether the pass decided nothing.
    pub fn is_empty(&self) -> bool {
        self.assign.is_empty() && self.raise.is_empty() && self.delete.is_empty()
    }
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
///   loses its `capacity` job.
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
        let fitting: Vec<&RunnerPresence> = runners
            .iter()
            .filter(|runner| fits(requirements.as_ref(), project, runner))
            .collect();
        let current = job.assigned_runner.as_ref();
        let reason = current.and_then(|current| {
            match runners.iter().find(|runner| &runner.runner == current) {
                None => Some(MoveReason::Unseen),
                Some(runner) if !fits(requirements.as_ref(), project, runner) => {
                    Some(MoveReason::Misfit)
                }
                Some(_) if candidate.stale => Some(MoveReason::Timeout),
                Some(_) => None,
            }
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
        match (fitting.is_empty(), &candidate.capacity) {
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

/// The work a claimed runner job asks for: its payload's `work`, `{"kind": "stage" | "step",
/// "job": {…}}`, with the job's id and the fence's attempt filled into `job`.
pub fn work_from_payload(job: &Job, fence: &Fence) -> Result<Work, WorkPayloadError> {
    let mut work = job
        .payload
        .get("work")
        .cloned()
        .ok_or(WorkPayloadError::Missing)?;
    let body = work
        .get_mut("job")
        .and_then(Value::as_object_mut)
        .ok_or(WorkPayloadError::Missing)?;
    body.insert("job".to_owned(), Value::String(job.id.0.clone()));
    body.insert("attempt".to_owned(), Value::String(fence.attempt.0.clone()));
    serde_json::from_value(work).map_err(|error| WorkPayloadError::Unreadable(error.to_string()))
}
