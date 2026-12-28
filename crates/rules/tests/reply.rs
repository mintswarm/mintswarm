//! The text form of a reply reads into the same reply as the structured form, or into every fault
//! with its line.

#![cfg(test)]

use mintswarm_domain::interaction::reply::{Reply, ReplyEntry};
use mintswarm_rules::reply::{TextFault, TextFaultKind, read};

fn answer(set: u64, question: &str, labels: &[&str], text: Option<&str>) -> ReplyEntry {
    ReplyEntry::Answer {
        set,
        question: question.to_owned(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        text: text.map(str::to_owned),
    }
}

fn reads(text: &str) -> Reply {
    read(text).unwrap_or_else(|faults| panic!("{text:?} reads: {faults:?}"))
}

#[test]
fn text_alone_is_the_message() {
    assert_eq!(
        reads("\nPlease look at the tests too.\nThey are slow.\n\n"),
        Reply {
            entries: Vec::new(),
            message: Some("Please look at the tests too.\nThey are slow.".to_owned()),
            run: None,
        }
    );
}

#[test]
fn a_choice_head_line_gives_its_labels_and_the_notes_below_it() {
    let text = "Go on, please.\n\ns1/q1: Keep accepting them; \"Refuse them\"\nOld rounds matter.\n\
                s1/q2: Option b\n";
    assert_eq!(
        reads(text),
        Reply {
            entries: vec![
                answer(
                    1,
                    "q1",
                    &["Keep accepting them", "\"Refuse them\""],
                    Some("Old rounds matter.")
                ),
                answer(1, "q2", &["Option b"], None),
            ],
            message: Some("Go on, please.".to_owned()),
            run: None,
        }
    );
}

#[test]
fn an_open_answer_is_the_text_below_its_empty_head_line() {
    assert_eq!(
        reads("s2/q3:\nUse the blob store.\nIt is content-addressed.\n"),
        Reply {
            entries: vec![answer(
                2,
                "q3",
                &[],
                Some("Use the blob store.\nIt is content-addressed.")
            )],
            ..Reply::default()
        }
    );
}

#[test]
fn investigate_ends_a_set_with_the_text_below_it() {
    assert_eq!(
        reads("s1: investigate\nCheck the lock order first.\ns2:   investigate  \n"),
        Reply {
            entries: vec![
                ReplyEntry::Investigate {
                    set: 1,
                    text: Some("Check the lock order first.".to_owned()),
                },
                ReplyEntry::Investigate { set: 2, text: None },
            ],
            ..Reply::default()
        }
    );
}

#[test]
fn every_fault_is_listed_with_its_line_and_no_reply_is_given() {
    let text = "A message.\n\
                s0/q1: a\n\
                s1/q1: a;;b\n\
                s1/q2: a\n\
                s1/q2: b\n\
                s3: go on\n\
                s4/q 1: x\n\
                s4/q1: ok\n";
    let fault = |line, kind| TextFault { line, kind };
    assert_eq!(
        read(text),
        Err(vec![
            fault(2, TextFaultKind::MalformedReference),
            fault(3, TextFaultKind::EmptyLabel),
            fault(5, TextFaultKind::RepeatedHead),
            fault(6, TextFaultKind::SetHeadNotInvestigate),
        ])
    );
    assert_eq!(
        read("s1/q1: a;\n"),
        Err(vec![fault(1, TextFaultKind::EmptyLabel)])
    );
    assert_eq!(TextFaultKind::EmptyLabel.name(), "EMPTY_LABEL");
}

#[test]
fn a_line_that_only_looks_like_a_head_is_text() {
    assert_eq!(
        reads("see: the plan\nso: what\n"),
        Reply {
            message: Some("see: the plan\nso: what".to_owned()),
            ..Reply::default()
        }
    );
}
