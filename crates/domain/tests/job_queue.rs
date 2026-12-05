//! The retry rule of a queued job, its defaults, and the job and interaction kinds: the domain
//! side of the job queue's model, whose rest is tested in `crates/proto/tests/job_queue.rs`.

#![cfg(test)]

use std::collections::HashSet;
use std::time::Duration;

use mintswarm_domain::job::{ATTEMPT_CAP, InteractionKind, JobKind, Kind};
use mintswarm_domain::queue::{
    DEFAULT_ASSIGNMENT_TIMEOUT, DEFAULT_BACKOFF_SECONDS, Retries, RetryDecision,
};

const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

#[test]
fn backoff_doubles_per_attempt() {
    let delays: Vec<_> = (1..=4)
        .map(|n| {
            match (Retries {
                max_attempts: 10,
                backoff_seconds: 30,
            })
            .decide(n)
            {
                RetryDecision::Retry { delay } => delay.as_secs(),
                RetryDecision::Escalate => panic!("attempt {n} escalated"),
                RetryDecision::Refuse => panic!("attempt {n} refused"),
            }
        })
        .collect();
    assert_eq!(delays, [30, 60, 120, 240]);
    assert_eq!(
        RETRIES.decide(0),
        RetryDecision::Retry {
            delay: Duration::from_secs(30)
        },
        "attempt 0 is read as 1"
    );
}

#[test]
fn backoff_saturates() {
    let retries = Retries {
        max_attempts: u32::MAX,
        backoff_seconds: 30,
    };
    for n in [64, 65, 1_000, u32::MAX - 1] {
        assert_eq!(
            retries.decide(n),
            RetryDecision::Retry {
                delay: Duration::from_secs(u64::MAX)
            }
        );
    }
}

#[test]
fn kind_names_are_disjoint_and_round_trip() {
    let jobs: HashSet<_> = JobKind::ALL.iter().map(|kind| kind.as_str()).collect();
    let interactions: HashSet<_> = InteractionKind::ALL
        .iter()
        .map(|kind| kind.as_str())
        .collect();
    assert!(jobs.is_disjoint(&interactions));

    let kinds = JobKind::ALL.iter().map(|kind| Kind::Job(*kind)).chain(
        InteractionKind::ALL
            .iter()
            .map(|kind| Kind::Interaction(*kind)),
    );
    for kind in kinds {
        assert_eq!(Kind::from_name(kind.as_str()), Some(kind));
        assert_eq!(kind.to_string(), kind.as_str());
    }
    assert_eq!(Kind::from_name("no_such_kind"), None);
}

#[test]
fn only_the_service_jobs_may_lack_a_work_item() {
    let lacking: Vec<_> = JobKind::ALL
        .iter()
        .map(|kind| Kind::Job(*kind))
        .chain(
            InteractionKind::ALL
                .iter()
                .map(|kind| Kind::Interaction(*kind)),
        )
        .filter(|kind| kind.may_lack_work_item())
        .collect();
    assert_eq!(
        lacking,
        [
            Kind::Job(JobKind::Evaluate),
            Kind::Job(JobKind::Sweep),
            Kind::Job(JobKind::SweepCommit),
            Kind::Job(JobKind::Reconcile),
            Kind::Job(JobKind::Replan),
            Kind::Job(JobKind::PruneAttempts),
            Kind::Job(JobKind::GithubStatusPoll),
            Kind::Job(JobKind::PruneJobLog),
            Kind::Job(JobKind::PruneRunners),
        ]
    );
}

#[test]
fn only_the_prunes_and_the_status_poll_are_plane_wide() {
    let plane_wide: Vec<_> = JobKind::ALL
        .iter()
        .map(|kind| Kind::Job(*kind))
        .chain(
            InteractionKind::ALL
                .iter()
                .map(|kind| Kind::Interaction(*kind)),
        )
        .filter(|kind| kind.plane_wide())
        .collect();
    assert_eq!(
        plane_wide,
        [
            Kind::Job(JobKind::PruneAttempts),
            Kind::Job(JobKind::GithubStatusPoll),
            Kind::Job(JobKind::PruneJobLog),
            Kind::Job(JobKind::PruneRunners),
        ]
    );
    assert!(plane_wide.iter().all(|kind| kind.may_lack_work_item()));
}

#[test]
fn retries_default_to_the_attempt_cap_and_thirty_seconds() {
    assert_eq!(
        Retries::default(),
        Retries {
            max_attempts: ATTEMPT_CAP,
            backoff_seconds: 30,
        }
    );
    assert_eq!(DEFAULT_BACKOFF_SECONDS, 30);
}

#[test]
fn the_assignment_timeout_defaults_to_two_minutes() {
    assert_eq!(DEFAULT_ASSIGNMENT_TIMEOUT, Duration::from_secs(120));
}
