//! The state projection: the kind table, the frontier and the first-match rules.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::ids::JobId;
use mintswarm_domain::projection::{
    AWAITING_APPROVAL, AWAITING_MERGE, BLOCKED, DONE, ESCALATED, IMPLEMENTING, IN_REVIEW, NONE,
    PLANNING, QUEUED, VALUES,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::projection::{
    ItemJobs, ItemView, JobView, KindProjection, kind_projection, project,
};
use mintswarm_proto::job::queue::Edge;
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{BlockReason, InteractionKind, JobKind};

use KindProjection::{ByReviewRound, NotProjected, Release, Value};

/// Step 1's table, written out kind by kind.
const TABLE: &[(Kind, KindProjection)] = &[
    (Kind::Job(JobKind::Pin), Value(PLANNING)),
    (Kind::Job(JobKind::Prepare), Value(PLANNING)),
    (Kind::Job(JobKind::Analyse), Value(PLANNING)),
    (Kind::Job(JobKind::Reclassify), Value(PLANNING)),
    (Kind::Job(JobKind::Design), Value(PLANNING)),
    (Kind::Job(JobKind::Decompose), Value(PLANNING)),
    (Kind::Job(JobKind::FileChildren), Value(PLANNING)),
    (Kind::Job(JobKind::Plan), Value(PLANNING)),
    (Kind::Job(JobKind::PlanFloor), Value(PLANNING)),
    (Kind::Job(JobKind::Assess), Value(PLANNING)),
    (Kind::Job(JobKind::DecidePlan), Value(PLANNING)),
    (
        Kind::Interaction(InteractionKind::ApproveDesign),
        Value(AWAITING_APPROVAL),
    ),
    (
        Kind::Interaction(InteractionKind::ApproveDecomposition),
        Value(AWAITING_APPROVAL),
    ),
    (
        Kind::Interaction(InteractionKind::ApprovePlan),
        Value(AWAITING_APPROVAL),
    ),
    (Kind::Job(JobKind::Implement), Value(IMPLEMENTING)),
    (Kind::Job(JobKind::Commit), ByReviewRound),
    (Kind::Job(JobKind::Gates), ByReviewRound),
    (Kind::Job(JobKind::SummariseGates), ByReviewRound),
    (Kind::Job(JobKind::Push), ByReviewRound),
    (Kind::Job(JobKind::Review), Value(IN_REVIEW)),
    (Kind::Job(JobKind::Address), Value(IN_REVIEW)),
    (Kind::Job(JobKind::LandingFloor), Value(IN_REVIEW)),
    (Kind::Job(JobKind::LandingJudge), Value(IN_REVIEW)),
    (Kind::Job(JobKind::DecideLanding), Value(IN_REVIEW)),
    (Kind::Job(JobKind::Land), Value(AWAITING_MERGE)),
    (Kind::Job(JobKind::Rebase), Value(AWAITING_MERGE)),
    (Kind::Job(JobKind::Resolve), Value(AWAITING_MERGE)),
    (Kind::Job(JobKind::AwaitMerged), Value(AWAITING_MERGE)),
    (
        Kind::Interaction(InteractionKind::ReviewPr),
        Value(AWAITING_MERGE),
    ),
    (Kind::Interaction(InteractionKind::Answer), Value(ESCALATED)),
    (
        Kind::Interaction(InteractionKind::Permission),
        Value(ESCALATED),
    ),
    (
        Kind::Interaction(InteractionKind::Escalation),
        Value(ESCALATED),
    ),
    (
        Kind::Interaction(InteractionKind::ExternalSteps),
        Value(ESCALATED),
    ),
    (
        Kind::Interaction(InteractionKind::Cancelled),
        Value(ESCALATED),
    ),
    (Kind::Job(JobKind::Release), Release),
    (Kind::Job(JobKind::Evaluate), NotProjected),
    (Kind::Job(JobKind::Effect), NotProjected),
    (Kind::Job(JobKind::Interpret), NotProjected),
    (Kind::Job(JobKind::Sweep), NotProjected),
    (Kind::Job(JobKind::SweepCommit), NotProjected),
    (Kind::Job(JobKind::Reconcile), NotProjected),
    (Kind::Job(JobKind::Replan), NotProjected),
    (Kind::Job(JobKind::PruneAttempts), NotProjected),
    (Kind::Job(JobKind::GithubStatusPoll), NotProjected),
    (Kind::Job(JobKind::PruneJobLog), NotProjected),
    (Kind::Job(JobKind::PruneRunners), NotProjected),
    (Kind::Job(JobKind::ReconcilePull), NotProjected),
    (Kind::Job(JobKind::PriorityRead), NotProjected),
    (Kind::Job(JobKind::InteractionDeadline), NotProjected),
    (Kind::Job(JobKind::AwaitClosed), NotProjected),
    (Kind::Job(JobKind::AgentCall), NotProjected),
    (Kind::Job(JobKind::CommandCall), NotProjected),
    (Kind::Job(JobKind::BuiltinCall), NotProjected),
    (Kind::Job(JobKind::CancelPath), NotProjected),
    (Kind::Job(JobKind::EventWait), NotProjected),
    (Kind::Interaction(InteractionKind::Capacity), NotProjected),
    (Kind::Interaction(InteractionKind::HumanCall), NotProjected),
    (Kind::Interaction(InteractionKind::Assumption), NotProjected),
    (
        Kind::Interaction(InteractionKind::ReviewRequest),
        NotProjected,
    ),
    (Kind::Interaction(InteractionKind::Notice), NotProjected),
];

fn job(id: &str, kind: Kind) -> JobView {
    JobView {
        id: JobId(id.into()),
        kind,
        attempts: 0,
        ever_leased: false,
    }
}

fn leased(id: &str, kind: Kind) -> JobView {
    JobView {
        attempts: 1,
        ever_leased: true,
        ..job(id, kind)
    }
}

fn edge(blocked: &str, blocker: &str, reason: BlockReason) -> Edge {
    Edge {
        blocked: JobId(blocked.into()),
        blocker: JobId(blocker.into()),
        reason,
    }
}

fn open(review_round: u32, jobs: Vec<JobView>, edges: Vec<Edge>) -> ItemView {
    ItemView {
        admitted: true,
        closed: false,
        item: Some(ItemJobs {
            review_round,
            jobs,
            edges,
        }),
    }
}

const fn j(kind: JobKind) -> Kind {
    Kind::Job(kind)
}

const fn i(kind: InteractionKind) -> Kind {
    Kind::Interaction(kind)
}

#[test]
fn the_kind_table_pins_every_kind_to_its_row() {
    for (kind, row) in TABLE {
        assert_eq!(kind_projection(*kind), *row, "{}", kind.as_str_name());
    }
    for unspecified in [j(JobKind::Unspecified), i(InteractionKind::Unspecified)] {
        assert_eq!(kind_projection(unspecified), NotProjected);
    }
}

#[test]
fn the_kind_table_covers_every_job_and_interaction_kind_exactly() {
    let listed: BTreeSet<Kind> = TABLE.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(listed.len(), TABLE.len(), "a kind is listed twice");
    let all: BTreeSet<Kind> = specified::<JobKind>()
        .map(Kind::Job)
        .chain(specified::<InteractionKind>().map(Kind::Interaction))
        .collect();
    assert_eq!(listed, all);
    assert_eq!(TABLE.len(), 60);
    for (kind, row) in TABLE {
        if let Value(value) = row {
            assert!(VALUES.contains(value), "{}", kind.as_str_name());
        }
    }
}

#[test]
fn a_decomposed_parent_is_implementing_until_closed() {
    let mut view = open(
        0,
        vec![job("r", j(JobKind::Release))],
        vec![
            edge("r", "c1", BlockReason::Children),
            edge("r", "c2", BlockReason::Children),
        ],
    );
    assert_eq!(project(&view), IMPLEMENTING);
    view.closed = true;
    assert_eq!(project(&view), DONE);
}

#[test]
fn a_release_without_children_is_awaiting_merge() {
    let view = open(0, vec![leased("r", j(JobKind::Release))], vec![]);
    assert_eq!(project(&view), AWAITING_MERGE);
}

#[test]
fn a_frontier_held_only_by_blocked_by_edges_is_blocked() {
    let view = open(
        0,
        vec![job("p", j(JobKind::Prepare)), job("r", j(JobKind::Release))],
        vec![
            edge("r", "p", BlockReason::Pipeline),
            edge("p", "x1", BlockReason::BlockedBy),
            edge("p", "x2", BlockReason::BlockedBy),
        ],
    );
    assert_eq!(project(&view), BLOCKED);
}

#[test]
fn landing_order_does_not_block() {
    let view = open(
        1,
        vec![job("l", j(JobKind::Land))],
        vec![edge("l", "other-land", BlockReason::LandingOrder)],
    );
    assert_eq!(project(&view), AWAITING_MERGE);
}

#[test]
fn an_interaction_edge_does_not_block() {
    let view = open(
        0,
        vec![
            leased("m", j(JobKind::Implement)),
            job("a", i(InteractionKind::Answer)),
        ],
        vec![edge("m", "a", BlockReason::Interaction)],
    );
    assert_eq!(project(&view), ESCALATED);
}

#[test]
fn children_edges_do_not_block() {
    let view = open(
        0,
        vec![job("r", j(JobKind::Release))],
        vec![edge("r", "c", BlockReason::Children)],
    );
    assert_ne!(project(&view), BLOCKED);
}

#[test]
fn one_unblocked_frontier_job_stops_blocked() {
    let view = open(
        0,
        vec![
            job("p", j(JobKind::Prepare)),
            job("q", i(InteractionKind::Answer)),
        ],
        vec![edge("p", "x", BlockReason::BlockedBy)],
    );
    assert_eq!(project(&view), ESCALATED);
}

#[test]
fn an_effect_pipeline_edge_beside_blocked_by_stops_blocked() {
    let view = open(
        0,
        vec![job("p", j(JobKind::Prepare)), job("e", j(JobKind::Effect))],
        vec![
            edge("p", "x", BlockReason::BlockedBy),
            edge("p", "e", BlockReason::Pipeline),
        ],
    );
    assert_eq!(project(&view), QUEUED);
}

#[test]
fn a_blocked_prepare_beside_an_effect_stays_blocked() {
    let view = open(
        0,
        vec![job("p", j(JobKind::Prepare)), job("e", j(JobKind::Effect))],
        vec![edge("p", "x", BlockReason::BlockedBy)],
    );
    assert_eq!(project(&view), BLOCKED);
}

#[test]
fn a_fresh_prepare_beside_an_effect_stays_queued() {
    let view = open(
        0,
        vec![job("p", j(JobKind::Prepare)), job("e", j(JobKind::Effect))],
        vec![],
    );
    assert_eq!(project(&view), QUEUED);
}

#[test]
fn only_service_and_capacity_jobs_give_none() {
    let view = open(
        0,
        vec![
            job("e", j(JobKind::Effect)),
            job("v", j(JobKind::Evaluate)),
            job("c", i(InteractionKind::Capacity)),
        ],
        vec![],
    );
    assert_eq!(project(&view), NONE);
}

#[test]
fn an_empty_frontier_gives_none() {
    let view = open(
        0,
        vec![
            leased("a", j(JobKind::Plan)),
            leased("b", j(JobKind::Assess)),
        ],
        vec![
            edge("a", "b", BlockReason::Pipeline),
            edge("b", "a", BlockReason::Pipeline),
        ],
    );
    assert_eq!(project(&view), NONE);
}

#[test]
fn commit_gates_and_push_follow_the_review_round() {
    for kind in [JobKind::Commit, JobKind::Gates, JobKind::Push] {
        for (round, expected) in [(0, IMPLEMENTING), (1, IN_REVIEW), (3, IN_REVIEW)] {
            let view = open(round, vec![leased("s", j(kind))], vec![]);
            assert_eq!(project(&view), expected, "{kind} at round {round}");
        }
    }
}

#[test]
fn an_escalation_beside_a_running_implement_is_escalated() {
    let view = open(
        0,
        vec![
            leased("m", j(JobKind::Implement)),
            job("x", i(InteractionKind::Escalation)),
        ],
        vec![],
    );
    assert_eq!(project(&view), ESCALATED);
}

/// `view` with one more open job of `kind`, and also, when the view has a job that is not held
/// by `blocked_by` edges alone, an `interaction` edge from the new job into the view's first job.
/// Rule 4 reads every edge into a frontier job whatever its blocker's kind, so an `interaction`
/// edge into a job held by `blocked_by` edges ends `blocked` for every interaction kind alike;
/// that view gets the new job without the edge.
fn with_interaction(view: &ItemView, kind: InteractionKind) -> Vec<ItemView> {
    let Some(item) = &view.item else {
        return vec![view.clone()];
    };
    let mut jobs = item.jobs.clone();
    jobs.push(job("new", i(kind)));
    let added = ItemView {
        item: Some(ItemJobs {
            jobs,
            ..item.clone()
        }),
        ..view.clone()
    };
    let mut views = vec![added.clone()];
    if project(view) == BLOCKED {
        return views;
    }
    if let (Some(first), Some(added_item)) = (item.jobs.first(), &added.item) {
        let mut edges = added_item.edges.clone();
        edges.push(edge(&first.id.0, "new", BlockReason::Interaction));
        views.push(ItemView {
            item: Some(ItemJobs {
                edges,
                ..added_item.clone()
            }),
            ..added
        });
    }
    views
}

#[test]
fn the_assumption_and_review_request_kinds_leave_the_projection_unchanged() {
    let mut closed = open(0, vec![leased("m", j(JobKind::Implement))], vec![]);
    closed.closed = true;
    let views = [
        open(0, vec![leased("m", j(JobKind::Implement))], vec![]),
        open(
            0,
            vec![job("p", j(JobKind::Plan))],
            vec![edge("p", "x", BlockReason::BlockedBy)],
        ),
        open(
            0,
            vec![
                leased("m", j(JobKind::Implement)),
                job("x", i(InteractionKind::Escalation)),
            ],
            vec![],
        ),
        open(
            0,
            vec![
                leased("a", j(JobKind::Plan)),
                leased("b", j(JobKind::Assess)),
            ],
            vec![
                edge("a", "b", BlockReason::Pipeline),
                edge("b", "a", BlockReason::Pipeline),
            ],
        ),
        closed,
    ];
    for view in &views {
        let expected = project(view);
        for kind in [
            InteractionKind::Assumption,
            InteractionKind::ReviewRequest,
            InteractionKind::Notice,
        ] {
            for changed in with_interaction(view, kind) {
                assert_eq!(project(&changed), expected, "{kind:?} in {view:?}");
            }
        }
    }
}

#[test]
fn a_de_admitted_item_gives_none_even_when_closed() {
    let mut view = open(0, vec![leased("m", j(JobKind::Implement))], vec![]);
    view.admitted = false;
    assert_eq!(project(&view), NONE);
    view.closed = true;
    assert_eq!(project(&view), NONE);
}

#[test]
fn a_closed_issue_gives_done() {
    let mut view = open(0, vec![leased("m", j(JobKind::Implement))], vec![]);
    view.closed = true;
    assert_eq!(project(&view), DONE);
}

#[test]
fn no_work_item_gives_none() {
    let view = ItemView {
        admitted: true,
        closed: false,
        item: None,
    };
    assert_eq!(project(&view), NONE);
}

#[test]
fn a_fresh_prepare_is_queued_and_a_started_one_planning() {
    assert_eq!(
        project(&open(0, vec![job("p", j(JobKind::Prepare))], vec![])),
        QUEUED
    );
    let leased_once = JobView {
        ever_leased: true,
        ..job("p", j(JobKind::Prepare))
    };
    assert_eq!(project(&open(0, vec![leased_once], vec![])), PLANNING);
    let retried = JobView {
        attempts: 1,
        ..job("p", j(JobKind::Prepare))
    };
    assert_eq!(project(&open(0, vec![retried], vec![])), PLANNING);
}

/// A work item as it enters work: `pin`, then `prepare`, then `release`, through `pipeline`
/// edges.
fn entered(pin: JobView) -> ItemView {
    open(
        0,
        vec![
            pin,
            job("p", j(JobKind::Prepare)),
            job("r", j(JobKind::Release)),
        ],
        vec![
            edge("p", "n", BlockReason::Pipeline),
            edge("r", "p", BlockReason::Pipeline),
        ],
    )
}

#[test]
fn a_frontier_pin_is_queued() {
    assert_eq!(project(&entered(job("n", j(JobKind::Pin)))), QUEUED);
    assert_eq!(
        project(&open(0, vec![job("n", j(JobKind::Pin))], vec![])),
        QUEUED
    );
}

#[test]
fn a_failed_pin_with_attempts_stays_queued() {
    assert_eq!(project(&entered(leased("n", j(JobKind::Pin)))), QUEUED);
    let exhausted = JobView {
        attempts: 7,
        ..leased("n", j(JobKind::Pin))
    };
    assert_eq!(project(&entered(exhausted)), QUEUED);
}

#[test]
fn a_pin_held_only_by_blocked_by_edges_is_blocked() {
    let mut view = entered(job("n", j(JobKind::Pin)));
    if let Some(item) = view.item.as_mut() {
        item.edges.push(edge("n", "x1", BlockReason::BlockedBy));
    }
    assert_eq!(project(&view), BLOCKED);
}

#[test]
fn a_fresh_prepare_after_pin_is_queued() {
    // `pin` completed and is gone: the fresh `prepare` is the frontier.
    let view = open(
        0,
        vec![job("p", j(JobKind::Prepare)), job("r", j(JobKind::Release))],
        vec![edge("r", "p", BlockReason::Pipeline)],
    );
    assert_eq!(project(&view), QUEUED);
    let started = open(
        0,
        vec![
            leased("p", j(JobKind::Prepare)),
            job("r", j(JobKind::Release)),
        ],
        vec![edge("r", "p", BlockReason::Pipeline)],
    );
    assert_eq!(project(&started), PLANNING);
}

#[test]
fn a_job_held_only_by_an_effect_stays_in_the_frontier() {
    let view = open(
        0,
        vec![
            job("e", j(JobKind::Effect)),
            job("r", j(JobKind::Review)),
            job("z", j(JobKind::Release)),
        ],
        vec![
            edge("r", "e", BlockReason::Pipeline),
            edge("z", "r", BlockReason::Pipeline),
            edge("z", "e", BlockReason::Pipeline),
        ],
    );
    assert_eq!(project(&view), IN_REVIEW);
}

#[test]
fn the_rank_decides_between_frontier_jobs() {
    let pairs = [
        (
            i(InteractionKind::Answer),
            i(InteractionKind::ApprovePlan),
            ESCALATED,
        ),
        (
            i(InteractionKind::ApprovePlan),
            j(JobKind::Land),
            AWAITING_APPROVAL,
        ),
        (j(JobKind::Land), j(JobKind::Review), AWAITING_MERGE),
        (j(JobKind::Review), j(JobKind::Implement), IN_REVIEW),
        (j(JobKind::Implement), j(JobKind::Analyse), IMPLEMENTING),
    ];
    for (high, low, expected) in pairs {
        let view = open(0, vec![leased("a", low), leased("b", high)], vec![]);
        assert_eq!(project(&view), expected);
    }
}

#[test]
fn every_result_is_one_of_the_ten_and_never_plan_approved() {
    let kinds: Vec<Kind> = TABLE
        .iter()
        .filter(|(_, row)| *row != NotProjected)
        .map(|(kind, _)| *kind)
        .collect();
    let reasons = [None]
        .into_iter()
        .chain(specified::<BlockReason>().map(Some));
    let reasons: Vec<Option<BlockReason>> = reasons.collect();
    let mut sets: Vec<Vec<Kind>> = kinds.iter().map(|kind| vec![*kind]).collect();
    for (index, first) in kinds.iter().enumerate() {
        for second in &kinds[index..] {
            sets.push(vec![*first, *second]);
        }
    }
    let mut seen = BTreeSet::new();
    for set in &sets {
        for &reason in &reasons {
            for round in [0, 1] {
                for closed in [false, true] {
                    for admitted in [false, true] {
                        for started in [false, true] {
                            let jobs: Vec<JobView> = set
                                .iter()
                                .enumerate()
                                .map(|(n, kind)| {
                                    let id = n.to_string();
                                    if started {
                                        leased(&id, *kind)
                                    } else {
                                        job(&id, *kind)
                                    }
                                })
                                .collect();
                            let edges = reason
                                .map(|reason| edge("0", "elsewhere", reason))
                                .into_iter()
                                .collect();
                            let mut view = open(round, jobs, edges);
                            view.closed = closed;
                            view.admitted = admitted;
                            let value = project(&view);
                            assert!(VALUES.contains(&value), "{value}");
                            assert_ne!(value, "plan approved");
                            seen.insert(value);
                        }
                    }
                }
            }
        }
    }
    let unseen: Vec<&str> = VALUES
        .iter()
        .copied()
        .filter(|value| !seen.contains(value))
        .collect();
    assert!(unseen.is_empty(), "never reached: {unseen:?}");
}
