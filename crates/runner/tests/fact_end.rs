//! `mintswarm-runner tool fact end`: the binary on synthetic transcripts in a temporary `HOME`,
//! with a temporary journal and worktree; never a real transcript.
//!
//! Every journal line is decoded with `proto::otlp`. Refusals are checked by exit code and the
//! tool's prefix, never by wording another crate wrote.

#![cfg(test)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_domain::facts::catalogue::{ActivitySource, Stage, Trigger};
use mintswarm_domain::facts::ids::{self, ItemKey, SpanKind};
use mintswarm_domain::facts::{Fact, FactKind};
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_runner::journal::JOURNAL_ENV;
use serde_json::{Value, json};

const BINARY: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

const MODEL: &str = "claude-sonnet-5-5";

fn ts(second: u32) -> String {
    format!("2026-12-01T10:{:02}:{:02}.000Z", second / 60, second % 60)
}

fn assistant(second: u32, id: &str, content: Value, usage: [u64; 4]) -> Value {
    json!({
        "type": "assistant",
        "timestamp": ts(second),
        "message": {
            "role": "assistant",
            "id": id,
            "model": MODEL,
            "content": content,
            "usage": {
                "input_tokens": usage[0],
                "output_tokens": usage[1],
                "cache_read_input_tokens": usage[2],
                "cache_creation_input_tokens": usage[3],
            },
        },
    })
}

fn tool_use(second: u32, message: &str, id: &str, name: &str, input: Value) -> Value {
    assistant(
        second,
        message,
        json!([{ "type": "tool_use", "id": id, "name": name, "input": input }]),
        [1, 2, 3, 4],
    )
}

fn tool_result(second: u32, id: &str) -> Value {
    json!({
        "type": "user",
        "timestamp": ts(second),
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": id, "content": "ok" }],
        },
    })
}

fn text(second: u32, id: &str, body: &str) -> Value {
    assistant(
        second,
        id,
        json!([{ "type": "text", "text": body }]),
        [1, 2, 3, 4],
    )
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

/// A transcript of two messages over three records, with a Bash and a Read call, and a phase.
fn transcript(command: &str) -> String {
    lines(&[
        json!({ "type": "user", "timestamp": ts(0), "message": { "role": "user", "content": "Go." } }),
        text(
            1,
            "msg_a",
            "<!-- mintswarm: fact phase explore -->\nLooking.",
        ),
        tool_use(
            2,
            "msg_a",
            "toolu_bash",
            "Bash",
            json!({ "command": command }),
        ),
        tool_result(3, "toolu_bash"),
        tool_use(
            4,
            "msg_b",
            "toolu_read",
            "Read",
            json!({ "file_path": "/repo/a.rs" }),
        ),
        tool_result(5, "toolu_read"),
    ])
}

/// A temporary home, journal and worktree, with the job's issue document.
struct Setup {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    journal: PathBuf,
    worktree: PathBuf,
}

impl Setup {
    fn new() -> Setup {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let home = tmp.path().join("home");
        let journal = tmp.path().join("journal");
        let worktree = tmp.path().join("worktree");
        fs::create_dir_all(worktree.join(".mintswarm/job/inputs")).unwrap();
        fs::create_dir_all(worktree.join(".mintswarm/job/outputs")).unwrap();
        fs::write(
            worktree.join(".mintswarm/job/inputs/issue.md"),
            "# feat: a thing\n\n- **Issue:** #534\n- **Kind:** implementation\n\
             - **Components:** runner, docs\n",
        )
        .unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:mintswarm/mintswarm.git",
            ],
        ] {
            let status = Command::new("git")
                .arg("-C")
                .arg(&worktree)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
        Setup {
            _tmp: tmp,
            home,
            journal,
            worktree,
        }
    }

    /// Writes agent `id`'s transcript, and its `meta.json` when `agent_type` is given.
    fn transcript(&self, id: &str, text: &str, agent_type: Option<&str>) {
        let dir = self.home.join(".claude/projects/-repo/session-1/subagents");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("agent-{id}.jsonl")), text).unwrap();
        if let Some(agent_type) = agent_type {
            let meta = json!({ "agentType": agent_type, "model": "claude-opus-5-5" });
            fs::write(dir.join(format!("agent-{id}.meta.json")), meta.to_string()).unwrap();
        }
    }

    /// Writes the outcome `<name>.result.json` and returns its path.
    fn outcome(&self, name: &str, status: &str, artefact: &str) -> PathBuf {
        let path = self
            .worktree
            .join(format!(".mintswarm/job/outputs/{name}.result.json"));
        let outcome = json!({
            "status": status,
            "artefact": artefact,
            "round": 2,
            "outputs": [],
            "questions": [{
                "id": "q1", "kind": "assumption", "question": "Which?", "why": "Because.",
                "shape": "open",
            }],
            "reason": if status == "failed" { "broke" } else { "" },
            "commit": null,
            "pr_title": null,
        });
        fs::write(&path, outcome.to_string()).unwrap();
        path
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        command.args(["tool", "fact"]);
        // end works on the job's checkout; the journal-only subcommands refuse a worktree
        if args.first() == Some(&"end") {
            command.args(["--worktree", "."]);
        }
        command
            .args(args)
            .env(JOURNAL_ENV, &self.journal)
            .env("HOME", &self.home)
            .env_remove("CLAUDE_CONFIG_DIR")
            .current_dir(&self.worktree);
        command
    }

    fn end(&self, id: &str, outcome: &Path) -> Output {
        self.command(&["end", "--run", id, "--outcome"])
            .arg(outcome)
            .output()
            .expect("the binary runs")
    }

    fn end_ok(&self, id: &str, outcome: &Path) -> String {
        let output = self.end(id, outcome);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn append(&self, fact: &Value) -> String {
        let output = self
            .command(&["append", "--json", &fact.to_string()])
            .output()
            .expect("the binary runs");
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Every journal line, in day-file order.
    fn raw_lines(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.journal) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for file in files {
            let text = fs::read_to_string(&file).unwrap();
            assert!(
                text.is_empty() || text.ends_with('\n'),
                "{}",
                file.display()
            );
            out.extend(text.lines().map(str::to_owned));
        }
        out
    }

    fn facts(&self) -> Vec<Fact> {
        self.raw_lines()
            .iter()
            .map(|line| otlp::decode_line(line).expect("a journal line decodes"))
            .collect()
    }
}

fn key() -> ItemKey {
    "github.com/mintswarm/mintswarm#534".parse().unwrap()
}

fn item_json() -> Value {
    json!({
        "mintswarm.item.tracker": "github.com",
        "mintswarm.item.repository": "mintswarm/mintswarm",
        "mintswarm.item.number": 534,
        "mintswarm.item.kind": "implementation",
        "mintswarm.item.components": ["runner"],
    })
}

fn started_json(id: &str) -> Value {
    json!({
        "kind": "stage_run_started",
        "item": item_json(),
        "time": 1_796_119_170_000_000_000_u64,
        "concerns": { "span": "stage_run", "local": [id] },
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "session",
            "mintswarm.stage": "review",
            "mintswarm.harness": "claude",
            "mintswarm.round": 3,
            "mintswarm.run.id": id,
            "mintswarm.trigger": "human",
        },
    })
}

fn of_kind(facts: &[Fact], kind: FactKind) -> Vec<&Fact> {
    facts.iter().filter(|f| f.kind() == kind).collect()
}

fn stage_run(
    facts: &[Fact],
) -> &mintswarm_domain::facts::SpanFact<mintswarm_domain::facts::kinds::StageRun> {
    let runs: Vec<_> = facts
        .iter()
        .filter_map(|f| match f {
            Fact::StageRun(run) => Some(run),
            _ => None,
        })
        .collect();
    assert_eq!(runs.len(), 1);
    runs[0]
}

/// `(traceId, spanId, parentSpanId)` of a span line.
fn span_ids(line: &str) -> (String, String, String) {
    let value: Value = serde_json::from_str(line).unwrap();
    let span = &value["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    let field = |name: &str| span[name].as_str().unwrap_or_default().to_owned();
    (field("traceId"), field("spanId"), field("parentSpanId"))
}

#[test]
fn writes_run_turn_and_tool_spans() {
    let setup = Setup::new();
    setup.transcript("agent1", &transcript("cargo build"), Some("msw-implement"));
    let outcome = setup.outcome("handoff", "complete", "handoff");
    let printed = setup.end_ok("agent1", &outcome);
    let facts = setup.facts();
    let run_id = ids::span_id(&key(), SpanKind::StageRun, &["agent1"]);
    assert_eq!(printed, format!("{run_id}\n"));
    let hex = run_id.to_string();
    assert_eq!(of_kind(&facts, FactKind::StageRun).len(), 1);
    assert_eq!(of_kind(&facts, FactKind::Phase).len(), 1);
    let turns: Vec<_> = of_kind(&facts, FactKind::Turn)
        .iter()
        .map(|f| f.span_id())
        .collect();
    assert_eq!(
        turns,
        ["msg_a", "msg_b"].map(|m| ids::span_id(&key(), SpanKind::Turn, &[hex.as_str(), m]))
    );
    let calls: Vec<_> = of_kind(&facts, FactKind::ToolCall)
        .iter()
        .map(|f| f.span_id())
        .collect();
    assert_eq!(
        calls,
        ["toolu_bash", "toolu_read"].map(|t| ids::span_id(
            &key(),
            SpanKind::ToolCall,
            &[hex.as_str(), t]
        ))
    );
    assert_eq!(facts.len(), 1 + 1 + 2 + 2);
    assert_eq!(facts[0].span_id(), run_id);
}

#[test]
fn run_attributes_from_started_record() {
    let setup = Setup::new();
    setup.transcript("agent2", &transcript("ls"), Some("msw-review"));
    setup.append(&started_json("agent2"));
    let outcome = setup.outcome("review", "complete", "review");
    setup.end_ok("agent2", &outcome);
    let facts = setup.facts();
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.stage, Stage::Review);
    assert_eq!(run.attributes.run.round, 3);
    assert_eq!(run.attributes.run.trigger, Trigger::Human);
    assert_eq!(run.attributes.queued_at, Some(1_796_119_170_000_000_000));
    assert_eq!(run.attributes.provenance.gaps, None);
    assert_eq!(run.item.components(), ["runner"]);
}

#[test]
fn without_started_record() {
    let setup = Setup::new();
    setup.transcript("agent3", &transcript("ls"), Some("msw-plan"));
    let outcome = setup.outcome("plan", "complete", "plan");
    setup.end_ok("agent3", &outcome);
    let facts = setup.facts();
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.stage, Stage::Plan);
    assert_eq!(run.attributes.run.round, 2);
    assert_eq!(run.attributes.run.trigger, Trigger::Pipeline);
    assert_eq!(run.attributes.queued_at, None);
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(vec!["start_unrecorded".into(), "trigger_unknown".into()])
    );
    assert_eq!(run.item.key(), &key());
    assert_eq!(run.item.kind(), IssueType::Implementation);
    assert_eq!(run.item.components(), ["runner", "docs"]);
}

#[test]
fn activity_from_project_rules() {
    let setup = Setup::new();
    let config = format!(
        "{REPO_CONFIG}\nmetrics:\n  activity:\n    rules:\n      - {{ command: cargo, args: [build], activity: compiling }}\n"
    );
    fs::write(setup.worktree.join(".mintswarm/config.yaml"), config).unwrap();
    setup.transcript(
        "agent4",
        &transcript("cargo build --release"),
        Some("msw-implement"),
    );
    let outcome = setup.outcome("handoff", "complete", "handoff");
    setup.end_ok("agent4", &outcome);
    let facts = setup.facts();
    let calls: Vec<_> = facts
        .iter()
        .filter_map(|f| match f {
            Fact::ToolCall(call) => Some((
                call.attributes.activity.clone(),
                call.attributes.activity_source,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        [
            ("compiling".to_owned(), ActivitySource::Project),
            ("reading".to_owned(), ActivitySource::Default),
        ]
    );
}

#[test]
fn no_argument_in_any_attribute() {
    let setup = Setup::new();
    let command = "cd /tmp/secret-dir && cargo test --package secret-pkg -- secret_filter";
    setup.transcript("agent5", &transcript(command), Some("msw-implement"));
    let outcome = setup.outcome("handoff", "complete", "handoff");
    setup.end_ok("agent5", &outcome);
    let facts = setup.facts();
    let program = facts.iter().find_map(|f| match f {
        Fact::ToolCall(call) if call.attributes.tool == "Bash" => call.attributes.program.clone(),
        _ => None,
    });
    assert_eq!(program.as_deref(), Some("cargo"));
    for line in setup.raw_lines() {
        assert!(!line.contains("secret"), "{line}");
    }
}

#[test]
fn outcome_status_maps_to_span_status() {
    for (status, code) in [
        ("complete", Some(1)),
        ("needs_input", Some(1)),
        ("failed", Some(2)),
    ] {
        let setup = Setup::new();
        setup.transcript("agent6", &transcript("ls"), Some("msw-implement"));
        let outcome = setup.outcome("handoff", status, "handoff");
        setup.end_ok("agent6", &outcome);
        let line = setup.raw_lines().remove(0);
        let value: Value = serde_json::from_str(&line).unwrap();
        let span = &value["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(span["status"]["code"].as_i64(), code, "{status}");
        let run = setup.facts();
        let run = stage_run(&run);
        assert_eq!(run.attributes.result.questions, Some(1));
        assert_eq!(run.attributes.result.assumptions, Some(1));
    }
}

#[test]
fn partial_line_reported() {
    let setup = Setup::new();
    setup.transcript("agent7", &transcript("ls"), Some("msw-review"));
    let started: Fact = serde_json::from_value(started_json("agent7")).unwrap();
    let origin = Origin {
        service_name: "test".into(),
        service_version: "0".into(),
        instance_id: "1".into(),
        host_name: "h".into(),
    };
    let line = otlp::encode_line(&started, &origin).unwrap();
    fs::create_dir_all(&setup.journal).unwrap();
    let day = setup.journal.join("2026-01-01.jsonl");
    fs::write(&day, format!("{line}\n{}", &line[..line.len() / 2])).unwrap();
    let outcome = setup.outcome("review", "complete", "review");
    let output = setup.end("agent7", &outcome);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    let reports: Vec<&str> = stderr.lines().collect();
    assert_eq!(reports.len(), 1, "{stderr}");
    assert!(reports[0].starts_with("fact end: "), "{stderr}");
    assert!(reports[0].contains("2026-01-01.jsonl"), "{stderr}");
    assert!(reports[0].contains("skipped"), "{stderr}");
    // The hand-written day file is left out; the lines the tool wrote are whole.
    fs::remove_file(&day).unwrap();
    let facts = setup.facts();
    assert_eq!(stage_run(&facts).attributes.run.round, 3);
}

#[test]
fn rerun_writes_identical_ids() {
    let setup = Setup::new();
    setup.transcript("agent8", &transcript("ls"), Some("msw-implement"));
    let outcome = setup.outcome("handoff", "complete", "handoff");
    setup.end_ok("agent8", &outcome);
    let first: Vec<_> = setup.raw_lines().iter().map(|l| span_ids(l)).collect();
    setup.end_ok("agent8", &outcome);
    let all: Vec<_> = setup.raw_lines().iter().map(|l| span_ids(l)).collect();
    assert_eq!(all.len(), 2 * first.len());
    assert_eq!(all[first.len()..], first[..]);
}

#[test]
fn refusals_exit_two() {
    let setup = Setup::new();
    let outcome = setup.outcome("handoff", "complete", "handoff");
    let refused = |output: Output| {
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("fact end: "), "{stderr}");
    };
    // No transcript.
    refused(setup.end("missing", &outcome));
    // An outcome that does not decode.
    setup.transcript("agent9", &transcript("ls"), Some("msw-implement"));
    let bad = setup
        .worktree
        .join(".mintswarm/job/outputs/bad.result.json");
    fs::write(&bad, "{}").unwrap();
    refused(setup.end("agent9", &bad));
    // Two transcripts for one id.
    let other = setup
        .home
        .join(".claude/projects/-repo/session-2/subagents");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("agent-agent9.jsonl"), transcript("ls")).unwrap();
    refused(setup.end("agent9", &outcome));
    // Wrong arguments.
    refused(
        setup
            .command(&["end", "--run", "agent9"])
            .output()
            .expect("the binary runs"),
    );
    assert!(setup.raw_lines().is_empty());
}

#[test]
fn concurrent_writers_keep_lines_whole() {
    const WORKERS: u64 = 8;
    const PER_WORKER: u64 = 20;
    const ENDS: usize = 4;
    let setup = Arc::new(Setup::new());
    let outcome = setup.outcome("handoff", "complete", "handoff");
    for n in 0..ENDS {
        setup.transcript(&format!("run{n}"), &transcript("ls"), Some("msw-implement"));
    }
    let appenders: Vec<_> = (0..WORKERS)
        .map(|worker| {
            let setup = Arc::clone(&setup);
            std::thread::spawn(move || {
                (0..PER_WORKER)
                    .map(|n| {
                        let mut item = item_json();
                        item["mintswarm.item.number"] = json!(1000 + worker * PER_WORKER + n);
                        setup.append(&json!({
                            "kind": "picked_up",
                            "item": item,
                            "time": 1_796_119_200_000_000_000_u64,
                            "attributes": {
                                "mintswarm.provenance": "live",
                                "mintswarm.provenance.source": "session",
                            },
                        }))
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let enders: Vec<_> = (0..ENDS)
        .map(|n| {
            let setup = Arc::clone(&setup);
            let outcome = outcome.clone();
            std::thread::spawn(move || setup.end_ok(&format!("run{n}"), &outcome))
        })
        .collect();
    let appended: Vec<String> = appenders
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    let runs: Vec<String> = enders
        .into_iter()
        .map(|h| h.join().unwrap().trim().to_owned())
        .collect();
    let facts = setup.facts();
    assert_eq!(facts.len(), (WORKERS * PER_WORKER) as usize + ENDS * 6);
    let identities: BTreeSet<String> = facts
        .iter()
        .map(|f| match f.fact_id() {
            Some(id) => format!("{}/{id}", f.trace_id()),
            None => format!("{}/{}", f.trace_id(), f.span_id()),
        })
        .collect();
    assert_eq!(identities.len(), facts.len());
    let fact_ids: BTreeSet<String> = facts
        .iter()
        .filter_map(|f| f.fact_id().map(|id| id.to_string()))
        .collect();
    for id in &appended {
        assert!(fact_ids.contains(id), "{id}");
    }
    let span_ids: BTreeSet<String> = facts.iter().map(|f| f.span_id().to_string()).collect();
    for id in &runs {
        assert!(span_ids.contains(id), "{id}");
    }
}

/// A record for a `needs_input` analysis with four questions, one an assumption and two
/// `must_decide`, as an older saver wrote it, without the recommendation's `confidence` and
/// without `selected` on the options it leaves out; it still reads.
const BASE_NEEDS_INPUT_RECORD: &str = r##"{
  "status": "needs_input",
  "artefact": "analysis",
  "round": 2,
  "outputs": [
    {
      "kind": "analysis",
      "path": ".mintswarm/job/outputs/analysis.md",
      "sha256": "1d07c981cb76f93c68fdc07bdd920972b331b2a047a64dbbbd718b8e24f750ce"
    }
  ],
  "questions": [
    {
      "id": "q1",
      "kind": "recommended",
      "question": "Which parser?",
      "why": "It decides the component.",
      "shape": "one",
      "options": [
        {
          "id": "a",
          "label": "domain",
          "consequence": "Types and parser together.",
          "trade_off": "A wider crate.",
          "recommended": 80,
          "selected": true
        },
        {
          "id": "b",
          "label": "runner",
          "consequence": "Only the runner parses.",
          "trade_off": null,
          "recommended": 20
        }
      ],
      "recommendation": {
        "answer": null,
        "reason": "The types live in domain."
      },
      "references": [
        {
          "kind": "file",
          "target": "crates/domain/src/lib.rs",
          "lines": "1-20"
        },
        {
          "kind": "artefact",
          "target": "analysis",
          "lines": null
        },
        {
          "kind": "ticket",
          "target": "#2147",
          "lines": null
        },
        {
          "kind": "design",
          "target": "§4.2",
          "lines": null
        },
        {
          "kind": "answer",
          "target": "s1/q2",
          "lines": null
        },
        {
          "kind": "url",
          "target": "https://example.com/a",
          "lines": null
        }
      ]
    },
    {
      "id": "q2",
      "kind": "must_decide",
      "question": "What should the reader be called?",
      "why": "The docs name it.",
      "shape": "open",
      "options": [],
      "recommendation": {
        "answer": "The frontmatter reader",
        "reason": "It reads the frontmatter."
      },
      "references": []
    },
    {
      "id": "q3",
      "kind": "assumption",
      "question": "Does the record keep its keys?",
      "why": "Old rounds still read.",
      "shape": "yes_no",
      "options": [
        {
          "id": "yes",
          "label": "Kept",
          "consequence": "Old rounds read.",
          "trade_off": null,
          "recommended": 90,
          "selected": true
        },
        {
          "id": "no",
          "label": "Renamed",
          "consequence": "Old rounds break.",
          "trade_off": null,
          "recommended": 10
        }
      ],
      "recommendation": {
        "answer": null,
        "reason": "Nothing else changes."
      },
      "references": []
    },
    {
      "id": "q4",
      "kind": "must_decide",
      "question": "Who owns the reader?",
      "why": "Its crate follows.",
      "shape": "open",
      "options": [],
      "recommendation": null,
      "references": []
    }
  ],
  "reason": "",
  "commit": null,
  "pr_title": null
}
"##;

#[test]
fn a_base_saver_record_reads() {
    let setup = Setup::new();
    setup.transcript("agent10", &transcript("ls"), Some("msw-analyse"));
    let outcome = setup
        .worktree
        .join(".mintswarm/job/outputs/analysis.result.json");
    fs::write(&outcome, BASE_NEEDS_INPUT_RECORD).unwrap();
    setup.end_ok("agent10", &outcome);
    let line = setup.raw_lines().remove(0);
    let value: Value = serde_json::from_str(&line).unwrap();
    let span = &value["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    let status = span["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["key"] == "mintswarm.outcome.status")
        .map(|a| a["value"]["stringValue"].clone());
    assert_eq!(status, Some(json!("needs_input")), "{line}");
    let facts = setup.facts();
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.round, 2);
    assert_eq!(run.attributes.result.questions, Some(4));
    assert_eq!(run.attributes.result.must_decide, Some(2));
    assert_eq!(run.attributes.result.assumptions, Some(1));
}
