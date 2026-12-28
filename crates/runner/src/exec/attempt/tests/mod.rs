//! Tests of the attempt supervisor and the worker pool, with a fake harness whose launches are
//! `/bin/sh` scripts: the corrective turn in [`correction`], the inputs in [`inputs`], the wall
//! clock, the stop ladder and the start events in [`limits`], stall detection and the sampler in
//! [`stall`], recovery after a crash in [`recover`] and the pool in [`pool`].

mod correction;
mod inputs;
mod limits;
mod pool;
mod recover;
mod stall;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mintswarm_config::{StageFrontmatter, Tier};
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::facts::catalogue::Tokens;
use mintswarm_proto::runner::v1::{AttemptOutcomeKind, RunnerEvent, runner_event};
use prost::Message;
use rustix::io::Errno;
use rustix::process::{Pid, Signal};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::watch;

use super::{
    AttemptReport, AttemptSpec, InputFile, InputSet, OpenTools, PlaceError, Places,
    SupervisorSettings, ToolSource, TreeSource,
};
use crate::exec::store::{AttemptRow, OutboxMode, Store, SystemClock};
use crate::harness::adapter::{
    Availability, HarnessAdapter, Launch, LaunchError, StageLaunch, StreamReader, Transcript, Usage,
};
use crate::probe::Capabilities;

/// The lines every fake launch runs first: its prompt, `$1`, is kept as `runs/run-<n>`, so the
/// files there count the runs that started and hold their prompts.
const PRELUDE: &str = "printf '%s' \"$1\" > \"$FAKE_RUNS/run-$FAKE_RUN\"\n";

/// `text` quoted for the shell.
pub(super) fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// A script line printing `value` as one JSON line.
pub(super) fn line(value: &Value) -> String {
    format!("printf '%s\\n' {}\n", quote(&value.to_string()))
}

/// The lines of a run that names session `s-1`, replies `reply` and succeeds.
pub(super) fn replies(reply: &str) -> String {
    [
        line(&serde_json::json!({"session": "s-1"})),
        line(&serde_json::json!({"reply": reply, "cost": 0.5})),
        line(&serde_json::json!({"result": "success"})),
    ]
    .concat()
}

/// A review document with no findings.
pub(super) const DOCUMENT: &str = "---\nstatus: complete\nartefact: review\nquestions: []\n\
reason: \"\"\nfindings: []\n---\n# Review round 1: An issue\n\nPass, no findings.\n";

/// `document` in a four-backtick document block.
pub(super) fn reply_of(document: &str) -> String {
    format!("````markdown\n{document}````\n")
}

/// A reply the output rules take.
pub(super) fn valid_reply() -> String {
    reply_of(DOCUMENT)
}

/// A reply that breaks rule 3: a four-backtick fence inside the four-backtick document.
pub(super) fn rule_3_reply() -> String {
    reply_of(&format!("{DOCUMENT}````text\nx\n````\n"))
}

/// A harness whose launches run `/bin/sh` scripts.
pub(super) struct FakeAdapter {
    /// The first turn's script.
    pub(super) first: String,
    /// The corrective turn's script.
    pub(super) correct: String,
    /// The corrective turn's program.
    pub(super) correct_program: PathBuf,
    /// Whether `launch` fails as missing.
    pub(super) missing: bool,
    /// `FAKE_RUNS`: where each run keeps its prompt.
    pub(super) runs: PathBuf,
    /// `FAKE_DIR`: where scripts leave what the tests read.
    pub(super) dir: PathBuf,
    /// The runs launched so far.
    launched: Cell<u32>,
}

impl FakeAdapter {
    /// A fake running `first` and then `correct`, leaving its files under `dir`.
    pub(super) fn new(dir: &Path, first: &str, correct: &str) -> FakeAdapter {
        let runs = dir.join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        FakeAdapter {
            first: first.to_owned(),
            correct: correct.to_owned(),
            correct_program: PathBuf::from("/bin/sh"),
            missing: false,
            runs,
            dir: dir.to_path_buf(),
            launched: Cell::new(0),
        }
    }

    /// The launch of `script` with `prompt`, as run `n`.
    fn script(&self, program: &Path, script: &str, prompt: &str, cwd: &Path) -> Launch {
        let n = self.launched.get() + 1;
        self.launched.set(n);
        let env: BTreeMap<OsString, OsString> = [
            ("PATH", OsString::from("/usr/bin:/bin")),
            ("FAKE_RUNS", self.runs.clone().into_os_string()),
            ("FAKE_DIR", self.dir.clone().into_os_string()),
            ("FAKE_RUN", OsString::from(n.to_string())),
        ]
        .into_iter()
        .map(|(name, value)| (OsString::from(name), value))
        .collect();
        Launch {
            program: program.to_path_buf(),
            args: vec![
                OsString::from("-c"),
                OsString::from(format!("{PRELUDE}{script}")),
                OsString::from("fake"),
                OsString::from(prompt),
            ],
            env,
            cwd: cwd.to_path_buf(),
        }
    }

    /// The prompts of the runs that started, in order.
    pub(super) fn prompts(&self) -> Vec<String> {
        let mut runs: Vec<(u32, String)> = std::fs::read_dir(&self.runs)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                let n = name.strip_prefix("run-").unwrap().parse().unwrap();
                (n, std::fs::read_to_string(entry.path()).unwrap())
            })
            .collect();
        runs.sort();
        runs.into_iter().map(|(_, prompt)| prompt).collect()
    }
}

impl HarnessAdapter for FakeAdapter {
    fn availability(&self, _: &Capabilities) -> Availability {
        Availability::Available {
            version: None,
            validated: false,
            logged_in: None,
            credential_mode: None,
        }
    }

    fn launch(&self, stage: &StageLaunch) -> Result<Launch, LaunchError> {
        if self.missing {
            return Err(LaunchError::Missing {
                program: "fake-harness".to_owned(),
            });
        }
        Ok(self.script(
            Path::new("/bin/sh"),
            &self.first,
            &stage.prompt,
            &stage.worktree,
        ))
    }

    fn correct(&self, first: &Launch, _session: &str, message: &str) -> Launch {
        self.script(&self.correct_program, &self.correct, message, &first.cwd)
    }

    fn reader(&self) -> Box<dyn StreamReader> {
        Box::new(FakeReader::default())
    }

    fn interrupt_signal(&self) -> Signal {
        Signal::INT
    }

    fn interrupt(&self, pid: Pid) -> std::io::Result<()> {
        rustix::process::kill_process(pid, Signal::INT).map_err(std::io::Error::from)
    }
}

/// Reads one JSON object per line: `{"session": …}`, `{"reply": …, "cost": …}` and
/// `{"result": "success" | "cancelled" | …}`.
#[derive(Default)]
struct FakeReader {
    session_id: Option<String>,
    final_reply: Option<String>,
    cost: Option<f64>,
    result: Option<String>,
    other: usize,
}

impl StreamReader for FakeReader {
    fn line(&mut self, line: &str) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            self.other += 1;
            return;
        };
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        if let Some(session) = text("session") {
            self.session_id = Some(session);
        } else if let Some(reply) = text("reply") {
            self.final_reply = Some(reply);
            self.cost = value.get("cost").and_then(Value::as_f64);
        } else if let Some(result) = text("result") {
            self.result = Some(result);
        } else {
            self.other += 1;
        }
    }

    fn finish(self: Box<Self>) -> Transcript {
        let outcome = match self.result.as_deref() {
            Some("success") => AttemptOutcomeKind::Succeeded,
            Some("cancelled") => AttemptOutcomeKind::Cancelled,
            _ => AttemptOutcomeKind::Failed,
        };
        Transcript {
            session_id: self.session_id,
            version: None,
            final_reply: self.final_reply,
            usage: self.cost.map(|cost_usd| Usage {
                tokens: Tokens::default(),
                cost_usd,
            }),
            rate_limit: None,
            outcome,
            terminal_reason: self.result,
            other_events: self.other,
        }
    }
}

/// A tree and harness directory that are plain directories, kept between attempts.
pub(super) struct PlainTree {
    pub(super) tree: PathBuf,
    pub(super) harness_dir: PathBuf,
}

impl TreeSource for PlainTree {
    fn prepare(&self) -> Result<Places, PlaceError> {
        for dir in [&self.tree, &self.harness_dir] {
            std::fs::create_dir_all(dir).map_err(|error| PlaceError::Other(error.to_string()))?;
        }
        Ok(Places {
            tree: self.tree.clone(),
            harness_dir: self.harness_dir.clone(),
        })
    }
}

/// A tool directory that is a plain directory.
pub(super) struct PlainTools(pub(super) PathBuf);

struct PlainDir(PathBuf);

impl OpenTools for PlainDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl ToolSource for PlainTools {
    fn open(&self, _: &str) -> Result<Box<dyn OpenTools>, PlaceError> {
        std::fs::create_dir_all(&self.0).map_err(|error| PlaceError::Other(error.to_string()))?;
        Ok(Box::new(PlainDir(self.0.clone())))
    }
}

/// A temporary runner directory with its store, a tree, a harness and tool directory, the
/// fake's directory and a shutdown that never comes.
pub(super) struct World {
    pub(super) tmp: TempDir,
    pub(super) store: Arc<Mutex<Store>>,
    pub(super) tree: PlainTree,
    pub(super) tools: PlainTools,
    pub(super) fake_dir: PathBuf,
    _shutdown: watch::Sender<bool>,
    pub(super) shutdown: watch::Receiver<bool>,
}

impl World {
    pub(super) fn new() -> World {
        let tmp = TempDir::new().unwrap();
        World::at(tmp)
    }

    /// A world in `tmp`, whose runner directory is `tmp/runner`.
    pub(super) fn at(tmp: TempDir) -> World {
        let store = Store::open(
            &tmp.path().join("runner"),
            SystemClock,
            OutboxMode::Suppressed,
        )
        .unwrap();
        let fake_dir = tmp.path().join("fake");
        std::fs::create_dir_all(&fake_dir).unwrap();
        let (sender, shutdown) = watch::channel(false);
        World {
            store: Arc::new(Mutex::new(store)),
            tree: PlainTree {
                tree: tmp.path().join("tree"),
                harness_dir: tmp.path().join("harness"),
            },
            tools: PlainTools(tmp.path().join("tools")),
            fake_dir,
            tmp,
            _shutdown: sender,
            shutdown,
        }
    }

    /// A fake running `first` and then `correct`.
    pub(super) fn adapter(&self, first: &str, correct: &str) -> FakeAdapter {
        FakeAdapter::new(&self.fake_dir, first, correct)
    }

    /// Runs `spec` with `adapter` under `settings`.
    pub(super) async fn run(
        &self,
        adapter: &FakeAdapter,
        spec: &AttemptSpec,
        settings: &SupervisorSettings,
    ) -> AttemptReport {
        super::run(
            spec,
            &self.tree,
            &self.tools,
            &self.store,
            adapter,
            settings,
            &self.shutdown,
        )
        .await
        .unwrap()
    }

    /// The row of `attempt`.
    pub(super) fn row(&self, attempt: &str) -> AttemptRow {
        self.store
            .lock()
            .unwrap()
            .attempt(attempt)
            .unwrap()
            .unwrap()
    }

    /// The link events of `attempt`, in order.
    pub(super) fn events(&self, attempt: &str) -> Vec<runner_event::Body> {
        events(&self.store.lock().unwrap(), attempt)
    }
}

/// The link events of `attempt` in `store`, in order.
pub(super) fn events(store: &Store, attempt: &str) -> Vec<runner_event::Body> {
    store
        .unacked_link_events(1, 10_000)
        .unwrap()
        .into_iter()
        .map(|event| RunnerEvent::decode(event.payload.as_slice()).unwrap())
        .filter(|event| event.attempt_id == attempt)
        .filter_map(|event| event.body)
        .collect()
}

/// The warnings among `events`.
pub(super) fn warnings(events: &[runner_event::Body]) -> Vec<String> {
    events
        .iter()
        .filter_map(|body| match body {
            runner_event::Body::Warning(warning) => Some(warning.message.clone()),
            _ => None,
        })
        .collect()
}

/// The outcome events among `events`, with their reasons.
pub(super) fn outcomes(events: &[runner_event::Body]) -> Vec<(AttemptOutcomeKind, String)> {
    events
        .iter()
        .filter_map(|body| match body {
            runner_event::Body::Outcome(outcome) => Some((outcome.kind(), outcome.reason.clone())),
            _ => None,
        })
        .collect()
}

/// The attempt `id` of a review stage, with `inputs` and a wall clock of `wall_clock`.
pub(super) fn spec(id: &str, inputs: InputSet, wall_clock: Duration) -> AttemptSpec {
    AttemptSpec {
        attempt_id: id.to_owned(),
        job_id: "job-1".to_owned(),
        lease_epoch: 0,
        step: "review".to_owned(),
        n: 1,
        harness: "fake".to_owned(),
        frontmatter: StageFrontmatter {
            name: "review".to_owned(),
            description: "d".to_owned(),
            capabilities: Vec::new(),
            tier: Tier::Strong,
            includes: Vec::new(),
        },
        body: "body".to_owned(),
        instructions: String::new(),
        prompt: "review it".to_owned(),
        model: None,
        effort: None,
        max_turns: None,
        inputs,
        artefact: ArtefactKind::Review,
        round: 1,
        wall_clock,
    }
}

/// One input, `issue.md`, holding `text`.
pub(super) fn issue_input(text: &str) -> InputSet {
    InputSet::new([InputFile {
        path: "issue.md".to_owned(),
        bytes: text.as_bytes().to_vec(),
        source: "tracker".to_owned(),
    }])
    .unwrap()
}

/// Settings for tests: 300 ms to suspicion and 600 ms of grace, a sample every 50 ms, and
/// 300 ms after the interrupt and after SIGTERM.
pub(super) fn fast() -> SupervisorSettings {
    SupervisorSettings {
        suspect_after: Duration::from_millis(300),
        grace: Duration::from_millis(600),
        sample_every: Duration::from_millis(50),
        interrupt_wait: Duration::from_millis(300),
        term_wait: Duration::from_millis(300),
        stderr_cap: 1024,
    }
}

/// Whether `pid` is gone, polled until it is or `bound` has passed. A zombie that init has not
/// reaped yet still answers, so the check is polled.
pub(super) fn wait_gone(pid: i32, bound: Duration) -> bool {
    let pid = Pid::from_raw(pid).unwrap();
    let end = Instant::now() + bound;
    loop {
        match rustix::process::test_kill_process(pid) {
            Err(Errno::SRCH) => return true,
            _ if Instant::now() >= end => return false,
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Reads the pids a script wrote to `$FAKE_DIR/<name>`, once the file is there, within 10 s.
pub(super) fn read_pids(dir: &Path, name: &str) -> Vec<i32> {
    let path = dir.join(name);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(&path)
            && text.ends_with('\n')
        {
            return text
                .split_whitespace()
                .map(|pid| pid.parse().unwrap())
                .collect();
        }
        assert!(Instant::now() < end, "{} never appeared", path.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// [`read_pids`] without blocking the runtime's thread, within the same 10 s.
pub(super) async fn pids_of(dir: &Path, name: &str) -> Vec<i32> {
    let path = dir.join(name);
    let read = async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&path)
                && text.ends_with('\n')
            {
                return text
                    .split_whitespace()
                    .map(|pid| pid.parse().unwrap())
                    .collect();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    match tokio::time::timeout(Duration::from_secs(10), read).await {
        Ok(pids) => pids,
        Err(_) => panic!("{} never appeared", path.display()),
    }
}

/// SIGKILLs the process groups it holds when dropped, so a failed test leaves nothing running.
pub(super) struct KillOnDrop(pub(super) Vec<i32>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        for pgid in &self.0 {
            if let Some(pgid) = Pid::from_raw(*pgid) {
                let _ = rustix::process::kill_process_group(pgid, Signal::KILL);
            }
        }
    }
}
