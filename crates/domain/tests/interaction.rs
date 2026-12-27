//! The stored names of an interaction's endings and of what asked for it, and what an answer gets.

#![cfg(test)]

use std::time::{Duration, SystemTime};

use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::IdentityId;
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
