//! `mintswarm-runner tool fact sweep`, run in-process through `fact::dispatch` on synthetic
//! transcripts in a temporary `HOME`, with temporary journals, a temporary repository whose
//! config is committed at the base, a scripted local GitHub and a fixed clock; never a real
//! transcript.
//!
//! Every journal line is decoded with `proto::otlp`. Refusals are checked by exit class and the
//! tool's prefix, never by wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::facts::catalogue::{
    ProvenanceKind, ProvenanceSource, RunOutcome, Stage, Tokens,
};
use mintswarm_domain::facts::{Fact, SpanFact, kinds};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_rules::exit;
use mintswarm_runner::tool::fact;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_f4ctSw33pT0ken";

const MODEL: &str = "claude-sonnet-5-5";

/// 2026-12-01T00:00:00Z in Unix seconds.
const DAY: u64 = 20_788 * 86_400;

/// `hour:minute:second` on 2026-12-01, as a transcript writes it.
fn ts(hour: u64, second: u64) -> String {
    format!(
        "2026-12-01T{hour:02}:{:02}:{:02}.000Z",
        second / 60,
        second % 60
    )
}

/// The same time in Unix nanoseconds.
fn nanos(hour: u64, second: u64) -> u64 {
    (DAY + hour * 3_600 + second) * 1_000_000_000
}

/// The same time, `minutes` later, as a clock reading.
fn after(hour: u64, second: u64, minutes: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(DAY + hour * 3_600 + second + minutes * 60)
}

fn origin() -> Origin {
    Origin {
        service_name: "mintswarm-runner".into(),
        service_version: "0.0.0".into(),
        instance_id: "00000000-0000-4000-8000-000000000003".into(),
        host_name: "host.example".into(),
    }
}

fn assistant(hour: u64, second: u64, id: &str, content: Value, stop: Value) -> Value {
    json!({
        "type": "assistant",
        "timestamp": ts(hour, second),
        "message": {
            "role": "assistant",
            "id": id,
            "model": MODEL,
            "content": content,
            "stop_reason": stop,
            "usage": {
                "input_tokens": 1,
                "output_tokens": 2,
                "cache_read_input_tokens": 3,
                "cache_creation_input_tokens": 4,
            },
        },
    })
}

fn tool_use(hour: u64, second: u64, message: &str, id: &str, name: &str) -> Value {
    assistant(
        hour,
        second,
        message,
        json!([{ "type": "tool_use", "id": id, "name": name, "input": { "command": "ls" } }]),
        json!("tool_use"),
    )
}

fn tool_result(hour: u64, second: u64, id: &str) -> Value {
    json!({
        "type": "user",
        "timestamp": ts(hour, second),
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": id, "content": "ok" }],
        },
    })
}

fn text(hour: u64, second: u64, id: &str, body: &str, stop: Value) -> Value {
    assistant(
        hour,
        second,
        id,
        json!([{ "type": "text", "text": body }]),
        stop,
    )
}

fn prompt(hour: u64, body: &str) -> Value {
    json!({ "type": "user", "timestamp": ts(hour, 0), "message": { "role": "user", "content": body } })
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

/// A run at `hour` from second 0 to 5: a prompt, a phase, a Bash and a Read call over two
/// messages, ending in the Read's result.
fn transcript(hour: u64, first_prompt: &str) -> Vec<Value> {
    vec![
        prompt(hour, first_prompt),
        text(
            hour,
            1,
            "msg_a",
            "<!-- mintswarm: fact phase explore -->\nLooking.",
            Value::Null,
        ),
        tool_use(hour, 2, "msg_a", "toolu_bash", "Bash"),
        tool_result(hour, 3, "toolu_bash"),
        tool_use(hour, 4, "msg_b", "toolu_read", "Read"),
        tool_result(hour, 5, "toolu_read"),
    ]
}

/// The tokens [`transcript`] sums to: four records of usage `[1, 2, 3, 4]`, two messages.
fn transcript_tokens() -> Tokens {
    Tokens {
        input: 2 * (1 + 3 + 4),
        output: 2 * 2,
        cache_read: 2 * 3,
        cache_creation: 2 * 4,
    }
}

/// What one run gave.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

const SETUP: &str = "project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: master }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: master, path: .mintswarm }
  settings: { repo: acme/widgets, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

const CONFIG: &str = "tracker:
  kinds:
    implementation: { issue_type: Task }
    plan: { issue_type: Plan }
  components:
    source: labels
    label: \"component:{name}\"
components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// Issue 534 as GitHub serves it.
fn issue() -> String {
    json!({
        "number": 534,
        "type": { "name": "Task" },
        "labels": [{ "name": "component:runner" }, { "name": "mintswarm" }],
        "created_at": "2026-11-26T12:00:00Z",
    })
    .to_string()
}

/// A temporary home and journal, and a repository with its config committed at `base`, the
/// job's issue document and an outcome for `tool fact end`.
struct Setup {
    _dir: TempDir,
    home: PathBuf,
    journal: PathBuf,
    repo: PathBuf,
    base: String,
    api: String,
    /// The project directory of the repository's transcripts.
    project: String,
}

impl Setup {
    fn new(api: &str) -> Setup {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join(".mintswarm/dogfood")).unwrap();
        fs::write(repo.join(".mintswarm/config.yaml"), CONFIG).unwrap();
        fs::write(repo.join(".mintswarm/dogfood/project-setup.yaml"), SETUP).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["-c", "init.defaultBranch=master", "init", "-q"]);
        git(&[
            "add",
            ".mintswarm/config.yaml",
            ".mintswarm/dogfood/project-setup.yaml",
        ]);
        git(&["commit", "-q", "-m", "config"]);
        git(&["remote", "add", "origin", "git@github.com:acme/widgets.git"]);
        let base = git(&["rev-parse", "HEAD"]);
        let listed = git(&["worktree", "list", "--porcelain"]);
        let path = listed
            .lines()
            .find_map(|line| line.strip_prefix("worktree "))
            .unwrap()
            .to_owned();
        fs::create_dir_all(repo.join(".mintswarm/job/inputs")).unwrap();
        fs::create_dir_all(repo.join(".mintswarm/job/outputs")).unwrap();
        fs::write(
            repo.join(".mintswarm/job/inputs/issue.md"),
            "# feat: a thing\n\n- **Issue:** #534\n- **Kind:** implementation\n\
             - **Components:** runner\n",
        )
        .unwrap();
        let outcome = json!({
            "status": "complete", "artefact": "handoff", "round": 2, "outputs": [],
            "questions": [], "reason": "", "commit": null, "pr_title": null,
        });
        fs::write(
            repo.join(".mintswarm/job/outputs/handoff.result.json"),
            outcome.to_string(),
        )
        .unwrap();
        Setup {
            journal: dir.path().join("journal"),
            home,
            repo,
            base,
            api: api.to_owned(),
            project: fact::sweep::project_name(&path),
            _dir: dir,
        }
    }

    /// The subagents directory of `project`'s session-1.
    fn subagents(&self, project: &str) -> PathBuf {
        self.home
            .join(".claude/projects")
            .join(project)
            .join("session-1/subagents")
    }

    /// Writes agent `id`'s transcript under `project` and its `meta.json`.
    fn transcript_in(
        &self,
        project: &str,
        id: &str,
        records: &[Value],
        agent_type: &str,
        description: Option<&str>,
    ) -> PathBuf {
        let dir = self.subagents(project);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("agent-{id}.jsonl"));
        fs::write(&path, lines(records)).unwrap();
        let mut meta = json!({ "agentType": agent_type, "model": "claude-opus-5-5" });
        if let Some(description) = description {
            meta["description"] = json!(description);
        }
        fs::write(dir.join(format!("agent-{id}.meta.json")), meta.to_string()).unwrap();
        path
    }

    /// [`Setup::transcript_in`] the repository's project directory.
    fn transcript(
        &self,
        id: &str,
        records: &[Value],
        agent_type: &str,
        description: Option<&str>,
    ) -> PathBuf {
        let project = self.project.clone();
        self.transcript_in(&project, id, records, agent_type, description)
    }

    /// Writes the parent session: an `Agent` dispatch of `id` with `description`, and the
    /// launch-time `tool_result` that names the agent.
    fn parent_session(&self, id: &str, description: &str) {
        let records = [
            json!({
                "type": "assistant",
                "timestamp": ts(9, 0),
                "message": {
                    "role": "assistant", "id": "msg_parent", "model": MODEL,
                    "content": [{
                        "type": "tool_use", "id": "toolu_dispatch", "name": "Agent",
                        "input": { "description": description, "prompt": "Go.",
                                   "run_in_background": true },
                    }],
                },
            }),
            json!({
                "type": "user",
                "timestamp": ts(9, 1),
                "message": {
                    "role": "user",
                    "content": [{ "type": "tool_result", "tool_use_id": "toolu_dispatch",
                                  "content": "Launched." }],
                },
                "toolUseResult": { "status": "async_launched", "agentId": id },
            }),
        ];
        let path = self
            .home
            .join(".claude/projects")
            .join(&self.project)
            .join("session-1.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, lines(&records)).unwrap();
    }

    /// Runs `tool fact` with `argv` into `journal` at `clock`, with `--worktree` when
    /// `worktree`, on a blocking thread so the tool's runtime does not nest in the test's.
    async fn run_in(
        &self,
        journal: &Path,
        argv: &[&str],
        clock: SystemTime,
        worktree: bool,
    ) -> Ran {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let (journal, repo, home, api) = (
            journal.to_owned(),
            self.repo.clone(),
            self.home.clone(),
            self.api.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let env = |name: &str| (name == "MSW_TOKEN").then(|| OsString::from(TOKEN));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let outcome = fact::dispatch(
                &argv,
                &mut &b""[..],
                fact::Context {
                    end: fact::end::Context {
                        journal: Ok(journal),
                        home: Some(home.into_os_string()),
                        claude_config_dir: None,
                    },
                    worktree: worktree.then_some(repo),
                    env: &env,
                    api_base: &api,
                },
                &origin(),
                move || clock,
                &mut out,
                &mut err,
            );
            Ran {
                code: exit::code(&outcome),
                stdout: String::from_utf8(out).unwrap(),
                stderr: String::from_utf8(err).unwrap(),
            }
        })
        .await
        .unwrap()
    }

    /// `sweep` into `journal` at `clock`.
    async fn sweep_in(&self, journal: &Path, clock: SystemTime, extra: &[&str]) -> Ran {
        let mut argv = vec![
            "sweep",
            "--repo",
            "acme/widgets",
            "--base",
            self.base.as_str(),
        ];
        argv.extend_from_slice(extra);
        self.run_in(journal, &argv, clock, true).await
    }

    /// `sweep` into the journal at `clock`, which must exit 0.
    async fn sweep(&self, clock: SystemTime) -> Ran {
        let ran = self.sweep_in(&self.journal.clone(), clock, &[]).await;
        assert_eq!(ran.code, 0, "{ran:?}");
        ran
    }

    /// `end` of run `id` into `journal`, which must exit 0.
    async fn end_in(&self, journal: &Path, id: &str) -> Ran {
        let ran = self
            .run_in(
                journal,
                &[
                    "end",
                    "--run",
                    id,
                    "--outcome",
                    ".mintswarm/job/outputs/handoff.result.json",
                ],
                after(12, 0, 0),
                true,
            )
            .await;
        assert_eq!(ran.code, 0, "{ran:?}");
        ran
    }

    /// Appends the started record of run `id` into `journal`.
    async fn start_in(&self, journal: &Path, id: &str) {
        let ran = self
            .run_in(
                journal,
                &["append", "--json", &started(id).to_string()],
                after(9, 0, 0),
                false,
            )
            .await;
        assert_eq!(ran.code, 0, "{ran:?}");
    }

    /// Every journal line of `journal`, in day-file order.
    fn raw_lines_in(&self, journal: &Path) -> Vec<String> {
        let Ok(entries) = fs::read_dir(journal) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect();
        files.sort();
        files
            .iter()
            .flat_map(|file| {
                fs::read_to_string(file)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn raw_lines(&self) -> Vec<String> {
        self.raw_lines_in(&self.journal)
    }

    fn facts_in(&self, journal: &Path) -> Vec<Fact> {
        self.raw_lines_in(journal)
            .iter()
            .map(|line| otlp::decode_line(line).expect("a journal line decodes"))
            .collect()
    }

    fn facts(&self) -> Vec<Fact> {
        self.facts_in(&self.journal)
    }
}

fn started(id: &str) -> Value {
    json!({
        "kind": "stage_run_started",
        "item": {
            "mintswarm.item.tracker": "github.com",
            "mintswarm.item.repository": "acme/widgets",
            "mintswarm.item.number": 534,
            "mintswarm.item.kind": "implementation",
            "mintswarm.item.components": ["runner"],
        },
        "time": nanos(9, 30),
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

/// The stage-run spans of `facts`.
fn stage_runs(facts: &[Fact]) -> Vec<&SpanFact<kinds::StageRun>> {
    facts
        .iter()
        .filter_map(|f| match f {
            Fact::StageRun(run) => Some(run),
            _ => None,
        })
        .collect()
}

/// The one stage-run span of run `id`.
fn run_of<'a>(facts: &'a [Fact], id: &str) -> &'a SpanFact<kinds::StageRun> {
    let runs: Vec<_> = stage_runs(facts)
        .into_iter()
        .filter(|run| run.attributes.run.id == id)
        .collect();
    assert_eq!(runs.len(), 1, "{facts:?}");
    runs[0]
}

/// The run ids `sweep` printed, in order.
fn printed(ran: &Ran) -> Vec<String> {
    ran.stdout
        .lines()
        .map(|line| line.split(' ').next().unwrap().to_owned())
        .collect()
}

/// `(traceId, spanId, parentSpanId)` of each span line.
fn span_ids(lines: &[String]) -> Vec<(String, String, String)> {
    lines
        .iter()
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line).unwrap();
            let span = value
                .pointer("/resourceSpans/0/scopeSpans/0/spans/0")?
                .clone();
            let field = |name: &str| span[name].as_str().unwrap_or_default().to_owned();
            Some((field("traceId"), field("spanId"), field("parentSpanId")))
        })
        .collect()
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_quiet_transcripts_and_final_replies_are_swept() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    let old = transcript(10, "Go.");
    let ends_in_reply = {
        let mut records = transcript(12, "Go.");
        records.push(text(12, 6, "msg_c", "Done.", json!("end_turn")));
        records
    };
    let ends_in_tool_use = {
        let mut records = transcript(12, "Go.");
        records.push(tool_use(12, 6, "msg_c", "toolu_more", "Bash"));
        records
    };
    let mid_message = {
        let mut records = transcript(12, "Go.");
        records.push(text(12, 6, "msg_c", "Done.", Value::Null));
        records
    };
    for (id, records) in [
        ("old", &old),
        ("reply", &ends_in_reply),
        ("tooluse", &ends_in_tool_use),
        ("midmessage", &mid_message),
    ] {
        setup.transcript(id, records, "msw-review", None);
        setup.start_in(&setup.journal, id).await;
    }
    // A labelled run whose parent session holds only the launch-time result of its dispatch.
    setup.transcript("launched", &transcript(12, "Go."), "msw-plan", None);
    setup.parent_session("launched", "plan:534");
    responder.reply(200, issue());

    // Ten minutes after the young transcripts' last record, two hours after the old one's.
    let ran = setup.sweep(after(12, 6, 10)).await;
    assert_eq!(printed(&ran), strings(&["old", "reply"]), "{ran:?}");
    assert!(ran.stderr.is_empty(), "{}", ran.stderr);
    let facts = setup.facts();
    let ended: Vec<&str> = stage_runs(&facts)
        .iter()
        .map(|run| run.attributes.run.id.as_str())
        .collect();
    assert_eq!(ended, ["old", "reply"]);
    assert!(responder.requests().is_empty());

    // An hour on, every quiet one is.
    let ran = setup.sweep(after(12, 6, 61)).await;
    assert_eq!(
        printed(&ran),
        strings(&["launched", "midmessage", "tooluse"]),
        "{ran:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_started_run_without_an_end_is_closed_with_an_unknown_outcome() {
    let setup = Setup::new("http://127.0.0.1:9");
    setup.transcript("agent1", &transcript(10, "Go."), "msw-review", None);
    setup.start_in(&setup.journal, "agent1").await;
    let ran = setup.sweep(after(12, 0, 0)).await;
    let facts = setup.facts();
    let run = run_of(&facts, "agent1");
    assert_eq!(
        ran.stdout,
        format!("agent1 closed {}\n", facts.last().unwrap().span_id())
    );
    // The children first, the stage-run span that marks the run as ended last.
    assert_eq!(facts.len(), 1 + 5 + 1);
    assert!(matches!(facts[0], Fact::StageRunStarted(_)));
    assert!(
        facts[1..6]
            .iter()
            .all(|fact| !matches!(fact, Fact::StageRun(_)))
    );
    assert!(matches!(facts[6], Fact::StageRun(_)));
    assert_eq!(run.attributes.outcome, RunOutcome::Unknown);
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(strings(&["outcome_unknown"]))
    );
    assert_eq!(
        run.attributes.provenance.kind,
        ProvenanceKind::Reconstructed
    );
    assert_eq!(
        run.attributes.provenance.source,
        ProvenanceSource::Transcript
    );
    assert_eq!(run.attributes.run.stage, Stage::Review);
    assert_eq!(run.attributes.run.round, 3);
    assert_eq!(run.start, nanos(9, 30));
    assert_eq!(run.end, nanos(10, 5));
    assert_eq!(run.attributes.result.questions, None);
    // The OTLP span status is UNSET: the line has no status member.
    let raw = setup.raw_lines();
    let line = raw.last().unwrap();
    let value: Value = serde_json::from_str(line).unwrap();
    let span = value
        .pointer("/resourceSpans/0/scopeSpans/0/spans/0")
        .unwrap();
    assert!(span.get("status").is_none(), "{line}");
    // Every span of the run is reconstructed from the transcript.
    assert!(facts[1..].iter().all(|fact| {
        let provenance = fact.provenance();
        provenance.kind == ProvenanceKind::Reconstructed
            && provenance.source == ProvenanceSource::Transcript
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_labelled_run_without_a_started_record_is_reconstructed() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    setup.transcript(
        "planrun",
        &transcript(10, "Go."),
        "general-purpose",
        Some("plan:534 the plan"),
    );
    let ran = setup.sweep(after(12, 0, 0)).await;
    let facts = setup.facts();
    let run = run_of(&facts, "planrun");
    assert_eq!(
        ran.stdout,
        format!(
            "planrun reconstructed {}\n",
            facts.last().unwrap().span_id()
        )
    );
    assert_eq!(run.attributes.run.stage, Stage::Plan);
    assert_eq!(run.attributes.run.round, 0);
    assert_eq!((run.start, run.end), (nanos(10, 0), nanos(10, 5)));
    assert_eq!(run.attributes.tokens, transcript_tokens());
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(strings(&[
            "start_unrecorded",
            "trigger_unknown",
            "round_unknown",
            "outcome_unknown",
        ]))
    );
    assert_eq!(
        run.attributes.provenance.kind,
        ProvenanceKind::Reconstructed
    );
    assert_eq!(run.item.key().to_string(), "github.com/acme/widgets#534");
    assert_eq!(run.item.components(), ["runner"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unlabelled_stage_run_is_inferred_from_its_agent_type_and_worktree() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    setup.transcript(
        "reviewrun",
        &transcript(
            10,
            "Review the change in /work/.mintswarm/worktrees/mintswarm-534-thing/crates.",
        ),
        "msw-review",
        None,
    );
    setup.sweep(after(12, 0, 0)).await;
    let facts = setup.facts();
    let run = run_of(&facts, "reviewrun");
    assert_eq!(run.attributes.run.stage, Stage::Review);
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(strings(&[
            "start_unrecorded",
            "trigger_unknown",
            "round_unknown",
            "label_inferred",
            "outcome_unknown",
        ]))
    );
    assert_eq!(run.item.key().to_string(), "github.com/acme/widgets#534");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_label_from_the_parent_session_gives_the_span_one_from_meta_gives() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    responder.reply(200, issue());
    let records = transcript(10, "Go.");
    setup.transcript("planrun", &records, "general-purpose", Some("plan:534"));
    let from_meta = setup.journal.with_file_name("from-meta");
    let ran = setup.sweep_in(&from_meta, after(12, 0, 0), &[]).await;
    assert_eq!(ran.code, 0, "{ran:?}");

    setup.transcript("planrun", &records, "general-purpose", None);
    setup.parent_session("planrun", "msw-plan:#534 the plan");
    let from_parent = setup.journal.with_file_name("from-parent");
    let ran = setup.sweep_in(&from_parent, after(12, 0, 0), &[]).await;
    assert_eq!(ran.code, 0, "{ran:?}");

    let (meta, parent) = (setup.facts_in(&from_meta), setup.facts_in(&from_parent));
    assert!(!meta.is_empty());
    assert_eq!(meta, parent);
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_that_cannot_or_need_not_be_swept() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    // A stage outside the catalogue: one skip line.
    setup.transcript(
        "designreview",
        &transcript(10, "Go."),
        "msw-design-review",
        Some("design-review:534"),
    );
    // Another project's run, and a helper subagent without a label: nothing at all.
    setup.transcript_in(
        "-elsewhere",
        "foreign",
        &transcript(10, "Go."),
        "msw-plan",
        Some("plan:534"),
    );
    setup.transcript(
        "explore",
        &transcript(
            10,
            "Look at /work/.mintswarm/worktrees/mintswarm-534-thing/crates.",
        ),
        "Explore",
        None,
    );
    let ran = setup.sweep(after(12, 0, 0)).await;
    assert!(ran.stdout.is_empty(), "{ran:?}");
    let skipped: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(skipped.len(), 1, "{}", ran.stderr);
    assert!(
        skipped[0].starts_with("fact sweep: designreview: skipped "),
        "{}",
        ran.stderr
    );
    assert!(setup.raw_lines().is_empty());
    assert!(responder.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn swept_spans_carry_the_ids_end_derives() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    let records = transcript(10, "Go.");
    setup.transcript("started", &records, "msw-implement", None);
    setup.transcript(
        "unstarted",
        &records,
        "msw-implement",
        Some("implement:534"),
    );

    // With a started record, in separate journals.
    let (live, swept) = (
        setup.journal.with_file_name("live"),
        setup.journal.with_file_name("swept"),
    );
    for journal in [&live, &swept] {
        setup.start_in(journal, "started").await;
    }
    setup.end_in(&live, "started").await;
    // Without one: end falls back on issue.md, the sweep on the label.
    setup.end_in(&live, "unstarted").await;
    let ran = setup.sweep_in(&swept, after(12, 0, 0), &[]).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(printed(&ran), strings(&["started", "unstarted"]));

    let (live_lines, swept_lines) = (setup.raw_lines_in(&live), setup.raw_lines_in(&swept));
    let (mut live_ids, mut swept_ids) = (span_ids(&live_lines), span_ids(&swept_lines));
    // A run span, a phase, two turns and two tool calls per run.
    assert_eq!(live_ids.len(), 12);
    // end writes the run span first, the sweep last; the ids are the same.
    live_ids.sort();
    swept_ids.sort();
    assert_eq!(live_ids, swept_ids);
    let (live_facts, swept_facts) = (setup.facts_in(&live), setup.facts_in(&swept));
    // Each swept run's stage-run span follows its five child spans.
    let run_lines: Vec<usize> = swept_facts
        .iter()
        .enumerate()
        .filter(|(_, fact)| matches!(fact, Fact::StageRun(_)))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(run_lines, [6, 12]);
    for id in ["started", "unstarted"] {
        let (live_run, swept_run) = (run_of(&live_facts, id), run_of(&swept_facts, id));
        assert_eq!(live_run.attributes.provenance.kind, ProvenanceKind::Live);
        assert_eq!(
            swept_run.attributes.provenance.kind,
            ProvenanceKind::Reconstructed
        );
        assert_eq!(live_run.attributes.tokens, swept_run.attributes.tokens);
        assert_eq!(
            (live_run.start, live_run.end),
            (swept_run.start, swept_run.end)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ended_runs_and_a_second_sweep_write_nothing() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    let records = transcript(10, "Go.");
    setup.transcript("ended", &records, "msw-implement", None);
    setup.start_in(&setup.journal, "ended").await;
    setup.end_in(&setup.journal, "ended").await;
    let before = setup.raw_lines();
    let ran = setup.sweep(after(12, 0, 0)).await;
    assert!(ran.stdout.is_empty(), "{ran:?}");
    assert_eq!(setup.raw_lines(), before);

    setup.transcript("closed", &records, "msw-review", None);
    setup.start_in(&setup.journal, "closed").await;
    setup.transcript("rebuilt", &records, "msw-plan", Some("plan:534"));
    let ran = setup.sweep(after(12, 0, 0)).await;
    assert_eq!(printed(&ran), strings(&["closed", "rebuilt"]));
    let swept = setup.raw_lines();
    let ran = setup.sweep(after(13, 0, 0)).await;
    assert!(ran.stdout.is_empty(), "{ran:?}");
    assert!(ran.stderr.is_empty(), "{ran:?}");
    assert_eq!(setup.raw_lines(), swept);
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn since_drops_older_transcripts() {
    let setup = Setup::new("http://127.0.0.1:9");
    let path = setup.transcript("agent1", &transcript(10, "Go."), "msw-review", None);
    setup.start_in(&setup.journal, "agent1").await;
    let modified = UNIX_EPOCH + Duration::from_secs(DAY + 10 * 3_600 + 5);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let before = setup.raw_lines();
    let ran = setup
        .sweep_in(&setup.journal, after(12, 0, 0), &["--since", "2026-12-02"])
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
    assert_eq!(setup.raw_lines(), before);

    let ran = setup
        .sweep_in(
            &setup.journal,
            after(12, 0, 0),
            &["--since", "2026-12-01T09:00:00Z"],
        )
        .await;
    assert_eq!(printed(&ran), strings(&["agent1"]), "{ran:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals() {
    let setup = Setup::new("http://127.0.0.1:9");
    setup.transcript("agent1", &transcript(10, "Go."), "msw-review", None);
    let journal = setup.journal.clone();
    let base = setup.base.clone();

    let ran = setup
        .run_in(
            &journal,
            &["sweep", "--repo", "acme/widgets", "--base", &base],
            after(12, 0, 0),
            false,
        )
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact: "), "{}", ran.stderr);

    let ran = setup
        .run_in(&journal, &["sweep", "--base", &base], after(12, 0, 0), true)
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact sweep: "), "{}", ran.stderr);

    let ran = setup
        .sweep_in(&journal, after(12, 0, 0), &["--since", "yesterday"])
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact sweep: "), "{}", ran.stderr);

    // A journal that is a file cannot be read.
    fs::write(&journal, "not a directory").unwrap();
    let ran = setup.sweep_in(&journal, after(12, 0, 0), &[]).await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact sweep: "), "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_agent_id_under_two_sessions_is_skipped() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    let path = setup.transcript(
        "twice",
        &transcript(10, "Go."),
        "msw-plan",
        Some("plan:534"),
    );
    let other = path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .with_file_name("session-2")
        .join("subagents");
    fs::create_dir_all(&other).unwrap();
    for name in ["agent-twice.jsonl", "agent-twice.meta.json"] {
        fs::copy(path.with_file_name(name), other.join(name)).unwrap();
    }
    let ran = setup.sweep(after(12, 0, 0)).await;
    assert!(ran.stdout.is_empty(), "{ran:?}");
    let skipped: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(skipped.len(), 1, "{}", ran.stderr);
    assert!(
        skipped[0].starts_with("fact sweep: twice: skipped "),
        "{}",
        ran.stderr
    );
    assert!(setup.raw_lines().is_empty());
    assert!(responder.requests().is_empty());
}
