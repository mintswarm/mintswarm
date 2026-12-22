//! Contract tests: the record types against their committed fixtures, JSON's integers above
//! `i64`, the code host's lack of a merge, and the harness names.

use std::fmt::Debug;
use std::path::PathBuf;

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::records::{
    AgentEntry, ApprovalInputs, ApprovalRef, BaseRef, Bound, ConfigRef, Decision, DecisionRecord,
    FactsInput, FactsRecord, FloorRecord, Json, KickoffRecord, LandingAgents,
    LandingDecisionRecord, LandingFloorLayer, LandingFloorRecord, LandingInputs,
    LandingJudgementLayer, LandingLayers, LandingSubject, LayerStatus, Mode, RoundRecord, Ruling,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

const TOOLS: [&str; 6] = [
    FloorRecord::TOOL,
    DecisionRecord::TOOL,
    RoundRecord::TOOL,
    FactsRecord::TOOL,
    LandingFloorRecord::TOOL,
    LandingDecisionRecord::TOOL,
];

/// The line re-serialised through `T`, as an order-preserving tree.
fn through<T: Serialize + DeserializeOwned>(line: &str, version: u32, want: u32) -> Json {
    assert_eq!(version, want, "record version");
    let record: T = serde_json::from_str(line).expect("the record deserialises strictly");
    let text = serde_json::to_string(&record).expect("the record serialises");
    serde_json::from_str(&text).expect("the re-serialisation is JSON")
}

fn field<'a>(tree: &'a Json, key: &str) -> &'a Json {
    match tree {
        Json::Object(entries) => entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .expect("the record has the field"),
        _ => panic!("the record is not an object"),
    }
}

/// The committed `tests/fixtures/records.jsonl`.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/records.jsonl")
}

#[test]
fn records_round_trip_the_committed_fixtures() {
    let path = fixtures();
    let text = std::fs::read_to_string(&path).expect("the fixtures are readable");
    let mut seen = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let tree: Json = serde_json::from_str(line).expect("the fixture is JSON");
        let Json::String(tool) = field(&tree, "tool").clone() else {
            panic!("line {}: tool is not a string", number + 1);
        };
        let Json::Int(version) = *field(&tree, "version") else {
            panic!("line {}: version is not an integer", number + 1);
        };
        let version = u32::try_from(version).expect("version fits");
        let again = match tool.as_str() {
            FloorRecord::TOOL => through::<FloorRecord>(line, version, FloorRecord::VERSION),
            DecisionRecord::TOOL => {
                through::<DecisionRecord>(line, version, DecisionRecord::VERSION)
            }
            RoundRecord::TOOL => through::<RoundRecord>(line, version, RoundRecord::VERSION),
            FactsRecord::TOOL => through::<FactsRecord>(line, version, FactsRecord::VERSION),
            LandingFloorRecord::TOOL => {
                through::<LandingFloorRecord>(line, version, LandingFloorRecord::VERSION)
            }
            LandingDecisionRecord::TOOL => {
                through::<LandingDecisionRecord>(line, version, LandingDecisionRecord::VERSION)
            }
            other => panic!("line {}: unknown tool {other}", number + 1),
        };
        assert_eq!(
            again,
            tree,
            "line {} of {}: {tool} does not round-trip key for key",
            number + 1,
            path.display()
        );
        seen.push(tool);
    }
    for tool in TOOLS {
        assert!(seen.iter().any(|t| t == tool), "no fixture for {tool}");
    }
}

/// The first decision record among the fixtures, as a tree.
fn decision_fixture() -> Json {
    let text = std::fs::read_to_string(fixtures()).expect("the fixtures are readable");
    text.lines()
        .map(|line| serde_json::from_str::<Json>(line).expect("the fixture is JSON"))
        .find(|tree| *field(tree, "tool") == Json::String(DecisionRecord::TOOL.to_owned()))
        .expect("a decision record fixture")
}

/// `tree` with `key` appended last.
fn with_key(tree: Json, key: &str, value: Json) -> Json {
    let Json::Object(mut entries) = tree else {
        panic!("the record is not an object");
    };
    entries.push((key.to_owned(), value));
    Json::Object(entries)
}

fn maintainer(extra: Option<(&str, Json)>) -> Json {
    let mut entries = vec![
        ("ruling".to_owned(), Json::String("approved".to_owned())),
        ("approver".to_owned(), Json::String("maintainer".to_owned())),
        (
            "time".to_owned(),
            Json::String("2026-11-28T10:00:00Z".to_owned()),
        ),
        ("agrees".to_owned(), Json::Bool(true)),
        (
            "record".to_owned(),
            Json::String("https://github.com/o/r/issues/1#issuecomment-2".to_owned()),
        ),
    ];
    if let Some((key, value)) = extra {
        entries.push((key.to_owned(), value));
    }
    Json::Object(entries)
}

#[test]
fn a_decision_record_with_the_maintainer_round_trips() {
    let tree = with_key(decision_fixture(), "maintainer", maintainer(None));
    let line = serde_json::to_string(&tree).expect("the tree serialises");
    let record: DecisionRecord = serde_json::from_str(&line).expect("the record deserialises");
    let maintainer = record.maintainer.as_ref().expect("the maintainer is read");
    assert_eq!(maintainer.ruling, Ruling::Approved);
    assert!(maintainer.agrees);
    let again = through::<DecisionRecord>(&line, record.version, DecisionRecord::VERSION);
    assert_eq!(again, tree);
}

#[test]
fn an_unknown_key_in_the_maintainer_is_rejected() {
    let extra = Some(("note", Json::String("x".to_owned())));
    let tree = with_key(decision_fixture(), "maintainer", maintainer(extra));
    let line = serde_json::to_string(&tree).expect("the tree serialises");
    assert!(serde_json::from_str::<DecisionRecord>(&line).is_err());
}

/// The keys of `tree`, in order.
fn keys(tree: &Json) -> Vec<&str> {
    match tree {
        Json::Object(entries) => entries.iter().map(|(k, _)| k.as_str()).collect(),
        _ => panic!("not an object"),
    }
}

fn agent(model: &str) -> AgentEntry {
    AgentEntry {
        harness: Some("claude".into()),
        model: Some(model.into()),
        effort: None,
        configured_model: Some("opus".into()),
        model_given: model != "opus",
        model_differs: model != "opus",
    }
}

#[test]
fn a_landing_decision_record_keeps_the_docstring_key_order() {
    let base = BaseRef {
        reference: "origin/master".into(),
        commit: rev('a'),
    };
    let record = LandingDecisionRecord {
        tool: LandingDecisionRecord::TOOL.into(),
        version: LandingDecisionRecord::VERSION,
        approval: "landing".into(),
        subject: LandingSubject {
            pr: PrNumber(7),
            issue: None,
            components: vec!["domain".into()],
            plan: Bound {
                path: "plan.md".into(),
                sha256: "0".repeat(64),
            },
            base,
            head: BaseRef {
                reference: "HEAD".into(),
                commit: rev('b'),
            },
            config: ConfigRef {
                path: ".mintswarm/config.yaml".into(),
                commit: rev('a'),
            },
        },
        mode: Mode::Judged,
        min_confidence: 95,
        layers: LandingLayers {
            floor: LandingFloorLayer {
                status: LayerStatus::Unusable,
                problems: vec!["the floor verdict is missing".into()],
                path: ".mintswarm/job/outputs/landing-floor.json".into(),
                sha256: None,
                verdict: None,
                rules: Vec::new(),
                not_evaluated: Vec::new(),
                evidence: Vec::new(),
            },
            judgement: LandingJudgementLayer {
                status: LayerStatus::NotRun,
                problems: Vec::new(),
                stage: "landing".into(),
                path: String::new(),
                sha256: None,
                confidence: None,
                band: None,
                hard_triggers: Vec::new(),
                doubts: Vec::new(),
                reasons: Vec::new(),
                safety_verdicts: Vec::new(),
                steer_verdicts: Vec::new(),
            },
        },
        would_be: Decision::Human,
        effective: Decision::Human,
        reasons: vec!["floor: unusable".into()],
        acts: false,
        inputs: LandingInputs {
            facts: FactsInput {
                path: "facts.json".into(),
                sha256: None,
            },
            approval: ApprovalInputs {
                approver: Some("maintainer".into()),
                approved_at: None,
                approval_ref: Some(ApprovalRef::Int(12)),
                kickoff_records: vec![KickoffRecord {
                    kind: "decision".into(),
                    path: Some("decision.json".into()),
                    sha256: None,
                }],
            },
            steers: Vec::new(),
        },
        agents: LandingAgents {
            implement: agent("opus"),
            review: agent("opus"),
            landing: agent("sonnet"),
        },
    };
    let text = serde_json::to_string(&record).expect("the record serialises");
    let tree: Json = serde_json::from_str(&text).expect("the record is JSON");
    assert_eq!(
        *field(&tree, "tool"),
        Json::String("mintswarm-landing-decision".into())
    );
    assert_eq!(*field(&tree, "version"), Json::Int(5));
    assert_eq!(
        keys(&tree),
        [
            "tool",
            "version",
            "approval",
            "subject",
            "mode",
            "min_confidence",
            "layers",
            "would_be",
            "effective",
            "reasons",
            "acts",
            "inputs",
            "agents",
        ]
    );
    assert_eq!(
        keys(field(&tree, "subject")),
        [
            "pr",
            "issue",
            "components",
            "plan",
            "base",
            "head",
            "config"
        ]
    );
    assert_eq!(
        keys(field(field(&tree, "subject"), "config")),
        ["path", "commit"]
    );
    let layers = field(&tree, "layers");
    assert_eq!(keys(layers), ["floor", "judgement"]);
    assert_eq!(
        keys(field(layers, "floor")),
        [
            "status",
            "problems",
            "path",
            "sha256",
            "verdict",
            "rules",
            "not_evaluated",
            "evidence",
        ]
    );
    assert_eq!(
        keys(field(layers, "judgement")),
        [
            "status",
            "problems",
            "stage",
            "path",
            "sha256",
            "confidence",
            "band",
            "hard_triggers",
            "doubts",
            "reasons",
        ]
    );
    let inputs = field(&tree, "inputs");
    assert_eq!(keys(inputs), ["facts", "approval"]);
    assert_eq!(keys(field(inputs, "facts")), ["path", "sha256"]);
    let approval = field(inputs, "approval");
    assert_eq!(
        keys(approval),
        ["approver", "approved_at", "approval_ref", "kickoff_records"]
    );
    assert_eq!(*field(approval, "approval_ref"), Json::Int(12));
    let Json::Array(kickoff) = field(approval, "kickoff_records") else {
        panic!("kickoff_records is not a list");
    };
    assert_eq!(keys(&kickoff[0]), ["kind", "path", "sha256"]);
    let agents = field(&tree, "agents");
    assert_eq!(keys(agents), ["implement", "review", "landing"]);
    assert_eq!(
        keys(field(agents, "landing")),
        [
            "harness",
            "model",
            "effort",
            "configured_model",
            "model_given",
            "model_differs",
        ]
    );
    round_trip(record);
}

fn round_trip<T>(value: T)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug + Send + Sync + 'static,
{
    let text = serde_json::to_string(&value).expect("the value serialises");
    let back: T = serde_json::from_str(&text).expect("the value deserialises");
    assert_eq!(back, value, "{text}");
}

fn rev(c: char) -> RevId {
    RevId(c.to_string().repeat(40))
}

#[test]
fn json_keeps_integers_above_i64() {
    let tree: Json = serde_json::from_str("[1, -1, 18446744073709551615]").expect("JSON");
    assert_eq!(
        tree,
        Json::Array(vec![Json::Int(1), Json::Int(-1), Json::UInt(u64::MAX)])
    );
    let text = serde_json::to_string(&tree).expect("serialises");
    assert_eq!(text, "[1,-1,18446744073709551615]");
}

#[test]
fn code_host_declares_no_merge() {
    let source = include_str!("../src/tracker.rs");
    let start = source
        .find("pub trait CodeHost")
        .expect("tracker.rs declares CodeHost");
    let rest = &source[start..];
    let end = rest.find("\n}").expect("the CodeHost block ends");
    let block = &rest[..end];
    // Only lines that start with `fn ` declare a method; doc comments and bodies do not count.
    let names: Vec<&str> = block
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("fn "))
        .map(|s| s.split(['(', '<']).next().unwrap_or_default().trim())
        .collect();
    assert_eq!(
        names,
        ["open_pr", "mark_ready", "request_review", "read_pr"]
    );
    assert!(names.iter().all(|n| !n.contains("merge")), "{names:?}");
}

/// A harness's name is the one serde gives it.
#[test]
fn a_harness_name_is_its_serde_name() {
    use mintswarm_domain::facts::catalogue::Harness;
    for &harness in Harness::ALL {
        let serde = serde_json::to_value(harness).unwrap();
        assert_eq!(serde.as_str(), Some(harness.name()), "{harness:?}");
    }
}
