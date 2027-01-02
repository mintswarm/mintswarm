//! `mintswarm-runner tool fact backfill`, run in-process through `fact::dispatch` on synthetic
//! transcripts under temporary roots, with temporary journals, job directories and kept rounds,
//! a temporary repository whose config is committed at the base, a scripted local GitHub and a
//! fixed clock; never a real transcript.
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
    Band, Judge, OutcomeStatus, ProvenanceKind, ProvenanceSource, RunOutcome, Stage, Tokens,
};
use mintswarm_domain::facts::ids::SpanKind;
use mintswarm_domain::facts::{Fact, LogFact, SpanFact, SpanRef, kinds};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_rules::binding::digest;
use mintswarm_rules::exit;
use mintswarm_rules::metrics::fold;
use mintswarm_runner::tool::fact;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_b4ckf1llT0ken";

const MODEL: &str = "claude-sonnet-5-5";

/// 2026-12-01T00:00:00Z in Unix seconds.
const DAY: u64 = 20_788 * 86_400;

/// The start of the record the tests backfill from.
const SINCE: &str = "2026-12-01";

/// A handoff as save-output saves it.
const HANDOFF: &str = "---\nstatus: complete\nartefact: handoff\nquestions: []\nreason: \"\"\n\
                       verification: []\n---\n# Handoff: x\n";

/// A plan as save-output saves it.
const PLAN: &str =
    "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n---\n# Plan: x\n";

/// A review as save-output saves it.
const REVIEW: &str = "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\n\
                      findings: []\n---\n# Review\n\nAll good.\n";

/// An assessment as save-output saves it.
const ASSESSMENT: &str = "---\nstatus: complete\nartefact: assessment\nquestions: []\n\
                          reason: \"\"\nenvelope: {\"confidence\": 82, \"band\": \"likely-safe\", \
                          \"hard_triggers\": [], \"reason\": \"y\", \"doubts\": [{\"statement\": \
                          \"s\", \"consequence\": \"c\", \"resolution\": \"r\"}]}\n---\n\
                          # Assessment: x\n\nThe judgement.\n";

/// A landing judgement as save-output saves it.
const LANDING: &str = "---\nstatus: complete\nartefact: landing\nquestions: []\nreason: \"\"\n\
                       envelope: {\"confidence\": 60, \"band\": \"needs-review\", \
                       \"hard_triggers\": [\"protected_paths\"], \"reason\": \"y\", \"doubts\": \
                       [{\"statement\": \"s\", \"consequence\": \"c\", \"resolution\": \"r\"}]}\n\
                       ---\n# Landing: x\n\nThe judgement.\n";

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

/// Noon on 2026-12-01, the clock every backfill runs at.
fn noon() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(DAY + 12 * 3_600)
}

fn origin() -> Origin {
    Origin {
        service_name: "mintswarm-runner".into(),
        service_version: "0.0.0".into(),
        instance_id: "00000000-0000-4000-8000-000000000004".into(),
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

/// [`transcript`], then a final reply at second 6 returning `document` in its block.
fn replied(hour: u64, first_prompt: &str, document: &str) -> Vec<Value> {
    let mut records = transcript(hour, first_prompt);
    records.push(text(
        hour,
        6,
        "msg_c",
        &format!("````markdown\n{document}````\n"),
        json!("end_turn"),
    ));
    records
}

/// The tokens [`replied`] sums to: records of usage `[1, 2, 3, 4]` over three messages.
fn replied_tokens() -> Tokens {
    Tokens {
        input: 3 * (1 + 3 + 4),
        output: 3 * 2,
        cache_read: 3 * 3,
        cache_creation: 3 * 4,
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

/// A temporary home, backup, job directories, kept rounds and journal, and a repository with its
/// config committed at `base`, the job's issue document and an outcome for `tool fact end`.
struct Setup {
    dir: TempDir,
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
        fs::write(
            repo.join(".mintswarm/job/outputs/handoff.result.json"),
            result_record("handoff", 1, HANDOFF),
        )
        .unwrap();
        for root in ["backup/projects", "jobs", "rounds"] {
            fs::create_dir_all(dir.path().join(root)).unwrap();
        }
        fs::create_dir_all(home.join(".claude/projects")).unwrap();
        Setup {
            journal: dir.path().join("journal"),
            home,
            repo,
            base,
            api: api.to_owned(),
            project: fact::sweep::project_name(&path),
            dir,
        }
    }

    /// The live transcript root.
    fn live(&self) -> PathBuf {
        self.home.join(".claude")
    }

    /// The backup's transcript root.
    fn backup(&self) -> PathBuf {
        self.dir.path().join("backup")
    }

    /// The job directories' root.
    fn jobs(&self) -> PathBuf {
        self.dir.path().join("jobs")
    }

    /// The kept rounds' root.
    fn rounds(&self) -> PathBuf {
        self.dir.path().join("rounds")
    }

    /// The project directory of a job worktree of the repository that has since been removed.
    fn job_project(&self) -> String {
        format!("{}--mintswarm-worktrees-mintswarm-534-thing", self.project)
    }

    /// Writes agent `id`'s transcript under `root`'s `project` and its `meta.json`.
    fn transcript_at(
        &self,
        root: &Path,
        project: &str,
        id: &str,
        records: &[Value],
        agent_type: &str,
        description: Option<&str>,
    ) -> PathBuf {
        let dir = root
            .join("projects")
            .join(project)
            .join("session-1/subagents");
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

    /// [`Setup::transcript_at`] the live root's repository project directory.
    fn transcript(&self, id: &str, records: &[Value], agent_type: &str, label: Option<&str>) {
        let project = self.project.clone();
        self.transcript_at(&self.live(), &project, id, records, agent_type, label);
    }

    /// Writes `<name>.result.json` for `document` under the job directory `job`.
    fn result(&self, job: &str, name: &str, round: u32, document: &str) {
        let dir = self.jobs().join(job).join(".mintswarm/job/outputs");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{name}.result.json")),
            result_record(name, round, document),
        )
        .unwrap();
    }

    /// Writes a decision record `name` under the job directory `job`.
    fn decision(&self, job: &str, name: &str, record: &Value) -> PathBuf {
        let dir = self.jobs().join(job).join(".mintswarm/job/records");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, record.to_string()).unwrap();
        path
    }

    /// Keeps `document` as the `kind-round` round's `<kind>.md`, unfenced, as save-output wrote
    /// it, with its `round.json`.
    fn kept(&self, kind: &str, round: u32, document: &str) {
        let dir = self.rounds().join("534").join(format!("{kind}-{round}"));
        fs::create_dir_all(&dir).unwrap();
        let name = format!("{kind}.md");
        fs::write(dir.join(&name), document).unwrap();
        let record = json!({
            "tool": "mintswarm-keep-round", "version": 2, "kind": kind, "round": round,
            "head": "0".repeat(40), "kept_at": "2026-12-01T11:00:00Z",
            "files": [{ "name": name, "sha256": digest(document.as_bytes()) }],
        });
        fs::write(dir.join("round.json"), format!("{record:#}\n")).unwrap();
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

    /// `backfill` into `journal` with `extra` after `--since`.
    async fn backfill_in(&self, journal: &Path, extra: &[&str]) -> Ran {
        let mut argv = vec![
            "backfill",
            "--repo",
            "acme/widgets",
            "--base",
            self.base.as_str(),
            "--since",
            SINCE,
        ];
        argv.extend_from_slice(extra);
        self.run_in(journal, &argv, noon(), true).await
    }

    /// `backfill` into the journal over `roots`, which must exit 0.
    async fn backfill(&self, roots: &[(&str, PathBuf)]) -> Ran {
        let roots: Vec<String> = roots
            .iter()
            .flat_map(|(flag, root)| [(*flag).to_owned(), root.display().to_string()])
            .collect();
        let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
        let ran = self.backfill_in(&self.journal.clone(), &roots).await;
        assert_eq!(ran.code, 0, "{ran:?}");
        ran
    }

    /// Every root: both transcript roots, the job directories and the kept rounds.
    fn every_root(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("--transcripts", self.live()),
            ("--transcripts", self.backup()),
            ("--jobs", self.jobs()),
            ("--rounds", self.rounds()),
        ]
    }

    /// `end` of run `id` into `journal`, which must exit 0.
    async fn end_in(&self, journal: &Path, id: &str) {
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
                noon(),
                true,
            )
            .await;
        assert_eq!(ran.code, 0, "{ran:?}");
    }

    /// `sweep` into the journal, which must exit 0.
    async fn sweep(&self) {
        let ran = self
            .run_in(
                &self.journal,
                &["sweep", "--repo", "acme/widgets", "--base", &self.base],
                noon(),
                true,
            )
            .await;
        assert_eq!(ran.code, 0, "{ran:?}");
    }

    /// Appends `fact` into `journal`.
    async fn append_in(&self, journal: &Path, fact: &Value) {
        let ran = self
            .run_in(
                journal,
                &["append", "--json", &fact.to_string()],
                noon(),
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

/// The result record save-output writes for `document` as `<name>.md` at `round`.
fn result_record(name: &str, round: u32, document: &str) -> String {
    json!({
        "status": "complete", "artefact": name, "round": round,
        "outputs": [{
            "kind": name, "path": format!(".mintswarm/job/outputs/{name}.md"),
            "sha256": digest(document.as_bytes()),
        }],
        "questions": [], "reason": "", "commit": null, "pr_title": null,
    })
    .to_string()
}

/// A decision record of `tool` with its judgement layer on `document`.
fn decision_record(
    tool: &str,
    version: u32,
    approval: &str,
    document: &str,
    confidence: u32,
    band: &str,
    triggers: &[&str],
) -> Value {
    json!({
        "tool": tool, "version": version, "approval": approval, "mode": "judged",
        "min_confidence": 75,
        "layers": {
            "floor": { "status": "ok" },
            "judgement": {
                "status": "ok", "sha256": digest(document.as_bytes()),
                "confidence": confidence, "band": band, "hard_triggers": triggers,
            },
        },
    })
}

fn item() -> Value {
    json!({
        "mintswarm.item.tracker": "github.com",
        "mintswarm.item.repository": "acme/widgets",
        "mintswarm.item.number": 534,
        "mintswarm.item.kind": "implementation",
        "mintswarm.item.components": ["runner"],
    })
}

fn started(id: &str) -> Value {
    json!({
        "kind": "stage_run_started",
        "item": item(),
        "time": nanos(9, 30),
        "concerns": { "span": "stage_run", "local": [id] },
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "session",
            "mintswarm.stage": "assess",
            "mintswarm.harness": "claude",
            "mintswarm.round": 1,
            "mintswarm.run.id": id,
            "mintswarm.trigger": "pipeline",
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

/// The scores of `facts`.
fn scores(facts: &[Fact]) -> Vec<&LogFact<kinds::ConfidenceScored>> {
    facts
        .iter()
        .filter_map(|f| match f {
            Fact::ConfidenceScored(score) => Some(score),
            _ => None,
        })
        .collect()
}

/// The first word of each line the tool printed with `verb`.
fn printed(ran: &Ran, verb: &str) -> Vec<String> {
    ran.stdout
        .lines()
        .filter(|line| line.split(' ').nth(1) == Some(verb))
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
async fn backfilled_runs_carry_tokens_timings_outcomes_and_rounds() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    // A run of a removed job worktree: the live root holds a copy cut before its reply, the
    // backup the whole of it, matched by a result record.
    let whole = replied(10, "Go.", HANDOFF);
    let job = setup.job_project();
    setup.transcript_at(
        &setup.live(),
        &job,
        "implrun",
        &whole[..whole.len() - 1],
        "msw-implement",
        Some("implement:534"),
    );
    setup.transcript_at(
        &setup.backup(),
        &job,
        "implrun",
        &whole,
        "msw-implement",
        Some("implement:534"),
    );
    setup.result("job-534", "handoff", 1, HANDOFF);
    // A review run matched to its kept round 2.
    setup.transcript(
        "reviewrun",
        &replied(11, "Go.", REVIEW),
        "msw-review",
        Some("review:534"),
    );
    setup.kept("review", 2, REVIEW);
    // A run from another repository's project directory.
    setup.transcript_at(
        &setup.live(),
        "-elsewhere-repo",
        "foreign",
        &replied(10, "Go.", PLAN),
        "msw-plan",
        Some("plan:534"),
    );

    let ran = setup.backfill(&setup.every_root()).await;
    assert_eq!(
        printed(&ran, "backfilled"),
        strings(&["implrun", "reviewrun"]),
        "{ran:?}"
    );
    assert!(ran.stderr.is_empty(), "{}", ran.stderr);
    let facts = setup.facts();
    assert_eq!(stage_runs(&facts).len(), 2);

    let implement = run_of(&facts, "implrun");
    assert_eq!(implement.attributes.run.stage, Stage::Implement);
    assert_eq!(implement.attributes.tokens, replied_tokens());
    // The longer copy was read: it runs to its reply.
    assert_eq!(
        (implement.start, implement.end),
        (nanos(10, 0), nanos(10, 6))
    );
    assert_eq!(
        implement.attributes.outcome,
        RunOutcome::Known(OutcomeStatus::Complete)
    );
    assert_eq!(implement.attributes.run.round, 1);
    assert_eq!(
        implement.attributes.provenance.gaps,
        Some(strings(&["start_unrecorded", "trigger_unknown"]))
    );

    let review = run_of(&facts, "reviewrun");
    assert_eq!(review.attributes.run.stage, Stage::Review);
    assert_eq!(review.attributes.run.round, 2);
    assert_eq!(
        review.attributes.outcome,
        RunOutcome::Known(OutcomeStatus::Complete)
    );
    assert_eq!((review.start, review.end), (nanos(11, 0), nanos(11, 6)));
    let gaps = review
        .attributes
        .provenance
        .gaps
        .clone()
        .unwrap_or_default();
    assert!(
        !gaps
            .iter()
            .any(|gap| gap == "outcome_unknown" || gap == "round_unknown")
    );
    assert_eq!(review.item.key().to_string(), "github.com/acme/widgets#534");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn backfilled_spans_carry_the_ids_end_derives() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    let records = replied(10, "Go.", HANDOFF);
    setup.transcript("started", &records, "msw-implement", None);
    setup.transcript(
        "unstarted",
        &records,
        "msw-implement",
        Some("implement:534"),
    );
    let (live, backfilled) = (
        setup.journal.with_file_name("live"),
        setup.journal.with_file_name("backfilled"),
    );
    for journal in [&live, &backfilled] {
        setup.append_in(journal, &started("started")).await;
    }
    setup.end_in(&live, "started").await;
    setup.end_in(&live, "unstarted").await;
    let ran = setup
        .backfill_in(
            &backfilled,
            &["--transcripts", &setup.live().display().to_string()],
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        printed(&ran, "backfilled"),
        strings(&["started", "unstarted"])
    );
    let (mut live_ids, mut backfilled_ids) = (
        span_ids(&setup.raw_lines_in(&live)),
        span_ids(&setup.raw_lines_in(&backfilled)),
    );
    // A run span, a phase, three turns and two tool calls per run.
    assert_eq!(live_ids.len(), 14);
    live_ids.sort();
    backfilled_ids.sort();
    assert_eq!(live_ids, backfilled_ids);
}

#[tokio::test(flavor = "multi_thread")]
async fn scores_attach_to_the_judge_run() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    setup.transcript(
        "assessrun",
        &replied(10, "Go.", ASSESSMENT),
        "msw-assess",
        Some("assess:534"),
    );
    setup.transcript(
        "landingrun",
        &replied(11, "Go.", LANDING),
        "msw-landing",
        Some("landing:534"),
    );
    let mut plan = decision_record(
        "mintswarm-approval-decision",
        4,
        "plan",
        ASSESSMENT,
        82,
        "likely-safe",
        &[],
    );
    plan["a_key_of_a_later_version"] = json!(true);
    setup.decision("job-a", "plan-decision.json", &plan);
    setup.decision(
        "job-b",
        "landing-decision.json",
        &decision_record(
            "mintswarm-landing-decision",
            5,
            "landing",
            LANDING,
            60,
            "needs-review",
            &["protected_paths"],
        ),
    );
    let orphan = setup.decision(
        "job-c",
        "decomposition-decision.json",
        &decision_record(
            "mintswarm-approval-decision",
            5,
            "decomposition",
            "# A document no transcript returned\n",
            90,
            "safe",
            &[],
        ),
    );

    let ran = setup.backfill(&setup.every_root()).await;
    let facts = setup.facts();
    let found = scores(&facts);
    assert_eq!(found.len(), 2, "{ran:?}");
    assert_eq!(printed(&ran, "scored").len(), 2, "{ran:?}");
    let skipped: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(skipped.len(), 1, "{}", ran.stderr);
    assert!(
        skipped[0].starts_with(&format!("fact backfill: {}: skipped ", orphan.display())),
        "{}",
        ran.stderr
    );

    for (run, judge, value, band, triggers) in [
        ("assessrun", Judge::Plan, 0.82, Band::LikelySafe, None),
        (
            "landingrun",
            Judge::Landing,
            0.6,
            Band::NeedsReview,
            Some(strings(&["protected_paths"])),
        ),
    ] {
        let span = run_of(&facts, run);
        let score = found
            .iter()
            .find(|score| score.attributes.judge == judge)
            .unwrap();
        assert_eq!(score.attributes.value, value);
        assert_eq!(score.attributes.threshold, 0.75);
        assert_eq!(score.attributes.band, band);
        assert_eq!(score.attributes.hard_triggers, triggers);
        let concerns = SpanRef {
            span: SpanKind::StageRun,
            local: strings(&[run]),
        };
        assert_eq!(score.concerns.as_ref(), Some(&concerns));
        assert_eq!((score.time, &score.item), (span.end, &span.item));
        // A live score of the same run and judge has the same fact id.
        let live: Fact = serde_json::from_value(json!({
            "kind": "confidence_scored",
            "item": item(),
            "time": nanos(13, 0),
            "concerns": { "span": "stage_run", "local": [run] },
            "attributes": {
                "mintswarm.provenance": "live",
                "mintswarm.provenance.source": "session",
                "mintswarm.judge": judge,
                "mintswarm.confidence.value": 0.5,
                "mintswarm.confidence.band": "uncertain",
                "mintswarm.confidence.threshold": 0.5,
            },
        }))
        .unwrap();
        assert_eq!(
            Fact::ConfidenceScored((*score).clone()).fact_id(),
            live.fact_id()
        );
        assert!(live.fact_id().is_some());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_fact_is_reconstructed_with_its_source_and_gaps() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue());
    setup.transcript(
        "assessrun",
        &replied(10, "Go.", ASSESSMENT),
        "msw-assess",
        Some("assess:534"),
    );
    setup.decision(
        "job-a",
        "plan-decision.json",
        &decision_record(
            "mintswarm-approval-decision",
            5,
            "plan",
            ASSESSMENT,
            82,
            "likely-safe",
            &[],
        ),
    );
    // No label and no record: the stage from the agent type, the issue from the first prompt.
    setup.transcript(
        "inferred",
        &transcript(
            10,
            "Review the change in /work/.mintswarm/worktrees/mintswarm-534-thing/crates.",
        ),
        "msw-review",
        None,
    );
    setup.backfill(&setup.every_root()).await;
    let facts = setup.facts();
    assert_eq!(stage_runs(&facts).len(), 2);
    assert_eq!(scores(&facts).len(), 1);
    for fact in &facts {
        let provenance = fact.provenance();
        assert_eq!(provenance.kind, ProvenanceKind::Reconstructed, "{fact:?}");
        let source = match fact {
            Fact::ConfidenceScored(_) => ProvenanceSource::JobRecord,
            _ => ProvenanceSource::Transcript,
        };
        assert_eq!(provenance.source, source, "{fact:?}");
    }
    let score = scores(&facts)[0];
    assert_eq!(score.attributes.provenance.gaps, None);
    assert_eq!(
        run_of(&facts, "inferred").attributes.provenance.gaps,
        Some(strings(&[
            "start_unrecorded",
            "trigger_unknown",
            "round_unknown",
            "label_inferred",
            "outcome_unknown",
        ]))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn live_copies_win_and_count_once() {
    let setup = Setup::new("http://127.0.0.1:9");
    setup.transcript("judgerun", &replied(10, "Go.", HANDOFF), "msw-assess", None);
    setup.append_in(&setup.journal, &started("judgerun")).await;
    setup.end_in(&setup.journal, "judgerun").await;
    let live_score = json!({
        "kind": "confidence_scored",
        "item": item(),
        "time": nanos(10, 6),
        "concerns": { "span": "stage_run", "local": ["judgerun"] },
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "session",
            "mintswarm.judge": "plan",
            "mintswarm.confidence.value": 0.9,
            "mintswarm.confidence.band": "safe",
            "mintswarm.confidence.threshold": 0.75,
        },
    });
    setup.append_in(&setup.journal, &live_score).await;
    setup.decision(
        "job-a",
        "plan-decision.json",
        &decision_record(
            "mintswarm-approval-decision",
            5,
            "plan",
            HANDOFF,
            82,
            "likely-safe",
            &[],
        ),
    );
    setup.result("job-a", "handoff", 1, HANDOFF);
    let before = setup.raw_lines();
    let ran = setup.backfill(&setup.every_root()).await;
    assert!(ran.stdout.is_empty(), "{ran:?}");
    assert_eq!(setup.raw_lines(), before);

    let ledger = fold(setup.facts());
    let runs = stage_runs(ledger.facts());
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].attributes.provenance.kind, ProvenanceKind::Live);
    let found = scores(ledger.facts());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].attributes.provenance.kind, ProvenanceKind::Live);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_backfill_keeps_the_ledger() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    // One issue read by the sweep, one by the first backfill.
    responder.reply(200, issue());
    responder.reply(200, issue());
    setup.transcript(
        "swept",
        &replied(10, "Go.", REVIEW),
        "msw-review",
        Some("review:534"),
    );
    setup.sweep().await;
    let swept = run_of(&setup.facts(), "swept").clone();
    assert!(
        swept
            .attributes
            .provenance
            .gaps
            .as_ref()
            .unwrap()
            .contains(&"outcome_unknown".to_owned())
    );
    setup.result("job-a", "review", 1, REVIEW);
    setup.transcript(
        "assessrun",
        &replied(11, "Go.", ASSESSMENT),
        "msw-assess",
        Some("assess:534"),
    );
    setup.decision(
        "job-b",
        "plan-decision.json",
        &decision_record(
            "mintswarm-approval-decision",
            5,
            "plan",
            ASSESSMENT,
            82,
            "likely-safe",
            &[],
        ),
    );

    let first = setup.backfill(&setup.every_root()).await;
    assert_eq!(
        printed(&first, "backfilled"),
        strings(&["assessrun", "swept"]),
        "{first:?}"
    );
    assert_eq!(printed(&first, "scored").len(), 1, "{first:?}");
    let once = fold(setup.facts());
    let lines = setup.raw_lines();

    let second = setup.backfill(&setup.every_root()).await;
    assert!(second.stdout.is_empty(), "{second:?}");
    assert_eq!(setup.raw_lines(), lines);
    assert_eq!(fold(setup.facts()), once);

    // The fold keeps the copy the backfill enriched.
    let ledger = fold(setup.facts());
    let kept = run_of(ledger.facts(), "swept");
    assert_eq!(
        kept.attributes.outcome,
        RunOutcome::Known(OutcomeStatus::Complete)
    );
    assert_eq!(kept.attributes.run.round, 1);

    // A pass over fewer roots leaves the enriched copy in place.
    let fewer = setup
        .backfill(&[
            ("--transcripts", setup.live()),
            ("--transcripts", setup.backup()),
        ])
        .await;
    assert!(fewer.stdout.is_empty(), "{fewer:?}");
    assert_eq!(setup.raw_lines(), lines);
    assert_eq!(fold(setup.facts()), once);
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals() {
    let setup = Setup::new("http://127.0.0.1:9");
    let journal = setup.journal.clone();
    let base = setup.base.clone();
    let live = setup.live().display().to_string();
    let missing = setup.dir.path().join("missing").display().to_string();

    let ran = setup
        .run_in(
            &journal,
            &[
                "backfill",
                "--repo",
                "acme/widgets",
                "--base",
                &base,
                "--since",
                SINCE,
                "--transcripts",
                &live,
            ],
            noon(),
            false,
        )
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact: "), "{}", ran.stderr);

    let no_since = setup
        .run_in(
            &journal,
            &[
                "backfill",
                "--repo",
                "acme/widgets",
                "--base",
                &base,
                "--transcripts",
                &live,
            ],
            noon(),
            true,
        )
        .await;
    for (ran, why) in [
        (no_since, "no --since"),
        (setup.backfill_in(&journal, &[]).await, "no --transcripts"),
        (
            setup
                .backfill_in(&journal, &["--transcripts", &missing])
                .await,
            "a missing transcript root",
        ),
        (
            setup
                .backfill_in(&journal, &["--transcripts", &live, "--jobs", &missing])
                .await,
            "a missing job root",
        ),
        (
            setup
                .backfill_in(&journal, &["--transcripts", &live, "--bogus", "x"])
                .await,
            "an unknown flag",
        ),
    ] {
        assert_eq!(ran.code, 2, "{why}: {ran:?}");
        assert!(
            ran.stderr.starts_with("fact backfill: "),
            "{why}: {}",
            ran.stderr
        );
        assert!(ran.stdout.is_empty(), "{why}");
    }
    assert!(setup.raw_lines().is_empty());
}
