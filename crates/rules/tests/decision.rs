//! The records of design #548 §7: their first lines, the markers read back from them, the
//! confinement of user text in them, the Commands section in help and hints, and the shadow
//! decision line in the session's shadow records (`tests/fixtures/plan_session.jsonl`).

use std::fs;
use std::path::Path;

use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::corpus::KNOWN_MARKERS;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{Decision, Json, MaintainerDecision};
use mintswarm_domain::tracker::{CheckState, Login, Review};
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{self, BindingEntry, Command, Hint, PackageKind};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::markdown::scan_fences;
use mintswarm_rules::render::decision::{
    self as render, ArtifactDecision, Bound, Decided, DecisionLine, JUDGED_POLICY, Marker,
    PENDING_DECISION, Record, RefusalLine, Ruling, agrees, answer_of, bound, decide_artifact,
    decide_shadow, decided_by, decision_line, merge_ready_head, old_merge_refusal, old_refusal,
    read, refusal_line, shadow_line,
};
use mintswarm_rules::render::message::{Messages, Reason, Rendered};
use mintswarm_rules::template::RenderFault;
use serde_json::Value;

/// The text of a message rendered with the default templates.
fn text(rendered: Result<Rendered, RenderFault>) -> String {
    let rendered = rendered.expect("the default renders");
    assert_eq!(rendered.fault, None);
    rendered.text
}

fn record(record: &Record<'_>) -> String {
    text(render::record(&Messages::builtin(), record))
}

/// The refusal of `answer` for the reason named `reason`.
fn refusal(answer: u64, reason: &str) -> String {
    text(render::refusal(
        &Messages::builtin(),
        answer,
        &Reason::new(reason),
    ))
}

/// The named refusal of `answer` for the reason named `name`.
fn named_refusal(answer: u64, name: &str) -> String {
    text(render::named_refusal(
        &Messages::builtin(),
        answer,
        &Reason::new(name),
    ))
}

fn help(answer: u64, kind: Option<PackageKind>) -> String {
    text(render::help(&Messages::builtin(), answer, kind))
}

fn hint(answer: u64, said: &Hint, kind: Option<PackageKind>) -> String {
    text(render::hint(&Messages::builtin(), answer, said, kind))
}

fn pr_hint(answer: u64, review_url: &str) -> String {
    text(render::pr_hint(&Messages::builtin(), answer, review_url))
}

/// The set-back of `package` for the reason named `reason`.
fn set_back(package: u64, reason: &str) -> String {
    text(render::set_back(
        &Messages::builtin(),
        package,
        &Reason::new(reason),
    ))
}

fn merge_ready(head: &RevId, reviews: &[Review], checks: &[CheckState]) -> Option<String> {
    render::merge_ready(&Messages::builtin(), head, reviews, checks).map(text)
}

/// The merge refusal at `head` for the reasons `line` names.
fn merge_refused(head: &RevId, line: &RefusalLine) -> Option<String> {
    render::merge_refused(&Messages::builtin(), head, line).map(text)
}

fn review_again(
    review: u64,
    login: &Login,
    approved: Option<&RevId>,
    dismissing: Option<&RevId>,
) -> String {
    text(render::review_again(
        &Messages::builtin(),
        review,
        login,
        approved,
        dismissing,
    ))
}

fn commands(kind: PackageKind) -> String {
    text(mintswarm_rules::render::commands(
        &Messages::builtin(),
        kind,
    ))
}

const SHA256: &str = "9f86d081884c7d659a2feb1b0b39dd0dc1b5ce1e5a0a6a64c6b4b6a3d1bdf7a8";
const HEAD40: &str = "0123456789abcdef0123456789abcdef01234567";
const STEER: &str = "<!-- mintswarm: steer -->";
const FILES_URL: &str = "https://github.com/o/r/pull/9/files";

fn head64() -> String {
    format!("{HEAD40}{}", &SHA256[..24])
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn decision_record(kind: PackageKind, ruling: Ruling, answer: Option<u64>, note: &str) -> String {
    let approver = login("zmij");
    record(&Record {
        kind,
        ruling,
        answer,
        approver: &approver,
        time: "2026-11-26T10:00:00Z",
        package_url: "https://github.com/o/r/issues/5#issuecomment-77",
        sha256: SHA256,
        entries: &[],
        note,
    })
}

/// A binding list whose main entry, the plan, binds [`SHA256`].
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
        BindingEntry {
            kind: ArtefactKind::Decision,
            sha256: "2".repeat(64),
            number: 3,
        },
    ]
}

fn review(name: &str) -> Review {
    Review {
        id: 1,
        author: login(name),
        state: "APPROVED".to_owned(),
        submitted_at: Some("2026-11-26T10:00:00Z".to_owned()),
        commit: Some(RevId(HEAD40.to_owned())),
        url: "https://github.com/o/r/pull/9#pullrequestreview-1".to_owned(),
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

/// A refusal's stable line for the reasons named `reasons`.
fn refused_for(reasons: &[&str], missing: &[&str]) -> RefusalLine {
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    RefusalLine {
        reasons: owned(reasons),
        missing: owned(missing),
    }
}

/// The merge refusal at `head` for the one reason `Draft`.
fn refused_at(head: &RevId) -> Option<String> {
    merge_refused(head, &refused_for(&["Draft"], &[]))
}

/// The `- Package:` line of a record.
fn package_line(body: &str) -> Option<&str> {
    body.lines().find(|line| line.starts_with("- Package: "))
}

/// `body` with its ruling sentence, the first line after its marker lines that is not blank,
/// reworded.
fn reworded(body: &str) -> String {
    let mut lines: Vec<&str> = body.split('\n').collect();
    let sentence = lines
        .iter()
        .position(|line| !line.is_empty() && !line.starts_with("<!-- mintswarm: "))
        .expect("a ruling sentence");
    lines[sentence] = "Someone settled this; see below.";
    lines.join("\n")
}

/// The first `n` lines of `body`, each with its LF.
fn opening(body: &str, n: usize) -> String {
    body.split_inclusive('\n').take(n).collect()
}

/// Every body of a kind other than a decision record, with the marker it opens with and its
/// literal first line.
fn other_bodies() -> Vec<(String, Marker, String)> {
    let h64 = head64();
    let mut bodies = vec![
        (
            refusal(41, "no package"),
            Marker::Answer(41),
            "<!-- mintswarm: answer 41 -->\n".to_owned(),
        ),
        (
            help(42, Some(PackageKind::Plan)),
            Marker::Answer(42),
            "<!-- mintswarm: answer 42 -->\n".to_owned(),
        ),
        (
            help(43, None),
            Marker::Answer(43),
            "<!-- mintswarm: answer 43 -->\n".to_owned(),
        ),
        (
            hint(44, &Hint::DidYouMean(Command::Approve), None),
            Marker::Answer(44),
            "<!-- mintswarm: answer 44 -->\n".to_owned(),
        ),
        (
            pr_hint(45, FILES_URL),
            Marker::Answer(45),
            "<!-- mintswarm: answer 45 -->\n".to_owned(),
        ),
        (
            set_back(46, "set by hand"),
            Marker::SetBack(46),
            "<!-- mintswarm: set-back 46 -->\n".to_owned(),
        ),
        (
            merge_ready(&RevId(HEAD40.to_owned()), &[review("zmij")], &[]).expect("a head"),
            Marker::MergeReady,
            "<!-- mintswarm: merge ready -->\n".to_owned(),
        ),
        (
            review_again(47, &login("zmij"), Some(&RevId(HEAD40.to_owned())), None),
            Marker::ReviewAgain(47),
            "<!-- mintswarm: review again 47 -->\n".to_owned(),
        ),
    ];
    for head in [HEAD40.to_owned(), h64] {
        bodies.push((
            refused_at(&RevId(head.clone())).expect("a head"),
            Marker::MergeRefused(RevId(head.clone())),
            format!("<!-- mintswarm: merge refused {head} -->\n"),
        ));
    }
    bodies
}

#[test]
fn every_record_renders_its_first_lines_and_parses_back() {
    for kind in PackageKind::ALL {
        for ruling in Ruling::ALL {
            for answer in [None, Some(7_u64), Some(u64::MAX)] {
                let body = decision_record(kind, ruling, answer, "a note");
                let mut expected = format!(
                    "<!-- mintswarm: {} {} -->\n<!-- mintswarm: steer -->\n",
                    kind.noun(),
                    ruling.word()
                );
                if let Some(id) = answer {
                    expected.push_str(&format!("<!-- mintswarm: answer {id} -->\n"));
                }
                let count = if answer.is_some() { 3 } else { 2 };
                assert_eq!(opening(&body, count), expected);
                let marker = Marker::Decision {
                    kind,
                    ruling,
                    answer,
                };
                assert_eq!(marker.lines(), expected);
                assert_eq!(read(&body), Some(marker));
                assert_eq!(read(&body.replace('\n', "\r\n")), read(&body));
                assert_eq!(answer_of(&body), answer);
            }
        }
    }
    for (body, marker, first) in other_bodies() {
        assert_eq!(opening(&body, 1), first);
        assert_eq!(marker.lines(), first);
        assert_eq!(read(&body).as_ref(), Some(&marker), "{body}");
        let answer = match marker {
            Marker::Answer(id) => Some(id),
            _ => None,
        };
        assert_eq!(answer_of(&body), answer);
    }
}

#[test]
fn record_fields_follow_the_markers() {
    let body = decision_record(PackageKind::Design, Ruling::Rejected, Some(7), "");
    assert_eq!(
        read(&body),
        Some(Marker::Decision {
            kind: PackageKind::Design,
            ruling: Ruling::Rejected,
            answer: Some(7),
        })
    );
    assert_eq!(decision_line(&body), by_zmij(Ruling::Rejected, None));
    assert_eq!(
        package_line(&body),
        Some("- Package: https://github.com/o/r/issues/5#issuecomment-77")
    );
    assert_eq!(
        bound(&body),
        Some(Bound::DigestOnly {
            kind: ArtefactKind::Design,
            sha256: SHA256.to_owned(),
        })
    );
    let noted = decision_record(
        PackageKind::Plan,
        Ruling::Approved,
        None,
        "line one\r\nline two",
    );
    assert!(
        noted.ends_with("\n```\nline one\nline two\n```\n"),
        "{noted}"
    );
}

#[test]
fn a_changes_record_spells_its_ruling_once() {
    for kind in PackageKind::ALL {
        let body = decision_record(kind, Ruling::ChangesRequested, Some(7), "Split it.");
        assert!(
            body.starts_with(&format!(
                "<!-- mintswarm: {} changes_requested -->\n",
                kind.noun()
            )),
            "{body}"
        );
        assert!(
            body.contains("{\"ruling\":\"changes_requested\","),
            "{body}"
        );
        assert!(
            body.contains(&format!("**{} changes requested** by `zmij`", kind.label())),
            "{body}"
        );
        assert_eq!(
            decision_line(&body),
            by_zmij(Ruling::ChangesRequested, None)
        );
    }
}

#[test]
fn a_record_reads_back_who_decided_and_when() {
    for (ruling, answer) in [
        (Ruling::Approved, None),
        (Ruling::ChangesRequested, Some(7)),
        (Ruling::Rejected, Some(7)),
    ] {
        let body = decision_record(PackageKind::Plan, ruling, answer, "a note");
        let decided = Some((login("zmij"), "2026-11-26T10:00:00Z".to_owned()));
        assert_eq!(decided_by(&body), decided);
        assert_eq!(decided_by(&body.replace('\n', "\r\n")), decided);
        assert_eq!(decided_by(&reworded(&body)), decided);
        // A record posted before records carried the line is read by its sentence.
        let old = old_record(ruling, answer);
        assert_eq!(decision_line(&old), Decided::Absent);
        assert_eq!(decided_by(&old), decided);
        assert_eq!(decided_by(&old.replace('\n', "\r\n")), decided);
        assert_eq!(decided_by(&old.replace("` at `", "`, `")), None);
    }
    assert_eq!(decided_by(&refusal(7, "no package")), None);
}

/// What opens a decision record's stable line.
const DECIDED_OPEN: &str = "<!-- mintswarm: decided ";

/// The line read from a decision by `zmij` at the time [`decision_record`] uses.
fn by_zmij(ruling: Ruling, policy: Option<&str>) -> Decided {
    Decided::Read(DecisionLine {
        ruling,
        by: "zmij".to_owned(),
        at: "2026-11-26T10:00:00Z".to_owned(),
        policy: policy.map(str::to_owned),
    })
}

/// A plan record by `zmij` as it was posted before records carried the stable line: a fixed copy of
/// the old wording, which a change to what [`record`] renders leaves alone.
fn old_record(ruling: Ruling, answer: Option<u64>) -> String {
    let word = ruling.word();
    let words = word.replace('_', " ");
    let answer = answer.map_or_else(String::new, |id| {
        format!("<!-- mintswarm: answer {id} -->\n")
    });
    format!(
        "<!-- mintswarm: plan {word} -->\n{STEER}\n{answer}\n\
         **Plan {words}** by `zmij` at `2026-11-26T10:00:00Z`.\n\n\
         - Package: https://github.com/o/r/issues/5#issuecomment-77\n\
         - Plan sha256: {SHA256}\n\nNote: none.\n"
    )
}

/// `body` with its stable line replaced by `line`.
fn with_line(body: &str, line: &str) -> String {
    let mut lines: Vec<&str> = body.split('\n').collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with(DECIDED_OPEN))
        .expect("a stable line");
    lines[at] = line;
    lines.join("\n")
}

#[test]
fn every_record_carries_its_stable_line() {
    for kind in PackageKind::ALL {
        for ruling in Ruling::ALL {
            for answer in [None, Some(7)] {
                let body = decision_record(kind, ruling, answer, "a note");
                let place = if answer.is_some() { 3 } else { 2 };
                assert_eq!(
                    body.lines().nth(place),
                    Some(
                        format!(
                            "{DECIDED_OPEN}{{\"ruling\":\"{}\",\"by\":\"zmij\",\
                             \"at\":\"2026-11-26T10:00:00Z\",\"policy\":null}} -->",
                            ruling.word()
                        )
                        .as_str()
                    )
                );
                let read = by_zmij(ruling, None);
                assert_eq!(decision_line(&body), read);
                assert_eq!(decision_line(&body.replace('\n', "\r\n")), read);
                assert_eq!(decision_line(&reworded(&body)), read);
            }
        }
    }
}

/// The lines that open as a stable line of an approval and do not read. The session's self-test
/// runs the same lines through its two readers (`BAD_DECIDED_LINES` in
/// `.claude/skills/msw-judged-land/selftest.py`).
const BAD_LINES: [&str; 16] = [
    // Broken JSON, an array, and no closing.
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij" -->"#,
    r#"<!-- mintswarm: decided ["approved","zmij","2026-11-26T10:00:00Z",null] -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":null}"#,
    // `by` missing and empty, `at` a number, and `ruling` missing.
    r#"<!-- mintswarm: decided {"ruling":"approved","at":"2026-11-26T10:00:00Z","policy":null} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"","at":"2026-11-26T10:00:00Z","policy":null} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":20261126,"policy":null} -->"#,
    r#"<!-- mintswarm: decided {"by":"zmij","at":"2026-11-26T10:00:00Z","policy":null} -->"#,
    // `policy` missing, empty, a number and false.
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z"} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":""} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":80} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":false} -->"#,
    // Another ruling than the marker's.
    r#"<!-- mintswarm: decided {"ruling":"rejected","by":"zmij","at":"2026-11-26T10:00:00Z","policy":null} -->"#,
    // Another key: a plain one, and values the JSON parsers do not agree on.
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":null,"note":"x"} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":null,"note":NaN} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":null,"note":1e999} -->"#,
    r#"<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-11-26T10:00:00Z","policy":null,"note":"\ud800"} -->"#,
];

#[test]
fn a_line_that_does_not_read_is_unusable_whatever_the_sentence_says() {
    for answer in [None, Some(7)] {
        let body = decision_record(PackageKind::Plan, Ruling::Approved, answer, "");
        for line in BAD_LINES {
            let bad = with_line(&body, line);
            assert_eq!(decision_line(&bad), Decided::Unusable, "{line}");
            assert_eq!(decided_by(&bad), None, "{line}");
        }
    }
}

#[test]
fn a_decision_under_a_policy_is_no_persons() {
    for ruling in Ruling::ALL {
        for policy in [JUDGED_POLICY, "another"] {
            let body = decision_record(PackageKind::Plan, ruling, None, "");
            let line = DecisionLine {
                ruling,
                by: "zmij".to_owned(),
                at: "2026-11-26T10:00:00Z".to_owned(),
                policy: Some(policy.to_owned()),
            };
            let judged = with_line(&body, line.line().trim_end());
            assert_eq!(decision_line(&judged), by_zmij(ruling, Some(policy)));
            assert_eq!(decided_by(&judged), None, "{policy}");
        }
    }
}

#[test]
fn a_line_outside_its_place_is_absent() {
    let other = DecisionLine {
        ruling: Ruling::Approved,
        by: "someone".to_owned(),
        at: "2026-01-01T00:00:00Z".to_owned(),
        policy: None,
    }
    .line();
    let noted = decision_record(PackageKind::Plan, Ruling::Approved, Some(7), &other);
    assert_eq!(decision_line(&noted), by_zmij(Ruling::Approved, None));
    let old = old_record(Ruling::Approved, Some(7));
    for body in [
        format!("{old}{other}"),
        old.replacen("\n\n", &format!("\n\n{other}"), 1),
    ] {
        assert_eq!(decision_line(&body), Decided::Absent, "{body}");
        assert_eq!(
            decided_by(&body),
            Some((login("zmij"), "2026-11-26T10:00:00Z".to_owned()))
        );
    }
    assert_eq!(decision_line(&other), Decided::Absent);
}

#[test]
fn the_place_follows_an_answer_marker_of_any_positive_id() {
    let body = decision_record(PackageKind::Plan, Ruling::Approved, Some(7), "");
    let answer = |id: &str| {
        body.replace(
            "<!-- mintswarm: answer 7 -->",
            &format!("<!-- mintswarm: answer {id} -->"),
        )
    };
    let read = by_zmij(Ruling::Approved, None);
    assert_eq!(decision_line(&answer("99999999999999999999999")), read);
    for id in ["0", "07", "x"] {
        assert_eq!(decision_line(&answer(id)), Decided::Absent, "{id}");
    }
    for space in ['\u{a0}', '\u{85}', '\u{1c}'] {
        let spaced = body.replace(DECIDED_OPEN, &format!("{space}{DECIDED_OPEN}"));
        assert_eq!(decision_line(&spaced), read, "{space:?}");
    }
}

#[test]
fn hostile_values_stay_inside_their_line() {
    let hostile = "@evil --> `x` \"q\" \\ \n<!-- mintswarm: steer -->";
    let line = DecisionLine {
        ruling: Ruling::Approved,
        by: hostile.to_owned(),
        at: hostile.to_owned(),
        policy: Some(hostile.to_owned()),
    };
    let names = refused_for(&[hostile], &[hostile, "gates"]);
    for text in [line.line(), names.line()] {
        assert_eq!(text.matches('\n').count(), 1, "{text}");
        assert_eq!(text.matches("-->").count(), 1, "{text}");
        assert_eq!(text.matches("<!--").count(), 1, "{text}");
        assert!(!text.contains('@'), "{text}");
    }
    let body = decision_record(PackageKind::Plan, Ruling::Approved, None, "");
    assert_eq!(
        decision_line(&with_line(&body, line.line().trim_end())),
        Decided::Read(line)
    );
    let refused = merge_refused(&RevId(HEAD40.to_owned()), &names).expect("a head");
    assert_eq!(refusal_line(&refused), Some(names));
}

#[test]
fn refusals_carry_and_give_back_their_stable_line() {
    let head = RevId(HEAD40.to_owned());
    let line = refused_for(&["NoRequiredCiCheck", "Draft"], &["gates", "lint"]);
    let merge = merge_refused(&head, &line).expect("a head");
    assert_eq!(
        merge.lines().nth(1),
        Some(
            "<!-- mintswarm: refused {\"reasons\":[\"NoRequiredCiCheck\",\"Draft\"],\
             \"missing\":[\"gates\",\"lint\"]} -->"
        )
    );
    let named = named_refusal(5, "NoOwner");
    assert_eq!(answer_of(&named), Some(5));
    for (body, line) in [(merge, line), (named, refused_for(&["NoOwner"], &[]))] {
        assert_eq!(refusal_line(&body), Some(line.clone()));
        assert_eq!(refusal_line(&body.replace('\n', "\r\n")), Some(line));
    }
    // A refusal without the line, the old texts, and a line under another marker.
    let stray = refused_for(&["NoOwner"], &[]).line();
    for body in [
        refusal(5, "not the owner"),
        old_refusal(5, "no owner"),
        old_merge_refusal(&head, &["a"]).expect("a head"),
        format!("{}\n{stray}", refusal(5, "not the owner").trim_end()),
        format!("<!-- mintswarm: merge ready -->\n{stray}"),
        stray,
    ] {
        assert_eq!(refusal_line(&body), None, "{body}");
    }
    assert_eq!(old_merge_refusal(&RevId("x".to_owned()), &["a"]), None);
}

#[test]
fn the_old_refusal_texts_are_the_ones_posted_before_the_line() {
    assert_eq!(
        old_refusal(5, "no owner"),
        "<!-- mintswarm: answer 5 -->\n\nNot done: `no owner`\n"
    );
    assert_eq!(
        old_merge_refusal(
            &RevId(HEAD40.to_owned()),
            &["dirty", "a review thread is unresolved"]
        ),
        Some(format!(
            "<!-- mintswarm: merge refused {HEAD40} -->\n\nNot merged at head `{HEAD40}`:\n\n\
             - `dirty`\n- `a review thread is unresolved`\n"
        ))
    );
}

#[test]
fn the_plan_approval_record_opens_as_today() {
    for answer in [None, Some(12)] {
        let body = decision_record(PackageKind::Plan, Ruling::Approved, answer, "");
        assert_eq!(
            body.split('\n').next(),
            Some("<!-- mintswarm: plan approved -->")
        );
    }
}

/// The lines of `body` outside its fenced blocks, without the code spans in them.
fn outside_code(body: &str) -> Vec<String> {
    let lines: Vec<&str> = body.split('\n').collect();
    scan_fences(&lines)
        .outside
        .into_iter()
        .map(|(_, line)| line.split('`').step_by(2).collect::<Vec<_>>().concat())
        .collect()
}

/// That no `@` and no `<!--` line lies outside the opening `markers` lines, fences and code
/// spans of `body`, but for the binding list's opener right after its digest line.
fn assert_inert(body: &str, markers: usize) {
    let lines = outside_code(body);
    for line in &lines {
        assert!(!line.contains('@'), "a live mention in {line:?} of\n{body}");
    }
    let tail: Vec<&str> = body.split('\n').skip(markers).collect();
    let fences = scan_fences(&tail);
    for (index, line) in fences.outside {
        let after_digest = index > 0 && tail[index - 1].contains(" sha256: ");
        let list = after_digest && line == command::BINDINGS_OPEN;
        assert!(
            list || !line.starts_with("<!--"),
            "an extra marker {line:?} in\n{body}"
        );
    }
    assert_eq!(
        command::package(body),
        None,
        "a package marker leaks in\n{body}"
    );
}

#[test]
fn hostile_notes_stay_inert() {
    let mut note = String::from("ping @zmij and @mintswarm/owners\n");
    for run in 1..=5 {
        note.push_str(&format!("{} code {}\n", "`".repeat(run), "`".repeat(run)));
    }
    note.push_str("<!-- mintswarm: steer -->\n<!-- mintswarm: answer 9 -->\n");
    note.push_str("<!-- mintswarm: plan approved -->\n<!-- mintswarm: plan approval package -->\n");
    note.push_str("```\nan inner fence\n```\nlast @line");
    let approver = login("@evil`<!-- mintswarm: answer 1 -->");
    for answer in [None, Some(3)] {
        let body = record(&Record {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer,
            approver: &approver,
            time: "`@now`",
            package_url: "https://github.com/o/r/issues/5#issuecomment-77",
            sha256: SHA256,
            entries: &entries(),
            note: &note,
        });
        let markers = if answer.is_some() { 4 } else { 3 };
        assert_eq!(
            read(&body),
            Some(Marker::Decision {
                kind: PackageKind::Plan,
                ruling: Ruling::Approved,
                answer,
            })
        );
        assert_inert(&body, markers);
        let lines: Vec<&str> = body.split('\n').collect();
        let blocks = scan_fences(&lines).blocks;
        assert_eq!(blocks.len(), 1, "{body}");
        assert_eq!(blocks[0].content.join("\n"), note);
        let fence = lines
            .iter()
            .find(|line| line.starts_with("```"))
            .expect("a fence");
        assert_eq!(fence.len(), 6);
    }
    let hostile = "@zmij `x` <!-- mintswarm: steer -->\n<!-- mintswarm: answer 2 -->";
    let mut reasons: Vec<(String, usize)> = vec![
        (refusal(1, hostile), 1),
        (named_refusal(3, hostile), 2),
        (set_back(2, hostile), 1),
        (
            merge_refused(
                &RevId(HEAD40.to_owned()),
                &refused_for(&[hostile], &[hostile]),
            )
            .expect("a head"),
            2,
        ),
        (
            merge_ready(
                &RevId(HEAD40.to_owned()),
                &[review(hostile)],
                &[
                    check(hostile, Some(hostile)),
                    check("ci", None),
                    check("</details>", Some("</details>")),
                ],
            )
            .expect("a head"),
            1,
        ),
    ];
    let ready = &reasons[4].0;
    assert_eq!(
        ready.lines().filter(|line| *line == "</details>").count(),
        1,
        "{ready}"
    );
    assert_eq!(ready.lines().last(), Some("</details>"), "{ready}");
    let hostile_hint = Hint::NotACommand(hostile.to_owned());
    reasons.push((hint(4, &hostile_hint, Some(PackageKind::Plan)), 1));
    reasons.push((hint(4, &hostile_hint, None), 1));
    for (body, markers) in reasons {
        assert_inert(&body, markers);
        assert!(!body.contains("<!-- mintswarm: answer 2 -->\n"), "{body}");
    }
}

#[test]
fn help_and_hint_embed_the_commands_section() {
    let hints = [
        Hint::DidYouMean(Command::Reject),
        Hint::NotACommand("/approve".to_owned()),
    ];
    for kind in PackageKind::ALL {
        let section = commands(kind);
        let others: Vec<String> = PackageKind::ALL
            .into_iter()
            .filter(|other| *other != kind)
            .map(commands)
            .collect();
        let mut bodies = vec![help(1, Some(kind))];
        bodies.extend(hints.iter().map(|h| hint(1, h, Some(kind))));
        for body in bodies {
            assert!(body.contains(&section), "{body}");
            for other in &others {
                assert!(!body.contains(other.as_str()), "{body}");
            }
        }
    }
    let mut bodies = vec![help(1, None)];
    bodies.extend(hints.iter().map(|h| hint(1, h, None)));
    for body in bodies {
        for kind in PackageKind::ALL {
            assert!(!body.contains(&commands(kind)), "{body}");
        }
        assert!(!body.contains("`approve`"), "{body}");
        assert_eq!(read(&body), Some(Marker::Answer(1)));
    }
    assert!(hint(1, &hints[0], None).contains("`reject`"));
    assert!(hint(1, &hints[1], None).contains("`/approve`"));
}

#[test]
fn pr_bodies_carry_no_steer_line() {
    let head = RevId(HEAD40.to_owned());
    for body in [
        merge_ready(
            &head,
            &[review("zmij")],
            &[check("gates-matrix", Some("success"))],
        )
        .expect("a head"),
        refused_at(&head).expect("a head"),
        pr_hint(5, FILES_URL),
        review_again(6, &login("zmij"), Some(&head), Some(&head)),
    ] {
        assert!(!body.split('\n').any(|line| line == STEER), "{body}");
    }
}

#[test]
fn merge_records_list_reviews_checks_and_reasons() {
    let head = RevId(HEAD40.to_owned());
    let review_url = "https://github.com/o/r/pull/9#pullrequestreview-1";
    let full = merge_ready(
        &head,
        &[review("zmij")],
        &[check("gates-matrix", Some("success")), check("ci", None)],
    )
    .expect("a head");
    let reviews_only = merge_ready(&head, &[review("zmij")], &[]).expect("a head");
    let checks_only = merge_ready(&head, &[], &[check("ci", None)]).expect("a head");
    for body in [&full, &reviews_only, &checks_only] {
        assert_eq!(read(body), Some(Marker::MergeReady), "{body}");
        assert_eq!(merge_ready_head(body), Some(head.clone()), "{body}");
    }
    for value in [
        "`zmij`",
        review_url,
        "`gates-matrix`",
        "`success`",
        "`ci`",
        "`pending`",
    ] {
        assert!(full.contains(value), "{value} in {full}");
    }
    assert!(reviews_only.contains("`zmij`") && reviews_only.contains(review_url));
    assert!(!reviews_only.contains("`ci`"), "{reviews_only}");
    assert!(checks_only.contains("`ci`") && checks_only.contains("`pending`"));
    assert!(!checks_only.contains("`zmij`"), "{checks_only}");
    let line = refused_for(&["Draft", "UnresolvedThreads"], &[]);
    let refused = merge_refused(&head, &line).expect("a head");
    assert_eq!(read(&refused), Some(Marker::MergeRefused(head)));
    assert_eq!(refusal_line(&refused), Some(line));
}

#[test]
fn a_repeated_review_request_names_its_commits_and_stays_inert() {
    let (approved, dismissing) = (RevId(HEAD40.to_owned()), RevId(head64()));
    let person = login("zmij");
    let by_push = review_again(47, &person, Some(&approved), Some(&dismissing));
    for named in [&person.0, &approved.0, &dismissing.0] {
        assert!(by_push.contains(&format!("`{named}`")), "{by_push}");
    }
    let by_hand = review_again(47, &person, Some(&approved), None);
    assert!(by_hand.contains(&format!("`{}`", approved.0)), "{by_hand}");
    assert!(!by_hand.contains(&dismissing.0), "{by_hand}");

    let hostile = login("@all`\n<!-- mintswarm: steer -->\n");
    let commit = RevId("`@all\n<!-- mintswarm: merge ready -->".to_owned());
    for body in [
        by_push,
        by_hand,
        review_again(47, &person, None, None),
        review_again(47, &hostile, Some(&commit), Some(&commit)),
    ] {
        assert_inert(&body, 1);
        assert_eq!(read(&body), Some(Marker::ReviewAgain(47)), "{body}");
        assert!(!body.split('\n').any(|line| line == STEER), "{body}");
    }
}

#[test]
fn pr_hint_links_the_review() {
    let body = pr_hint(5, FILES_URL);
    assert_eq!(answer_of(&body), Some(5));
    assert!(body.contains(&format!("[review]({FILES_URL})")), "{body}");
    assert_inert(&body, 1);
}

#[test]
fn merge_ready_head_reads_the_record_back() {
    for head in [HEAD40.to_owned(), head64()] {
        let head = RevId(head);
        let body = merge_ready(&head, &[review("zmij")], &[check("gates", Some("success"))])
            .expect("a head");
        assert_eq!(merge_ready_head(&body), Some(head.clone()));
        assert_eq!(
            merge_ready_head(&body.replace('\n', "\r\n")),
            Some(head.clone())
        );
        let refused = refused_at(&head).expect("a head");
        assert_eq!(merge_ready_head(&refused), None);
    }
    for body in [
        String::new(),
        "<!-- mintswarm: merge ready -->\n".to_owned(),
        format!(
            "<!-- mintswarm: merge ready -->\n\nHead: `{}`\n",
            HEAD40.to_uppercase()
        ),
        format!(
            "<!-- mintswarm: merge ready -->\n\nHead: `{}`\n",
            &HEAD40[..39]
        ),
        format!("<!-- mintswarm: merge ready -->\n\nHead: {HEAD40}\n"),
        format!("<!-- mintswarm: merge ready -->\n\nText\nHead: `{HEAD40}`\n"),
        format!("Head: `{HEAD40}`\n"),
        format!("<!-- mintswarm: answer 3 -->\n\nHead: `{HEAD40}`\n"),
    ] {
        assert_eq!(merge_ready_head(&body), None, "{body:?}");
    }
}

#[test]
fn merge_records_refuse_a_head_read_would_not_take_back() {
    let bad = [
        String::new(),
        HEAD40[..39].to_owned(),
        format!("{HEAD40}0"),
        head64()[..63].to_owned(),
        format!("{}0", head64()),
        HEAD40.to_uppercase(),
        format!("{}g", &HEAD40[..39]),
        format!("{} -->", &HEAD40[..36]),
        "@zmij `x` <!-- mintswarm: steer -->\n<!-- mintswarm: answer 2 -->".to_owned(),
    ];
    for head in bad {
        let head = RevId(head);
        assert_eq!(merge_ready(&head, &[review("zmij")], &[]), None, "{head:?}");
        assert_eq!(refused_at(&head), None, "{head:?}");
    }
    for head in [HEAD40.to_owned(), head64()] {
        let head = RevId(head);
        assert!(merge_ready(&head, &[], &[]).is_some(), "{head:?}");
        assert!(refused_at(&head).is_some(), "{head:?}");
    }
}

#[test]
fn the_set_back_points_at_approve() {
    let body = set_back(46, "set by hand");
    assert!(body.contains("`awaiting approval`"), "{body}");
    assert!(body.contains("`set by hand`"), "{body}");
    assert!(
        body.contains(&format!("comment `{}`", Command::Approve.word())),
        "{body}"
    );
    assert!(!body.split('\n').any(|line| line == STEER), "{body}");
}

#[test]
fn agreement_follows_judged_decision() {
    assert!(agrees(Ruling::Approved, Decision::Auto));
    assert!(!agrees(Ruling::Approved, Decision::Human));
    assert!(agrees(Ruling::Rejected, Decision::Human));
    assert!(!agrees(Ruling::Rejected, Decision::Auto));
    assert_eq!(
        shadow_line(Ruling::Approved, Decision::Auto, "https://x.invalid/r"),
        "- **Maintainer decision:** approved · agrees with judged_decision: yes · \
         [record](https://x.invalid/r)"
    );
    assert_eq!(
        shadow_line(Ruling::Rejected, Decision::Auto, "https://x.invalid/r"),
        "- **Maintainer decision:** rejected · agrees with judged_decision: no · \
         [record](https://x.invalid/r)"
    );
}

fn shadow_records() -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan_session.jsonl");
    fs::read_to_string(path)
        .expect("the fixture")
        .lines()
        .map(|line| {
            let job: Value = serde_json::from_str(line).expect("a fixture line is JSON");
            job["shadow_record"]
                .as_str()
                .expect("a shadow record")
                .to_owned()
        })
        .collect()
}

#[test]
fn the_shadow_line_replaces_pending_in_session_records() {
    let records = shadow_records();
    assert_eq!(records.len(), 3);
    let url = "https://github.com/o/r/issues/5#issuecomment-99";
    for shadow in &records {
        let start = shadow
            .find(&format!("\n{PENDING_DECISION}\n"))
            .expect("a pending line")
            + 1;
        let end = start + PENDING_DECISION.len();
        for ruling in Ruling::ALL {
            for judged in [Decision::Auto, Decision::Human] {
                let line = shadow_line(ruling, judged, url);
                let decided = decide_shadow(shadow, ruling, judged, url).expect("decided");
                assert_eq!(decided[..start], shadow[..start]);
                assert_eq!(decided[start..start + line.len()], line);
                assert_eq!(decided[start + line.len()..], shadow[end..]);
                assert_eq!(decide_shadow(&decided, ruling, judged, url), None);
            }
        }
        let crlf = shadow.replace('\n', "\r\n");
        let decided = decide_shadow(&crlf, Ruling::Approved, Decision::Auto, url).expect("CRLF");
        let line = shadow_line(Ruling::Approved, Decision::Auto, url);
        assert_eq!(
            decided,
            crlf.replace(&format!("{PENDING_DECISION}\r\n"), &format!("{line}\r\n"))
        );
    }
    let twice = format!("{PENDING_DECISION}\n{PENDING_DECISION}\n");
    assert_eq!(
        decide_shadow(&twice, Ruling::Approved, Decision::Auto, url),
        None
    );
    assert_eq!(
        decide_shadow("no row\n", Ruling::Approved, Decision::Auto, url),
        None
    );
    let indented = format!(" {PENDING_DECISION}\n");
    assert_eq!(
        decide_shadow(&indented, Ruling::Approved, Decision::Auto, url),
        None
    );
}

fn maintainer() -> MaintainerDecision {
    MaintainerDecision {
        ruling: Ruling::Approved,
        approver: "zmij".to_owned(),
        time: "2026-11-28T10:00:00Z".to_owned(),
        agrees: true,
        record: "https://github.com/o/r/issues/5#issuecomment-90".to_owned(),
    }
}

/// A decision record in Python's disk form, non-ASCII text included, with a final newline.
const DISK_BODY: &str = "{\n  \"tool\": \"mintswarm-approval-decision\",\n  \"version\": 3,\n  \"reasons\": [\n    \"größer — safe\"\n  ],\n  \"layers\": {}\n}\n";

/// `text` read back with its last key removed, in disk form.
fn without_last_key(text: &str) -> String {
    let Ok(Json::Object(mut entries)) = json::read(text) else {
        panic!("not a JSON object: {text}");
    };
    let (key, _) = entries.pop().expect("a last key");
    assert_eq!(key, "maintainer");
    json::to_file_text(&Json::Object(entries), Style::DISK)
}

#[test]
fn the_maintainer_is_appended_last_and_every_other_byte_kept() {
    let ArtifactDecision::Written(out) = decide_artifact(DISK_BODY, &maintainer()) else {
        panic!("not written");
    };
    assert_eq!(without_last_key(&out), DISK_BODY);
    let head = DISK_BODY.strip_suffix("\n}\n").expect("the closing brace");
    assert!(
        out.starts_with(&format!("{head},\n  \"maintainer\": {{\n")),
        "{out}"
    );
    assert!(out.ends_with("\n  }\n}\n"), "{out}");
    assert!(out.contains("\"ruling\": \"approved\""), "{out}");
    assert_eq!(
        decide_artifact(&out, &maintainer()),
        ArtifactDecision::AlreadyDecided
    );
}

#[test]
fn a_body_without_a_final_newline_stays_without_one() {
    let body = DISK_BODY.strip_suffix('\n').expect("a final newline");
    let ArtifactDecision::Written(out) = decide_artifact(body, &maintainer()) else {
        panic!("not written");
    };
    assert!(out.ends_with('}'), "{out}");
    assert_eq!(without_last_key(&out), DISK_BODY);
}

#[test]
fn a_version_2_record_is_written() {
    let body = "{\n  \"tool\": \"mintswarm-approval-decision\",\n  \"version\": 2,\n  \"approval\": \"plan\",\n  \"inputs\": {\n    \"plan\": \"plan.md\"\n  },\n  \"decision\": \"human\"\n}\n";
    let ArtifactDecision::Written(out) = decide_artifact(body, &maintainer()) else {
        panic!("not written");
    };
    assert_eq!(without_last_key(&out), body);
}

#[test]
fn a_body_that_is_no_json_object_is_not_written() {
    for body in ["Plan approval decision: human", "[\n  1\n]\n", "{\"a\": 1"] {
        assert_eq!(
            decide_artifact(body, &maintainer()),
            ArtifactDecision::NotJsonObject,
            "{body:?}"
        );
    }
}

#[test]
fn a_decided_record_is_not_written_again() {
    let body = "{\n  \"tool\": \"x\",\n  \"maintainer\": null\n}\n";
    assert_eq!(
        decide_artifact(body, &maintainer()),
        ArtifactDecision::AlreadyDecided
    );
}

#[test]
fn a_body_not_in_disk_form_is_not_written() {
    for body in [
        "{\"tool\": \"x\", \"version\": 3}\n",
        "{\n    \"tool\": \"x\"\n}\n",
        "{\n  \"tool\": \"\\u00e9\"\n}\n",
        "{\n  \"tool\": \"x\"\n}\n\n",
    ] {
        assert_eq!(
            decide_artifact(body, &maintainer()),
            ArtifactDecision::NotCanonical,
            "{body:?}"
        );
    }
}

#[test]
fn the_corpus_known_markers_are_the_decision_record_lines() {
    let mut lines: Vec<String> = Vec::new();
    for kind in PackageKind::ALL {
        for ruling in Ruling::ALL {
            let marker = Marker::Decision {
                kind,
                ruling,
                answer: None,
            };
            for line in marker.lines().lines() {
                assert!(
                    KNOWN_MARKERS.contains(&line),
                    "{line:?} is a known corpus marker"
                );
                if !lines.iter().any(|known| known == line) {
                    lines.push(line.to_owned());
                }
            }
        }
    }
    let mut known: Vec<&str> = KNOWN_MARKERS.to_vec();
    known.sort_unstable();
    lines.sort_unstable();
    assert_eq!(
        known, lines,
        "the known markers are exactly the record lines"
    );
}

#[test]
fn a_record_gives_its_binding_list_back() {
    let approver = login("zmij");
    let entries = entries();
    for answer in [None, Some(12)] {
        let body = record(&Record {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer,
            approver: &approver,
            time: "2026-11-26T10:00:00Z",
            package_url: "https://github.com/o/r/issues/5#issuecomment-77",
            sha256: SHA256,
            entries: &entries,
            note: "a note",
        });
        let digest_line = format!("- Plan sha256: {SHA256}\n");
        assert!(
            body.contains(&format!("{digest_line}{}", command::binding_list(&entries))),
            "{body}"
        );
        assert_eq!(bound(&body), Some(Bound::Listed(entries.clone())));
        assert_eq!(bound(&body.replace('\n', "\r\n")), bound(&body));
        assert_eq!(bound(&body).and_then(|b| b.decision_number()), Some(3));
        assert_inert(&body, if answer.is_some() { 4 } else { 3 });
    }
}

#[test]
fn an_old_record_binds_only_its_digest() {
    let session = format!(
        "<!-- mintswarm: plan approved -->\n{STEER}\n**Plan approved** by `zmij` at \
         `2026-12-01T19:45:31Z`.\n\n- Package: https://github.com/o/r/issues/864#issuecomment-1\n\
         - Plan sha256: {SHA256}\n\n> Approve\n\n(https://github.com/o/r/issues/864#issuecomment-2)\n"
    );
    let plane = decision_record(PackageKind::Design, Ruling::Rejected, Some(7), "");
    for (body, kind) in [(session, ArtefactKind::Plan), (plane, ArtefactKind::Design)] {
        let read = bound(&body);
        assert_eq!(
            read,
            Some(Bound::DigestOnly {
                kind,
                sha256: SHA256.to_owned(),
            }),
            "{body}"
        );
        assert_eq!(read.and_then(|b| b.decision_number()), None);
    }
}

#[test]
fn a_binding_list_in_a_note_plants_nothing() {
    let note = format!(
        "{}\ndecision {} 9\n{}",
        command::BINDINGS_OPEN,
        "3".repeat(64),
        command::BINDINGS_CLOSE
    );
    let body = decision_record(PackageKind::Plan, Ruling::Approved, Some(4), &note);
    assert_eq!(
        bound(&body),
        Some(Bound::DigestOnly {
            kind: ArtefactKind::Plan,
            sha256: SHA256.to_owned(),
        })
    );
}

#[test]
fn only_decision_records_and_well_formed_lists_are_bound() {
    for body in [
        refusal(1, "no"),
        "plain text".to_owned(),
        format!("<!-- mintswarm: plan approved -->\n{STEER}\n- Package: x\n- Plan sha256: short\n"),
        format!(
            "<!-- mintswarm: plan approved -->\n{STEER}\n- Package: x\n- Plan sha256: {SHA256}\n\
             {}\nplan {SHA256} 2\n",
            command::BINDINGS_OPEN
        ),
        format!(
            "<!-- mintswarm: plan approved -->\n{STEER}\n- Package: x\n- Plan sha256: {SHA256}\n\
             {}\nanalysis {SHA256} 2\n{}\n",
            command::BINDINGS_OPEN,
            command::BINDINGS_CLOSE
        ),
    ] {
        assert_eq!(bound(&body), None, "{body}");
    }
}

/// The fixture approval of `tests/fixtures/approval-record/`, which `test_fixtures` exports.
mod fixture {
    pub const PACKAGE: &str = include_str!("fixtures/approval-record/package.md");
    pub const PLAN: &str = include_str!("fixtures/approval-record/plan.md");
    pub const ANALYSIS: &str = include_str!("fixtures/approval-record/analysis.md");
    pub const DECISION: &str = include_str!("fixtures/approval-record/decision.json");
    pub const COMMAND: &str = include_str!("fixtures/approval-record/command.md");
    pub const RECORD: &str = include_str!("fixtures/approval-record/record.md");
}

#[test]
fn the_fixture_record_is_what_record_renders() {
    use mintswarm_rules::output::canonical;
    let entries = command::bindings(fixture::PACKAGE).expect("the fixture's list reads");
    for (kind, body, number) in [
        (ArtefactKind::Plan, fixture::PLAN, 2),
        (ArtefactKind::Analysis, fixture::ANALYSIS, 1),
        (ArtefactKind::Decision, fixture::DECISION, 3),
    ] {
        assert_eq!(canonical(body), body, "{kind:?} is canonical");
        let entry = entries.iter().find(|e| e.kind == kind).expect("an entry");
        assert_eq!(entry.sha256, digest(body.as_bytes()), "{kind:?}");
        assert_eq!(entry.number, number);
    }
    let Some(command::PackageRead::Current { sha256, .. }) = command::package(fixture::PACKAGE)
    else {
        panic!("the fixture package is current");
    };
    let Some(command::Reading::Command { note, .. }) = command::read(fixture::COMMAND) else {
        panic!("the fixture command reads");
    };
    let approver = login("maintainer");
    let body = record(&Record {
        kind: PackageKind::Plan,
        ruling: Ruling::Approved,
        answer: Some(71),
        approver: &approver,
        time: "2026-12-08T10:00:00Z",
        package_url: "https://github.com/o/r/issues/7#issuecomment-70",
        sha256: &sha256,
        entries: &entries,
        note: &note,
    });
    // What code reads, never the wording: an edit of the sentence needs no change to the fixture.
    assert_eq!(read(&body), read(fixture::RECORD));
    assert_eq!(
        body.lines().find(|line| line.starts_with(DECIDED_OPEN)),
        fixture::RECORD
            .lines()
            .find(|line| line.starts_with(DECIDED_OPEN))
    );
    assert_eq!(decision_line(&body), decision_line(fixture::RECORD));
    assert!(matches!(decision_line(&body), Decided::Read(_)), "{body}");
    assert_eq!(package_line(&body), package_line(fixture::RECORD));
    assert_eq!(bound(fixture::RECORD), bound(&body));
    assert_eq!(bound(&body), Some(Bound::Listed(entries)));
}
