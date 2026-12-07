//! The command reader, its hints, the Commands section and the package reader, with the parsing
//! cases of `.mintswarm/dogfood/github/watch-plan-approvals.py`'s `command_of` translated to the
//! `approve`, `reject` and `help` words.

use std::fs;
use std::path::Path;

use mintswarm_config::Stage;
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::records::{DecisionRecord, FloorRecord};
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{
    BINDINGS_CLOSE, BINDINGS_OPEN, BindingEntry, BindingsError, Command, Hint, PackageKind,
    PackageRead, Reading, binding_list, bindings, package, read,
};
use mintswarm_rules::render::approval::{Assessed, Package, approval_package};
use mintswarm_rules::render::commands;
use serde_json::Value;

fn command(body: &str) -> Option<(Command, String)> {
    match read(body) {
        Some(Reading::Command { command, note, .. }) => Some((command, note)),
        _ => None,
    }
}

/// The command and target of a full command line.
fn target(body: &str) -> Option<(Command, Option<Stage>)> {
    match read(body) {
        Some(Reading::Command {
            command, target, ..
        }) => Some((command, target)),
        _ => None,
    }
}

/// The command word and hint of a partial reading.
fn partial(body: &str) -> Option<(Command, Option<Hint>)> {
    match read(body) {
        Some(Reading::Partial { command, hint, .. }) => Some((command, hint)),
        _ => None,
    }
}

fn hint(body: &str) -> Option<Hint> {
    match read(body) {
        Some(Reading::Hint(hint)) => Some(hint),
        _ => None,
    }
}

#[test]
fn command_lines_parse_with_their_note() {
    let cases = [
        ("Approve", Command::Approve),
        ("APPROVE", Command::Approve),
        ("reject", Command::Reject),
        ("help", Command::Help),
    ];
    for (word, expected) in cases {
        let body = format!("\r\nLooks good.\r\n  \t{word} \t\r\nShip it.\r\n\r\n");
        assert_eq!(
            command(&body),
            Some((expected, "Looks good.\nShip it.".to_owned())),
            "{word:?}"
        );
    }
}

#[test]
fn a_command_with_a_crlf_note() {
    assert_eq!(
        command("approve \r\nlooks good"),
        Some((Command::Approve, "looks good".to_owned()))
    );
    assert_eq!(command("help"), Some((Command::Help, String::new())));
}

#[test]
fn the_note_keeps_its_inner_lines_verbatim() {
    assert_eq!(
        command("First\n\n  indented\napprove\n> quoted\n\nlast  \n\n"),
        Some((
            Command::Approve,
            "First\n\n  indented\n> quoted\n\nlast  ".to_owned()
        ))
    );
}

#[test]
fn quoted_and_code_lines_are_not_commands() {
    let none = [
        "Should I post\n> approve\nhere?",
        "> Should I post\napprove",
        ">> nested\napprove",
        "Post this:\n```\napprove\n```",
        "Post this:\n~~~text\napprove\n~~~",
        "Post this:\n```\napprove",
        "Post this:\n\n    approve",
        "\tapprove",
    ];
    for body in none {
        assert_eq!(read(body), None, "{body:?}");
    }
    let some = [
        "> Should I post this?\n\napprove",
        "```\nreject\n```\napprove",
        ">\napprove",
        "> quoted\n```\n```\napprove",
        "   approve",
    ];
    for body in some {
        assert_eq!(
            command(body).map(|(command, _)| command),
            Some(Command::Approve),
            "{body:?}"
        );
    }
}

#[test]
fn a_fence_closes_only_on_a_long_enough_run() {
    assert_eq!(read("````\n```\napprove\n```"), None);
    assert_eq!(
        command("```\nhelp\n`````\napprove").map(|(command, _)| command),
        Some(Command::Approve)
    );
}

#[test]
fn a_command_after_quoted_text_counts() {
    assert_eq!(
        command("Looks good to me.\napprove"),
        Some((Command::Approve, "Looks good to me.".to_owned()))
    );
}

#[test]
fn first_command_line_wins() {
    assert_eq!(
        command("reject\nwhy not\napprove"),
        Some((Command::Reject, "why not\napprove".to_owned()))
    );
    assert_eq!(
        command("help\napprove").map(|(command, _)| command),
        Some(Command::Help)
    );
}

#[test]
fn a_command_line_beats_a_hint_line() {
    assert_eq!(
        command("approved\n/approve-plan\nreject").map(|(command, _)| command),
        Some(Command::Reject)
    );
}

#[test]
fn near_misses_get_hints() {
    let not_a_command = hint("/approve-plan").expect("a hint");
    assert_eq!(not_a_command, Hint::NotACommand("/approve-plan".to_owned()));
    assert_eq!(
        not_a_command.to_string(),
        "`/approve-plan` is not a command"
    );
    let approved = hint("approved").expect("a hint");
    assert_eq!(approved, Hint::DidYouMean(Command::Approve));
    assert_eq!(approved.to_string(), "did you mean `approve`?");
    assert_eq!(hint("rejct"), Some(Hint::DidYouMean(Command::Reject)));
    assert_eq!(hint("Aprove"), Some(Hint::DidYouMean(Command::Approve)));
    assert_eq!(
        hint("  /Help  "),
        Some(Hint::NotACommand("/Help".to_owned()))
    );
    assert_eq!(
        hint("Thanks\nrejct\napproved"),
        Some(Hint::DidYouMean(Command::Reject))
    );
}

#[test]
fn hidden_and_mixed_near_misses_get_nothing() {
    for body in [
        "> approved",
        "```\nrejct\n```",
        "    /approve-plan",
        "Approve.",
        "/approve-plan please",
    ] {
        assert_eq!(read(body), None, "{body:?}");
    }
}

#[test]
fn session_and_prose_words_get_nothing() {
    for word in [
        "changes",
        "veto",
        "steer",
        "continue",
        "accept",
        "replan",
        "cancel",
        "planning",
        "This looks fine to me, thanks.",
    ] {
        assert_eq!(read(word), None, "{word:?}");
    }
}

#[test]
fn a_reject_names_its_target_in_any_case() {
    let cases = [
        ("reject plan", Stage::Plan),
        ("REJECT Design", Stage::Design),
        ("reject Analysis", Stage::Analyse),
        ("  reject \t decompose  ", Stage::Decompose),
    ];
    for (body, stage) in cases {
        assert_eq!(
            target(body),
            Some((Command::Reject, Some(stage))),
            "{body:?}"
        );
    }
    for command in Command::ALL {
        assert_eq!(target(command.word()), Some((command, None)), "{command:?}");
    }
}

#[test]
fn approve_with_a_target_is_not_a_full_command() {
    assert_eq!(partial("approve plan"), Some((Command::Approve, None)));
    assert_eq!(partial("help plan"), Some((Command::Help, None)));
    assert_eq!(target("approve plan"), None);
    assert_eq!(
        read("approve plan"),
        Some(Reading::Partial {
            command: Command::Approve,
            line: "approve plan".to_owned(),
            hint: None,
        })
    );
}

#[test]
fn a_command_word_with_more_text_is_partial() {
    for (body, line) in [
        ("reject the plan", "reject the plan"),
        ("reject decomposition", "reject decomposition"),
        ("  Reject plan now  ", "Reject plan now"),
    ] {
        assert_eq!(
            read(body),
            Some(Reading::Partial {
                command: Command::Reject,
                line: line.to_owned(),
                hint: None,
            }),
            "{body:?}"
        );
    }
    assert_eq!(partial("approve please"), Some((Command::Approve, None)));
    for body in ["Approve.", "rejecting this", "> reject the plan"] {
        assert_eq!(read(body), None, "{body:?}");
    }
}

#[test]
fn a_full_command_beats_a_partial_and_a_partial_keeps_the_hint() {
    assert_eq!(
        target("reject the plan\napprove"),
        Some((Command::Approve, None))
    );
    assert_eq!(
        partial("approved\nreject the plan"),
        Some((Command::Reject, Some(Hint::DidYouMean(Command::Approve))))
    );
    assert_eq!(partial("reject the plan"), Some((Command::Reject, None)));
    assert_eq!(
        partial("reject the plan\napprove please"),
        Some((Command::Reject, None)),
        "the first partial line wins"
    );
}

#[test]
fn a_targeted_reject_keeps_the_base_note() {
    for body in [
        "Too broad.\nreject design\nRedo it.",
        "Too broad.\r\nreject design\r\nRedo it.\r\n",
    ] {
        assert_eq!(
            command(body),
            Some((Command::Reject, "Too broad.\nRedo it.".to_owned())),
            "{body:?}"
        );
    }
}

/// The backticked word opening each row of a Commands section.
fn listed_words(section: &str) -> Vec<&str> {
    section
        .lines()
        .filter_map(|line| line.strip_prefix("- `"))
        .filter_map(|rest| rest.split('`').next())
        .collect()
}

#[test]
fn commands_section_lists_only_parsable_commands() {
    for kind in PackageKind::ALL {
        let section = commands(kind);
        assert!(section.starts_with("<details><summary>Commands</summary>\n\n"));
        assert!(section.ends_with("\n\n</details>\n"));
        assert!(
            section.contains(&format!(
                "the {} in the latest approval package",
                kind.noun()
            )),
            "{kind:?}"
        );
        let words = listed_words(&section);
        let parsed: Vec<Command> = words
            .iter()
            .map(|word| command(word).expect("a listed word parses").0)
            .collect();
        assert_eq!(parsed, Command::ALL, "{kind:?}");
    }
}

#[test]
fn the_plan_commands_section_reads_in_full() {
    assert_eq!(
        commands(PackageKind::Plan),
        "<details><summary>Commands</summary>\n\
         \n\
         - `approve`: approve the plan in the latest approval package; the comment's other lines \
         are a note.\n\
         - `reject`: reject the plan in the latest approval package; the comment's other lines are \
         a note.\n\
         - `help`: reply with the commands valid on this issue now.\n\
         \n\
         A command counts only when it stands alone on its own line, outside quotes and code; only \
         the first one in a comment counts.\n\
         \n\
         </details>\n"
    );
}

#[test]
fn package_reader() {
    let sha = "0123456789abcdef".repeat(4);
    for kind in PackageKind::ALL {
        let body = format!(
            "  {}  \r\n {} \r\n\r\n## Approval package\r\n",
            kind.marker(),
            kind.digest_line(&sha)
        );
        assert_eq!(
            package(&body),
            Some(PackageRead::Current {
                kind,
                sha256: sha.clone()
            }),
            "{kind:?}"
        );
        let not_current = |second: &str| {
            let body = format!("{}\n{second}", kind.marker());
            assert_eq!(
                package(&body),
                Some(PackageRead::NotCurrent(kind)),
                "{kind:?} {second:?}"
            );
        };
        not_current(&kind.digest_line(&sha[..63]));
        not_current(&kind.digest_line(&sha.to_uppercase()));
        not_current(&kind.digest_line(&format!("{}g", &sha[..63])));
        not_current(&kind.digest_line(&format!("{sha}0")));
        not_current("");
        not_current(&format!("{} sha256:  {sha}", kind.label()));
        let other = PackageKind::ALL
            .into_iter()
            .find(|other| *other != kind)
            .expect("another kind");
        not_current(&other.digest_line(&sha));
        assert_eq!(
            package(kind.marker()),
            Some(PackageRead::NotCurrent(kind)),
            "{kind:?} without a second line"
        );
    }
    assert_eq!(package(&format!("Plan sha256: {sha}")), None);
    assert_eq!(
        package(&format!(
            "Hello\n{}\nPlan sha256: {sha}",
            PackageKind::Plan.marker()
        )),
        None
    );
    assert_eq!(package(""), None);
}

#[test]
fn approval_package_round_trips() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan_session.jsonl");
    let fixture = fs::read_to_string(path).expect("the fixture");
    let job: Value =
        serde_json::from_str(fixture.lines().next().expect("a job")).expect("a JSON job");
    let text = |key: &str| job[key].as_str().expect("a string");
    let record: DecisionRecord = serde_json::from_str(text("decision")).expect("a decision");
    let floor: FloorRecord = serde_json::from_str(text("floor")).expect("a floor record");
    let plan = text("plan");
    let section = commands(PackageKind::Plan);
    let body = approval_package(&Package {
        plan: plan.as_bytes(),
        tldr_url: "https://example.invalid/tldr",
        plan_url: "https://example.invalid/plan",
        note: "",
        size: &[],
        packages: &[],
        assessed: Some(Assessed {
            floor: &floor,
            decision: &record,
            assessment_url: Some("https://example.invalid/assessment"),
            decision_url: "https://example.invalid/decision",
            shadow_url: None,
        }),
        commands: Some(&section),
        bindings: &[],
    });
    assert_eq!(
        package(&body),
        Some(PackageRead::Current {
            kind: PackageKind::Plan,
            sha256: digest(plan.as_bytes())
        })
    );
    assert_eq!(read(&body), None, "a package gives no command");
}

/// A sha256 made of `c` repeated.
fn sha_of(c: char) -> String {
    c.to_string().repeat(64)
}

fn entry(kind: ArtefactKind, sha256: &str, number: u64) -> BindingEntry {
    BindingEntry {
        kind,
        sha256: sha256.to_owned(),
        number,
    }
}

/// The plan session fixture's first job.
fn session_job() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan_session.jsonl");
    let fixture = fs::read_to_string(path).expect("the fixture");
    serde_json::from_str(fixture.lines().next().expect("a job")).expect("a JSON job")
}

#[test]
fn a_plan_package_round_trips_its_binding_list() {
    let job = session_job();
    let text = |key: &str| job[key].as_str().expect("a string");
    let record: DecisionRecord = serde_json::from_str(text("decision")).expect("a decision");
    let floor: FloorRecord = serde_json::from_str(text("floor")).expect("a floor record");
    let plan = text("plan");
    let entries = [
        entry(ArtefactKind::Plan, &digest(plan.as_bytes()), 12),
        entry(ArtefactKind::Analysis, &sha_of('a'), 3),
        entry(ArtefactKind::Decision, &sha_of('d'), 14),
    ];
    let section = commands(PackageKind::Plan);
    let body = approval_package(&Package {
        plan: plan.as_bytes(),
        tldr_url: "https://example.invalid/tldr",
        plan_url: "https://example.invalid/plan",
        note: "",
        size: &[],
        packages: &[],
        assessed: Some(Assessed {
            floor: &floor,
            decision: &record,
            assessment_url: Some("https://example.invalid/assessment"),
            decision_url: "https://example.invalid/decision",
            shadow_url: None,
        }),
        commands: Some(&section),
        bindings: &entries,
    });
    let third = body.split('\n').nth(2).expect("a third line");
    assert_eq!(third, BINDINGS_OPEN);
    assert_eq!(bindings(&body), Ok(entries.to_vec()));
    assert_eq!(
        package(&body),
        Some(PackageRead::Current {
            kind: PackageKind::Plan,
            sha256: digest(plan.as_bytes())
        })
    );
    assert_eq!(read(&body), None, "a package gives no command");
    let approved: Vec<bool> = entries.iter().map(BindingEntry::is_approved).collect();
    assert_eq!(approved, [true, true, false]);
}

/// A package of `kind` binding `sha256`, with `rest` from its third line.
fn body_of(kind: PackageKind, sha256: &str, rest: &str) -> String {
    format!("{}\n{}\n{rest}", kind.marker(), kind.digest_line(sha256))
}

#[test]
fn design_and_decomposition_packages_round_trip_their_binding_lists() {
    for kind in [PackageKind::Design, PackageKind::Decomposition] {
        let main = sha_of('b');
        let entries = [
            entry(kind.artefact_kind(), &main, 7),
            entry(ArtefactKind::Analysis, &sha_of('c'), 2),
        ];
        let body = body_of(
            kind,
            &main,
            &format!("{}\n## Approval package\n", binding_list(&entries)),
        );
        assert_eq!(bindings(&body), Ok(entries.to_vec()), "{kind:?}");
        assert_eq!(
            package(&body),
            Some(PackageRead::Current {
                kind,
                sha256: main.clone()
            }),
            "{kind:?}"
        );
        let crlf = body.replace('\n', "\r\n");
        assert_eq!(bindings(&crlf), Ok(entries.to_vec()), "{kind:?} with CRLF");
    }
}

#[test]
fn an_empty_list_renders_nothing_and_an_empty_block_reads_empty() {
    assert_eq!(binding_list(&[]), "");
    let body = body_of(
        PackageKind::Plan,
        &sha_of('e'),
        &format!("{BINDINGS_OPEN}\n{BINDINGS_CLOSE}\n\n## Approval package\n"),
    );
    assert_eq!(bindings(&body), Ok(vec![]));
}

#[test]
fn packages_without_a_binding_list_read_an_empty_list() {
    for kind in PackageKind::ALL {
        let current = body_of(kind, &sha_of('f'), "\n## Approval package\n");
        assert_eq!(bindings(&current), Ok(vec![]), "{kind:?} current");
        assert_eq!(
            bindings(&format!(
                "{}\nno digest\n\n## Approval package\n",
                kind.marker()
            )),
            Ok(vec![]),
            "{kind:?} not current"
        );
        assert_eq!(bindings(kind.marker()), Ok(vec![]), "{kind:?} marker only");
        let fenced = body_of(
            kind,
            &sha_of('f'),
            &format!(
                "\n## Approval package\n\n```\n{BINDINGS_OPEN}\nplan {} 1\n{BINDINGS_CLOSE}\n```\n",
                sha_of('f')
            ),
        );
        assert_eq!(
            bindings(&fenced),
            Ok(vec![]),
            "{kind:?} with a fenced example"
        );
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan_session.jsonl");
    let fixture = fs::read_to_string(path).expect("the fixture");
    for line in fixture.lines() {
        let job: Value = serde_json::from_str(line).expect("a JSON job");
        let posted = job["approval_package"].as_str().expect("a posted package");
        assert_eq!(bindings(posted), Ok(vec![]), "#{}", job["issue"]);
    }
}

/// What `bindings` gives for a plan package binding the digest of all `1`s, with `rest` from its
/// third line.
fn refusal(rest: &str) -> Result<Vec<BindingEntry>, BindingsError> {
    bindings(&body_of(PackageKind::Plan, &sha_of('1'), rest))
}

/// A block of `lines` under a plan package binding the digest of all `1`s.
fn block(lines: &[String]) -> Result<Vec<BindingEntry>, BindingsError> {
    refusal(&format!(
        "{BINDINGS_OPEN}\n{}\n{BINDINGS_CLOSE}\n\n## Approval package\n",
        lines.join("\n")
    ))
}

#[test]
fn a_binding_list_is_refused_by_error_class() {
    let main = format!("plan {} 4", sha_of('1'));
    let with = |line: String| block(&[main.clone(), line]);
    assert!(matches!(
        with(format!("verdict {} 5", sha_of('2'))),
        Err(BindingsError::UnknownKind { .. })
    ));
    for sha in [
        "2".repeat(63),
        "2".repeat(65),
        "A".repeat(64),
        "g".repeat(64),
    ] {
        assert!(
            matches!(
                with(format!("analysis {sha} 5")),
                Err(BindingsError::MalformedSha256 { .. })
            ),
            "{sha}"
        );
    }
    for number in ["five", "-5", "5a", "99999999999999999999"] {
        assert!(
            matches!(
                with(format!("analysis {} {number}", sha_of('2'))),
                Err(BindingsError::BadNumber { .. })
            ),
            "{number}"
        );
    }
    assert!(matches!(
        block(&[format!("plan {} 4", sha_of('9'))]),
        Err(BindingsError::MainDigestMismatch)
    ));
    assert!(matches!(
        block(&[format!("analysis {} 4", sha_of('2'))]),
        Err(BindingsError::NoMainEntry(ArtefactKind::Plan))
    ));
    assert!(matches!(
        with(format!("plan {} 6", sha_of('1'))),
        Err(BindingsError::DuplicateKind(ArtefactKind::Plan))
    ));
    for line in [
        format!("analysis {}", sha_of('2')),
        format!("analysis {} 5 x", sha_of('2')),
    ] {
        assert!(
            matches!(
                with(line.clone()),
                Err(BindingsError::MalformedEntry { .. })
            ),
            "{line}"
        );
    }
    assert!(matches!(
        refusal(&format!("{BINDINGS_OPEN}\n{main}\n\n## Approval package\n")),
        Err(BindingsError::Unclosed)
    ));
    assert!(matches!(
        bindings(&format!(
            "Hello\n{BINDINGS_OPEN}\n{main}\n{BINDINGS_CLOSE}\n"
        )),
        Err(BindingsError::NotAPackage)
    ));
    assert!(matches!(
        bindings(&format!(
            "{}\nPlan sha256: short\n{BINDINGS_OPEN}\n{main}\n{BINDINGS_CLOSE}\n",
            PackageKind::Plan.marker()
        )),
        Err(BindingsError::NoDigestLine)
    ));
    for opener in [format!("{BINDINGS_OPEN} -->"), format!("{BINDINGS_OPEN}:")] {
        assert!(
            matches!(
                refusal(&format!("{opener}\n{main}\n{BINDINGS_CLOSE}\n")),
                Err(BindingsError::MalformedOpener)
            ),
            "{opener}"
        );
    }
    let listed = format!("{BINDINGS_OPEN}\n{main}\n{BINDINGS_CLOSE}\n");
    assert!(matches!(
        refusal(&format!("\n{listed}")),
        Err(BindingsError::MisplacedBlock { line: 4 })
    ));
    assert!(matches!(
        refusal(&format!("\n## Approval package\n\n{listed}")),
        Err(BindingsError::MisplacedBlock { .. })
    ));
    assert!(matches!(
        refusal(&format!("{listed}\n## Approval package\n\n{listed}")),
        Err(BindingsError::MisplacedBlock { .. })
    ));
}
