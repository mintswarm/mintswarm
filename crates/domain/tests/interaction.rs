//! The stored names of an interaction's endings and of what asked for it, and what an answer gets.

#![cfg(test)]

use std::time::{Duration, SystemTime};

use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::IdentityId;
use mintswarm_domain::interaction::question_set::{
    Decision, Role, SetQuestion, decide, question_reference, set_reference,
};
use mintswarm_domain::interaction::{
    AnswerRefusal, Answerer, AskKind, FoundInteraction, InteractionEnding, RecordedEnding,
    answerable,
};
use mintswarm_domain::ownership::Client;

#[test]
fn every_ending_round_trips_by_its_name() {
    let names: Vec<&str> = InteractionEnding::ALL.iter().map(|e| e.as_str()).collect();
    assert_eq!(
        names,
        ["answered", "deadline", "observed", "closed", "withdrawn"]
    );
    for &ending in InteractionEnding::ALL {
        assert_eq!(InteractionEnding::parse(ending.as_str()), Some(ending));
    }
    for unknown in ["", "Answered", "open"] {
        assert_eq!(InteractionEnding::parse(unknown), None, "{unknown:?}");
    }
}

#[test]
fn only_the_endings_nobody_acted_on_need_a_reason() {
    let needing: Vec<InteractionEnding> = InteractionEnding::ALL
        .iter()
        .copied()
        .filter(|ending| ending.needs_reason())
        .collect();
    assert_eq!(
        needing,
        [InteractionEnding::Deadline, InteractionEnding::Withdrawn]
    );
}

#[test]
fn a_deletion_reason_is_an_ending() {
    for (reason, ending) in [
        (DeletionReason::Deadline, InteractionEnding::Deadline),
        (DeletionReason::Withdrawn, InteractionEnding::Withdrawn),
    ] {
        assert_eq!(InteractionEnding::from(reason), ending);
    }
}

#[test]
fn every_ask_kind_round_trips_by_its_name() {
    let names: Vec<&str> = AskKind::ALL.iter().map(|kind| kind.as_str()).collect();
    assert_eq!(names, ["question_set", "permission"]);
    for &kind in AskKind::ALL {
        assert_eq!(AskKind::parse(kind.as_str()), Some(kind));
    }
    for unknown in ["", "questions", "QUESTION_SET"] {
        assert_eq!(AskKind::parse(unknown), None, "{unknown:?}");
    }
}

fn at() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// An interaction that ended at [`at`] with `ending` and `reason`, and by nobody.
fn ended(ending: InteractionEnding, reason: Option<&str>) -> RecordedEnding {
    RecordedEnding {
        ending,
        at: at(),
        reason: reason.map(str::to_owned),
        identity: None,
        login: None,
        client: None,
    }
}

#[test]
fn only_an_open_interaction_that_is_neither_held_nor_blocked_is_answerable() {
    let open = |held, blocked| answerable(Some(FoundInteraction::Open { held, blocked }));
    assert_eq!(open(false, false), Ok(()));
    assert_eq!(open(false, true), Err(AnswerRefusal::Blocked));
    assert_eq!(open(true, false), Err(AnswerRefusal::Held));
    assert_eq!(open(true, true), Err(AnswerRefusal::Held));
    assert_eq!(answerable(None), Err(AnswerRefusal::NotFound));
}

#[test]
fn a_later_answer_is_told_of_the_first() {
    let identity = Some(IdentityId("identity-1".to_owned()));
    let login = Some("ann".to_owned());
    for (identity, login) in [
        (identity.clone(), None),
        (None, login.clone()),
        (identity, login),
        (None, None),
    ] {
        let first = RecordedEnding {
            identity: identity.clone(),
            login: login.clone(),
            client: Some(Client::Ui),
            ..ended(InteractionEnding::Answered, None)
        };
        assert_eq!(
            answerable(Some(FoundInteraction::Ended(first))),
            Err(AnswerRefusal::AlreadyAnswered {
                at: at(),
                identity,
                login,
                client: Some(Client::Ui),
            })
        );
    }
}

#[test]
fn an_answer_is_told_of_any_other_ending() {
    for (ending, reason) in [
        (InteractionEnding::Deadline, Some("nobody answered")),
        (InteractionEnding::Withdrawn, Some("the job has ended")),
        (InteractionEnding::Observed, None),
        (InteractionEnding::Closed, None),
    ] {
        assert_eq!(
            answerable(Some(FoundInteraction::Ended(ended(ending, reason)))),
            Err(AnswerRefusal::Ended {
                ending,
                reason: reason.map(str::to_owned),
                at: at(),
            })
        );
    }
}

#[test]
fn every_refusal_but_not_found_has_a_name() {
    let answered = AnswerRefusal::AlreadyAnswered {
        at: at(),
        identity: None,
        login: None,
        client: None,
    };
    let ended = |ending| AnswerRefusal::Ended {
        ending,
        reason: None,
        at: at(),
    };
    for (refusal, name) in [
        (AnswerRefusal::Held, "INTERACTION_HELD"),
        (AnswerRefusal::Blocked, "NOT_ANSWERABLE"),
        (answered, "ALREADY_RESOLVED"),
        (ended(InteractionEnding::Answered), "ALREADY_RESOLVED"),
        (ended(InteractionEnding::Deadline), "ALREADY_RESOLVED"),
        (ended(InteractionEnding::Observed), "ALREADY_RESOLVED"),
        (ended(InteractionEnding::Withdrawn), "INTERACTION_WITHDRAWN"),
        (ended(InteractionEnding::Closed), "INTERACTION_WITHDRAWN"),
        (AnswerRefusal::StaleSubject, "STALE_SUBJECT"),
        (AnswerRefusal::NotPermitted, "NOT_PERMITTED"),
        (
            AnswerRefusal::NotOffered {
                offered: Vec::new(),
            },
            "OUTCOME_NOT_OFFERED",
        ),
        (
            AnswerRefusal::TextNotTaken { without_text: true },
            "TEXT_NOT_TAKEN",
        ),
        (
            AnswerRefusal::TextNotTaken {
                without_text: false,
            },
            "TEXT_NOT_TAKEN",
        ),
        (AnswerRefusal::TextRequired, "TEXT_REQUIRED"),
    ] {
        assert_eq!(refusal.name(), Some(name), "{refusal:?}");
    }
    assert_eq!(AnswerRefusal::NotFound.name(), None);
}

#[test]
fn text_not_taken_says_whether_the_outcome_needs_the_text() {
    let without = AnswerRefusal::TextNotTaken { without_text: true }
        .explanation()
        .expect("an explanation");
    assert!(without.contains("reach no stage"), "{without}");
    assert!(without.contains("can be given without it"), "{without}");
    let needed = AnswerRefusal::TextNotTaken {
        without_text: false,
    }
    .explanation()
    .expect("an explanation");
    assert!(needed.contains("reach no stage"), "{needed}");
    assert!(needed.contains("nothing without it"), "{needed}");
    assert_eq!(AnswerRefusal::TextRequired.explanation(), None);
    assert_eq!(AnswerRefusal::Blocked.explanation(), None);
    assert_eq!(AnswerRefusal::NotPermitted.explanation(), None);
}

#[test]
fn an_answerer_gives_what_names_them() {
    let identity = IdentityId("identity-1".to_owned());
    let login = "ann".to_owned();
    for (answerer, parts) in [
        (
            Answerer::Identity {
                identity: identity.clone(),
                client: Client::Ui,
            },
            (Some(identity.clone()), None, Client::Ui),
        ),
        (
            Answerer::Login {
                login: login.clone(),
                client: Client::Tracker,
            },
            (None, Some(login.clone()), Client::Tracker),
        ),
        (
            Answerer::Linked {
                identity: identity.clone(),
                login: login.clone(),
                client: Client::Cli,
            },
            (Some(identity), Some(login), Client::Cli),
        ),
    ] {
        assert_eq!(answerer.into_parts(), parts);
    }
}

/// A set question `id` of `role`.
fn set_question(id: &str, role: Role) -> SetQuestion {
    SetQuestion {
        id: id.to_owned(),
        role,
    }
}

/// A set of a must-decide, a recommended question and two assumptions, in mixed order.
fn mixed_set() -> Vec<SetQuestion> {
    vec![
        set_question("q1", Role::Blocking),
        set_question("q2", Role::Assumption),
        set_question("q3", Role::Blocking),
        set_question("q4", Role::Assumption),
    ]
}

#[test]
fn a_replay_comes_before_the_violations() {
    assert_eq!(decide(true, true, &mixed_set()), Decision::Replay);
    assert_eq!(decide(true, false, &mixed_set()), Decision::Replay);
    assert!(!Decision::Replay.blocks());
}

#[test]
fn violations_refuse_the_set() {
    assert_eq!(decide(false, true, &mixed_set()), Decision::Violations);
    assert!(!Decision::Violations.blocks());
}

#[test]
fn a_set_opens_its_blocking_questions_together_and_each_assumption_alone() {
    let decision = decide(false, false, &mixed_set());
    assert_eq!(
        decision,
        Decision::Open {
            blocking: vec!["q1".to_owned(), "q3".to_owned()],
            assumptions: vec!["q2".to_owned(), "q4".to_owned()],
        }
    );
    assert!(decision.blocks());
}

#[test]
fn a_set_of_assumptions_alone_blocks_nothing() {
    let decision = decide(
        false,
        false,
        &[
            set_question("q1", Role::Assumption),
            set_question("q2", Role::Assumption),
        ],
    );
    assert_eq!(
        decision,
        Decision::Open {
            blocking: Vec::new(),
            assumptions: vec!["q1".to_owned(), "q2".to_owned()],
        }
    );
    assert!(!decision.blocks());
}

#[test]
fn short_references_name_the_set_and_its_questions() {
    assert_eq!(set_reference(3), "s3");
    assert_eq!(question_reference(&set_reference(3), "q1"), "s3/q1");
}

mod reply {
    use mintswarm_domain::ids::RunId;
    use mintswarm_domain::interaction::reply::{
        FaultKind, Reference, Reply, ReplyEntry, ReplyFault, RunEnded, Source, default_run,
        message_run, structure_faults, trim,
    };

    fn answer(set: u64, question: &str, labels: &[&str]) -> ReplyEntry {
        ReplyEntry::Answer {
            set,
            question: question.to_owned(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            text: None,
        }
    }

    fn run(id: &str) -> RunId {
        RunId(id.to_owned())
    }

    #[test]
    fn a_reference_round_trips_through_its_text() {
        for (text, reference) in [
            ("s1", Reference::Set(1)),
            ("s12", Reference::Set(12)),
            ("s3/q1", Reference::Question(3, "q1".to_owned())),
            ("s3/my_q-2", Reference::Question(3, "my_q-2".to_owned())),
        ] {
            assert_eq!(Reference::parse(text), Ok(reference.clone()), "{text}");
            assert_eq!(reference.to_string(), text);
        }
    }

    #[test]
    fn a_bad_reference_is_refused() {
        for text in [
            "", "s", "s0", "s01", "q1", "S1", "s1/", "s1/q 1", "s1/q1/x", "sx/q1", " s1", "s-1",
        ] {
            assert!(Reference::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn every_fault_has_its_own_name() {
        let names: Vec<&str> = FaultKind::ALL.iter().map(|kind| kind.name()).collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "{names:?}");
        assert!(names.contains(&"UNKNOWN_LABEL"));
        assert!(names.contains(&"TOO_MANY_OPTIONS"));
        assert_eq!(Source::Person.as_str(), "person");
        assert_eq!(Source::Recommendation.as_str(), "recommendation");
    }

    #[test]
    fn the_structure_faults_need_no_question() {
        assert_eq!(
            structure_faults(&Reply::default()),
            [ReplyFault {
                reference: None,
                kind: FaultKind::EmptyReply
            }]
        );
        let reply = Reply {
            entries: vec![
                answer(1, "q1", &["a"]),
                answer(1, "q1", &["b"]),
                ReplyEntry::Investigate { set: 1, text: None },
                ReplyEntry::Investigate { set: 2, text: None },
            ],
            ..Reply::default()
        };
        assert_eq!(
            structure_faults(&reply),
            [
                ReplyFault::at(
                    Reference::Question(1, "q1".to_owned()),
                    FaultKind::RepeatedEntry
                ),
                ReplyFault::at(Reference::Set(1), FaultKind::InvestigateWithAnswers),
            ]
        );
        let message = Reply {
            message: Some("Go on.".to_owned()),
            ..Reply::default()
        };
        assert_eq!(structure_faults(&message), []);
    }

    #[test]
    fn a_blank_message_counts_as_none() {
        for blank in ["", "  ", "\n\t"] {
            let reply = Reply {
                message: Some(blank.to_owned()),
                ..Reply::default()
            };
            assert_eq!(reply.message_text(), None, "{blank:?}");
            assert_eq!(
                structure_faults(&reply),
                [ReplyFault {
                    reference: None,
                    kind: FaultKind::EmptyReply
                }],
                "{blank:?}"
            );
            let draft = Reply {
                entries: vec![answer(1, "q1", &["a"])],
                message: Some("Kept.".to_owned()),
                run: None,
            };
            let sent = Reply {
                entries: vec![answer(1, "q1", &["a"])],
                message: Some(blank.to_owned()),
                run: None,
            };
            assert_eq!(
                trim(&draft, &sent),
                Some(Reply {
                    message: Some("Kept.".to_owned()),
                    ..Reply::default()
                }),
                "a blank message sends none: {blank:?}"
            );
        }
        let message = Reply {
            message: Some(" Go on. ".to_owned()),
            ..Reply::default()
        };
        assert_eq!(message.message_text(), Some(" Go on. "));
    }

    #[test]
    fn a_named_live_run_takes_the_message() {
        let live = [run("a"), run("b")];
        assert_eq!(
            message_run(Some(&run("b")), &live, &[Some(run("a"))]),
            Ok(Some(run("b")))
        );
    }

    #[test]
    fn a_named_ended_run_is_refused_with_the_live_runs() {
        let live = [run("a"), run("b")];
        assert_eq!(
            message_run(Some(&run("gone")), &live, &[]),
            Err(RunEnded {
                live: live.to_vec()
            })
        );
        assert_eq!(
            message_run(Some(&run("gone")), &[], &[]),
            Err(RunEnded { live: Vec::new() })
        );
    }

    #[test]
    fn entries_of_one_run_take_their_message_to_it() {
        let live = [run("a"), run("b")];
        assert_eq!(
            message_run(None, &live, &[Some(run("b")), Some(run("b"))]),
            Ok(Some(run("b")))
        );
    }

    #[test]
    fn entries_of_different_runs_fall_to_the_first_admitted_live_run() {
        let live = [run("a"), run("b")];
        for entries in [
            vec![Some(run("b")), Some(run("a"))],
            vec![Some(run("b")), None],
            vec![None],
            vec![Some(run("gone"))],
            vec![],
        ] {
            assert_eq!(
                message_run(None, &live, &entries),
                Ok(Some(run("a"))),
                "{entries:?}"
            );
        }
    }

    #[test]
    fn with_no_live_run_a_message_is_for_none() {
        assert_eq!(message_run::<RunId>(None, &[], &[None]), Ok(None));
    }

    #[test]
    fn the_default_run_is_the_first_admitted_live_run() {
        let live = [run("a"), run("b")];
        assert_eq!(default_run(&live), Some(&run("a")));
        assert_eq!(default_run(&live[1..]), Some(&run("b")));
    }

    #[test]
    fn an_item_with_no_live_run_has_no_default_run() {
        assert_eq!(default_run::<RunId>(&[]), None);
    }

    #[test]
    fn trim_keeps_the_unsent_entries_and_drops_an_emptied_draft() {
        let draft = Reply {
            entries: vec![answer(1, "q1", &["a"]), answer(2, "q1", &["b"])],
            message: Some("Note.".to_owned()),
            run: Some(run("a")),
        };
        let sent = Reply {
            entries: vec![answer(1, "q1", &["c"])],
            message: Some("Other.".to_owned()),
            run: None,
        };
        assert_eq!(
            trim(&draft, &sent),
            Some(Reply {
                entries: vec![answer(2, "q1", &["b"])],
                message: None,
                run: None,
            })
        );
        let entries_only = Reply {
            entries: vec![answer(2, "q1", &[])],
            ..Reply::default()
        };
        assert_eq!(
            trim(&draft, &entries_only),
            Some(Reply {
                entries: vec![answer(1, "q1", &["a"])],
                ..draft.clone()
            })
        );
        let everything = Reply {
            entries: vec![answer(1, "q1", &[]), answer(2, "q1", &[])],
            message: Some("All.".to_owned()),
            run: None,
        };
        assert_eq!(trim(&draft, &everything), None);
    }

    #[test]
    fn a_reply_reads_back_from_its_json() {
        let reply = Reply {
            entries: vec![
                ReplyEntry::Answer {
                    set: 1,
                    question: "q1".to_owned(),
                    labels: vec!["Option a".to_owned()],
                    text: Some("Because.".to_owned()),
                },
                ReplyEntry::Investigate { set: 2, text: None },
            ],
            message: Some("Hi.".to_owned()),
            run: Some(run("r")),
        };
        let json = serde_json::to_value(&reply).expect("a reply serialises");
        assert_eq!(
            serde_json::from_value::<Reply>(json).expect("and reads back"),
            reply
        );
    }
}
