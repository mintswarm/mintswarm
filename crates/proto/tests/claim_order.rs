//! The claim order: the classes, phase 1's strict order, the stride over phase-2 entries, the
//! phase-2 guard and the admission that charges only what it admits.

#![cfg(test)]

use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{JobId, ProjectId};
use mintswarm_domain::priority::{Priority, ShareState};
use mintswarm_proto::job::claim_order::{
    ClaimCandidate, ClaimClass, PHASE_TWO_KINDS, admit, classify, level_of, merged, ranked,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::{InteractionKind, JobKind};

const GUARD: Duration = Duration::from_secs(30 * 60);

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn now() -> SystemTime {
    t0() + Duration::from_secs(3600)
}

fn candidate(job: &str, class: ClaimClass, level: Priority, open_since: u64) -> ClaimCandidate {
    ClaimCandidate {
        job: JobId(job.into()),
        project: Some(ProjectId("p".into())),
        class,
        level,
        open_since: t0() + Duration::from_secs(open_since),
        // An entry became ready a minute before the claim, so the guard stays out of the way.
        phase2_ready_at: (class == ClaimClass::Entry)
            .then(|| now() - Duration::from_secs(60) + Duration::from_secs(open_since)),
    }
}

/// An entry that became ready `waited` before [`now`].
fn entry_waited(job: &str, level: Priority, waited: Duration) -> ClaimCandidate {
    ClaimCandidate {
        phase2_ready_at: Some(now() - waited),
        ..candidate(job, ClaimClass::Entry, level, 0)
    }
}

fn ids(order: &[&ClaimCandidate]) -> Vec<String> {
    order.iter().map(|c| c.job.0.clone()).collect()
}

#[test]
fn classes_follow_the_phase_two_start() {
    let implement = Kind::Job(JobKind::Implement);
    assert_eq!(classify(implement, false), ClaimClass::Entry);
    assert_eq!(classify(implement, true), ClaimClass::Continuation);
    for kind in [
        JobKind::Analyse,
        JobKind::Plan,
        JobKind::Assess,
        JobKind::Prepare,
    ] {
        assert_eq!(
            classify(Kind::Job(kind), false),
            ClaimClass::PhaseOne,
            "{kind}"
        );
    }
    for kind in [JobKind::Gates, JobKind::Review, JobKind::Address] {
        assert_eq!(
            classify(Kind::Job(kind), true),
            ClaimClass::Continuation,
            "{kind}"
        );
    }
    assert_eq!(
        classify(Kind::Interaction(InteractionKind::Capacity), false),
        ClaimClass::PhaseOne
    );
    assert!(PHASE_TWO_KINDS.contains(&JobKind::Implement));
    assert!(PHASE_TWO_KINDS.contains(&JobKind::Review));
    assert!(!PHASE_TWO_KINDS.contains(&JobKind::Plan));
    assert!(!PHASE_TWO_KINDS.contains(&JobKind::Release));
}

#[test]
fn prepare_of_started_item_is_a_continuation() {
    assert_eq!(
        classify(Kind::Job(JobKind::Prepare), true),
        ClaimClass::Continuation
    );
}

#[test]
fn levels_read_from_the_stored_priority() {
    assert_eq!(level_of(0), Priority::Low);
    assert_eq!(level_of(1), Priority::Medium);
    assert_eq!(level_of(2), Priority::High);
    assert_eq!(level_of(3), Priority::Urgent);
    for other in [-1, 4, 100] {
        assert_eq!(level_of(other), Priority::Medium);
    }
}

#[test]
fn continuations_rank_first() {
    let candidates = [
        candidate("1", ClaimClass::Entry, Priority::Urgent, 0),
        candidate("2", ClaimClass::PhaseOne, Priority::Urgent, 0),
        candidate("3", ClaimClass::Continuation, Priority::Low, 50),
    ];
    let order = ranked(&candidates, &ShareState::default(), GUARD, now());
    assert_eq!(ids(&order), ["3", "2", "1"]);
}

#[test]
fn phase_one_goes_by_score_then_readiness_then_id() {
    let candidates = [
        candidate("10", ClaimClass::PhaseOne, Priority::Medium, 5),
        candidate("9", ClaimClass::PhaseOne, Priority::Medium, 5),
        candidate("8", ClaimClass::PhaseOne, Priority::Medium, 1),
        candidate("7", ClaimClass::PhaseOne, Priority::High, 9),
        candidate("6", ClaimClass::PhaseOne, Priority::Low, 0),
    ];
    let order = ranked(&candidates, &ShareState::default(), GUARD, now());
    assert_eq!(ids(&order), ["7", "8", "9", "10", "6"]);
}

#[test]
fn the_guard_moves_an_overdue_head_before_phase_one() {
    let stage = candidate("1", ClaimClass::PhaseOne, Priority::Urgent, 0);
    let over = [
        stage.clone(),
        entry_waited("2", Priority::Low, GUARD + Duration::from_secs(60)),
    ];
    let order = ranked(&over, &ShareState::default(), GUARD, now());
    assert_eq!(ids(&order), ["2", "1"]);

    let under = [
        stage.clone(),
        entry_waited("2", Priority::Low, GUARD - Duration::from_secs(60)),
    ];
    let order = ranked(&under, &ShareState::default(), GUARD, now());
    assert_eq!(ids(&order), ["1", "2"]);

    let at = [stage, entry_waited("2", Priority::Low, GUARD)];
    let order = ranked(&at, &ShareState::default(), GUARD, now());
    assert_eq!(ids(&order), ["1", "2"]);
}

#[test]
fn the_guard_never_passes_a_continuation_and_moves_only_the_head() {
    let candidates = [
        candidate("1", ClaimClass::Continuation, Priority::Low, 0),
        candidate("2", ClaimClass::PhaseOne, Priority::Urgent, 0),
        entry_waited("3", Priority::Urgent, GUARD * 2),
        entry_waited("4", Priority::Urgent, GUARD * 3),
    ];
    let order = ranked(&candidates, &ShareState::default(), GUARD, now());
    // Within a level, entries go by readiness: 4 is the head.
    assert_eq!(ids(&order), ["1", "4", "2", "3"]);
}

#[test]
fn skipped_candidates_are_not_charged() {
    let candidates = [
        candidate("1", ClaimClass::Entry, Priority::Urgent, 0),
        candidate("2", ClaimClass::Entry, Priority::High, 0),
        candidate("3", ClaimClass::PhaseOne, Priority::High, 0),
    ];
    let order = ranked(&candidates, &ShareState::default(), GUARD, now());
    assert_eq!(ids(&order), ["3", "1", "2"]);
    let admitted = admit(&order, |c| c.job.0 != "1", |_| true, 2);
    assert_eq!(admitted.jobs, [JobId("3".into()), JobId("2".into())]);
    assert_eq!(admitted.charges, [Priority::High]);
}

#[test]
fn fit_refusal_is_not_charged() {
    let candidates = [
        candidate("1", ClaimClass::Entry, Priority::Urgent, 0),
        candidate("2", ClaimClass::Entry, Priority::Medium, 0),
    ];
    let order = ranked(&candidates, &ShareState::default(), GUARD, now());
    let admitted = admit(&order, |_| true, |c| c.level != Priority::Urgent, 1);
    assert_eq!(admitted.jobs, [JobId("2".into())]);
    assert_eq!(admitted.charges, [Priority::Medium]);
    let none = admit(&order, |_| true, |_| true, 0);
    assert!(none.jobs.is_empty() && none.charges.is_empty());
}

#[test]
fn entries_over_fifteen_claims_follow_8_4_2_1() {
    let mut state = ShareState::default();
    let mut candidates: Vec<ClaimCandidate> = Priority::ALL
        .iter()
        .flat_map(|&level| {
            (0..20).map(move |n| candidate(&format!("{level}-{n:02}"), ClaimClass::Entry, level, n))
        })
        .collect();
    let mut sequence = String::new();
    for _ in 0..15 {
        let entries: Vec<_> = candidates
            .iter()
            .map(|c| mintswarm_domain::priority::EntryCandidate {
                job: c.job.clone(),
                level: c.level,
                ready_at: 0,
                size: mintswarm_domain::scale::Size::M,
            })
            .collect();
        state.observe(&entries);
        let order = ranked(&candidates, &state, GUARD, now());
        let admitted = admit(&order, |_| true, |_| true, 1);
        for &level in &admitted.charges {
            state.charge(level, 1);
        }
        let job = &admitted.jobs[0];
        let at = candidates.iter().position(|c| &c.job == job).unwrap();
        let level = candidates.remove(at).level;
        sequence.push(match level {
            Priority::Low => 'l',
            Priority::Medium => 'm',
            Priority::High => 'h',
            Priority::Urgent => 'u',
        });
    }
    assert_eq!(sequence, "uhmluuhuuhmuuhu");
}

/// `candidate` in project `project`.
fn in_project(project: &str, candidate: ClaimCandidate) -> ClaimCandidate {
    ClaimCandidate {
        project: Some(ProjectId(project.into())),
        ..candidate
    }
}

#[test]
fn projects_merge_by_class_score_readiness_and_id() {
    let share = ShareState::default();
    let p = [
        in_project("p", candidate("1", ClaimClass::PhaseOne, Priority::Low, 0)),
        in_project("p", candidate("2", ClaimClass::Entry, Priority::Urgent, 0)),
    ];
    let q = [
        in_project(
            "q",
            candidate("3", ClaimClass::PhaseOne, Priority::Urgent, 9),
        ),
        in_project(
            "q",
            candidate("4", ClaimClass::Continuation, Priority::Low, 9),
        ),
        in_project("q", candidate("5", ClaimClass::PhaseOne, Priority::Low, 5)),
    ];
    let order = merged(
        vec![
            (ranked(&p, &share, GUARD, now()), &share),
            (ranked(&q, &share, GUARD, now()), &share),
        ],
        now(),
    );
    // q's continuation, then the urgent stage of q before p's low one, the two low stages by
    // readiness, and p's entry last.
    assert_eq!(ids(&order), ["4", "3", "1", "5", "2"]);
}

#[test]
fn a_guarded_head_keeps_its_place_ahead_of_phase_one_across_projects() {
    let share = ShareState::default();
    let p = [
        in_project("p", candidate("1", ClaimClass::PhaseOne, Priority::Low, 0)),
        in_project(
            "p",
            entry_waited("2", Priority::High, GUARD + Duration::from_secs(60)),
        ),
    ];
    let q = [in_project(
        "q",
        candidate("3", ClaimClass::PhaseOne, Priority::Medium, 0),
    )];
    let order = merged(
        vec![
            (ranked(&p, &share, GUARD, now()), &share),
            (ranked(&q, &share, GUARD, now()), &share),
        ],
        now(),
    );
    // p's overdue head ranks with phase 1 by its score, ahead of q's medium stage.
    assert_eq!(ids(&order), ["2", "3", "1"]);
}

#[test]
fn each_project_keeps_its_own_order_in_the_merge() {
    let share = ShareState::default();
    let p: Vec<ClaimCandidate> = Priority::ALL
        .iter()
        .enumerate()
        .map(|(n, &level)| {
            in_project(
                "p",
                candidate(&format!("p{n}"), ClaimClass::Entry, level, 0),
            )
        })
        .collect();
    let q = [in_project(
        "q",
        candidate("q0", ClaimClass::Entry, Priority::Medium, 0),
    )];
    let p_order = ids(&ranked(&p, &share, GUARD, now()));
    let order = merged(
        vec![
            (ranked(&p, &share, GUARD, now()), &share),
            (ranked(&q, &share, GUARD, now()), &share),
        ],
        now(),
    );
    let p_in_merge: Vec<String> = ids(&order)
        .into_iter()
        .filter(|id| id.starts_with('p'))
        .collect();
    assert_eq!(p_in_merge, p_order);
    assert_eq!(order.len(), 5);
}
