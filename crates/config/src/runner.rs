//! The runner config: how many jobs a runner runs at once, how often it polls, the wall-clock
//! limit of each stage, how GitHub calls are retried, the machine's gate slots,
//! `embedding_model_dir`, the directory holding the embedding model files, `plane_address`,
//! the URL of the plane the runner connects to, `runner_id` and `audience`, what the plane's
//! `Register` answered at `join`, `github`, the GitHub REST base, git host and
//! trusted root the runner reaches GitHub with, `harnesses`, the harnesses enabled on the
//! runner, and `usage_poll_interval`, how often their accounts' usage limits are polled.
//!
//! The caller finds and reads the file; this module parses its text.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::retry::RetryPolicy;
use serde_json::Value;

use crate::github::{DEFAULT_GITHUB_API, GITHUB, base_url, ca_file, git_host, github_mapping};
use crate::{Error, Path, parse_yaml};

/// A stage, as named in `wall_clock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// `analyse`.
    Analyse,
    /// `design`.
    Design,
    /// `design-review`.
    DesignReview,
    /// `decompose`.
    Decompose,
    /// `decomposition-review`.
    DecompositionReview,
    /// `plan`.
    Plan,
    /// `plan-review`.
    PlanReview,
    /// `assess`.
    Assess,
    /// `implement`.
    Implement,
    /// `address`.
    Address,
    /// `gates`.
    Gates,
    /// `merge-triage`.
    MergeTriage,
    /// `review`.
    Review,
    /// `landing`.
    Landing,
}

impl Stage {
    /// Every stage, in pipeline order.
    pub const ALL: [Stage; 14] = [
        Stage::Analyse,
        Stage::Design,
        Stage::DesignReview,
        Stage::Decompose,
        Stage::DecompositionReview,
        Stage::Plan,
        Stage::PlanReview,
        Stage::Assess,
        Stage::Implement,
        Stage::Address,
        Stage::Gates,
        Stage::MergeTriage,
        Stage::Review,
        Stage::Landing,
    ];

    /// The stage's name in the config.
    pub fn name(self) -> &'static str {
        match self {
            Stage::Analyse => "analyse",
            Stage::Design => "design",
            Stage::DesignReview => "design-review",
            Stage::Decompose => "decompose",
            Stage::DecompositionReview => "decomposition-review",
            Stage::Plan => "plan",
            Stage::PlanReview => "plan-review",
            Stage::Assess => "assess",
            Stage::Implement => "implement",
            Stage::Address => "address",
            Stage::Gates => "gates",
            Stage::MergeTriage => "merge-triage",
            Stage::Review => "review",
            Stage::Landing => "landing",
        }
    }

    /// The stage named `name` in the config, if there is one.
    pub(crate) fn from_name(name: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|stage| stage.name() == name)
    }
}

/// The wall-clock limit of a stage that `wall_clock` does not name.
pub const DEFAULT_WALL_CLOCK: Duration = Duration::from_secs(3600);

/// The poll interval when the config gives none.
const DEFAULT_POLL_INTERVAL: u64 = 30;
/// The shortest and longest poll interval, in seconds.
const POLL_INTERVAL: (u64, u64) = (10, 60);

/// The usage poll interval when the config gives none.
const DEFAULT_USAGE_POLL_INTERVAL: u64 = 900;
/// The shortest and longest usage poll interval, in seconds: a minute and a day.
const USAGE_POLL_INTERVAL: (u64, u64) = (60, 86_400);

/// A validated runner config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerConfig {
    workers: u64,
    poll_interval: Duration,
    wall_clock: BTreeMap<Stage, Duration>,
    github_retry: RetryPolicy,
    gate_slots: Option<NonZeroU32>,
    gate_wait: Option<Duration>,
    embedding_model_dir: Option<PathBuf>,
    plane_address: Option<String>,
    runner_id: Option<String>,
    audience: Option<String>,
    github_api: String,
    git_host: GitHost,
    ca_file: Option<PathBuf>,
    harnesses: Vec<Harness>,
    usage_poll_interval: Duration,
}

impl RunnerConfig {
    /// The longest `gate_wait`: one week.
    pub const MAX_GATE_WAIT: Duration = Duration::from_secs(7 * 24 * 3600);

    /// The key naming the directory that holds the embedding model files.
    pub const EMBEDDING_MODEL_DIR: &str = "embedding_model_dir";

    /// The key naming the URL of the plane the runner connects to.
    pub const PLANE_ADDRESS: &str = "plane_address";

    /// The key naming the runner's id, which the plane's `Register` answered at `join`.
    pub const RUNNER_ID: &str = "runner_id";

    /// The key naming the audience of the runner's client assertions, which the plane's
    /// `Register` answered at `join`.
    pub const AUDIENCE: &str = "audience";

    /// The key naming the harnesses enabled on the runner.
    pub const HARNESSES: &str = "harnesses";

    /// The key naming how often the harness accounts' usage limits are polled.
    pub const USAGE_POLL_INTERVAL: &str = "usage_poll_interval";

    /// `workers`: how many jobs run at once, 1 when absent.
    pub fn workers(&self) -> u64 {
        self.workers
    }

    /// `poll_interval`, 30 s when absent.
    pub fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    /// The wall-clock limit of `stage`: `wall_clock.<stage>`, or [`DEFAULT_WALL_CLOCK`].
    pub fn wall_clock(&self, stage: Stage) -> Duration {
        self.wall_clock
            .get(&stage)
            .copied()
            .unwrap_or(DEFAULT_WALL_CLOCK)
    }

    /// `github_retry`: how GitHub calls are retried after a transient failure, each key the
    /// `mintswarm-domain` default ([`RetryPolicy::default`]) when absent.
    pub fn github_retry(&self) -> RetryPolicy {
        self.github_retry
    }

    /// `gate_slots`: how many gate runs may hold a slot at once on this machine, `None` when
    /// absent; the runner then takes a default from the CPU count.
    pub fn gate_slots(&self) -> Option<NonZeroU32> {
        self.gate_slots
    }

    /// `gate_wait`: how long a gate run waits for a slot before it gives up, `None` when absent;
    /// the runner then takes its default.
    pub fn gate_wait(&self) -> Option<Duration> {
        self.gate_wait
    }

    /// `embedding_model_dir`: the directory holding the embedding model files, exactly as
    /// written, `None` when absent. The runner resolves a relative path against the runner
    /// directory.
    pub fn embedding_model_dir(&self) -> Option<&std::path::Path> {
        self.embedding_model_dir.as_deref()
    }

    /// `plane_address`: the URL of the plane the runner connects to, exactly as written, `None`
    /// when absent. It is an `http://` or `https://` URL with a non-empty host.
    pub fn plane_address(&self) -> Option<&str> {
        self.plane_address.as_deref()
    }

    /// `runner_id`: the runner's id that the plane's `Register` answered at `join`, exactly as
    /// written, `None` when absent.
    pub fn runner_id(&self) -> Option<&str> {
        self.runner_id.as_deref()
    }

    /// `audience`: the audience of the runner's client assertions that the plane's `Register`
    /// answered at `join`, exactly as written, `None` when absent.
    pub fn audience(&self) -> Option<&str> {
        self.audience.as_deref()
    }

    /// `github.api`: the GitHub REST base the runner opens pull requests on, an absolute
    /// `http` or `https` URL with any trailing `/` trimmed, [`DEFAULT_GITHUB_API`] when absent.
    pub fn github_api(&self) -> &str {
        &self.github_api
    }

    /// `github.git`: the host git remotes are on, in canonical form, [`DEFAULT_GIT_HOST`]
    /// (`github.com`) when absent.
    ///
    /// [`DEFAULT_GIT_HOST`]: crate::DEFAULT_GIT_HOST
    pub fn git_host(&self) -> &GitHost {
        &self.git_host
    }

    /// `github.ca_file`: a trusted root for the git host only, exactly as written, `None` when
    /// absent. The runner resolves a relative path against the runner directory.
    pub fn ca_file(&self) -> Option<&std::path::Path> {
        self.ca_file.as_deref()
    }

    /// `harnesses`: the harnesses enabled on the runner, whose accounts' usage limits it polls,
    /// in the catalogue's order. Every one when absent, none for an empty mapping.
    pub fn harnesses(&self) -> &[Harness] {
        &self.harnesses
    }

    /// `usage_poll_interval`: how long the runner waits between two polls of a harness
    /// account's usage limits, 900 s when absent.
    pub fn usage_poll_interval(&self) -> Duration {
        self.usage_poll_interval
    }
}

/// Parse and validate a runner config.
///
/// Every key is optional. The keys are `workers` (an integer of 1 or more, default 1),
/// `poll_interval` (whole seconds from 10 to 60, default 30) and `wall_clock` (a
/// positive number of seconds per stage, default 3600), and `github_retry`, a mapping of
/// `attempts` (an integer of 1 or more, default
/// [`DEFAULT_ATTEMPTS`](mintswarm_domain::retry::DEFAULT_ATTEMPTS), 4), `base_delay` (default
/// [`DEFAULT_BASE_DELAY`](mintswarm_domain::retry::DEFAULT_BASE_DELAY), 1 s), `max_delay` (not
/// below `base_delay`, default [`DEFAULT_MAX_DELAY`](mintswarm_domain::retry::DEFAULT_MAX_DELAY),
/// 20 s) and `total` (default [`DEFAULT_TOTAL`](mintswarm_domain::retry::DEFAULT_TOTAL), 127 s),
/// the last three in positive seconds. `gate_slots` (an integer of 1 or more) and `gate_wait`
/// (whole seconds from 1 to [`RunnerConfig::MAX_GATE_WAIT`], one week) have no default here:
/// the runner resolves them when absent. `embedding_model_dir` (a non-empty path) is optional
/// and has no default: it names the directory holding the embedding model files, is kept
/// exactly as written and is not checked against the file system; the runner resolves a
/// relative path against the runner directory. `plane_address` is optional and has no default:
/// it is the URL of the plane the runner connects to, an `http://` or `https://` URL with a
/// non-empty host, kept exactly as written. `runner_id` and `audience` are optional and have no
/// default: they are what the plane's `Register` answered at `join`, each a non-empty string on
/// one line, kept exactly as written. `github` is a mapping of `api` (an absolute `http` or
/// `https` URL, any trailing `/` trimmed, default [`DEFAULT_GITHUB_API`]), `git`
/// (`hostname[:port]` as [`GitHost::parse`] reads it, default `github.com`) and `ca_file` (a
/// non-empty path with no newline and no NUL, kept as written, absent by default). `harnesses`
/// is a mapping of the enabled harnesses, `claude` and `codex`, each null or an empty mapping;
/// absent, both are enabled, and an empty mapping enables none. `usage_poll_interval` is whole
/// seconds from 60 to 86400, default 900. Any other key is rejected, under `github_retry`,
/// `github` and `harnesses` too.
pub fn load_runner_config(text: &str) -> Result<RunnerConfig, Error> {
    let value = parse_yaml(text)?;
    let root = Path::root();
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(&root, "the runner config must be a mapping"))?;
    if let Some(key) = map.keys().find(|key| {
        ![
            "workers",
            "poll_interval",
            "wall_clock",
            "github_retry",
            "gate_slots",
            "gate_wait",
            RunnerConfig::EMBEDDING_MODEL_DIR,
            RunnerConfig::PLANE_ADDRESS,
            RunnerConfig::RUNNER_ID,
            RunnerConfig::AUDIENCE,
            GITHUB,
            RunnerConfig::HARNESSES,
            RunnerConfig::USAGE_POLL_INTERVAL,
        ]
        .contains(&key.as_str())
    }) {
        return Err(Error::schema(&root.key(key), "unknown key"));
    }

    let workers = match map.get("workers") {
        None => 1,
        Some(value) => value.as_u64().filter(|&n| n >= 1).ok_or_else(|| {
            Error::schema(&root.key("workers"), "must be an integer of 1 or more")
        })?,
    };

    let poll_interval = match map.get("poll_interval") {
        None => DEFAULT_POLL_INTERVAL,
        Some(value) => value
            .as_u64()
            .filter(|n| (POLL_INTERVAL.0..=POLL_INTERVAL.1).contains(n))
            .ok_or_else(|| {
                Error::schema(
                    &root.key("poll_interval"),
                    format!(
                        "must be whole seconds from {} to {}, not {value}",
                        POLL_INTERVAL.0, POLL_INTERVAL.1
                    ),
                )
            })?,
    };

    let mut wall_clock = BTreeMap::new();
    if let Some(value) = map.get("wall_clock") {
        let path = root.key("wall_clock");
        let stages = value
            .as_object()
            .ok_or_else(|| Error::schema(&path, "must be a mapping"))?;
        for (name, seconds) in stages {
            let stage_path = path.key(name);
            let stage =
                Stage::from_name(name).ok_or_else(|| Error::schema(&stage_path, "unknown key"))?;
            wall_clock.insert(stage, positive_seconds(seconds, &stage_path)?);
        }
    }

    let github_retry = match map.get("github_retry") {
        None => RetryPolicy::default(),
        Some(value) => retry_policy(value, &root.key("github_retry"))?,
    };

    let gate_slots = match map.get("gate_slots") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .and_then(NonZeroU32::new)
                .ok_or_else(|| {
                    Error::schema(&root.key("gate_slots"), "must be an integer of 1 or more")
                })?,
        ),
    };

    let gate_wait = match map.get("gate_wait") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|&n| (1..=RunnerConfig::MAX_GATE_WAIT.as_secs()).contains(&n))
                .map(Duration::from_secs)
                .ok_or_else(|| {
                    Error::schema(
                        &root.key("gate_wait"),
                        format!(
                            "must be whole seconds from 1 to {}",
                            RunnerConfig::MAX_GATE_WAIT.as_secs()
                        ),
                    )
                })?,
        ),
    };

    let embedding_model_dir = match map.get(RunnerConfig::EMBEDDING_MODEL_DIR) {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|text| !text.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| {
                    Error::schema(
                        &root.key(RunnerConfig::EMBEDDING_MODEL_DIR),
                        "must be a non-empty path",
                    )
                })?,
        ),
    };

    let plane_address = match map.get(RunnerConfig::PLANE_ADDRESS) {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|text| is_plane_url(text))
                .map(str::to_owned)
                .ok_or_else(|| {
                    Error::schema(
                        &root.key(RunnerConfig::PLANE_ADDRESS),
                        "must be an http:// or https:// URL with a host",
                    )
                })?,
        ),
    };

    let runner_id = single_line(
        map.get(RunnerConfig::RUNNER_ID),
        &root,
        RunnerConfig::RUNNER_ID,
    )?;
    let audience = single_line(
        map.get(RunnerConfig::AUDIENCE),
        &root,
        RunnerConfig::AUDIENCE,
    )?;

    let harnesses = match map.get(RunnerConfig::HARNESSES) {
        None => Harness::ALL.to_vec(),
        Some(value) => harnesses(value, &root.key(RunnerConfig::HARNESSES))?,
    };

    let usage_poll_interval = match map.get(RunnerConfig::USAGE_POLL_INTERVAL) {
        None => DEFAULT_USAGE_POLL_INTERVAL,
        Some(value) => value
            .as_u64()
            .filter(|n| (USAGE_POLL_INTERVAL.0..=USAGE_POLL_INTERVAL.1).contains(n))
            .ok_or_else(|| {
                Error::schema(
                    &root.key(RunnerConfig::USAGE_POLL_INTERVAL),
                    format!(
                        "must be whole seconds from {} to {}, not {value}",
                        USAGE_POLL_INTERVAL.0, USAGE_POLL_INTERVAL.1
                    ),
                )
            })?,
    };

    let mut github_api = DEFAULT_GITHUB_API.to_owned();
    let mut git = GitHost::default();
    let mut ca = None;
    let github_path = root.key(GITHUB);
    if let Some(github) = map.get(GITHUB)
        && let Some(github) = github_mapping(github, &github_path, &["api", "git", "ca_file"])?
    {
        if let Some(value) = github.get("api") {
            github_api = base_url(value, &github_path.key("api"))?;
        }
        if let Some(value) = github.get("git") {
            git = git_host(value, &github_path.key("git"))?;
        }
        if let Some(value) = github.get("ca_file") {
            ca = Some(ca_file(value, &github_path.key("ca_file"))?);
        }
    }

    Ok(RunnerConfig {
        workers,
        poll_interval: Duration::from_secs(poll_interval),
        wall_clock,
        github_retry,
        gate_slots,
        gate_wait,
        embedding_model_dir,
        plane_address,
        runner_id,
        audience,
        github_api,
        git_host: git,
        ca_file: ca,
        harnesses,
        usage_poll_interval: Duration::from_secs(usage_poll_interval),
    })
}

/// The optional value of the top-level `key`: a non-empty string on one line, kept as written.
fn single_line(value: Option<&Value>, root: &Path, key: &str) -> Result<Option<String>, Error> {
    let Some(value) = value else {
        return Ok(None);
    };
    value
        .as_str()
        .filter(|text| !text.is_empty() && !text.contains(['\n', '\r']))
        .map(|text| Some(text.to_owned()))
        .ok_or_else(|| Error::schema(&root.key(key), "must be a non-empty string on one line"))
}

/// The harnesses the `harnesses` mapping at `path` enables, in the catalogue's order.
fn harnesses(value: &Value, path: &Path) -> Result<Vec<Harness>, Error> {
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping"))?;
    let mut enabled = BTreeSet::new();
    for (name, settings) in map {
        let path = path.key(name);
        let index = Harness::ALL
            .iter()
            .position(|&harness| harness.name() == name)
            .ok_or_else(|| Error::schema(&path, "unknown key"))?;
        match settings {
            Value::Null => {}
            Value::Object(settings) => {
                if let Some(key) = settings.keys().next() {
                    return Err(Error::schema(&path.key(key), "unknown key"));
                }
            }
            _ => return Err(Error::schema(&path, "must be null or an empty mapping")),
        }
        enabled.insert(index);
    }
    Ok(enabled
        .into_iter()
        .map(|index| Harness::ALL[index])
        .collect())
}

/// Whether `text` is an `http://` or `https://` URL with a non-empty host and no whitespace.
fn is_plane_url(text: &str) -> bool {
    if text.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(rest) = text
        .strip_prefix("http://")
        .or_else(|| text.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    !host.is_empty()
}

/// A positive number of seconds.
fn positive_seconds(value: &Value, path: &Path) -> Result<Duration, Error> {
    value
        .as_f64()
        .filter(|s| s.is_finite() && *s > 0.0)
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
        // A value too small for a nanosecond converts to zero, which is not positive.
        .filter(|limit| !limit.is_zero())
        .ok_or_else(|| Error::schema(path, "must be a positive number of seconds"))
}

/// The `github_retry` mapping at `path`, each missing key at its default.
fn retry_policy(value: &Value, path: &Path) -> Result<RetryPolicy, Error> {
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping"))?;
    if let Some(key) = map
        .keys()
        .find(|key| !["attempts", "base_delay", "max_delay", "total"].contains(&key.as_str()))
    {
        return Err(Error::schema(&path.key(key), "unknown key"));
    }
    let mut policy = RetryPolicy::default();
    if let Some(value) = map.get("attempts") {
        policy.attempts = value
            .as_u64()
            .filter(|&n| n >= 1)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| {
                Error::schema(&path.key("attempts"), "must be an integer of 1 or more")
            })?;
    }
    for (key, slot) in [
        ("base_delay", &mut policy.base_delay),
        ("max_delay", &mut policy.max_delay),
        ("total", &mut policy.total),
    ] {
        if let Some(value) = map.get(key) {
            *slot = positive_seconds(value, &path.key(key))?;
        }
    }
    if policy.max_delay < policy.base_delay {
        return Err(Error::schema(
            &path.key("max_delay"),
            "must not be below base_delay",
        ));
    }
    Ok(policy)
}
