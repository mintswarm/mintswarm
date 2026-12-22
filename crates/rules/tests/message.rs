//! The whole texts of the keeper's messages, pinned as the renderers write them: the person
//! record of every kind and ruling, each command refusal and set-back reason, help, hints, the
//! pull request hint, the merge records and the repeated review request.

use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::{CheckState, Login, Review};
use mintswarm_rules::command::{BindingEntry, Command, Hint, PackageKind};
use mintswarm_rules::render::decision::{
    JudgedRecord, Record, RefusalLine, Ruling, help, hint, judged_record, merge_ready,
    merge_refused, named_refusal, pr_hint, record, refusal, review_again, set_back,
};
use mintswarm_rules::render::message::{Messages, Reason, Rendered};
use serde_json::{Value, json};

const SHA256: &str = "9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8";
const HEAD40: &str = "0123456789abcdef0123456789abcdef01234567";
const FILES_URL: &str = "https://github.com/o/r/pull/9/files";
const PACKAGE_URL: &str = "https://github.com/o/r/issues/5#issuecomment-77";

/// The merge refusal reasons by name, in guard order, with the sentence each is listed by.
const MERGE_REASONS: &[(&str, &str)] = &[
    ("NoLinkedIssue", "the branch links no issue"),
    ("IssueUntrusted", "the linked issue is not trusted"),
    (
        "IssueNotAwaitingMerge",
        "the linked issue is not awaiting merge",
    ),
    ("NotOpen", "the pull request is not open"),
    ("Draft", "the pull request is a draft"),
    ("WrongBase", "the pull request targets another base"),
    (
        "NotFactoryBranch",
        "the head branch is not a factory branch",
    ),
    ("ForkHead", "the head branch is not in this repository"),
    ("Hold", "the pull request carries the hold label"),
    (
        "MergeabilityUnknown",
        "GitHub has not worked out whether the pull request is mergeable",
    ),
    (
        "NotMergeable",
        "GitHub reports the pull request not mergeable",
    ),
    ("Conflict", "the pull request conflicts with its base"),
    (
        "ChecksNotAtHead",
        "the checks were read at another commit than the head",
    ),
    ("NoRequiredCiCheck", "a required CI check is missing"),
    (
        "RequiredCiSuiteMissing",
        "a required CI check's suite is missing",
    ),
    (
        "ForeignRequiredCiRun",
        "a run in a required CI check's suite is by another App",
    ),
    ("SuiteNotSucceeded", "a check suite has not succeeded"),
    ("RunNotSucceeded", "a check run has not succeeded"),
    ("NoGlossaryCheck", "the glossary check has not succeeded"),
    (
        "TooManyStatuses",
        "there are more statuses than one page shows",
    ),
    ("StatusNotSucceeded", "a commit status has not succeeded"),
    ("UnresolvedThreads", "a review thread is unresolved"),
    ("ReviewRerequested", "a review was requested again"),
    ("ApprovalsNotTrusted", "no approval is trusted"),
    (
        "NotCovered",
        "the approvals do not cover every approval group",
    ),
    (
        "ShapeChanged",
        "an approval was not shown to keep the approved shape",
    ),
    ("HeadNotApproved", "the head moved since it was checked"),
    ("ForeignIssue", "the head branch names another issue"),
    ("NoApprovalSteer", "no approval steer names the head"),
    ("ApprovalWithdrawn", "a later steer withdraws the approval"),
    (
        "NotOpenedByBee",
        "the glossary pull request was not opened by the bee",
    ),
    (
        "NoChangedFiles",
        "the glossary pull request changes no file",
    ),
    (
        "NonGlossaryFile",
        "the glossary pull request changes a file outside the glossary",
    ),
    (
        "NoGlossaryMarker",
        "the glossary pull request's body has no glossary marker",
    ),
    (
        "SourceNotSingle",
        "the glossary pull request does not cite exactly one source comment",
    ),
    (
        "SourceUnreadable",
        "the glossary pull request's source comment cannot be read",
    ),
    (
        "SourceNotRecord",
        "the glossary pull request's source is not an approval record",
    ),
    (
        "SourceByBot",
        "the glossary pull request's source was written by another bot",
    ),
    (
        "SourceNotPermitted",
        "the glossary pull request's source author may not approve it",
    ),
    (
        "SourceNotBefore",
        "the glossary pull request's source was not written before it",
    ),
    (
        "SteerOnGlossaryPr",
        "a steer is on the glossary pull request",
    ),
    ("SteerOnJudgedPr", "a steer is on the pull request"),
    (
        "RecordTool",
        "the landing decision record does not read as one",
    ),
    (
        "RecordHead",
        "the landing decision record judged another pull request or head",
    ),
    ("FloorFailed", "the landing floor is not usable"),
    ("FloorHit", "a landing floor rule hit"),
    ("HardTrigger", "the landing judgement holds a hard trigger"),
    (
        "LowConfidence",
        "the landing judgement's confidence is too low",
    ),
    ("NoChanges", "the pull request changes no file"),
    (
        "SafetyVerdict",
        "the judgement gives no safe verdict on a protected path or a waived hard trigger",
    ),
    (
        "ChangedDuringChecks",
        "the pull request changed during the checks",
    ),
    (
        "LandingCheckNotPosted",
        "the keeper could not set mintswarm/landing to success",
    ),
];

/// The command refusal reasons and set-back reasons by name, with their values and the sentence
/// each gives.
fn reasons() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        ("Bot", json!({}), "the sender is a bot"),
        (
            "Untrusted",
            json!({}),
            "the issue is not trusted: a trusted actor must set its trusted label, and a label \
             that is already there must be removed and set again",
        ),
        (
            "NotTrustedWith",
            json!({"action": "approve"}),
            "`tracker.actions.approve` does not trust the issue's owner",
        ),
        (
            "NoOwner",
            json!({}),
            "the issue has no owner who filed it or an ancestor",
        ),
        ("NotOwner", json!({}), "the sender is not the issue's owner"),
        (
            "NoWriteAccess",
            json!({}),
            "the sender has no write access to the repository",
        ),
        (
            "NotAwaiting",
            json!({"state": "planning"}),
            "the issue is not awaiting approval (msw-state planning)",
        ),
        (
            "NoPackage",
            json!({}),
            "the issue has no current approval package",
        ),
        (
            "Predates",
            json!({}),
            "it predates the current approval package",
        ),
        ("Edited", json!({}), "it was edited after it was posted"),
        (
            "AlreadyDecided",
            json!({}),
            "the current approval package is already decided",
        ),
        (
            "TargetNotActedOn",
            json!({"target": "decompose"}),
            "it names the target `decompose`, which the plane does not act on yet; nothing \
             changed",
        ),
        (
            "NoBindingList",
            json!({}),
            "the approval package has no binding list of the artefacts it binds; a new package \
             must list them",
        ),
        (
            "BadBindingList",
            json!({"error": "the binding list is not closed"}),
            "the approval package's binding list does not read: the binding list is not closed",
        ),
        (
            "ArtefactMissing",
            json!({"kind": "analysis", "number": 4}),
            "the binding list's `analysis` entry names artefact 4, which the issue does not have",
        ),
        (
            "DigestMismatch",
            json!({"kind": "plan", "number": 2, "actual": "1".repeat(64), "listed": SHA256}),
            "the `plan` artefact 2 has sha256 \
             1111111111111111111111111111111111111111111111111111111111111111, not the \
             9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8 its binding entry \
             lists",
        ),
        (
            "StoreRefused",
            json!({"kind": "decision", "number": 3, "refusal": "the blob is too large"}),
            "the blob store refused the `decision` artefact 3: the blob is too large",
        ),
        (
            "UnreadSender",
            json!({}),
            "`plan approved` was set by hand, and who set it cannot be read",
        ),
        (
            "CommandFirst",
            json!({}),
            "`plan approved` was set by hand after an `approve` or `reject` that decides first",
        ),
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

/// The text of a message rendered with the default templates, which no fault stands in for.
fn text(rendered: Result<Rendered, impl std::fmt::Debug>) -> String {
    let rendered = rendered.expect("the default renders");
    assert_eq!(rendered.fault, None);
    rendered.text
}

/// The reason `name` with `values`.
fn reason(name: &str, values: &Value) -> Reason {
    let mut reason = Reason::new(name);
    for (key, value) in values.as_object().expect("an object") {
        reason = reason.with(key, value.clone());
    }
    reason
}

/// The person record of `kind` ruled `ruling`, answering `answer`, with `note` and `entries`.
fn render_record(
    kind: PackageKind,
    ruling: Ruling,
    answer: Option<u64>,
    note: &str,
    entries: &[BindingEntry],
) -> String {
    let approver = login("zmij");
    text(record(
        &Messages::builtin(),
        &Record {
            kind,
            ruling,
            answer,
            approver: &approver,
            time: "2026-11-26T10:00:00Z",
            package_url: PACKAGE_URL,
            sha256: SHA256,
            entries,
            note,
        },
    ))
}

/// The answer refusing command 71 for the reason `name` with `values`, worded `sentence`.
fn render_refusal(name: &str, values: &Value, _sentence: &str) -> String {
    text(refusal(&Messages::builtin(), 71, &reason(name, values)))
}

/// The no-owner refusal of command 71, which carries its stable line.
fn render_named_refusal(_sentence: &str) -> String {
    text(named_refusal(
        &Messages::builtin(),
        71,
        &Reason::new("NoOwner"),
    ))
}

/// The set-back of package 70 for the reason `name` with `values`, worded `sentence`.
fn render_set_back(name: &str, values: &Value, _sentence: &str) -> String {
    text(set_back(&Messages::builtin(), 70, &reason(name, values)))
}

/// The merge refusal at [`HEAD40`] for `names`, with the missing checks `missing`.
fn render_merge_refused(names: &[&str], missing: &[&str]) -> String {
    let line = RefusalLine {
        reasons: names.iter().map(|name| (*name).to_owned()).collect(),
        missing: missing.iter().map(|name| (*name).to_owned()).collect(),
    };
    text(merge_refused(&Messages::builtin(), &RevId(HEAD40.to_owned()), &line).expect("a head"))
}

/// The merge-ready record at [`HEAD40`].
fn render_merge_ready(reviews: &[Review], checks: &[CheckState]) -> String {
    text(
        merge_ready(
            &Messages::builtin(),
            &RevId(HEAD40.to_owned()),
            reviews,
            checks,
        )
        .expect("a head"),
    )
}

fn render_help(kind: Option<PackageKind>) -> String {
    text(help(&Messages::builtin(), 72, kind))
}

fn render_hint(said: &Hint, kind: Option<PackageKind>) -> String {
    text(hint(&Messages::builtin(), 72, said, kind))
}

fn render_pr_hint() -> String {
    text(pr_hint(&Messages::builtin(), 73, FILES_URL))
}

fn render_review_again(approved: Option<&RevId>, dismissing: Option<&RevId>) -> String {
    text(review_again(
        &Messages::builtin(),
        74,
        &login("zmij"),
        approved,
        dismissing,
    ))
}

/// Every message and its name.
fn messages() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let note = "The plan is sound.\n\nA second ``line`` with ```` a fence.";
    for kind in PackageKind::ALL {
        for ruling in Ruling::ALL {
            let name = format!("record {} {}", kind.noun(), ruling.word());
            out.push((
                format!("{name} answer note"),
                render_record(kind, ruling, Some(71), note, &[]),
            ));
            out.push((
                format!("{name} blank"),
                render_record(kind, ruling, None, " \n\t", &[]),
            ));
        }
    }
    out.push((
        "record plan approved entries".to_owned(),
        render_record(
            PackageKind::Plan,
            Ruling::Approved,
            Some(71),
            "fine",
            &entries(),
        ),
    ));
    for (name, values, sentence) in reasons() {
        out.push((
            format!("refusal {name}"),
            render_refusal(name, &values, sentence),
        ));
        out.push((
            format!("set-back {name}"),
            render_set_back(name, &values, sentence),
        ));
    }
    out.push((
        "named refusal NoOwner".to_owned(),
        render_named_refusal("the issue has no owner who filed it or an ancestor"),
    ));
    let contexts = [
        None,
        Some(PackageKind::Plan),
        Some(PackageKind::Design),
        Some(PackageKind::Decomposition),
    ];
    for kind in contexts {
        let context = kind.map_or("none", PackageKind::noun);
        out.push((format!("help {context}"), render_help(kind)));
        for (said, hinted) in [
            ("slash", Hint::NotACommand("/approve".to_owned())),
            ("approve", Hint::DidYouMean(Command::Approve)),
            ("reject", Hint::DidYouMean(Command::Reject)),
            ("help", Hint::DidYouMean(Command::Help)),
        ] {
            out.push((format!("hint {said} {context}"), render_hint(&hinted, kind)));
        }
    }
    out.push(("pr hint".to_owned(), render_pr_hint()));
    out.push((
        "merge ready reviews checks".to_owned(),
        render_merge_ready(
            &[review("zmij", 1), review("other", 2)],
            &[
                check("gates-matrix", Some("success")),
                check("ci", None),
                check("lint", Some("failure")),
            ],
        ),
    ));
    out.push((
        "merge ready reviews".to_owned(),
        render_merge_ready(&[review("zmij", 1)], &[]),
    ));
    out.push((
        "merge ready checks".to_owned(),
        render_merge_ready(&[], &[check("ci", None)]),
    ));
    out.push(("merge ready bare".to_owned(), render_merge_ready(&[], &[])));
    let names: Vec<&str> = MERGE_REASONS.iter().map(|(name, _)| *name).collect();
    out.push((
        "merge refused every reason".to_owned(),
        render_merge_refused(&names, &["gates", "lint"]),
    ));
    out.push((
        "merge refused no missing".to_owned(),
        render_merge_refused(&["NoRequiredCiCheck", "Draft"], &[]),
    ));
    let approved = RevId(HEAD40.to_owned());
    let dismissing = RevId(format!("{HEAD40}{}", &SHA256[..24]));
    out.push((
        "review again pushed".to_owned(),
        render_review_again(Some(&approved), Some(&dismissing)),
    ));
    out.push((
        "review again by hand".to_owned(),
        render_review_again(Some(&approved), None),
    ));
    out.push((
        "review again bare".to_owned(),
        render_review_again(None, None),
    ));
    out
}

/// The texts the renderers wrote before their wording moved to templates, by message.
const PINS: &[(&str, &str)] = &[
    (
        "record plan approved answer note",
        "<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 71 -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Plan approved** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Plan sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote:\n\n`````\nThe plan is sound.\n\nA second ``line`` with ```` a fence.\n`````\n",
    ),
    (
        "record plan approved blank",
        "<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Plan approved** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Plan sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote: none.\n",
    ),
    (
        "record plan rejected answer note",
        "<!-- mintswarm: plan rejected -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 71 -->\n<!-- mintswarm: decided {\"ruling\":\"rejected\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Plan rejected** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Plan sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote:\n\n`````\nThe plan is sound.\n\nA second ``line`` with ```` a fence.\n`````\n",
    ),
    (
        "record plan rejected blank",
        "<!-- mintswarm: plan rejected -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: decided {\"ruling\":\"rejected\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Plan rejected** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Plan sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote: none.\n",
    ),
    (
        "record design approved answer note",
        "<!-- mintswarm: design approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 71 -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Design approved** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Design sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote:\n\n`````\nThe plan is sound.\n\nA second ``line`` with ```` a fence.\n`````\n",
    ),
    (
        "record design approved blank",
        "<!-- mintswarm: design approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Design approved** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Design sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote: none.\n",
    ),
    (
        "record design rejected answer note",
        "<!-- mintswarm: design rejected -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 71 -->\n<!-- mintswarm: decided {\"ruling\":\"rejected\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Design rejected** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Design sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote:\n\n`````\nThe plan is sound.\n\nA second ``line`` with ```` a fence.\n`````\n",
    ),
    (
        "record design rejected blank",
        "<!-- mintswarm: design rejected -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: decided {\"ruling\":\"rejected\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Design rejected** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Design sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote: none.\n",
    ),
    (
        "record decomposition approved answer note",
        "<!-- mintswarm: decomposition approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 71 -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Decomposition approved** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Decomposition sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote:\n\n`````\nThe plan is sound.\n\nA second ``line`` with ```` a fence.\n`````\n",
    ),
    (
        "record decomposition approved blank",
        "<!-- mintswarm: decomposition approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Decomposition approved** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Decomposition sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote: none.\n",
    ),
    (
        "record decomposition rejected answer note",
        "<!-- mintswarm: decomposition rejected -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 71 -->\n<!-- mintswarm: decided {\"ruling\":\"rejected\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Decomposition rejected** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Decomposition sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote:\n\n`````\nThe plan is sound.\n\nA second ``line`` with ```` a fence.\n`````\n",
    ),
    (
        "record decomposition rejected blank",
        "<!-- mintswarm: decomposition rejected -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: decided {\"ruling\":\"rejected\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Decomposition rejected** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Decomposition sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n\nNote: none.\n",
    ),
    (
        "record plan approved entries",
        "<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 71 -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-11-26T10:00:00Z\",\"policy\":null} -->\n\n**Plan approved** by `zmij` at `2026-11-26T10:00:00Z`.\n\n- Package: https://github.com/o/r/issues/5#issuecomment-77\n- Plan sha256: 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8\n<!-- mintswarm: bindings\nplan 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8 2\nanalysis 1111111111111111111111111111111111111111111111111111111111111111 1\n-->\n\nNote:\n\n```\nfine\n```\n",
    ),
    (
        "refusal Bot",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the sender is a bot`\n",
    ),
    (
        "set-back Bot",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the sender is a bot`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal Untrusted",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the issue is not trusted: a trusted actor must set its trusted label, and a label that is already there must be removed and set again`\n",
    ),
    (
        "set-back Untrusted",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the issue is not trusted: a trusted actor must set its trusted label, and a label that is already there must be removed and set again`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal NotTrustedWith",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `'tracker.actions.approve' does not trust the issue's owner`\n",
    ),
    (
        "set-back NotTrustedWith",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `'tracker.actions.approve' does not trust the issue's owner`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal NoOwner",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the issue has no owner who filed it or an ancestor`\n",
    ),
    (
        "set-back NoOwner",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the issue has no owner who filed it or an ancestor`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal NotOwner",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the sender is not the issue's owner`\n",
    ),
    (
        "set-back NotOwner",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the sender is not the issue's owner`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal NoWriteAccess",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the sender has no write access to the repository`\n",
    ),
    (
        "set-back NoWriteAccess",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the sender has no write access to the repository`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal NotAwaiting",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the issue is not awaiting approval (msw-state planning)`\n",
    ),
    (
        "set-back NotAwaiting",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the issue is not awaiting approval (msw-state planning)`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal NoPackage",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the issue has no current approval package`\n",
    ),
    (
        "set-back NoPackage",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the issue has no current approval package`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal Predates",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `it predates the current approval package`\n",
    ),
    (
        "set-back Predates",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `it predates the current approval package`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal Edited",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `it was edited after it was posted`\n",
    ),
    (
        "set-back Edited",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `it was edited after it was posted`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal AlreadyDecided",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the current approval package is already decided`\n",
    ),
    (
        "set-back AlreadyDecided",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the current approval package is already decided`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal TargetNotActedOn",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `it names the target 'decompose', which the plane does not act on yet; nothing changed`\n",
    ),
    (
        "set-back TargetNotActedOn",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `it names the target 'decompose', which the plane does not act on yet; nothing changed`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal NoBindingList",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the approval package has no binding list of the artefacts it binds; a new package must list them`\n",
    ),
    (
        "set-back NoBindingList",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the approval package has no binding list of the artefacts it binds; a new package must list them`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal BadBindingList",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the approval package's binding list does not read: the binding list is not closed`\n",
    ),
    (
        "set-back BadBindingList",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the approval package's binding list does not read: the binding list is not closed`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal ArtefactMissing",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the binding list's 'analysis' entry names artefact 4, which the issue does not have`\n",
    ),
    (
        "set-back ArtefactMissing",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the binding list's 'analysis' entry names artefact 4, which the issue does not have`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal DigestMismatch",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the 'plan' artefact 2 has sha256 1111111111111111111111111111111111111111111111111111111111111111, not the 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8 its binding entry lists`\n",
    ),
    (
        "set-back DigestMismatch",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the 'plan' artefact 2 has sha256 1111111111111111111111111111111111111111111111111111111111111111, not the 9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8 its binding entry lists`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal StoreRefused",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `the blob store refused the 'decision' artefact 3: the blob is too large`\n",
    ),
    (
        "set-back StoreRefused",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `the blob store refused the 'decision' artefact 3: the blob is too large`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal UnreadSender",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `'plan approved' was set by hand, and who set it cannot be read`\n",
    ),
    (
        "set-back UnreadSender",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `'plan approved' was set by hand, and who set it cannot be read`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "refusal CommandFirst",
        "<!-- mintswarm: answer 71 -->\n\nNot done: `'plan approved' was set by hand after an 'approve' or 'reject' that decides first`\n",
    ),
    (
        "set-back CommandFirst",
        "<!-- mintswarm: set-back 70 -->\n\n`msw-state` went back to `awaiting approval`: `'plan approved' was set by hand after an 'approve' or 'reject' that decides first`.\n\nTo approve, comment `approve` on a line of its own.\n",
    ),
    (
        "named refusal NoOwner",
        "<!-- mintswarm: answer 71 -->\n<!-- mintswarm: refused {\"reasons\":[\"NoOwner\"],\"missing\":[]} -->\n\nNot done: `the issue has no owner who filed it or an ancestor`\n",
    ),
    (
        "help none",
        "<!-- mintswarm: answer 72 -->\n\nNo approval is awaited on this issue, so no command applies now.\n",
    ),
    (
        "hint slash none",
        "<!-- mintswarm: answer 72 -->\n\n`/approve` is not a command.\n\nNo approval is awaited on this issue, so no command applies now.\n",
    ),
    (
        "hint approve none",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `approve`?\n\nNo approval is awaited on this issue, so no command applies now.\n",
    ),
    (
        "hint reject none",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `reject`?\n\nNo approval is awaited on this issue, so no command applies now.\n",
    ),
    (
        "hint help none",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `help`?\n\nNo approval is awaited on this issue, so no command applies now.\n",
    ),
    (
        "help plan",
        "<!-- mintswarm: answer 72 -->\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the plan in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the plan in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint slash plan",
        "<!-- mintswarm: answer 72 -->\n\n`/approve` is not a command.\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the plan in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the plan in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint approve plan",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `approve`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the plan in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the plan in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint reject plan",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `reject`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the plan in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the plan in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint help plan",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `help`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the plan in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the plan in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "help design",
        "<!-- mintswarm: answer 72 -->\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the design in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the design in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint slash design",
        "<!-- mintswarm: answer 72 -->\n\n`/approve` is not a command.\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the design in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the design in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint approve design",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `approve`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the design in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the design in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint reject design",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `reject`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the design in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the design in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint help design",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `help`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the design in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the design in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "help decomposition",
        "<!-- mintswarm: answer 72 -->\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the decomposition in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the decomposition in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint slash decomposition",
        "<!-- mintswarm: answer 72 -->\n\n`/approve` is not a command.\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the decomposition in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the decomposition in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint approve decomposition",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `approve`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the decomposition in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the decomposition in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint reject decomposition",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `reject`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the decomposition in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the decomposition in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "hint help decomposition",
        "<!-- mintswarm: answer 72 -->\n\nDid you mean `help`?\n\n<details><summary>Commands</summary>\n\n- `approve`: approve the decomposition in the latest approval package; the comment's other lines are a note.\n- `reject`: reject the decomposition in the latest approval package; the comment's other lines are a note.\n- `help`: reply with the commands valid on this issue now.\n\nA command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.\n\n</details>\n",
    ),
    (
        "pr hint",
        "<!-- mintswarm: answer 73 -->\n\nA pull request is approved by a GitHub review of its head commit; an `approve` comment is no approval.\n\nGive the [review](https://github.com/o/r/pull/9/files).\n",
    ),
    (
        "merge ready reviews checks",
        "<!-- mintswarm: merge ready -->\n\nHead: `0123456789abcdef0123456789abcdef01234567`\n\n- Approved by `zmij` ([review](https://github.com/o/r/pull/9#pullrequestreview-1))\n- Approved by `other` ([review](https://github.com/o/r/pull/9#pullrequestreview-2))\n\n<details><summary>Checks (3)</summary>\n\n- Check `gates-matrix`: `success`\n- Check `ci`: `pending`\n- Check `lint`: `failure`\n\n</details>\n",
    ),
    (
        "merge ready reviews",
        "<!-- mintswarm: merge ready -->\n\nHead: `0123456789abcdef0123456789abcdef01234567`\n\n- Approved by `zmij` ([review](https://github.com/o/r/pull/9#pullrequestreview-1))\n",
    ),
    (
        "merge ready checks",
        "<!-- mintswarm: merge ready -->\n\nHead: `0123456789abcdef0123456789abcdef01234567`\n\n<details><summary>Checks (1)</summary>\n\n- Check `ci`: `pending`\n\n</details>\n",
    ),
    (
        "merge ready bare",
        "<!-- mintswarm: merge ready -->\n\nHead: `0123456789abcdef0123456789abcdef01234567`\n",
    ),
    (
        "merge refused every reason",
        "<!-- mintswarm: merge refused 0123456789abcdef0123456789abcdef01234567 -->\n<!-- mintswarm: refused {\"reasons\":[\"NoLinkedIssue\",\"IssueUntrusted\",\"IssueNotAwaitingMerge\",\"NotOpen\",\"Draft\",\"WrongBase\",\"NotFactoryBranch\",\"ForkHead\",\"Hold\",\"MergeabilityUnknown\",\"NotMergeable\",\"Conflict\",\"ChecksNotAtHead\",\"NoRequiredCiCheck\",\"RequiredCiSuiteMissing\",\"ForeignRequiredCiRun\",\"SuiteNotSucceeded\",\"RunNotSucceeded\",\"NoGlossaryCheck\",\"TooManyStatuses\",\"StatusNotSucceeded\",\"UnresolvedThreads\",\"ReviewRerequested\",\"ApprovalsNotTrusted\",\"NotCovered\",\"ShapeChanged\",\"HeadNotApproved\",\"ForeignIssue\",\"NoApprovalSteer\",\"ApprovalWithdrawn\",\"NotOpenedByBee\",\"NoChangedFiles\",\"NonGlossaryFile\",\"NoGlossaryMarker\",\"SourceNotSingle\",\"SourceUnreadable\",\"SourceNotRecord\",\"SourceByBot\",\"SourceNotPermitted\",\"SourceNotBefore\",\"SteerOnGlossaryPr\",\"SteerOnJudgedPr\",\"RecordTool\",\"RecordHead\",\"FloorFailed\",\"FloorHit\",\"HardTrigger\",\"LowConfidence\",\"NoChanges\",\"SafetyVerdict\",\"ChangedDuringChecks\",\"LandingCheckNotPosted\"],\"missing\":[\"gates\",\"lint\"]} -->\n\nNot merged at head `0123456789abcdef0123456789abcdef01234567`:\n\n- `the branch links no issue`\n- `the linked issue is not trusted: a trusted actor must set its trusted label, and a label that is already there must be removed and set again`\n- `the linked issue is not awaiting merge`\n- `the pull request is not open`\n- `the pull request is a draft`\n- `the pull request targets another base`\n- `the head branch is not a factory branch`\n- `the head branch is not in this repository`\n- `the pull request carries the hold label`\n- `GitHub has not worked out whether the pull request is mergeable`\n- `GitHub reports the pull request not mergeable`\n- `the pull request conflicts with its base`\n- `the checks were read at another commit than the head`\n- `a required CI check is missing: gates, lint`\n- `a required CI check's suite is missing`\n- `a run in a required CI check's suite is by another App`\n- `a check suite has not succeeded`\n- `a check run has not succeeded`\n- `the glossary check has not succeeded`\n- `there are more statuses than one page shows`\n- `a commit status has not succeeded`\n- `a review thread is unresolved`\n- `a review was requested again`\n- `no approval is trusted`\n- `the approvals do not cover every approval group`\n- `an approval was not shown to keep the approved shape`\n- `the head moved since it was checked`\n- `the head branch names another issue`\n- `no approval steer names the head`\n- `a later steer withdraws the approval`\n- `the glossary pull request was not opened by the bee`\n- `the glossary pull request changes no file`\n- `the glossary pull request changes a file outside the glossary`\n- `the glossary pull request's body has no glossary marker`\n- `the glossary pull request does not cite exactly one source comment`\n- `the glossary pull request's source comment cannot be read`\n- `the glossary pull request's source is not an approval record`\n- `the glossary pull request's source was written by another bot`\n- `the glossary pull request's source author may not approve it`\n- `the glossary pull request's source was not written before it`\n- `a steer is on the glossary pull request`\n- `a steer is on the pull request`\n- `the landing decision record does not read as one`\n- `the landing decision record judged another pull request or head`\n- `the landing floor is not usable`\n- `a landing floor rule hit`\n- `the landing judgement holds a hard trigger`\n- `the landing judgement's confidence is too low`\n- `the pull request changes no file`\n- `the judgement gives no safe verdict on a protected path or a waived hard trigger`\n- `the pull request changed during the checks`\n- `the keeper could not set mintswarm/landing to success`\n",
    ),
    (
        "merge refused no missing",
        "<!-- mintswarm: merge refused 0123456789abcdef0123456789abcdef01234567 -->\n<!-- mintswarm: refused {\"reasons\":[\"NoRequiredCiCheck\",\"Draft\"],\"missing\":[]} -->\n\nNot merged at head `0123456789abcdef0123456789abcdef01234567`:\n\n- `a required CI check is missing`\n- `the pull request is a draft`\n",
    ),
    (
        "review again pushed",
        "<!-- mintswarm: review again 74 -->\n\nReview requested again from `zmij`: their approval of commit `0123456789abcdef0123456789abcdef01234567` was dismissed when commit `0123456789abcdef0123456789abcdef012345679f86d081884c7d659a2feb1b` was pushed.\n",
    ),
    (
        "review again by hand",
        "<!-- mintswarm: review again 74 -->\n\nReview requested again from `zmij`: their approval of commit `0123456789abcdef0123456789abcdef01234567` was dismissed.\n",
    ),
    (
        "review again bare",
        "<!-- mintswarm: review again 74 -->\n\nReview requested again from `zmij`: their approval was dismissed.\n",
    ),
];

#[test]
fn every_message_says_what_it_said_before() {
    let messages = messages();
    assert_eq!(messages.len(), PINS.len());
    for (name, body) in messages {
        let pinned = PINS
            .iter()
            .find(|(pin, _)| *pin == name)
            .map(|(_, text)| *text)
            .unwrap_or_else(|| panic!("no pin for {name}"));
        assert_eq!(body, pinned, "{name}");
    }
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

#[test]
fn the_judged_records_are_what_the_judged_scripts_printed() {
    let plan = include_str!("fixtures/approval-record/judged-plan.md");
    let decomposition = include_str!("fixtures/approval-record/judged-decomposition.md");
    let messages = Messages::builtin();
    assert_eq!(text(judged_record(&messages, &judged_plan(true))), plan);
    let exemption = "- Experimental exemption: every path of the plan lies in an experimental \
                     folder, so its confidence, its hard triggers and the other floor rules do \
                     not count.\n";
    assert_eq!(
        text(judged_record(&messages, &judged_plan(false))),
        plan.replace(exemption, "")
    );
    assert_eq!(
        text(judged_record(&messages, &judged_decomposition())),
        decomposition
    );
}
