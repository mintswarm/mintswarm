//! The plan decision against the committed capture `tests/fixtures/plan_decision.jsonl`, the
//! frozen expected output of every decision case it records, and `check_authority_triggers`.
//!
//! Each case compares the exit class, the comment printed and the `decision.json` bytes. Where a
//! case reads a captured floor verdict, the Rust floor's verdict for the same documents is fed
//! instead; where the two verdicts differ, because the Rust floor words a rule's reason itself,
//! that case compares the record with the rules' reasons and the floor layer's sha256 left out.
//! Those cases are named in [`RELAXED`].

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{BaseRef, Decision, LayerStatus, Mode, Verdict};
use mintswarm_rules::exit;
use mintswarm_rules::plan_decision::{self, ASSESSMENT_REFUSED, Assessment, Input, Inputs};
use mintswarm_rules::plan_floor::{self, Bundle, Item, Subjects};
use mintswarm_rules::render::{AUTHORITY_TRIGGERS, HARD_TRIGGERS};
use serde_json::Value;

/// The cases whose real verdict the Rust floor words differently, such as a `footprint` reason
/// that carries a parser's error: none of the self-test's cases today.
const RELAXED: &[&str] = &[];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn bytes(value: &Value) -> Vec<u8> {
    if let Some(text) = value.get("utf8").and_then(Value::as_str) {
        return text.as_bytes().to_vec();
    }
    let hex = value
        .get("hex")
        .and_then(Value::as_str)
        .expect("bytes are utf8 or hex");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex digits"))
        .collect()
}

fn item(value: &Value) -> Option<Item> {
    if value.is_null() {
        return None;
    }
    let path = value["path"].as_str().expect("a document path");
    Some(Item::new(path, bytes(&value["bytes"])))
}

/// One captured run.
struct Run {
    name: String,
    bundle: Bundle,
    /// The bundle of the real verdict: the documents the captured real verdict was written from.
    verdict_bundle: Option<Bundle>,
    verdict: Option<Vec<u8>>,
    /// The glossary files at the base commit.
    glossary: Vec<Item>,
    assessment_path: String,
    assessment: Option<Vec<u8>>,
    issue: u64,
    artifact: String,
    harness: String,
    model: String,
    exit: u8,
    record: Option<Vec<u8>>,
    stdout: String,
}

struct Fixture {
    runs: Vec<Run>,
    triggers: Value,
}

fn with_documents(bundle: &Bundle, documents: &Value) -> Bundle {
    Bundle {
        plan: item(&documents["plan"]).expect("a plan"),
        issue_document: item(&documents["issue_document"]),
        analysis: item(&documents["analysis"]),
        screen: item(&documents["screen"]),
        analysis_record: item(&documents["analysis_record"]),
        plan_record: item(&documents["plan_record"]),
        ..bundle.clone()
    }
}

/// A captured components list.
fn names(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("a components list")
        .iter()
        .map(|name| name.as_str().expect("a component name").to_owned())
        .collect()
}

fn fixture() -> Fixture {
    let text = fs::read_to_string(fixtures().join("plan_decision.jsonl")).expect("the fixture");
    let mut blobs: HashMap<(String, String), Vec<u8>> = HashMap::new();
    let mut runs = Vec::new();
    let mut triggers = Value::Null;
    for line in text.lines() {
        let entry: Value = serde_json::from_str(line).expect("a fixture line is JSON");
        let kind = entry["kind"].as_str().expect("a kind").to_owned();
        match kind.as_str() {
            "config" | "history" => {
                let digest = entry["sha256"].as_str().expect("a digest").to_owned();
                blobs.insert((kind, digest), bytes(&entry["bytes"]));
                continue;
            }
            "triggers" => {
                triggers = entry;
                continue;
            }
            "run" => {}
            _ => continue,
        }
        let blob = |kind: &str| {
            let digest = entry[kind].as_str().expect("a blob digest").to_owned();
            blobs[&(kind.to_owned(), digest)].clone()
        };
        let base = Bundle {
            config: Item::new(
                format!(
                    "{}/{}",
                    mintswarm_config::DEFINITIONS_DIR,
                    mintswarm_config::CONFIG_FILE
                ),
                blob("config"),
            ),
            subjects: Subjects::new(blob("history")),
            base: BaseRef {
                reference: entry["base"]["ref"].as_str().expect("a ref").to_owned(),
                commit: RevId(
                    entry["base"]["commit"]
                        .as_str()
                        .expect("a commit")
                        .to_owned(),
                ),
            },
            components: names(&entry["components"]),
            plan: Item::new("", Vec::new()),
            issue_document: None,
            analysis: None,
            screen: None,
            analysis_record: None,
            plan_record: None,
        };
        let bundle = with_documents(&base, &entry);
        let verdict = &entry["verdict"];
        let verdict_bundle = (verdict["real"] == true).then(|| Bundle {
            components: names(&verdict["components"]),
            ..with_documents(&base, &verdict["documents"])
        });
        let text = |key: &str| entry[key].as_str().expect("a string").to_owned();
        runs.push(Run {
            name: text("case"),
            bundle,
            verdict_bundle,
            verdict: (!verdict.is_null()).then(|| bytes(&verdict["bytes"])),
            glossary: entry["glossary"]
                .as_array()
                .expect("a glossary list")
                .iter()
                .map(|file| item(file).expect("a glossary file"))
                .collect(),
            assessment_path: entry["assessment"]["path"]
                .as_str()
                .expect("a path")
                .to_owned(),
            assessment: Some(&entry["assessment"]["bytes"])
                .filter(|b| !b.is_null())
                .map(bytes),
            issue: entry["issue"].as_u64().expect("an issue"),
            artifact: text("artifact"),
            harness: text("harness"),
            model: text("model"),
            exit: u8::try_from(entry["exit"].as_u64().expect("an exit code")).expect("0 to 255"),
            record: Some(&entry["record"]).filter(|r| !r.is_null()).map(bytes),
            stdout: text("stdout"),
        });
    }
    Fixture { runs, triggers }
}

fn input(bytes: Option<&Vec<u8>>) -> Input<'_> {
    bytes.map_or(Input::Missing, |bytes| Input::Bytes(bytes))
}

/// The run's assessment and who judged it, read as `input`.
fn assessment<'r>(run: &'r Run, input: Input<'r>) -> Option<Assessment<'r>> {
    Some(Assessment {
        path: &run.assessment_path,
        input,
        artifact: &run.artifact,
        harness: &run.harness,
        model: &run.model,
    })
}

/// A record without what the Rust floor words itself: the rules' reasons and the verdict's
/// sha256.
fn without_floor_wording(text: &[u8]) -> Value {
    let mut record: Value = serde_json::from_slice(text).expect("a JSON record");
    let floor = &mut record["layers"]["floor"];
    floor["sha256"] = Value::Null;
    if let Some(rules) = floor["rules"].as_array_mut() {
        for rule in rules {
            rule["reasons"] = Value::Null;
        }
    }
    record
}

#[test]
fn every_selftest_decision_case_matches() {
    let fixture = fixture();
    let runs = fixture.runs;
    assert!(runs.len() >= 120, "the fixture holds {} runs", runs.len());
    let auto = runs.iter().filter(|run| run.exit == 0).count();
    let shadow = runs
        .iter()
        .filter(|run| run.stdout.starts_with("### Shadow record"))
        .count();
    let real = runs
        .iter()
        .filter(|run| run.verdict_bundle.is_some())
        .count();
    assert!(
        auto >= 15 && shadow >= 8 && real >= 80,
        "{auto} auto, {shadow} shadow and {real} real-verdict runs"
    );
    let mut failures = Vec::new();
    let mut relaxed = Vec::new();
    for run in &runs {
        let real = run.verdict_bundle.as_ref().map(|bundle| {
            plan_floor::floor(bundle)
                .unwrap_or_else(|e| panic!("{}: the real verdict's floor: {e}", run.name))
                .text()
                .into_bytes()
        });
        let loosen = real.is_some() && real.as_ref() != run.verdict.as_ref();
        let verdict = real.as_ref().or(run.verdict.as_ref());
        let inputs = Inputs {
            bundle: &run.bundle,
            issue: run.issue,
            verdict: input(verdict),
            assessment: assessment(run, input(run.assessment.as_ref())),
            glossary: Some(&run.glossary),
        };
        let decided = plan_decision::decide(&inputs);
        // an unusable input prints nothing, as the capture records, so the error goes only into the
        // failure message
        let (code, text, stdout, unusable) = match &decided {
            Ok(d) => (
                exit::code(&d.outcome()),
                Some(d.text().as_bytes().to_vec()),
                d.comment().unwrap_or("").to_owned(),
                String::new(),
            ),
            Err(e) => (2, None, String::new(), format!(" (unusable: {e})")),
        };
        let same_record = if loosen {
            relaxed.push(run.name.clone());
            text.as_deref().map(without_floor_wording)
                == run.record.as_deref().map(without_floor_wording)
        } else {
            text == run.record
        };
        if code != run.exit || !same_record || stdout != run.stdout {
            failures.push(format!(
                "{}: exit {code}{unusable}, expected {}\n--- got\n{}{}\n--- expected\n{}{}",
                run.name,
                run.exit,
                text.as_deref()
                    .map_or_else(String::new, |t| String::from_utf8_lossy(t).into_owned()),
                stdout,
                run.record
                    .as_deref()
                    .map_or_else(String::new, |t| String::from_utf8_lossy(t).into_owned()),
                run.stdout
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} runs differ:\n{}",
        failures.len(),
        runs.len(),
        failures.join("\n")
    );
    assert_eq!(
        relaxed, RELAXED,
        "the cases compared without the floor's wording"
    );
}

#[test]
fn check_authority_triggers() {
    let triggers = fixture().triggers;
    let names = |key: &str| -> Vec<String> {
        triggers[key]
            .as_array()
            .expect("a list")
            .iter()
            .map(|t| t.as_str().expect("a name").to_owned())
            .collect()
    };
    assert_eq!(
        names("hard"),
        HARD_TRIGGERS,
        "the decision's triggers, in order"
    );
    assert_eq!(
        names("authority"),
        AUTHORITY_TRIGGERS,
        "the decision's triggers, in order"
    );
    for (index, trigger) in AUTHORITY_TRIGGERS.iter().enumerate() {
        assert!(
            HARD_TRIGGERS.contains(trigger),
            "{trigger} is a hard trigger"
        );
        assert!(
            !AUTHORITY_TRIGGERS[..index].contains(trigger),
            "{trigger} is listed once"
        );
    }
}

#[test]
fn a_bundle_without_the_documents_is_unusable() {
    let run = fixture()
        .runs
        .into_iter()
        .find(|run| run.exit != 2)
        .expect("a run");
    let mut bundle = run.bundle.clone();
    bundle.analysis = None;
    let inputs = Inputs {
        bundle: &bundle,
        issue: run.issue,
        verdict: Input::Missing,
        assessment: assessment(&run, Input::Unreadable),
        glossary: Some(&run.glossary),
    };
    assert!(plan_decision::decide(&inputs).is_err());
    let inputs = Inputs {
        bundle: &run.bundle,
        ..inputs
    };
    let decided = plan_decision::decide(&inputs).expect("usable input");
    let judgement = &decided.record().layers.judgement;
    assert_eq!(judgement.problems, ["the assessment cannot be read"]);
    assert_eq!(judgement.sha256, None);
    let mut altered = run.bundle.clone();
    altered.plan.bytes.push(b' ');
    let inputs = Inputs {
        bundle: &altered,
        ..inputs
    };
    assert!(plan_decision::decide(&inputs).is_err(), "a broken binding");
}

#[test]
fn a_verdict_for_other_components_names_them() {
    let runs = fixture().runs;
    for name in ["judged components reordered", "judged components different"] {
        let run = runs
            .iter()
            .find(|run| run.name == name)
            .unwrap_or_else(|| panic!("no run {name:?}"));
        let bundle = run.verdict_bundle.as_ref().expect("a real verdict");
        assert_ne!(bundle.components, run.bundle.components, "{name}");
        let verdict = plan_floor::floor(bundle)
            .expect("the real verdict's floor")
            .text();
        let inputs = Inputs {
            bundle: &run.bundle,
            issue: run.issue,
            verdict: Input::Bytes(verdict.as_bytes()),
            assessment: assessment(run, Input::Missing),
            glossary: Some(&run.glossary),
        };
        let decided = plan_decision::decide(&inputs).expect("usable input");
        assert_eq!(
            decided.record().layers.floor.problems,
            ["the floor verdict's components do not match --components"],
            "{name}"
        );
    }
}

/// `bundle` with its config's plan mode, `"mode": "judged"` in the self-test's JSON configs, set
/// to `mode`.
fn in_mode(bundle: &Bundle, mode: Mode) -> Bundle {
    let config = String::from_utf8(bundle.config.bytes.clone()).expect("a UTF-8 config");
    let changed = config.replacen(
        "\"mode\": \"judged\"",
        &format!("\"mode\": \"{}\"", mode.name()),
        1,
    );
    assert!(
        config.contains("\"mode\": \"judged\""),
        "the config sets the plan mode to judged"
    );
    let mut bundle = bundle.clone();
    bundle.config = Item::new(bundle.config.path.clone(), changed.into_bytes());
    bundle
}

/// The real-verdict runs at a `judged` config, the first with a clean floor and the first with a
/// hit, each with its bundle under `mode` and the floor's verdict for it.
fn floor_only_runs(mode: Mode) -> Vec<(Run, Bundle, String, Verdict)> {
    let mut found: Vec<(Run, Bundle, String, Verdict)> = Vec::new();
    for run in fixture().runs {
        if run.verdict_bundle.is_none() || !run.name.starts_with("judged ") {
            continue;
        }
        let bundle = in_mode(&run.bundle, mode);
        let Ok(floor) = plan_floor::floor(&bundle) else {
            continue;
        };
        let verdict = floor.record().verdict;
        if found.iter().all(|(_, _, _, v)| *v != verdict) {
            found.push((run, bundle, floor.text(), verdict));
        }
    }
    assert_eq!(found.len(), 2, "a clean and a hit floor");
    found
}

#[test]
fn dangerously_auto_decides_on_the_floor_alone() {
    for (run, bundle, verdict, result) in floor_only_runs(Mode::DangerouslyAuto) {
        let inputs = Inputs {
            bundle: &bundle,
            issue: run.issue,
            verdict: Input::Bytes(verdict.as_bytes()),
            assessment: None,
            glossary: Some(&run.glossary),
        };
        let decided = plan_decision::decide(&inputs).expect("usable input");
        let record = decided.record();
        let expected = if result == Verdict::Clean {
            Decision::Auto
        } else {
            Decision::Human
        };
        assert_eq!(record.mode, Mode::DangerouslyAuto);
        assert_eq!(record.version, 4);
        assert_eq!(
            (record.decision, record.judged_decision),
            (expected, expected)
        );
        assert_eq!(record.layers.floor.status, LayerStatus::Usable);
        let judgement = &record.layers.judgement;
        assert_eq!(judgement.status, LayerStatus::NotRun);
        assert!(judgement.problems.is_empty() && judgement.reasons.is_empty());
        assert_eq!(
            (judgement.path.as_str(), judgement.sha256.as_ref()),
            ("", None)
        );
        assert!(!judgement.as_configured);
        assert_eq!(
            record.reasons.first().map(String::as_str),
            Some(
                "mode dangerously-auto: no assessment runs; a clean floor approves without a human"
            )
        );
        assert!(record.reasons.contains(&"judgement: not run".to_owned()));
        assert!(!record.reasons.iter().any(|r| r.contains("as configured")));
        assert_eq!(
            decided.warnings(),
            [
                "pipeline.plan.approval.mode is dangerously-auto: no assessment runs, and a clean \
              floor approves without a person"
            ]
        );
        match expected {
            Decision::Auto => {
                let comment = decided.comment().expect("the auto-approval comment");
                assert!(
                    comment.contains("- **Mode:** `dangerously-auto`"),
                    "{comment}"
                );
                assert!(
                    comment.contains(
                        "- **Assessment:** not run: mode `dangerously-auto` approves on a clean \
                         floor alone."
                    ),
                    "{comment}"
                );
            }
            Decision::Human => assert_eq!(decided.comment(), None),
        }

        // An assessment is refused: the mode runs none.
        let given = Inputs {
            assessment: assessment(&run, input(run.assessment.as_ref())),
            ..inputs
        };
        let refused = plan_decision::decide(&given).expect_err("an assessment is refused");
        assert_eq!(refused.message(), ASSESSMENT_REFUSED);

        // A missing verdict leaves the floor unusable, and the plan goes to a person.
        let missing = Inputs {
            verdict: Input::Missing,
            ..inputs
        };
        let decided = plan_decision::decide(&missing).expect("usable input");
        assert_eq!(decided.record().decision, Decision::Human);
    }
}

#[test]
fn human_runs_neither_the_floor_nor_the_decision() {
    let (run, _, _, _) = floor_only_runs(Mode::Judged).remove(0);
    let human = in_mode(&run.bundle, Mode::Human);
    let refused = plan_floor::floor(&human).expect_err("the floor does not run");
    assert_eq!(refused.message(), plan_floor::HUMAN_REFUSED);
    for given in [None, assessment(&run, input(run.assessment.as_ref()))] {
        let inputs = Inputs {
            bundle: &human,
            issue: run.issue,
            verdict: Input::Missing,
            assessment: given,
            glossary: Some(&run.glossary),
        };
        let refused = plan_decision::decide(&inputs).expect_err("the decision does not run");
        assert_eq!(refused.message(), plan_floor::HUMAN_REFUSED);
    }

    // Under shadow and judged the assessment is required.
    for mode in [Mode::Shadow, Mode::Judged] {
        let bundle = in_mode(&run.bundle, mode);
        let inputs = Inputs {
            bundle: &bundle,
            issue: run.issue,
            verdict: Input::Missing,
            assessment: None,
            glossary: Some(&run.glossary),
        };
        let refused = plan_decision::decide(&inputs).expect_err("the assessment is required");
        assert_eq!(refused.message(), plan_decision::assessment_required(mode));
    }
}

/// `bundle` with a plan frontmatter holding a `duplicate` and a `contradicts` row before its
/// plan, and a plan record whose `must_decide` questions name both.
fn with_related_rows(bundle: &Bundle) -> Bundle {
    let questions = ["Is #12 the same change?", "Does #13 still stand?"];
    let frontmatter = format!(
        "---\nstatus: needs_input\nartefact: plan\nquestions:\n{}reason: \"\"\nrelated:\n  - \
         {{item: \"#12\", relation: duplicate, evidence: Both ask for it.}}\n  - {{item: \"#13\", \
         relation: contradicts, evidence: It undoes it.}}\n---\n",
        questions
            .iter()
            .enumerate()
            .map(|(i, question)| format!(
                "  - id: q{}\n    kind: must_decide\n    question: {question:?}\n    why: A case.\n    \
                 shape: yes_no\n",
                i + 1
            ))
            .collect::<String>()
    );
    let plan = format!(
        "{frontmatter}{}",
        std::str::from_utf8(&bundle.plan.bytes).expect("a UTF-8 plan")
    );
    let record = serde_json::json!({
        "questions": questions
            .iter()
            .map(|question| serde_json::json!({"kind": "must_decide", "question": question}))
            .collect::<Vec<_>>(),
    })
    .to_string();
    Bundle {
        plan: Item::new(&bundle.plan.path, plan.into_bytes()),
        plan_record: Some(Item::new(
            bundle.plan.path.replace(".md", ".result.json"),
            record.into_bytes(),
        )),
        ..bundle.clone()
    }
}

#[test]
fn a_duplicate_or_contradicts_row_with_its_question_never_decides_auto() {
    let (run, _, _, _) = floor_only_runs(Mode::Judged)
        .into_iter()
        .find(|(_, _, _, verdict)| *verdict == Verdict::Clean)
        .expect("a clean floor run");
    for mode in [Mode::Shadow, Mode::Judged, Mode::DangerouslyAuto] {
        let bundle = with_related_rows(&in_mode(&run.bundle, mode));
        let floor = plan_floor::floor(&bundle).expect("a usable bundle");
        assert_eq!(floor.record().verdict, Verdict::Hit, "{}", mode.name());
        let verdict = floor.text();
        let inputs = Inputs {
            bundle: &bundle,
            issue: run.issue,
            verdict: Input::Bytes(verdict.as_bytes()),
            assessment: (mode != Mode::DangerouslyAuto)
                .then(|| assessment(&run, input(run.assessment.as_ref())))
                .flatten(),
            glossary: Some(&run.glossary),
        };
        let decided = plan_decision::decide(&inputs).expect("usable input");
        let record = decided.record();
        assert_eq!(
            (record.decision, record.judged_decision),
            (Decision::Human, Decision::Human),
            "{}",
            mode.name()
        );
        assert_eq!(
            record.layers.floor.status,
            LayerStatus::Usable,
            "{}",
            mode.name()
        );
    }
    let human = with_related_rows(&in_mode(&run.bundle, Mode::Human));
    let refused = plan_floor::floor(&human).expect_err("the floor does not run");
    assert_eq!(refused.message(), plan_floor::HUMAN_REFUSED);
    let inputs = Inputs {
        bundle: &human,
        issue: run.issue,
        verdict: Input::Missing,
        assessment: assessment(&run, input(run.assessment.as_ref())),
        glossary: Some(&run.glossary),
    };
    let refused = plan_decision::decide(&inputs).expect_err("the decision does not run");
    assert_eq!(refused.message(), plan_floor::HUMAN_REFUSED);
}
