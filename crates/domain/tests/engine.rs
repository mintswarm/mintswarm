//! The engine's types and the rules of one frame: the guard of a backward transfer, how an
//! `exceeded` chain's hold ends, and the pass; the run state read back from its JSON, the
//! refusals of its readers, and the review facts of a planned revision.

#![cfg(test)]

use mintswarm_domain::engine::{
    Cause, Closing, CounterKey, Counters, EnteredBy, ExceededEnd, Frame, FrameState, FrameStatus,
    GuardError, Guarded, Hold, InteractionKind, Judged, LiveJob, LiveWork, Owner, PlannedRevision,
    PreviousRun, RecordedResult, ReportedFact, Resource, ResultEnd, Revision, RevisionKey,
    RevisionRef, RevisionSource, RunEnding, RunState, Transfer, Validity,
};
use mintswarm_domain::ids::{FrameId, JobId, ResourceId, RevId, RunId};
use mintswarm_domain::pipeline::load::{CallPlace, PlaceChain, PlaceStep, ProgramFrame, Sha256};
use mintswarm_domain::pipeline::{CallPath, CrossRunRef, Name, Outcome, StatusKey};
use serde_json::{Value, json};

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

fn key(guarded: &str, from: &str) -> CounterKey {
    CounterKey {
        guarded: name(guarded),
        from: name(from),
    }
}

fn place(site: &str, pass: u32) -> CallPlace {
    CallPlace {
        pass,
        site: name(site),
        steps: Vec::new(),
    }
}

/// The pack's `implement_stage` call list, with `review_code`'s `exceeded` chain cut down to
/// `skip`: `(write_code, review_code)` ranks 0 with `max` 4, and `(write_code, run_gates)` ranks
/// 1 with `max` 2.
fn implement() -> ProgramFrame {
    serde_json::from_value(json!({
        "call": null,
        "sites": [
            { "call": "write_code", "rounds": [
                { "from": "run_gates", "max": 2, "exceeded": [{ "exit": "gates_exhausted" }] },
                { "from": "review_code", "max": 4, "exceeded": ["skip"] },
            ] },
            { "call": "run_gates" },
            { "call": "push" },
            { "call": "check_review" },
            { "call": "review", "as": "review_code" },
        ],
        "counters": [
            { "guarded": "write_code", "from": "review_code", "max": 4, "rank": 0 },
            { "guarded": "write_code", "from": "run_gates", "max": 2, "rank": 1 },
        ],
    }))
    .unwrap()
}

/// A frame at `position` in pass 1 with the counters `counts`.
fn at(position: u32, counts: &[((&str, &str), u32)]) -> FrameState {
    let counters =
        Counters::from_entries(counts.iter().map(|((g, f), n)| (key(g, f), *n))).unwrap();
    FrameState {
        position,
        counters,
        ..FrameState::entered()
    }
}

/// `review_code`'s `change_request`: reset the gate counter and restart `write_code`.
fn change_request(pass: u32) -> Transfer {
    Transfer {
        guarded: name("write_code"),
        issuer: place("review_code", pass),
        resets: vec![key("write_code", "run_gates")],
    }
}

/// A gate failure: restart `write_code` with no reset.
fn gate_failure(pass: u32) -> Transfer {
    Transfer {
        guarded: name("write_code"),
        issuer: place("run_gates", pass),
        resets: Vec::new(),
    }
}

/// The state of a cancelled `change_request`, with the gate counter at 1.
fn held() -> FrameState {
    let state = at(
        4,
        &[
            (("write_code", "review_code"), 4),
            (("write_code", "run_gates"), 1),
        ],
    );
    match state.transfer(&implement(), &change_request(1)).unwrap() {
        Guarded::Cancelled { state, .. } => state,
        ahead => panic!("the transfer is cancelled: {ahead:#?}"),
    }
}

#[test]
fn engine_ids_serialise_as_their_text() {
    assert_eq!(
        serde_json::to_value(RunId("r-1".into())).unwrap(),
        json!("r-1")
    );
    assert_eq!(
        serde_json::to_value(FrameId("f-1".into())).unwrap(),
        json!("f-1")
    );
    assert_eq!(
        serde_json::to_value(ResourceId("x-1".into())).unwrap(),
        json!("x-1")
    );
    let back: FrameId = serde_json::from_value(json!("f-1")).unwrap();
    assert_eq!(back, FrameId("f-1".into()));
}

#[test]
fn a_transfer_below_max_resets_raises_and_starts_a_pass() {
    let state = at(
        4,
        &[
            (("write_code", "review_code"), 1),
            (("write_code", "run_gates"), 2),
        ],
    );
    let Guarded::Ahead(after) = state.transfer(&implement(), &change_request(1)).unwrap() else {
        panic!("the transfer goes ahead");
    };
    assert_eq!(after.counters.get(&key("write_code", "run_gates")), 0);
    assert_eq!(after.counters.get(&key("write_code", "review_code")), 2);
    assert_eq!(after.pass(), 2);
    assert_eq!(after.pass_targets, [0]);
    assert_eq!(after.position, 0);
    assert_eq!(after.hold, None);
    // The reset keeps its counter, so the writer stores the zero.
    assert!(
        after
            .counters
            .iter()
            .any(|(k, n)| *k == key("write_code", "run_gates") && n == 0)
    );
}

#[test]
fn a_transfer_at_max_holds_its_resets() {
    let state = at(
        4,
        &[
            (("write_code", "review_code"), 4),
            (("write_code", "run_gates"), 1),
        ],
    );
    let decided = state.transfer(&implement(), &change_request(1)).unwrap();
    let Guarded::Cancelled {
        state: after,
        guarded,
        rounds,
    } = decided
    else {
        panic!("the transfer is cancelled");
    };
    assert_eq!(guarded, name("write_code"));
    assert_eq!(rounds, 1, "the index of the entry in `rounds`");
    assert_eq!(
        after.counters, state.counters,
        "no counter is raised or reset"
    );
    assert_eq!(after.pass(), 1, "no pass is raised");
    assert_eq!(after.position, 4);
    assert_eq!(
        after.hold,
        Some(Hold {
            issuer: place("review_code", 1),
            guarded: name("write_code"),
            rounds: 1,
            resets: vec![key("write_code", "run_gates")],
        })
    );
}

#[test]
fn do_step_applies_the_hold() {
    let state = held();
    let after = state
        .end_exceeded(&implement(), ExceededEnd::DoStep)
        .unwrap();
    assert_eq!(after.counters.get(&key("write_code", "run_gates")), 0);
    assert_eq!(
        after.counters.get(&key("write_code", "review_code")),
        4,
        "no counter is raised"
    );
    assert_eq!(after.pass(), 2);
    assert_eq!(after.pass_targets, [0]);
    assert_eq!(after.position, 0);
    assert_eq!(after.hold, None);
}

#[test]
fn a_hold_without_resets_still_gives_do_step_its_target() {
    let state = at(1, &[(("write_code", "run_gates"), 2)]);
    let Guarded::Cancelled { state, rounds, .. } =
        state.transfer(&implement(), &gate_failure(1)).unwrap()
    else {
        panic!("the transfer is cancelled");
    };
    assert_eq!(rounds, 0);
    let hold = state.hold.clone().expect("a hold without resets");
    assert!(hold.resets.is_empty());
    let after = state
        .end_exceeded(&implement(), ExceededEnd::DoStep)
        .unwrap();
    assert_eq!(after.position, 0);
    assert_eq!(after.pass(), 2);
    assert_eq!(after.counters, state.counters);
    assert_eq!(after.hold, None);
}

#[test]
fn a_reset_not_ranked_below_the_consumed_counter_is_refused() {
    for count in [0, 2] {
        let state = at(1, &[(("write_code", "run_gates"), count)]);
        for reset in [
            key("write_code", "run_gates"),
            key("write_code", "review_code"),
        ] {
            let transfer = Transfer {
                resets: vec![reset.clone()],
                ..gate_failure(1)
            };
            assert_eq!(
                state.transfer(&implement(), &transfer),
                Err(GuardError::ResetNotBelow {
                    reset,
                    consumed: key("write_code", "run_gates"),
                }),
                "count {count}"
            );
        }
    }
}

#[test]
fn the_rules_refuse_what_the_loader_refuses() {
    let state = at(1, &[]);
    let list = implement();
    let unknown_site = Transfer {
        guarded: name("nowhere"),
        ..gate_failure(1)
    };
    assert_eq!(
        state.transfer(&list, &unknown_site),
        Err(GuardError::UnknownSite(name("nowhere")))
    );
    let unknown_issuer = Transfer {
        issuer: place("nowhere", 1),
        ..gate_failure(1)
    };
    assert_eq!(
        state.transfer(&list, &unknown_issuer),
        Err(GuardError::UnknownSite(name("nowhere")))
    );
    let unguarded = Transfer {
        guarded: name("push"),
        ..gate_failure(1)
    };
    assert_eq!(
        state.transfer(&list, &unguarded),
        Err(GuardError::Unguarded {
            guarded: name("push"),
            from: name("run_gates"),
        })
    );
    let unknown_counter = Transfer {
        resets: vec![key("push", "run_gates")],
        ..change_request(1)
    };
    assert_eq!(
        state.transfer(&list, &unknown_counter),
        Err(GuardError::UnknownCounter(key("push", "run_gates")))
    );
    assert_eq!(
        state.end_exceeded(&list, ExceededEnd::DoStep),
        Err(GuardError::NoHold)
    );
}

/// Every end of an `exceeded` chain but `do_step`.
const OTHER_ENDS: [ExceededEnd; 8] = [
    ExceededEnd::Skip,
    ExceededEnd::FallThrough,
    ExceededEnd::SkipTo,
    ExceededEnd::Exit,
    ExceededEnd::Stop,
    ExceededEnd::Rematch,
    ExceededEnd::Status,
    ExceededEnd::CutOff,
];

#[test]
fn every_other_end_drops_the_hold() {
    let state = held();
    for end in OTHER_ENDS {
        let after = state.end_exceeded(&implement(), end).unwrap();
        assert_eq!(after.hold, None, "{end:?}");
        assert_eq!(
            after.counters.get(&key("write_code", "run_gates")),
            1,
            "{end:?} keeps the held counter's value"
        );
        assert_eq!(after.pass(), 1, "{end:?}");
        assert_eq!(after.position, state.position, "{end:?}");
    }
}

/// A call list whose inner `exceeded` chain restarts an outer loop: `a`, `b` and `c` are each
/// guarded from `r`, with the counters `(a, r)`, `(b, r)` and `(c, r)` ranked in that order.
/// `b`'s `exceeded` chain resets `(b, r)` and restarts `a`, another guarded call, under `a`'s own
/// `rounds` entry from the same root `r`.
fn inner_restarts_outer() -> ProgramFrame {
    serde_json::from_value(json!({
        "call": null,
        "sites": [
            { "call": "w", "as": "a", "rounds": [{ "from": "r", "max": 2, "exceeded": ["skip"] }] },
            { "call": "w", "as": "b", "rounds": [{ "from": "r", "max": 1, "exceeded": [
                { "reset": { "call": "b", "rounds": "r" } },
                { "restart": "a" },
            ] }] },
            { "call": "w", "as": "c", "rounds": [{ "from": "r", "max": 1, "exceeded": ["skip"] }] },
            { "call": "w", "as": "r", "outcome": { "done": [
                { "reset": { "call": "c", "rounds": "r" } },
                { "restart": "b" },
            ] } },
        ],
        "counters": [
            { "guarded": "a", "from": "r", "max": 2, "rank": 0 },
            { "guarded": "b", "from": "r", "max": 1, "rank": 1 },
            { "guarded": "c", "from": "r", "max": 1, "rank": 2 },
        ],
    }))
    .unwrap()
}

#[test]
fn a_restart_of_another_call_drops_the_hold() {
    let list = inner_restarts_outer();
    // `r` restarts `b` at its max: the transfer is cancelled, and its reset of `(c, r)`, which
    // stands at 1, is held.
    let start = at(3, &[(("a", "r"), 0), (("b", "r"), 1), (("c", "r"), 1)]);
    let restart_b = Transfer {
        guarded: name("b"),
        issuer: place("r", 1),
        resets: vec![key("c", "r")],
    };
    let Guarded::Cancelled { state: holding, .. } = start.transfer(&list, &restart_b).unwrap()
    else {
        panic!("`(b, r)` is at its max");
    };
    assert_eq!(holding.hold.as_ref().unwrap().resets, [key("c", "r")]);

    // `b`'s `exceeded` chain restarts `a`. The `restart` is written in the chain itself, so no call
    // of it issued the transfer, and the issuer is `r`, the same root.
    let issuer = place("r", 1);
    let restart_a = Transfer {
        guarded: name("a"),
        issuer: issuer.clone(),
        resets: vec![key("b", "r")],
    };

    let Guarded::Ahead(after) = holding.transfer(&list, &restart_a).unwrap() else {
        panic!("`(a, r)` is below its max");
    };
    assert_eq!(after.hold, None);
    assert_eq!(
        after.counters.get(&key("c", "r")),
        1,
        "the held reset is dropped"
    );
    assert_eq!(
        after.counters.get(&key("b", "r")),
        0,
        "the new chain's reset applies"
    );
    assert_eq!(after.counters.get(&key("a", "r")), 1);
    assert_eq!(after.pass(), 2);
    assert_eq!(after.position, 0);

    let mut exhausted = holding.clone();
    exhausted.counters.set(key("a", "r"), 2);
    let Guarded::Cancelled {
        state: after,
        guarded,
        rounds,
    } = exhausted.transfer(&list, &restart_a).unwrap()
    else {
        panic!("`(a, r)` is at its max");
    };
    assert_eq!((guarded, rounds), (name("a"), 0));
    assert_eq!(
        after.hold,
        Some(Hold {
            issuer,
            guarded: name("a"),
            rounds: 0,
            resets: vec![key("b", "r")],
        }),
        "the new chain's resets only"
    );
    assert_eq!(
        after.counters, exhausted.counters,
        "the dropped reset keeps `(c, r)` at 1"
    );
    assert_eq!(after.pass(), 1);
}

#[test]
fn an_end_without_a_hold_changes_nothing() {
    let state = at(
        2,
        &[
            (("write_code", "review_code"), 3),
            (("write_code", "run_gates"), 1),
        ],
    )
    .next_pass(1);
    for end in OTHER_ENDS {
        assert_eq!(
            state.end_exceeded(&implement(), end).unwrap(),
            state,
            "{end:?}"
        );
    }
}

#[test]
fn next_pass_records_its_target() {
    let state = FrameState::entered().next_pass(3).next_pass(1);
    assert_eq!(state.pass(), 3);
    assert_eq!(state.pass_targets, [3, 1]);
    assert_eq!(state.position, 1);
}

fn frame_id(text: &str) -> FrameId {
    FrameId(text.to_owned())
}

fn revision_key(frame: &str, site: &str, pass: u32, output: &str) -> RevisionKey {
    RevisionKey {
        frame: frame_id(frame),
        place: place(site, pass),
        path: CallPath::parse(&format!("p/{site}")).unwrap(),
        output: name(output),
    }
}

fn result(end: ResultEnd, late: bool) -> RecordedResult {
    RecordedResult {
        frame: frame_id("f-root"),
        place: place("review_code", 2),
        path: CallPath::parse("p/review_code").unwrap(),
        end,
        read: vec![RevisionRef {
            run: RunId("r-0".into()),
            key: revision_key("f-old", "write_code", 1, "handoff"),
        }],
        produced: vec![revision_key("f-root", "review_code", 2, "findings")],
        made: vec![ResourceId("x-1".into())],
        facts: vec![
            ReportedFact::Pushed(RevId("a".repeat(40))),
            ReportedFact::MergeCommitted,
            ReportedFact::Escalated(JobId("j-esc".into())),
        ],
        late,
    }
}

fn provided_absent(run: Option<RunId>) -> Cause {
    Cause::ProvidedAbsent {
        provider: name("previous_run"),
        run,
        reference: CrossRunRef::parse("plan:plan").unwrap(),
    }
}

/// A run state with a hold, a raised and a reset counter, a closing value, an unknown
/// interaction, a late suspended result, two `failed` results whose causes name a run and none,
/// and a previous run.
fn whole_state() -> RunState {
    let mut root = held();
    root.counters.set(key("write_code", "run_gates"), 0);
    let revision = Revision {
        key: revision_key("f-root", "write_code", 1, "handoff"),
        kind: name("handoff"),
        sha256: Sha256("b".repeat(64)),
        validity: Validity::Valid,
    };
    let nested = Frame {
        id: frame_id("f-seq"),
        path: CallPath::parse("p/implement").unwrap(),
        entered_by: Some(EnteredBy {
            parent: frame_id("f-root"),
            place: place("implement", 1),
        }),
        state: FrameState {
            status: FrameStatus::Abandoned,
            ..FrameState::entered()
        },
    };
    let failed = |run| {
        result(
            ResultEnd::Status {
                status: StatusKey::Failed,
                cause: Some(provided_absent(run)),
            },
            false,
        )
    };
    RunState {
        run: RunId("r-1".into()),
        closing: Some(Closing {
            ending: RunEnding::Exit(Outcome::parse("done").unwrap()),
            heir: Some(Owner::Interaction(JobId("j-esc".into()))),
            worktree_lost: false,
        }),
        frames: vec![
            Frame {
                id: frame_id("f-root"),
                path: CallPath::parse("p").unwrap(),
                entered_by: None,
                state: root,
            },
            nested,
        ],
        revisions: vec![revision.clone()],
        resources: vec![
            Resource {
                id: ResourceId("x-1".into()),
                effect: "open_draft_pr".into(),
                resource: json!({ "number": 7 }),
                owner: Owner::Frame(frame_id("f-root")),
            },
            Resource {
                id: ResourceId("x-2".into()),
                effect: "assign".into(),
                resource: json!(["someone"]),
                owner: Owner::WorkItem,
            },
        ],
        results: vec![
            result(ResultEnd::Outcome(Outcome::parse("done").unwrap()), false),
            result(ResultEnd::Suspended, true),
            result(ResultEnd::LostAttempt, false),
            failed(Some(RunId("r-0".into()))),
            failed(None),
        ],
        jobs: vec![
            LiveJob {
                id: JobId("j-call".into()),
                leased: true,
                work: LiveWork::Call {
                    frame: frame_id("f-root"),
                    place: place("push", 2),
                    late: true,
                    assessment: false,
                    timeouts: Vec::new(),
                    timed_out: false,
                },
                cause: None,
                blocks: vec![JobId("j-release".into())],
            },
            LiveJob {
                id: JobId("j-unknown".into()),
                leased: false,
                work: LiveWork::Interaction(None),
                cause: None,
                blocks: vec![JobId("j-call".into())],
            },
            LiveJob {
                id: JobId("j-esc".into()),
                leased: false,
                work: LiveWork::Interaction(Some(InteractionKind::Escalation)),
                cause: None,
                blocks: vec![JobId("j-release".into())],
            },
            LiveJob {
                id: JobId("j-release".into()),
                leased: false,
                work: LiveWork::Release,
                cause: None,
                blocks: Vec::new(),
            },
        ],
        previous: Some(PreviousRun {
            run: RunId("r-0".into()),
            frames: Vec::new(),
            revisions: vec![Revision {
                validity: Validity::Invalidated,
                ..revision
            }],
            results: vec![result(ResultEnd::Suspended, true)],
        }),
    }
}

#[test]
fn a_whole_run_state_reads_back_equal() {
    let state = whole_state();
    assert!(state.frames[0].state.hold.is_some());
    let text = serde_json::to_string(&state).unwrap();
    let back: RunState = serde_json::from_str(&text).unwrap();
    assert_eq!(back, state);
    assert_eq!(serde_json::to_string(&back).unwrap(), text);
    // The rules give the same answers on the state read back.
    let root = &back.frames[0].state;
    assert_eq!(
        root.end_exceeded(&implement(), ExceededEnd::DoStep),
        state.frames[0]
            .state
            .end_exceeded(&implement(), ExceededEnd::DoStep)
    );
}

#[test]
fn a_lost_worktree_and_the_cancel_paths_job_read_back_equal() {
    let mut state = whole_state();
    state.closing = Some(Closing {
        ending: RunEnding::Stopped,
        heir: None,
        worktree_lost: true,
    });
    state.jobs.push(LiveJob {
        id: JobId("j-cancel".into()),
        leased: false,
        work: LiveWork::CancelPath,
        cause: None,
        blocks: vec![JobId("j-release".into())],
    });
    let value = serde_json::to_value(&state).unwrap();
    assert_eq!(value["closing"]["worktree_lost"], json!(true));
    assert_eq!(value["jobs"][4]["work"], json!("cancel_path"));
    let back: RunState = serde_json::from_value(value).unwrap();
    assert_eq!(back, state);

    // A closing value stored without the key reads as a kept worktree, and is written without it.
    let value = serde_json::to_value(whole_state()).unwrap();
    assert!(value["closing"].get("worktree_lost").is_none());
    let back: RunState = serde_json::from_value(value).unwrap();
    assert!(!back.closing.unwrap().worktree_lost);
}

#[test]
fn counters_are_written_as_a_list() {
    let state = at(
        0,
        &[
            (("write_code", "run_gates"), 1),
            (("write_code", "review_code"), 0),
        ],
    );
    assert_eq!(
        serde_json::to_value(&state.counters).unwrap(),
        json!([
            { "guarded": "write_code", "from": "review_code", "count": 0 },
            { "guarded": "write_code", "from": "run_gates", "count": 1 },
        ])
    );
}

#[test]
fn a_repeated_counter_is_refused() {
    let entries = json!([
        { "guarded": "write_code", "from": "run_gates", "count": 1 },
        { "guarded": "write_code", "from": "run_gates", "count": 2 },
    ]);
    assert!(serde_json::from_value::<Counters>(entries).is_err());
    assert!(
        Counters::from_entries([
            (key("write_code", "run_gates"), 1),
            (key("write_code", "run_gates"), 1)
        ])
        .is_err()
    );
}

/// `value` with `false` written at `pointer`.
fn edited(mut value: Value, pointer: &str) -> Value {
    *value
        .pointer_mut(pointer)
        .unwrap_or_else(|| panic!("{pointer}")) = json!(false);
    value
}

#[test]
fn a_suspended_result_that_is_not_late_is_refused() {
    let value = serde_json::to_value(whole_state()).unwrap();
    assert_eq!(value["results"][1]["end"], json!("suspended"));
    let refused = edited(value.clone(), "/results/1/late");
    assert!(serde_json::from_value::<RunState>(refused).is_err());
    let refused = edited(value, "/previous/results/0/late");
    assert!(serde_json::from_value::<RunState>(refused).is_err());
}

#[test]
fn a_call_job_without_its_late_or_assessment_mark_is_refused() {
    let value = serde_json::to_value(whole_state()).unwrap();
    let call = &value["jobs"][0]["work"]["call"];
    assert_eq!(call["late"], json!(true));
    assert_eq!(call["assessment"], json!(false));
    for key in ["late", "assessment"] {
        let mut refused = value.clone();
        refused["jobs"][0]["work"]["call"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(
            serde_json::from_value::<RunState>(refused).is_err(),
            "{key}"
        );
    }
}

#[test]
fn an_unknown_key_is_refused() {
    let mut value = serde_json::to_value(whole_state()).unwrap();
    let mut status = serde_json::to_value(whole_state()).unwrap();
    assert_eq!(
        status["results"][3]["end"]["status"]["status"],
        json!("failed")
    );
    status["results"][3]["end"]["status"]["extra"] = json!(1);
    assert!(serde_json::from_value::<RunState>(status).is_err());
    let end = json!({ "status": { "status": "failed", "cause": null, "extra": 1 } });
    assert!(serde_json::from_value::<ResultEnd>(end).is_err());
    value["frames"][0]["state"]["extra"] = json!(1);
    assert!(serde_json::from_value::<RunState>(value).is_err());
}

#[test]
fn an_unknown_interaction_keeps_the_job_it_blocks() {
    let job = LiveJob {
        id: JobId("j-question".into()),
        leased: false,
        work: LiveWork::Interaction(None),
        cause: None,
        blocks: vec![JobId("j-call".into())],
    };
    let value = serde_json::to_value(&job).unwrap();
    let back: LiveJob = serde_json::from_value(value).unwrap();
    assert_eq!(back, job);
    assert_eq!(back.work, LiveWork::Interaction(None));
    assert_eq!(back.blocks, [JobId("j-call".into())]);
}

#[test]
fn a_planned_revision_holds_the_review_facts() {
    let revision = Revision {
        key: revision_key("f-root", "review_code", 2, "findings"),
        kind: name("review_result"),
        sha256: Sha256("c".repeat(64)),
        validity: Validity::Valid,
    };
    let review = RevisionRef {
        run: RunId("r-1".into()),
        key: revision_key("f-root", "review_code", 1, "findings"),
    };
    let produced = |at_review_cap, judged, responds_to| PlannedRevision {
        revision: revision.clone(),
        source: RevisionSource::Produced {
            at_review_cap,
            judged,
            responds_to,
        },
    };
    let none = produced(false, Judged::Nothing, None);
    let RevisionSource::Produced {
        at_review_cap,
        judged,
        responds_to,
    } = &none.source
    else {
        panic!("produced");
    };
    assert!(!at_review_cap);
    assert_eq!(*judged, Judged::Nothing);
    assert_eq!(*responds_to, None);

    for judged in [
        Judged::Artefact {
            kind: name("plan"),
            sha256: Sha256("d".repeat(64)),
        },
        Judged::PrDiff,
        Judged::PrDelta,
        Judged::AsReferred,
    ] {
        let planned = produced(false, judged.clone(), Some(review.clone()));
        assert!(matches!(
            &planned.source,
            RevisionSource::Produced { judged: j, responds_to: Some(r), .. }
                if *j == judged && *r == review
        ));
    }

    let capped = produced(true, Judged::PrDiff, None);
    assert!(matches!(
        capped.source,
        RevisionSource::Produced {
            at_review_cap: true,
            ..
        }
    ));

    let copy = PlannedRevision {
        revision,
        source: RevisionSource::Copy { of: review.clone() },
    };
    assert_eq!(copy.source, RevisionSource::Copy { of: review });
}

#[test]
fn two_keys_that_differ_only_in_place_differ() {
    let before = revision_key("f-root", "push", 1, "handoff");
    let mut after = before.clone();
    after.place.steps.push(PlaceStep {
        chain: PlaceChain::SiteBefore,
        index: 0,
    });
    assert_ne!(before, after);
    let before = RevisionRef {
        run: RunId("r-1".into()),
        key: before,
    };
    let after = RevisionRef {
        run: RunId("r-1".into()),
        key: after,
    };
    assert_ne!(before, after);
    assert_ne!(
        serde_json::to_value(&before).unwrap(),
        serde_json::to_value(&after).unwrap()
    );
}

#[test]
fn the_pass_of_a_key_is_that_of_its_place() {
    let key = revision_key("f-root", "write_code", 3, "handoff");
    assert_eq!(key.pass(), 3);
    assert_eq!(key.pass(), key.place.pass);
}
