//! The keeper's messages as their readers take them: every message rendered with the default
//! templates reads back as its data says, with each value code writes in it; an edited template
//! changes the messages it words and nothing a reader takes; and an edited template that does not
//! parse, does not render, or drops or moves a line code reads back gives the default, naming the
//! template. No test here compares a message's whole text: the wording is the templates'.

use std::collections::BTreeMap;

use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::{CheckState, Login, Review};
use mintswarm_rules::command::{BindingEntry, Command, Hint, PackageKind};
use mintswarm_rules::render;
use mintswarm_rules::render::decision::{
    Bound, Decided, DecisionLine, JudgedRecord, Marker, Record, RefusalLine, Ruling, answer_of,
    bound, decision_line, help, hint, judged_record, merge_ready, merge_ready_head, merge_refused,
    named_refusal, pr_hint, read, record, refusal, refusal_line, review_again, set_back,
};
use mintswarm_rules::render::message::{self, Messages, Reason, Rendered};
use mintswarm_rules::template::RenderFault;
use serde_json::{Value, json};

const SHA256: &str = "9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8";
const HEAD40: &str = "0123456789abcdef0123456789abcdef01234567";
const FILES_URL: &str = "https://github.com/o/r/pull/9/files";
const PACKAGE_URL: &str = "https://github.com/o/r/issues/5#issuecomment-77";
const TIME: &str = "2026-11-26T10:00:00Z";

/// The merge refusal reasons by name, in guard order.
const MERGE_REASONS: &[&str] = &[
    "NoLinkedIssue",
    "IssueUntrusted",
    "IssueNotAwaitingMerge",
    "NotOpen",
    "Draft",
    "WrongBase",
    "NotFactoryBranch",
    "ForkHead",
    "Hold",
    "MergeabilityUnknown",
    "NotMergeable",
    "Conflict",
    "ChecksNotAtHead",
    "NoRequiredCiCheck",
    "RequiredCiSuiteMissing",
    "ForeignRequiredCiRun",
    "SuiteNotSucceeded",
    "RunNotSucceeded",
    "NoGlossaryCheck",
    "TooManyStatuses",
    "StatusNotSucceeded",
    "UnresolvedThreads",
    "ReviewRerequested",
    "ApprovalsNotTrusted",
    "NotCovered",
    "ShapeChanged",
    "HeadNotApproved",
    "ForeignIssue",
    "NoApprovalSteer",
    "ApprovalWithdrawn",
    "NotOpenedByBee",
    "NoChangedFiles",
    "NonGlossaryFile",
    "NoGlossaryMarker",
    "SourceNotSingle",
    "SourceUnreadable",
    "SourceNotRecord",
    "SourceByBot",
    "SourceNotPermitted",
    "SourceNotBefore",
    "SteerOnGlossaryPr",
    "SteerOnJudgedPr",
    "RecordTool",
    "RecordHead",
    "FloorFailed",
    "FloorHit",
    "HardTrigger",
    "LowConfidence",
    "NoChanges",
    "SafetyVerdict",
    "ChangedDuringChecks",
    "LandingCheckNotPosted",
];

/// The command refusal reasons and set-back reasons by name, with their values.
fn reasons() -> Vec<(&'static str, Value)> {
    vec![
        ("Bot", json!({})),
        ("Untrusted", json!({})),
        ("NotTrustedWith", json!({"action": "approve"})),
        ("NoOwner", json!({})),
        ("NotOwner", json!({})),
        ("NoWriteAccess", json!({})),
        ("NotAwaiting", json!({"state": "planning"})),
        ("NoPackage", json!({})),
        ("Predates", json!({})),
        ("Edited", json!({})),
        ("AlreadyDecided", json!({})),
        ("TargetNotActedOn", json!({"target": "decompose"})),
        ("NoBindingList", json!({})),
        (
            "BadBindingList",
            json!({"error": "the binding list is not closed"}),
        ),
        ("ArtefactMissing", json!({"kind": "analysis", "number": 4})),
        (
            "DigestMismatch",
            json!({"kind": "plan", "number": 2, "actual": "1".repeat(64), "listed": SHA256}),
        ),
        (
            "StoreRefused",
            json!({"kind": "decision", "number": 3, "refusal": "the blob is too large"}),
        ),
        ("UnreadSender", json!({})),
        ("CommandFirst", json!({})),
    ]
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn entries() -> Vec<BindingEntry> {
    vec![
        BindingEntry {
            kind: ArtefactKind::Plan,
            sha256: SHA256.to_owned(),
            number: 2,
        },
        BindingEntry {
            kind: ArtefactKind::Analysis,
            sha256: "1".repeat(64),
            number: 1,
        },
    ]
}

fn review(name: &str, id: u64) -> Review {
    Review {
        id,
        author: login(name),
        state: "APPROVED".to_owned(),
        submitted_at: Some("2026-11-26T10:00:00Z".to_owned()),
        commit: Some(RevId(HEAD40.to_owned())),
        url: format!("https://github.com/o/r/pull/9#pullrequestreview-{id}"),
        author_is_bot: false,
        body: String::new(),
    }
}

fn check(name: &str, conclusion: Option<&str>) -> CheckState {
    CheckState {
        name: name.to_owned(),
        conclusion: conclusion.map(str::to_owned),
        source: "check-run".to_owned(),
        app: None,
    }
}

/// The reason `name` with `values`.
fn reason(name: &str, values: &Value) -> Reason {
    let mut reason = Reason::new(name);
    for (key, value) in values.as_object().expect("an object") {
        reason = reason.with(key, value.clone());
    }
    reason
}

/// The values of `values` as they are written: strings as they are, numbers in decimal.
fn written(values: &Value) -> Vec<String> {
    values
        .as_object()
        .expect("an object")
        .values()
        .map(|value| {
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
        })
        .collect()
}

/// What the readers take from a message.
#[derive(Debug, PartialEq, Eq)]
struct Read {
    marker: Option<Marker>,
    answer: Option<u64>,
    decided: Decided,
    refused: Option<RefusalLine>,
    bound: Option<Bound>,
    head: Option<RevId>,
}

impl Read {
    fn of(text: &str) -> Read {
        Read {
            marker: read(text),
            answer: answer_of(text),
            decided: decision_line(text),
            refused: refusal_line(text),
            bound: bound(text),
            head: merge_ready_head(text),
        }
    }

    /// What a message opening with `marker`, and with no other line a reader takes, gives.
    fn marked(marker: Option<Marker>) -> Read {
        let answer = match marker {
            Some(Marker::Answer(id)) => Some(id),
            _ => None,
        };
        Read {
            marker,
            answer,
            decided: Decided::Absent,
            refused: None,
            bound: None,
            head: None,
        }
    }
}

type Render = Box<dyn Fn(&Messages) -> Result<Rendered, RenderFault>>;

/// A message: its name, how it is rendered, what its readers take and the values code writes in
/// it.
struct Message {
    name: String,
    render: Render,
    read: Read,
    values: Vec<String>,
}

fn message(name: impl Into<String>, render: Render, read: Read, values: Vec<String>) -> Message {
    Message {
        name: name.into(),
        render,
        read,
        values,
    }
}

/// The person record of `kind` ruled `ruling`, answering `answer`, with `note` and `entries`.
fn person_record(
    kind: PackageKind,
    ruling: Ruling,
    answer: Option<u64>,
    note: &'static str,
    entries: Vec<BindingEntry>,
) -> Message {
    let listed = entries.clone();
    let render: Render = Box::new(move |messages| {
        record(
            messages,
            &Record {
                kind,
                ruling,
                answer,
                approver: &login("zmij"),
                time: TIME,
                package_url: PACKAGE_URL,
                sha256: SHA256,
                entries: &listed,
                note,
            },
        )
    });
    let count = entries.len();
    let bound = if entries.is_empty() {
        Bound::DigestOnly {
            kind: kind.artefact_kind(),
            sha256: SHA256.to_owned(),
        }
    } else {
        Bound::Listed(entries)
    };
    let mut values = vec![
        "`zmij`".to_owned(),
        format!("`{TIME}`"),
        PACKAGE_URL.to_owned(),
        SHA256.to_owned(),
    ];
    if !note.trim().is_empty() {
        values.push(format!("\n{note}\n"));
    }
    message(
        format!(
            "record {} {} {answer:?} blank {} entries {}",
            kind.noun(),
            ruling.word(),
            note.trim().is_empty(),
            count
        ),
        render,
        Read {
            marker: Some(Marker::Decision {
                kind,
                ruling,
                answer,
            }),
            answer,
            decided: Decided::Read(DecisionLine {
                ruling,
                by: "zmij".to_owned(),
                at: TIME.to_owned(),
                policy: None,
            }),
            refused: None,
            bound: Some(bound),
            head: None,
        },
        values,
    )
}

/// The judged-80 record of `record`.
fn judged(record: JudgedRecord<'static>) -> Message {
    let mut values = vec![
        format!("`{}`", record.keeper),
        format!("`{}`", record.time),
        record.package_url.to_owned(),
        record.sha256.to_owned(),
        record.confidence.to_owned(),
        record.assessment_url.to_owned(),
    ];
    values.extend(record.shadow_url.map(str::to_owned));
    let read = Read {
        marker: Some(Marker::Decision {
            kind: record.kind,
            ruling: Ruling::Approved,
            answer: None,
        }),
        answer: None,
        decided: Decided::Read(DecisionLine {
            ruling: Ruling::Approved,
            by: record.keeper.to_owned(),
            at: record.time.to_owned(),
            policy: Some("judged-80".to_owned()),
        }),
        refused: None,
        bound: Some(Bound::DigestOnly {
            kind: record.kind.artefact_kind(),
            sha256: record.sha256.to_owned(),
        }),
        head: None,
    };
    message(
        format!("judged {} {}", record.kind.noun(), record.exemption),
        Box::new(move |messages| judged_record(messages, &record)),
        read,
        values,
    )
}

/// The command words of the Commands section of `kind`, in code spans.
fn words(kind: Option<PackageKind>) -> Vec<String> {
    kind.map_or_else(Vec::new, |_| {
        Command::ALL
            .iter()
            .map(|command| format!("`{}`", command.word()))
            .collect()
    })
}

/// Every message, by the default templates' data.
fn messages() -> Vec<Message> {
    let mut out = Vec::new();
    for kind in PackageKind::ALL {
        for ruling in Ruling::ALL {
            out.push(person_record(
                kind,
                ruling,
                Some(71),
                "The plan is sound.\n\nA second ``line`` with ```` a fence.",
                Vec::new(),
            ));
            out.push(person_record(kind, ruling, None, " \n\t", Vec::new()));
        }
    }
    out.push(person_record(
        PackageKind::Plan,
        Ruling::Approved,
        Some(71),
        "fine",
        entries(),
    ));
    out.push(judged(judged_plan(true)));
    out.push(judged(judged_plan(false)));
    out.push(judged(judged_decomposition()));
    for (name, values) in reasons() {
        let given = reason(name, &values);
        out.push(message(
            format!("refusal {name}"),
            Box::new(move |messages| refusal(messages, 71, &given)),
            Read::marked(Some(Marker::Answer(71))),
            written(&values),
        ));
        let given = reason(name, &values);
        out.push(message(
            format!("set-back {name}"),
            Box::new(move |messages| set_back(messages, 70, &given)),
            Read::marked(Some(Marker::SetBack(70))),
            written(&values),
        ));
    }
    out.push(message(
        "named refusal NoOwner",
        Box::new(|messages| named_refusal(messages, 71, &Reason::new("NoOwner"))),
        Read {
            refused: Some(RefusalLine {
                reasons: vec!["NoOwner".to_owned()],
                missing: Vec::new(),
            }),
            ..Read::marked(Some(Marker::Answer(71)))
        },
        Vec::new(),
    ));
    let contexts = [
        None,
        Some(PackageKind::Plan),
        Some(PackageKind::Design),
        Some(PackageKind::Decomposition),
    ];
    for kind in contexts {
        let context = kind.map_or("none", PackageKind::noun);
        out.push(message(
            format!("help {context}"),
            Box::new(move |messages| help(messages, 72, kind)),
            Read::marked(Some(Marker::Answer(72))),
            words(kind),
        ));
        for (said, hinted, value) in [
            (
                "slash",
                Hint::NotACommand("/approve".to_owned()),
                "`/approve`",
            ),
            ("approve", Hint::DidYouMean(Command::Approve), "`approve`"),
            ("change", Hint::DidYouMean(Command::Changes), "`changes`"),
            ("reject", Hint::DidYouMean(Command::Reject), "`reject`"),
            ("help", Hint::DidYouMean(Command::Help), "`help`"),
        ] {
            let mut values = words(kind);
            values.push(value.to_owned());
            out.push(message(
                format!("hint {said} {context}"),
                Box::new(move |messages| hint(messages, 72, &hinted, kind)),
                Read::marked(Some(Marker::Answer(72))),
                values,
            ));
        }
    }
    for kind in PackageKind::ALL {
        out.push(message(
            format!("commands {}", kind.noun()),
            Box::new(move |messages| render::commands(messages, kind)),
            Read::marked(None),
            words(Some(kind)),
        ));
    }
    out.push(message(
        "pr hint",
        Box::new(|messages| pr_hint(messages, 73, FILES_URL)),
        Read::marked(Some(Marker::Answer(73))),
        vec![FILES_URL.to_owned(), "`approve`".to_owned()],
    ));
    let ready = |name: &str, reviews: Vec<Review>, checks: Vec<CheckState>| {
        let mut values: Vec<String> = reviews
            .iter()
            .flat_map(|review| [format!("`{}`", review.author.0), review.url.clone()])
            .collect();
        values.extend(checks.iter().map(|check| format!("`{}`", check.name)));
        message(
            format!("merge ready {name}"),
            Box::new(move |messages| {
                merge_ready(messages, &RevId(HEAD40.to_owned()), &reviews, &checks).expect("a head")
            }),
            Read {
                head: Some(RevId(HEAD40.to_owned())),
                ..Read::marked(Some(Marker::MergeReady))
            },
            values,
        )
    };
    out.push(ready(
        "reviews checks",
        vec![review("zmij", 1), review("other", 2)],
        vec![
            check("gates-matrix", Some("success")),
            check("ci", None),
            check("lint", Some("failure")),
        ],
    ));
    out.push(ready("reviews", vec![review("zmij", 1)], Vec::new()));
    out.push(ready("checks", Vec::new(), vec![check("ci", None)]));
    out.push(ready("bare", Vec::new(), Vec::new()));
    let refused = |name: &str, reasons: &[&str], missing: &[&str]| {
        let line = RefusalLine {
            reasons: reasons.iter().map(|name| (*name).to_owned()).collect(),
            missing: missing.iter().map(|name| (*name).to_owned()).collect(),
        };
        let mut values = vec![format!("`{HEAD40}`")];
        values.extend(missing.iter().map(|name| (*name).to_owned()));
        let given = line.clone();
        message(
            format!("merge refused {name}"),
            Box::new(move |messages| {
                merge_refused(messages, &RevId(HEAD40.to_owned()), &given).expect("a head")
            }),
            Read {
                refused: Some(line),
                ..Read::marked(Some(Marker::MergeRefused(RevId(HEAD40.to_owned()))))
            },
            values,
        )
    };
    out.push(refused("every reason", MERGE_REASONS, &["gates", "lint"]));
    out.push(refused("no missing", &["NoRequiredCiCheck", "Draft"], &[]));
    let dismissing = format!("{HEAD40}{}", &SHA256[..24]);
    for (name, approved, pushed) in [
        ("pushed", Some(HEAD40), Some(dismissing.clone())),
        ("by hand", Some(HEAD40), None),
        ("bare", None, None),
    ] {
        let mut values = vec!["`zmij`".to_owned()];
        values.extend(approved.map(|head| format!("`{head}`")));
        values.extend(pushed.iter().map(|head| format!("`{head}`")));
        let approved = approved.map(|head| RevId(head.to_owned()));
        let pushed = pushed.map(RevId);
        out.push(message(
            format!("review again {name}"),
            Box::new(move |messages| {
                review_again(
                    messages,
                    74,
                    &login("zmij"),
                    approved.as_ref(),
                    pushed.as_ref(),
                )
            }),
            Read::marked(Some(Marker::ReviewAgain(74))),
            values,
        ));
    }
    out
}

/// The judged-80 plan record of `judged-plan.md`, with the experimental exemption.
fn judged_plan(exemption: bool) -> JudgedRecord<'static> {
    JudgedRecord {
        kind: PackageKind::Plan,
        keeper: "mintswarm-dev-keeper[bot]",
        time: "2026-12-08T11:00:00Z",
        package_url: "https://github.com/o/r/issues/7/artifacts/3",
        sha256: "21c9ac2594aab6153830248c432fe10ba1118825b4fc57ae409926989e043c58",
        confidence: "Confident · 92",
        assessment_url: "https://github.com/o/r/issues/7/artifacts/4",
        shadow_url: Some("https://github.com/o/r/issues/7#issuecomment-69"),
        exemption,
    }
}

/// The judged-80 decomposition record of `judged-decomposition.md`.
fn judged_decomposition() -> JudgedRecord<'static> {
    JudgedRecord {
        kind: PackageKind::Decomposition,
        keeper: "mintswarm-dev-keeper[bot]",
        time: "2026-12-08T11:00:00Z",
        package_url: "https://github.com/o/r/issues/8#issuecomment-80",
        sha256: "70277dc08e7f0f5e25192a9294bfa7b8119dc187a7be941de4465a17e2ad1257",
        confidence: "Confident · 88",
        assessment_url: "https://github.com/o/r/issues/8/artifacts/10",
        shadow_url: None,
        exemption: false,
    }
}

/// The default source of the message template `name`.
fn default_source(name: &str) -> &'static str {
    match name {
        "record" => include_str!("../templates/messages/record.md"),
        "judged-record" => include_str!("../templates/messages/judged-record.md"),
        "refusal" => include_str!("../templates/messages/refusal.md"),
        "reason" => include_str!("../templates/messages/reason.md"),
        "set-back" => include_str!("../templates/messages/set-back.md"),
        "help" => include_str!("../templates/messages/help.md"),
        "hint" => include_str!("../templates/messages/hint.md"),
        "commands" => include_str!("../templates/messages/commands.md"),
        "commands-or-none" => include_str!("../templates/messages/commands-or-none.md"),
        "pr-hint" => include_str!("../templates/messages/pr-hint.md"),
        "merge-ready" => include_str!("../templates/messages/merge-ready.md"),
        "merge-refused" => include_str!("../templates/messages/merge-refused.md"),
        "merge-reason" => include_str!("../templates/messages/merge-reason.md"),
        "review-again" => include_str!("../templates/messages/review-again.md"),
        _ => panic!("no message template {name}"),
    }
}

/// The messages with the template `name` overridden by `source`.
fn overridden(name: &str, source: &str) -> Messages {
    Messages::with_overrides(BTreeMap::from([(name.to_owned(), source.to_owned())]))
}

/// An edit of the template `name` that keeps every line code reads back: a line of its own after
/// a message, or other words for one placed inside a line.
fn edit(name: &str) -> String {
    match name {
        "reason" | "merge-reason" => "edited {{ reason.name }}".to_owned(),
        "commands" | "commands-or-none" => format!("Edited {name}.\n"),
        _ => format!("{}\nEdited {name}.\n", default_source(name)),
    }
}

/// Each message with its default text, which no fault stands in for.
fn defaults() -> Vec<(Message, String)> {
    messages()
        .into_iter()
        .map(|message| {
            let rendered = (message.render)(&Messages::builtin()).expect("the default renders");
            assert_eq!(rendered.fault, None, "{}", message.name);
            let text = rendered.text;
            (message, text)
        })
        .collect()
}

/// The messages whose text an edit of the template `name` changes, with their default texts.
fn users(name: &str) -> Vec<(Message, String)> {
    let edited = overridden(name, &edit(name));
    defaults()
        .into_iter()
        .filter(|(message, default)| {
            (message.render)(&edited).expect("the edit renders").text != *default
        })
        .collect()
}

#[test]
fn every_message_reads_back_as_its_data_says() {
    for (message, text) in defaults() {
        assert_eq!(Read::of(&text), message.read, "{}: {text}", message.name);
        for value in &message.values {
            assert!(
                text.contains(value.as_str()),
                "{}: {value} in {text}",
                message.name
            );
        }
    }
}

#[test]
fn an_edited_template_changes_the_messages_it_words_and_nothing_a_reader_takes() {
    for name in message::NAMES {
        let edited = overridden(name, &edit(name));
        assert!(edited.faults().is_empty(), "{name}: {:?}", edited.faults());
        let users = users(name);
        assert!(!users.is_empty(), "{name} words no message");
        for (message, default) in users {
            let rendered = (message.render)(&edited).expect("the edit renders");
            assert_eq!(rendered.fault, None, "{name}: {}", message.name);
            assert!(
                rendered.text.to_lowercase().contains("edited"),
                "{name}: {}",
                rendered.text
            );
            assert_eq!(Read::of(&rendered.text), Read::of(&default), "{name}");
        }
    }
}

/// That every message the template `name` words gives its default text under `messages`, with
/// the template named as the fault, when it was loaded or rendered.
fn falls_back(name: &str, messages: &Messages, case: &str) {
    falls_back_for(name, messages, case, |_| true);
}

/// [`falls_back`] for the messages `which` picks.
fn falls_back_for(name: &str, messages: &Messages, case: &str, which: impl Fn(&Message) -> bool) {
    let template = message::key(name);
    let at_load = messages
        .faults()
        .iter()
        .any(|fault| fault.template == template);
    let users: Vec<_> = users(name)
        .into_iter()
        .filter(|(message, _)| which(message))
        .collect();
    assert!(!users.is_empty(), "{name} {case}: no message");
    for (message, default) in users {
        let rendered = (message.render)(messages).expect("the default renders");
        assert_eq!(rendered.text, default, "{name} {case}: {}", message.name);
        let at_render = rendered
            .fault
            .as_ref()
            .is_some_and(|fault| fault.template == template);
        assert!(
            at_load || at_render,
            "{name} {case}: {} names no fault: {:?}",
            message.name,
            rendered.fault
        );
        assert!(
            rendered
                .fault
                .iter()
                .chain(messages.faults())
                .all(|fault| fault.to_string().contains(&template)),
            "{name} {case}"
        );
    }
}

#[test]
fn a_template_that_does_not_parse_or_render_gives_the_default_naming_it() {
    for name in message::NAMES {
        falls_back(name, &overridden(name, "{% if %}"), "unparsable");
        falls_back(
            name,
            &overridden(name, "{{ nothing.here }}"),
            "unrenderable",
        );
    }
}

#[test]
fn a_template_that_drops_or_moves_a_line_code_reads_gives_the_default_naming_it() {
    let mut cases = 0;
    for name in message::NAMES {
        let source = default_source(name);
        for block in [
            "{{ marker | raw }}",
            "{{ markers | raw }}",
            "{{ head_line | raw }}",
            "{{ package | raw }}",
        ] {
            if !source.contains(block) {
                continue;
            }
            cases += 1;
            falls_back(
                name,
                &overridden(name, &source.replace(block, "")),
                "dropped",
            );
            if block != "{{ package | raw }}" {
                let last = format!("{}\n{block}\n", source.replace(block, "Moved."));
                falls_back(name, &overridden(name, &last), "moved last");
            }
        }
        if source.contains("{{ package | raw }}") {
            let digest = source.replace("{{ package | raw }}", "- Package: elsewhere");
            falls_back(name, &overridden(name, &digest), "no digest line");
        }
        if name == "record" {
            let list = source.replace(
                "{{ package | raw }}",
                "{{ package | raw | replace(\"<!-- mintswarm: bindings\", \"\\n<!-- mintswarm: \
                 bindings\") }}",
            );
            falls_back_for(
                name,
                &overridden(name, &list),
                "binding list moved",
                |message| matches!(message.read.bound, Some(Bound::Listed(_))),
            );
        }
    }
    assert!(
        cases >= 10,
        "{cases} lines code reads are placed by templates"
    );
}

#[test]
fn a_default_that_cannot_render_is_an_error() {
    let note = "x".repeat(70_000);
    let approver = login("zmij");
    let rendered = record(
        &Messages::builtin(),
        &Record {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer: Some(71),
            approver: &approver,
            time: TIME,
            package_url: PACKAGE_URL,
            sha256: SHA256,
            entries: &[],
            note: &note,
        },
    );
    assert!(rendered.is_err());
}

#[test]
fn the_judged_records_read_back_as_the_judged_fixtures() {
    let plan = include_str!("fixtures/approval-record/judged-plan.md");
    let decomposition = include_str!("fixtures/approval-record/judged-decomposition.md");
    for (record, fixture) in [
        (judged_plan(true), plan),
        (judged_plan(false), plan),
        (judged_decomposition(), decomposition),
    ] {
        let text = judged_record(&Messages::builtin(), &record)
            .expect("the default renders")
            .text;
        assert_eq!(Read::of(&text), Read::of(fixture));
        assert_eq!(
            text.contains("- Experimental exemption: "),
            record.exemption
        );
    }
}
