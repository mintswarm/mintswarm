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
fn only_held_has_a_name() {
    assert_eq!(AnswerRefusal::Held.name(), Some("INTERACTION_HELD"));
    let answered = AnswerRefusal::AlreadyAnswered {
        at: at(),
        identity: None,
        login: None,
        client: None,
    };
    let withdrawn = AnswerRefusal::Ended {
        ending: InteractionEnding::Withdrawn,
        reason: None,
        at: at(),
    };
    for refusal in [
        AnswerRefusal::NotFound,
        AnswerRefusal::Blocked,
        answered,
        withdrawn,
    ] {
        assert_eq!(refusal.name(), None, "{refusal:?}");
    }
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
