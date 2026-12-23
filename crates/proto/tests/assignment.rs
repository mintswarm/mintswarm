//! The assigner pass's pure rules: `fits` and `misfit`, `score`, `decide`, `seen_within`, the
//! affinity grace's `home_away`, `grace_passed`, `unstamp_swept` and `lost_homes`, and the work a
//! payload gives.

#![cfg(test)]

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{
    AttemptId, Fence, IssueNumber, JobId, LeaseEpoch, ProjectId, RunId, RunnerId, WorkItemId,
};
use mintswarm_domain::queue::{DEFAULT_AFFINITY_GRACE, DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_proto::job::assignment::{
    Candidate, Decision, HomeLoss, Misfit, ProbeSummary, Requirements, RunnerPresence, RunnerStats,
    Swept, WorkPayloadError, capacity_key, decide, fits, grace_passed, home_away, lost_homes,
    misfit, score, seen_within, unstamp_swept, work_from_payload,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{AffinityGraces, AssignedJob, Holder, Job, JobScope, MoveReason};
use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus};
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{ArtefactKind, Harness, RunnerMode, RunnerState, StepKind};
use serde_json::{Value, json};

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn project() -> ProjectId {
    ProjectId("p".into())
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.into())
}

fn job(id: &str) -> Job {
    Job {
        id: JobId(id.into()),
        scope: JobScope::Item(WorkItemId("7".into())),
        kind: Kind::Job(JobKind::Implement),
        executor: Executor::Runner,
        status: JobStatus::Open,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        not_before: t0(),
        open_since: t0(),
        created_at: t0(),
        attempts: 0,
        gate_rounds: 0,
        coalesce_key: None,
        rerun: false,
        assigned_runner: None,
        assigned_at: None,
        last_executor: None,
        lease: None,
        lease_epoch: LeaseEpoch(0),
        refused_at: None,
    }
}

/// A fitting worker runner of the project, with harness `claude` and model `opus`, probe `git`
/// passed and step kind `gates`.
fn presence(name: &str) -> RunnerPresence {
    RunnerPresence {
        runner: rid(name),
        project: Some(project()),
        mode: RunnerMode::Worker,
        state: RunnerState::Online,
        workers_free: 2,
        workers_total: 2,
        load: 0.0,
        suspended_kept: vec![],
        harnesses: vec![Harness {
            id: "claude".into(),
            version: "2.0".into(),
            models: vec!["opus".into()],
            ..Harness::default()
        }],
        probes: vec![
            ProbeSummary {
                id: "git".into(),
                passed: true,
            },
            ProbeSummary {
                id: "docker".into(),
                passed: false,
            },
        ],
        step_kinds: vec![StepKind::Gates],
        throttled: false,
        budget_exhausted: false,
    }
}

fn candidate(job: Job) -> Candidate {
    Candidate {
        job,
        project: Some(project()),
        issue: None,
        stale: false,
        capacity: None,
        home: None,
        run: None,
        stamped: false,
        past_grace: false,
    }
}

fn read(value: Value) -> Option<Requirements> {
    Requirements::read(&value)
}

#[test]
fn requirements_read_strictly() {
    assert_eq!(read(json!({})), Some(Requirements::default()));
    assert_eq!(read(Value::Null), Some(Requirements::default()));
    let full = read(
        json!({"work": {"kind": "step", "step": "gates"}, "harness": "claude",
                           "model": "opus", "probes": ["git"]}),
    )
    .expect("reads");
    assert_eq!(full.harness.as_deref(), Some("claude"));
    assert!(read(json!({"needs": 1})).is_none());
    assert!(read(json!({"work": {"kind": "step", "step": "gates", "extra": 1}})).is_none());
    assert!(read(json!({"work": {"kind": "lunch"}})).is_none());
    assert!(read(json!({"probes": "git"})).is_none());
    assert!(read(json!([])).is_none());
}

#[test]
fn every_misfit_is_found_and_never_fits() {
    let reqs = |value: Value| read(value).expect("reads");
    let p = project();
    let cases: Vec<(Option<Requirements>, RunnerPresence, Misfit)> = vec![
        (
            Some(reqs(json!({}))),
            RunnerPresence {
                mode: RunnerMode::Observer,
                ..presence("a")
            },
            Misfit::Observer,
        ),
        (
            Some(reqs(json!({}))),
            RunnerPresence {
                state: RunnerState::Draining,
                ..presence("a")
            },
            Misfit::NotOnline {
                state: RunnerState::Draining,
            },
        ),
        (
            Some(reqs(json!({}))),
            RunnerPresence {
                state: RunnerState::Paused,
                ..presence("a")
            },
            Misfit::NotOnline {
                state: RunnerState::Paused,
            },
        ),
        (
            Some(reqs(json!({}))),
            RunnerPresence {
                project: Some(ProjectId("q".into())),
                ..presence("a")
            },
            Misfit::OtherProject,
        ),
        (
            Some(reqs(json!({}))),
            RunnerPresence {
                project: None,
                ..presence("a")
            },
            Misfit::OtherProject,
        ),
        (
            Some(reqs(json!({}))),
            RunnerPresence {
                throttled: true,
                ..presence("a")
            },
            Misfit::Throttled,
        ),
        (
            Some(reqs(json!({}))),
            RunnerPresence {
                budget_exhausted: true,
                ..presence("a")
            },
            Misfit::BudgetExhausted,
        ),
        (None, presence("a"), Misfit::UnreadableRequirements),
        (
            Some(reqs(json!({"work": {"kind": "step", "step": "push"}}))),
            presence("a"),
            Misfit::MissingStep {
                step: StepKind::Push,
            },
        ),
        (
            Some(reqs(json!({"work": {"kind": "stage", "stage": "review"}}))),
            RunnerPresence {
                harnesses: vec![],
                ..presence("a")
            },
            Misfit::MissingHarness { harness: None },
        ),
        (
            Some(reqs(json!({"harness": "codex"}))),
            presence("a"),
            Misfit::MissingHarness {
                harness: Some("codex".into()),
            },
        ),
        (
            Some(reqs(json!({"model": "sonnet"}))),
            presence("a"),
            Misfit::MissingModel {
                model: "sonnet".into(),
            },
        ),
        (
            Some(reqs(json!({"probes": ["git", "docker"]}))),
            presence("a"),
            Misfit::MissingProbe {
                probe: "docker".into(),
            },
        ),
    ];
    for (requirements, runner, expected) in cases {
        assert_eq!(
            misfit(requirements.as_ref(), Some(&p), &runner),
            Some(expected.clone())
        );
        assert!(
            !fits(requirements.as_ref(), Some(&p), &runner),
            "{expected}"
        );
        let mut candidate = candidate(job("1"));
        candidate.job.requirements = match &requirements {
            Some(requirements) => serde_json::to_value(requirements).expect("serialises"),
            None => json!({"needs": 1}),
        };
        let decision = decide(&[candidate], &[runner], &BTreeMap::new(), &HashMap::new());
        assert!(decision.assign.is_empty(), "{expected}");
        assert_eq!(decision.raise.len(), 1, "{expected}");
    }
    let all = reqs(
        json!({"work": {"kind": "step", "step": "gates"}, "harness": "claude",
                          "model": "opus", "probes": ["git"]}),
    );
    assert!(fits(Some(&all), Some(&p), &presence("a")));
    let stage = reqs(json!({"work": {"kind": "stage", "stage": "review"}}));
    assert!(fits(Some(&stage), Some(&p), &presence("a")));
}

#[test]
fn an_empty_model_list_reads_as_any_model() {
    let p = project();
    let unknown = |id: &str| Harness {
        id: id.into(),
        version: "2.0".into(),
        models: vec![],
        ..Harness::default()
    };
    let named = read(json!({"harness": "claude", "model": "sonnet"})).expect("reads");
    let unnamed = read(json!({"model": "sonnet"})).expect("reads");
    let runner = RunnerPresence {
        harnesses: vec![unknown("claude")],
        ..presence("a")
    };
    assert_eq!(misfit(Some(&named), Some(&p), &runner), None);
    assert_eq!(misfit(Some(&unnamed), Some(&p), &runner), None);
    let listed = RunnerPresence {
        harnesses: vec![Harness {
            models: vec!["opus".into()],
            ..unknown("claude")
        }],
        ..presence("a")
    };
    let expected = Some(Misfit::MissingModel {
        model: "sonnet".into(),
    });
    assert_eq!(misfit(Some(&named), Some(&p), &listed), expected);
    assert_eq!(misfit(Some(&unnamed), Some(&p), &listed), expected);
}

#[test]
fn score_ranks_kept_then_free_then_load_then_record_then_id() {
    let mut j = job("1");
    j.last_executor = Some(Holder::Runner(rid("b")));
    let a = presence("a");
    let kept = RunnerPresence {
        suspended_kept: vec![JobId("1".into())],
        ..presence("b")
    };
    // A kept last executor wins even with less free capacity.
    assert!(score(&j, &kept, 0, None) > score(&j, &a, 5, None));
    // Listing the job is not enough without being its last executor.
    let listed_other = RunnerPresence {
        suspended_kept: vec![JobId("1".into())],
        ..presence("c")
    };
    assert!(score(&j, &listed_other, 1, None) < score(&j, &a, 2, None));
    // Free capacity, then load.
    assert!(score(&j, &a, 2, None) > score(&j, &presence("c"), 1, None));
    let loaded = RunnerPresence {
        load: 0.9,
        ..presence("a")
    };
    assert!(score(&j, &presence("c"), 1, None) > score(&j, &loaded, 1, None));
    // Then the smoothed success rate, then the shorter mean duration.
    let good = RunnerStats {
        attempts: 10,
        successes: 9,
        mean_success_seconds: Some(100.0),
    };
    let poor = RunnerStats {
        attempts: 10,
        successes: 2,
        mean_success_seconds: Some(10.0),
    };
    assert!(score(&j, &presence("c"), 1, Some(&good)) > score(&j, &presence("a"), 1, Some(&poor)));
    let fast = RunnerStats {
        mean_success_seconds: Some(50.0),
        ..good
    };
    assert!(score(&j, &presence("c"), 1, Some(&fast)) > score(&j, &presence("a"), 1, Some(&good)));
    // Then the runner id, lower first: the order is total.
    assert!(score(&j, &presence("a"), 1, None) > score(&j, &presence("c"), 1, None));
    assert_ne!(
        score(&j, &presence("a"), 1, None),
        score(&j, &presence("c"), 1, None)
    );
}

#[test]
fn stale_after_default_timeout() {
    let mut j = job("1");
    j.assigned_runner = Some(rid("a"));
    j.assigned_at = Some(t0());
    let retries = Retries::default();
    let at = |s| t0() + Duration::from_secs(s);
    assert!(!j.stale(false, false, retries, at(120), DEFAULT_ASSIGNMENT_TIMEOUT));
    assert!(j.stale(false, false, retries, at(121), DEFAULT_ASSIGNMENT_TIMEOUT));
}

#[test]
fn seen_within_is_strict() {
    let window = Duration::from_secs(60);
    let now = t0() + Duration::from_secs(1000);
    assert!(seen_within(now - Duration::from_secs(59), now, window));
    assert!(!seen_within(now - Duration::from_secs(60), now, window));
    assert!(seen_within(
        SystemTime::UNIX_EPOCH,
        SystemTime::UNIX_EPOCH,
        Duration::MAX
    ));
}

#[test]
fn an_unassigned_job_goes_to_the_best_fitting_runner() {
    let busy = RunnerPresence {
        workers_free: 0,
        ..presence("a")
    };
    let decision = decide(
        &[candidate(job("1"))],
        &[busy, presence("b")],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert_eq!(
        decision.assign,
        [AssignedJob {
            job: JobId("1".into()),
            runner: rid("b"),
            moved: None,
        }]
    );
    assert!(decision.raise.is_empty() && decision.delete.is_empty());
}

fn assigned(to: &str, stale: bool) -> Candidate {
    let mut j = job("1");
    j.assigned_runner = Some(rid(to));
    j.assigned_at = Some(t0());
    Candidate {
        stale,
        ..candidate(j)
    }
}

#[test]
fn each_move_reason_moves_to_another_fitting_runner() {
    let none = BTreeMap::new();
    let stats = HashMap::new();
    let moved = |decision: mintswarm_proto::job::assignment::Decision| {
        decision
            .assign
            .into_iter()
            .next()
            .map(|a| (a.runner, a.moved))
    };
    // Unseen: the assigned runner is not among the live ones.
    assert_eq!(
        moved(decide(
            &[assigned("gone", false)],
            &[presence("b")],
            &none,
            &stats
        )),
        Some((rid("b"), Some((rid("gone"), MoveReason::Unseen))))
    );
    // Misfit: live but draining.
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    assert_eq!(
        moved(decide(
            &[assigned("a", false)],
            &[draining, presence("b")],
            &none,
            &stats
        )),
        Some((rid("b"), Some((rid("a"), MoveReason::Misfit))))
    );
    // Timeout: live and fitting, but stale.
    assert_eq!(
        moved(decide(
            &[assigned("a", true)],
            &[presence("a"), presence("b")],
            &none,
            &stats
        )),
        Some((rid("b"), Some((rid("a"), MoveReason::Timeout))))
    );
    // Fresh and fitting: nothing.
    assert!(
        decide(
            &[assigned("a", false)],
            &[presence("a"), presence("b")],
            &none,
            &stats
        )
        .is_empty()
    );
}

#[test]
fn a_stale_assignment_with_no_other_fitting_runner_stays() {
    let decision = decide(
        &[assigned("a", true)],
        &[presence("a")],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert!(decision.is_empty());
}

#[test]
fn free_capacity_goes_down_within_a_pass() {
    // a has two free workers but one pending assignment; b has one free worker.
    let a = presence("a");
    let b = RunnerPresence {
        workers_free: 1,
        ..presence("b")
    };
    let pending = BTreeMap::from([(rid("a"), 1)]);
    let jobs: Vec<Candidate> = ["1", "2", "3"]
        .iter()
        .map(|id| candidate(job(id)))
        .collect();
    let decision = decide(&jobs, &[a, b], &pending, &HashMap::new());
    let runners: Vec<RunnerId> = decision.assign.iter().map(|a| a.runner.clone()).collect();
    // 1 → a (tie on free 1, lower id), 2 → b (a now 0, b 1), 3 → a (both 0, lower id).
    assert_eq!(runners, [rid("a"), rid("b"), rid("a")]);
}

#[test]
fn candidates_go_in_the_order_given() {
    // The store passes the claim order; decide neither re-sorts by priority nor by age.
    let mut low = job("1");
    low.priority = 0;
    let mut high = job("2");
    high.priority = 5;
    let mut older = job("3");
    older.open_since = t0() - Duration::from_secs(10);
    let one = RunnerPresence {
        workers_free: 1,
        ..presence("a")
    };
    let decision = decide(
        &[candidate(low), candidate(older), candidate(high)],
        &[
            one,
            RunnerPresence {
                workers_free: 0,
                ..presence("b")
            },
        ],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    let order: Vec<(&str, &str)> = decision
        .assign
        .iter()
        .map(|a| (a.job.0.as_str(), a.runner.0.as_str()))
        .collect();
    assert_eq!(order, [("1", "a"), ("3", "a"), ("2", "a")]);
}

#[test]
fn the_first_candidate_given_gets_the_freest_runner() {
    // Same priority and open_since, given 10 before 9: 10 goes to b, which has more free
    // workers, and 9 to a.
    let a = RunnerPresence {
        workers_free: 1,
        ..presence("a")
    };
    let decision = decide(
        &[candidate(job("10")), candidate(job("9"))],
        &[a, presence("b")],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    let order: Vec<(&str, &str)> = decision
        .assign
        .iter()
        .map(|a| (a.job.0.as_str(), a.runner.0.as_str()))
        .collect();
    assert_eq!(order, [("10", "b"), ("9", "a")]);
}

#[test]
fn a_move_frees_a_slot_only_for_a_claimable_assignment() {
    // Job 1 is assigned to b, stale and blocked by its capacity job, so b cannot claim it and
    // b's pending count of one is another job: b has 2 - 1 = 1 free worker, c has 2.
    let b = RunnerPresence {
        workers_free: 2,
        ..presence("b")
    };
    let c = RunnerPresence {
        workers_free: 2,
        ..presence("c")
    };
    let mut blocked = job("1");
    blocked.assigned_runner = Some(rid("b"));
    blocked.assigned_at = Some(t0());
    let blocked = Candidate {
        stale: true,
        capacity: Some(JobId("50".into())),
        ..candidate(blocked)
    };
    let pending = BTreeMap::from([(rid("b"), 1)]);
    let decision = decide(
        &[blocked, candidate(job("2")), candidate(job("3"))],
        &[b, c],
        &pending,
        &HashMap::new(),
    );
    let runners: Vec<(&str, &str)> = decision
        .assign
        .iter()
        .map(|a| (a.job.0.as_str(), a.runner.0.as_str()))
        .collect();
    // 1 → c (b 1, c 1); moving it frees nothing on b. 2 → b (tie, lower id; b 0). 3 → c.
    assert_eq!(runners, [("1", "c"), ("2", "b"), ("3", "c")]);
    assert_eq!(decision.delete, [JobId("50".into())]);
}

#[test]
fn a_move_away_pays_off_a_backlog_before_it_frees_a_slot() {
    // b has one free worker and three claimable pending assignments, a balance of -2; a is
    // idle with one. Job 1 on b is stale and moves to a: a 1 - 1 = 0, b -2 + 1 = -1, which
    // scores as 0. Job 2 then ties a and b on free capacity and goes to a, the lower id; a
    // balance clamped at 0 before the move would have read b as 1 and sent it to b.
    let a = RunnerPresence {
        workers_free: 1,
        ..presence("a")
    };
    let b = RunnerPresence {
        workers_free: 1,
        ..presence("b")
    };
    let mut stale = job("1");
    stale.assigned_runner = Some(rid("b"));
    stale.assigned_at = Some(t0());
    let stale = Candidate {
        stale: true,
        ..candidate(stale)
    };
    let pending = BTreeMap::from([(rid("b"), 3)]);
    let decision = decide(
        &[stale, candidate(job("2"))],
        &[a, b],
        &pending,
        &HashMap::new(),
    );
    let runners: Vec<(&str, &str)> = decision
        .assign
        .iter()
        .map(|a| (a.job.0.as_str(), a.runner.0.as_str()))
        .collect();
    assert_eq!(runners, [("1", "a"), ("2", "a")]);
}

#[test]
fn capacity_is_raised_once_and_deleted_on_a_fit() {
    let observer = RunnerPresence {
        mode: RunnerMode::Observer,
        ..presence("o")
    };
    let decision = decide(
        &[candidate(job("1"))],
        std::slice::from_ref(&observer),
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert_eq!(decision.raise.len(), 1);
    assert_eq!(decision.raise[0].job, JobId("1".into()));
    assert_eq!(
        decision.raise[0].payload,
        json!({"job": "1", "requirements": {}, "misfits": [{"misfit": "observer", "runner": "o"}]})
    );
    // With its capacity job already there, nothing more.
    let blocked = Candidate {
        capacity: Some(JobId("9".into())),
        ..candidate(job("1"))
    };
    assert!(
        decide(
            std::slice::from_ref(&blocked),
            &[observer],
            &BTreeMap::new(),
            &HashMap::new()
        )
        .is_empty()
    );
    // A fitting runner appears: assigned, and the capacity job deleted.
    let decision = decide(
        &[blocked],
        &[presence("a")],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert_eq!(decision.delete, [JobId("9".into())]);
    assert_eq!(decision.assign.len(), 1);
    assert_eq!(capacity_key(&JobId("1".into())), "capacity:1");
}

#[test]
fn kept_last_executor_ranks_first() {
    let mut j = job("1");
    j.last_executor = Some(Holder::Runner(rid("b")));
    let b = RunnerPresence {
        workers_free: 1,
        suspended_kept: vec![JobId("1".into())],
        ..presence("b")
    };
    let a = RunnerPresence {
        workers_free: 4,
        ..presence("a")
    };
    let decision = decide(
        &[candidate(j.clone())],
        &[a.clone(), b.clone()],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert_eq!(decision.assign[0].runner, rid("b"));
    let b = RunnerPresence {
        suspended_kept: vec![],
        ..b
    };
    let decision = decide(&[candidate(j)], &[a, b], &BTreeMap::new(), &HashMap::new());
    assert_eq!(decision.assign[0].runner, rid("a"));
}

#[test]
fn work_reads_from_the_payload_with_the_job_and_attempt() {
    let mut j = job("42");
    j.payload = json!({"work": {"kind": "step", "job": {
        "step": "gates", "base": "a".repeat(40), "head": null, "inputs": []}}});
    let fence = Fence {
        attempt: AttemptId("att-1".into()),
        lease_epoch: LeaseEpoch(1),
    };
    match work_from_payload(&j, &fence).expect("reads") {
        Work::Step(step) => {
            assert_eq!(step.job_id, "42");
            assert_eq!(step.attempt_id, "att-1");
            assert_eq!(step.step(), StepKind::Gates);
        }
        other => panic!("{other:?}"),
    }
    j.payload = json!({});
    assert_eq!(
        work_from_payload(&j, &fence),
        Err(WorkPayloadError::Missing)
    );
    j.payload = json!({"work": {"kind": "step", "job": {"step": "lunch"}}});
    assert!(matches!(
        work_from_payload(&j, &fence),
        Err(WorkPayloadError::Unreadable(_))
    ));
    // A stored job missing a key its hand-written type required is refused.
    j.payload = json!({"work": {"kind": "step", "job": {"step": "gates"}}});
    assert!(matches!(
        work_from_payload(&j, &fence),
        Err(WorkPayloadError::Unreadable(_))
    ));
    let mut without_round = stage_job();
    without_round
        .as_object_mut()
        .expect("an object")
        .remove("round");
    j.payload = json!({"work": {"kind": "stage", "job": without_round}});
    assert!(matches!(
        work_from_payload(&j, &fence),
        Err(WorkPayloadError::Unreadable(_))
    ));
    let mut no_sha = stage_job();
    no_sha["inputs"][0]
        .as_object_mut()
        .expect("an object")
        .remove("sha256");
    j.payload = json!({"work": {"kind": "stage", "job": no_sha}});
    assert!(matches!(
        work_from_payload(&j, &fence),
        Err(WorkPayloadError::Unreadable(_))
    ));
    // An input without its size reads, as 0.
    j.payload = json!({"work": {"kind": "stage", "job": stage_job()}});
    match work_from_payload(&j, &fence).expect("reads") {
        Work::Stage(stage) => {
            assert_eq!(stage.job_id, "42");
            assert_eq!(stage.attempt_id, "att-1");
            assert_eq!(stage.issue, 7);
            assert_eq!(stage.artefact(), ArtefactKind::Plan);
            assert_eq!(stage.round, 1);
            assert_eq!(stage.effort, None);
            assert_eq!(stage.inputs.len(), 1);
            assert_eq!(stage.inputs[0].path, "issue.md");
            assert_eq!(stage.inputs[0].size, 0);
        }
        other => panic!("{other:?}"),
    }
}

/// A stage job in the form the payloads were stored in, with the stored `job` and `attempt`
/// keys and an input without its size.
fn stage_job() -> Value {
    json!({
        "job": "x",
        "attempt": "y",
        "issue": 7,
        "components": ["core"],
        "stage": "plan",
        "harness": "claude",
        "model": "opus",
        "effort": null,
        "base": "a".repeat(40),
        "instructions": "b".repeat(40),
        "artefact": "plan",
        "round": 1,
        "inputs": [{"path": "issue.md", "sha256": "c".repeat(64)}],
    })
}

/// The run every homed candidate is bound to.
fn run() -> RunId {
    RunId("run-1".into())
}

/// `job` bound to a run whose home is `home`.
fn homed(job: Job, home: &str) -> Candidate {
    Candidate {
        home: Some(rid(home)),
        run: Some(run()),
        ..candidate(job)
    }
}

/// `candidate` stamped, its grace passed when `past`.
fn stamped(candidate: Candidate, past: bool) -> Candidate {
    Candidate {
        stamped: true,
        past_grace: past,
        ..candidate
    }
}

/// `job` assigned to `runner` at `t0()`.
fn assigned_to(mut job: Job, runner: &str) -> Job {
    job.assigned_runner = Some(rid(runner));
    job.assigned_at = Some(t0());
    job
}

#[test]
fn an_unassigned_homed_job_goes_to_the_home_over_a_freer_runner() {
    let home = RunnerPresence {
        workers_free: 1,
        ..presence("a")
    };
    let freer = RunnerPresence {
        workers_free: 4,
        ..presence("b")
    };
    let decision = decide(
        &[homed(job("1"), "a")],
        &[home, freer],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert_eq!(
        decision.assign,
        [AssignedJob {
            job: JobId("1".into()),
            runner: rid("a"),
            moved: None,
        }]
    );
    assert!(decision.raise.is_empty() && decision.delete.is_empty());
}

#[test]
fn a_homed_job_assigned_elsewhere_moves_to_the_home() {
    // b is live, fitting and fresh: without the home the job would stay there.
    let decision = decide(
        &[homed(assigned_to(job("1"), "b"), "a")],
        &[presence("a"), presence("b")],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert_eq!(
        decision.assign,
        [AssignedJob {
            job: JobId("1".into()),
            runner: rid("a"),
            moved: Some((rid("b"), MoveReason::Home)),
        }]
    );
    assert!(decision.raise.is_empty() && decision.delete.is_empty());
}

#[test]
fn a_homed_job_waits_while_its_home_does_not_fit() {
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    let lacking = RunnerPresence {
        probes: vec![],
        ..presence("a")
    };
    let mut needs_git = job("1");
    needs_git.requirements = json!({"probes": ["git"]});
    for (home, runners) in [
        ("draining", vec![draining, presence("b")]),
        // Unseen: the home is not among the live runners.
        ("unseen", vec![presence("b")]),
        ("missing a capability", vec![lacking, presence("b")]),
    ] {
        for candidate in [
            homed(needs_git.clone(), "a"),
            homed(assigned_to(needs_git.clone(), "b"), "a"),
            homed(assigned_to(needs_git.clone(), "a"), "a"),
        ] {
            let decision = decide(
                std::slice::from_ref(&candidate),
                &runners,
                &BTreeMap::new(),
                &HashMap::new(),
            );
            assert_eq!(
                decision,
                Decision {
                    stamp: vec![JobId("1".into())],
                    ..Decision::default()
                },
                "home {home}: the unstamped job is stamped and nothing else"
            );
            let decision = decide(
                &[stamped(candidate, false)],
                &runners,
                &BTreeMap::new(),
                &HashMap::new(),
            );
            assert!(decision.is_empty(), "home {home}: {decision:?}");
        }
    }
}

#[test]
fn a_homed_job_loses_its_capacity_job_while_its_home_does_not_fit() {
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    for job in [job("1"), assigned_to(job("1"), "b")] {
        let blocked = Candidate {
            capacity: Some(JobId("9".into())),
            ..homed(job, "a")
        };
        let decision = decide(
            &[blocked],
            &[draining.clone(), presence("b")],
            &BTreeMap::new(),
            &HashMap::new(),
        );
        assert!(decision.assign.is_empty() && decision.raise.is_empty());
        assert_eq!(decision.delete, [JobId("9".into())]);
    }
    // With the home fitting, the job goes there and loses its capacity job too.
    let blocked = Candidate {
        capacity: Some(JobId("9".into())),
        ..homed(job("1"), "a")
    };
    let decision = decide(
        &[blocked],
        &[presence("a"), presence("b")],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert_eq!(decision.assign.len(), 1);
    assert_eq!(decision.assign[0].runner, rid("a"));
    assert_eq!(decision.delete, [JobId("9".into())]);
}

#[test]
fn a_stale_assignment_on_the_home_stays() {
    let stale = Candidate {
        stale: true,
        ..homed(assigned_to(job("1"), "a"), "a")
    };
    let decision = decide(
        &[stale],
        &[presence("a"), presence("b")],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    assert!(decision.is_empty(), "{decision:?}");
}

#[test]
fn a_move_to_the_home_frees_nothing_on_the_runner_it_leaves() {
    // b's pending assignments never counted job 1, which only the home can claim, so moving it
    // away leaves b's one free worker as it was: job 2 then ties b and c and goes to b, the
    // lower id, and job 3 goes to c. Had the move freed a slot on b, job 3 would go to b too.
    let a = RunnerPresence {
        workers_free: 1,
        ..presence("a")
    };
    let b = RunnerPresence {
        workers_free: 1,
        ..presence("b")
    };
    let c = RunnerPresence {
        workers_free: 1,
        ..presence("c")
    };
    let decision = decide(
        &[
            homed(assigned_to(job("1"), "b"), "a"),
            candidate(job("2")),
            candidate(job("3")),
        ],
        &[a, b, c],
        &BTreeMap::new(),
        &HashMap::new(),
    );
    let runners: Vec<(&str, &str)> = decision
        .assign
        .iter()
        .map(|a| (a.job.0.as_str(), a.runner.0.as_str()))
        .collect();
    // 1 → a (a 0). 2 → b (b and c tie at 1, lower id; b 0). 3 → c.
    assert_eq!(runners, [("1", "a"), ("2", "b"), ("3", "c")]);
}

#[test]
fn a_candidate_with_no_home_decides_as_before() {
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    let observer = RunnerPresence {
        mode: RunnerMode::Observer,
        ..presence("o")
    };
    let cases: Vec<(Candidate, Vec<RunnerPresence>)> = vec![
        (candidate(job("1")), vec![presence("a"), presence("b")]),
        (
            candidate(assigned_to(job("1"), "a")),
            vec![draining.clone(), presence("b")],
        ),
        (
            Candidate {
                stale: true,
                ..candidate(assigned_to(job("1"), "a"))
            },
            vec![presence("a"), presence("b")],
        ),
        (
            candidate(assigned_to(job("1"), "gone")),
            vec![presence("b")],
        ),
        (candidate(job("1")), vec![observer.clone()]),
        (
            Candidate {
                capacity: Some(JobId("9".into())),
                ..candidate(job("1"))
            },
            vec![presence("a")],
        ),
    ];
    let expected = [
        (Some(("a", None)), 0, 0),
        (Some(("b", Some(("a", MoveReason::Misfit)))), 0, 0),
        (Some(("b", Some(("a", MoveReason::Timeout)))), 0, 0),
        (Some(("b", Some(("gone", MoveReason::Unseen)))), 0, 0),
        (None, 1, 0),
        (Some(("a", None)), 0, 1),
    ];
    for ((candidate, runners), (assign, raised, deleted)) in cases.into_iter().zip(expected) {
        assert_eq!(candidate.home, None);
        let decision = decide(&[candidate], &runners, &BTreeMap::new(), &HashMap::new());
        let got = decision.assign.first().map(|a| {
            (
                a.runner.0.clone(),
                a.moved.clone().map(|(from, reason)| (from.0, reason)),
            )
        });
        let want = assign.map(|(runner, moved): (&str, Option<(&str, MoveReason)>)| {
            (
                runner.to_owned(),
                moved.map(|(from, reason)| (from.to_owned(), reason)),
            )
        });
        assert_eq!(got, want);
        assert_eq!(decision.raise.len(), raised);
        assert_eq!(decision.delete.len(), deleted);
    }
}

/// The one decision of `candidate` against `runners`.
fn decide_one(candidate: Candidate, runners: &[RunnerPresence]) -> Decision {
    decide(&[candidate], runners, &BTreeMap::new(), &HashMap::new())
}

/// A job asking for `requirements`.
fn needing(requirements: Value) -> Job {
    let mut needs = job("1");
    needs.requirements = requirements;
    needs
}

#[test]
fn the_default_affinity_grace_is_fifteen_minutes() {
    assert_eq!(DEFAULT_AFFINITY_GRACE, Duration::from_secs(15 * 60));
    let graces = AffinityGraces::default();
    assert_eq!(graces.of(&project()), Duration::from_secs(900));
    assert_eq!(graces.of(&ProjectId("any".into())), DEFAULT_AFFINITY_GRACE);
    let own = AffinityGraces {
        projects: BTreeMap::from([(project(), Duration::from_secs(60))]),
        ..AffinityGraces::default()
    };
    assert_eq!(own.of(&project()), Duration::from_secs(60));
    assert_eq!(own.of(&ProjectId("other".into())), DEFAULT_AFFINITY_GRACE);
}

#[test]
fn grace_passed_at_the_boundary() {
    let grace = Duration::from_secs(900);
    let stamp = t0();
    assert!(!grace_passed(stamp, stamp, grace));
    assert!(
        !grace_passed(stamp, stamp + grace, grace),
        "exactly the grace"
    );
    assert!(grace_passed(
        stamp,
        stamp + grace + Duration::from_micros(1),
        grace
    ));
    assert!(!grace_passed(
        stamp,
        stamp + grace - Duration::from_micros(1),
        grace
    ));
    // A clock earlier than the grace after the epoch has passed no grace.
    assert!(!grace_passed(
        SystemTime::UNIX_EPOCH,
        SystemTime::UNIX_EPOCH + Duration::from_secs(10),
        grace
    ));
}

#[test]
fn an_away_home_stamps_its_job() {
    let other_project = RunnerPresence {
        project: Some(ProjectId("q".into())),
        ..presence("a")
    };
    let cases: Vec<(&str, Job, Vec<RunnerPresence>)> = vec![
        ("dead", job("1"), vec![presence("b")]),
        (
            "paused",
            job("1"),
            vec![
                RunnerPresence {
                    state: RunnerState::Paused,
                    ..presence("a")
                },
                presence("b"),
            ],
        ),
        (
            "draining",
            job("1"),
            vec![
                RunnerPresence {
                    state: RunnerState::Draining,
                    ..presence("a")
                },
                presence("b"),
            ],
        ),
        ("of another project", job("1"), vec![other_project]),
        (
            "missing the harness",
            needing(json!({"harness": "codex"})),
            vec![presence("a")],
        ),
        (
            "missing the step kind",
            needing(json!({"work": {"kind": "step", "step": "commit"}})),
            vec![presence("a")],
        ),
        (
            "missing the probe",
            needing(json!({"probes": ["docker"]})),
            vec![presence("a")],
        ),
    ];
    for (why, job, runners) in cases {
        let requirements = Requirements::read(&job.requirements);
        assert!(
            home_away(requirements.as_ref(), Some(&project()), &rid("a"), &runners),
            "{why}"
        );
        let decision = decide_one(homed(job, "a"), &runners);
        assert_eq!(decision.stamp, [JobId("1".into())], "{why}: {decision:?}");
        assert!(
            decision.assign.is_empty() && decision.raise.is_empty(),
            "{why}: {decision:?}"
        );
    }
}

#[test]
fn a_busy_or_usage_limited_home_is_not_away() {
    for (why, home) in [
        (
            "busy",
            RunnerPresence {
                workers_free: 0,
                ..presence("a")
            },
        ),
        (
            "throttled",
            RunnerPresence {
                throttled: true,
                ..presence("a")
            },
        ),
        (
            "out of budget",
            RunnerPresence {
                budget_exhausted: true,
                ..presence("a")
            },
        ),
    ] {
        let runners = vec![home, presence("b")];
        assert!(
            !home_away(
                Some(&Requirements::default()),
                Some(&project()),
                &rid("a"),
                &runners
            ),
            "{why}"
        );
        for candidate in [
            homed(job("1"), "a"),
            homed(assigned_to(job("1"), "a"), "a"),
            Candidate {
                stale: true,
                ..homed(assigned_to(job("1"), "a"), "a")
            },
        ] {
            let decision = decide_one(candidate, &runners);
            assert!(decision.stamp.is_empty(), "{why}: {decision:?}");
            assert!(decision.raise.is_empty(), "{why}: {decision:?}");
        }
        // Past any grace, a usage-limited home still holds its job back from a report.
        let waiting = stamped(homed(job("1"), "a"), true);
        assert!(lost_homes(&[waiting], &runners).is_empty(), "{why}");
    }
}

#[test]
fn a_returning_home_unstamps_its_job() {
    let decision = decide_one(stamped(homed(job("1"), "a"), false), &[presence("a")]);
    assert_eq!(decision.unstamp, [JobId("1".into())]);
    assert_eq!(decision.assign.len(), 1);
    assert_eq!(decision.assign[0].runner, rid("a"));
    assert!(decision.stamp.is_empty() && decision.raise.is_empty());
    // A stamped job on its home, the home back, is unstamped too.
    let decision = decide_one(
        stamped(homed(assigned_to(job("1"), "a"), "a"), true),
        &[presence("a")],
    );
    assert_eq!(
        decision,
        Decision {
            unstamp: vec![JobId("1".into())],
            ..Decision::default()
        }
    );
}

#[test]
fn a_stamped_candidate_with_no_home_is_unstamped() {
    // A job of an ended or homeless run comes through as an unbound job.
    let decision = decide_one(
        Candidate {
            stamped: true,
            ..candidate(job("1"))
        },
        &[presence("b")],
    );
    assert_eq!(decision.unstamp, [JobId("1".into())]);
    assert_eq!(decision.assign.len(), 1, "{decision:?}");
    assert_eq!(decision.assign[0].runner, rid("b"));
    let decision = decide_one(
        Candidate {
            stamped: true,
            ..candidate(job("1"))
        },
        &[],
    );
    assert_eq!(decision.unstamp, [JobId("1".into())]);
    assert_eq!(decision.raise.len(), 1, "no runner fits the unbound job");
}

#[test]
fn one_capacity_job_after_the_grace_with_no_other_fitter() {
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    let throttled = RunnerPresence {
        throttled: true,
        ..presence("b")
    };
    let runners = vec![draining, throttled];
    let within = decide_one(stamped(homed(job("1"), "a"), false), &runners);
    assert!(within.is_empty(), "within the grace: {within:?}");
    let past = decide_one(stamped(homed(job("1"), "a"), true), &runners);
    assert_eq!(past.raise.len(), 1, "{past:?}");
    assert_eq!(past.raise[0].job, JobId("1".into()));
    assert!(past.assign.is_empty() && past.stamp.is_empty() && past.delete.is_empty());
    // A job that holds its capacity job keeps it.
    let held = Candidate {
        capacity: Some(JobId("9".into())),
        ..stamped(homed(job("1"), "a"), true)
    };
    assert!(decide_one(held, &runners).is_empty());
}

#[test]
fn a_homed_capacity_job_goes_when_the_home_or_another_runner_fits() {
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    let held = || Candidate {
        capacity: Some(JobId("9".into())),
        ..stamped(homed(job("1"), "a"), true)
    };
    let back = decide_one(held(), &[presence("a")]);
    assert_eq!(back.delete, [JobId("9".into())]);
    assert_eq!(back.unstamp, [JobId("1".into())]);
    assert_eq!(back.assign.len(), 1);
    let other = decide_one(held(), &[draining, presence("b")]);
    assert_eq!(other.delete, [JobId("9".into())]);
    assert!(other.assign.is_empty() && other.unstamp.is_empty() && other.raise.is_empty());
}

#[test]
fn unstamp_swept_clears_only_present_homes() {
    let swept = |requirements: Value| Swept {
        job: JobId("1".into()),
        project: Some(project()),
        requirements,
        home: rid("a"),
    };
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    let throttled = RunnerPresence {
        throttled: true,
        ..presence("a")
    };
    assert_eq!(
        unstamp_swept(&[swept(json!({}))], &[presence("a")]),
        [JobId("1".into())],
        "a present home"
    );
    assert_eq!(
        unstamp_swept(&[swept(json!({}))], &[throttled]),
        [JobId("1".into())],
        "a throttled home is present"
    );
    assert!(
        unstamp_swept(&[swept(json!({}))], &[draining, presence("b")]).is_empty(),
        "an away home"
    );
    assert!(
        unstamp_swept(&[swept(json!({}))], &[presence("b")]).is_empty(),
        "an unseen home"
    );
    assert!(
        unstamp_swept(&[swept(json!({"probes": ["docker"]}))], &[presence("a")]).is_empty(),
        "a capability misfit"
    );
}

#[test]
fn lost_homes_waits_for_the_grace() {
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    let waiting = |past: bool| Candidate {
        issue: Some(IssueNumber(7)),
        ..stamped(homed(job("1"), "a"), past)
    };
    let with_other = vec![draining.clone(), presence("b")];
    assert!(lost_homes(&[waiting(false)], &with_other).is_empty());
    assert!(
        lost_homes(&[homed(job("1"), "a")], &with_other).is_empty(),
        "unstamped"
    );
    assert_eq!(
        lost_homes(&[waiting(true)], &with_other),
        [HomeLoss {
            job: JobId("1".into()),
            run: run(),
            project: Some(project()),
            issue: Some(IssueNumber(7)),
        }]
    );
    // An unseen home counts as away too.
    assert_eq!(lost_homes(&[waiting(true)], &[presence("b")]).len(), 1);
    // No other fitter: no report.
    assert!(lost_homes(&[waiting(true)], std::slice::from_ref(&draining)).is_empty());
    // A throttled other runner does not fit, so it does not count.
    let throttled = RunnerPresence {
        throttled: true,
        ..presence("b")
    };
    assert!(lost_homes(&[waiting(true)], &[draining.clone(), throttled]).is_empty());
    // A home that is back is never reported.
    assert!(lost_homes(&[waiting(true)], &[presence("a"), presence("b")]).is_empty());
    // A candidate with no home is never reported.
    let unbound = Candidate {
        past_grace: true,
        stamped: true,
        ..candidate(job("1"))
    };
    assert!(lost_homes(&[unbound], &with_other).is_empty());
}

#[test]
fn lost_homes_reports_one_job_per_run() {
    let draining = RunnerPresence {
        state: RunnerState::Draining,
        ..presence("a")
    };
    let first = stamped(homed(job("2"), "a"), true);
    let second = stamped(homed(job("1"), "a"), true);
    let elsewhere = Candidate {
        run: Some(RunId("run-2".into())),
        ..stamped(homed(job("3"), "a"), true)
    };
    let losses = lost_homes(&[first, second, elsewhere], &[draining, presence("b")]);
    let reported: Vec<(&str, &str)> = losses
        .iter()
        .map(|loss| (loss.job.0.as_str(), loss.run.0.as_str()))
        .collect();
    assert_eq!(reported, [("2", "run-1"), ("3", "run-2")]);
}
