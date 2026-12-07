//! Setting a check run on a commit by its name, as an App installation, with a token the caller
//! passes in.
//!
//! GitHub lets only the App that created a check run update it, so the run is looked up among
//! the calling App's own: `commits/{sha}/check-runs` with the run's `check_name`, the App's
//! `app_id` and `filter=latest`. A run found with the same state, title and summary is left as
//! it is; one that differs is PATCHed, which sets its fields whatever they held and so is safe to
//! repeat. With no run found, one is created: a create is not safe to repeat, since GitHub would
//! make a second run with the same name, so it is sent as [`Retrying::create`](crate::retry)
//! with the same lookup as its probe. Every write takes a grant of the [`ContentLimiter`] first.

use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::retry::{Exhausted, RetryPolicy};

use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::repo::is_commit_id;
use crate::rest::{ClientError, Reply, Rest, check_names, path_segment};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// The most characters GitHub takes in a check run's summary.
pub const MAX_SUMMARY_CHARS: usize = 65_535;

/// The state a check run is set to: running, or done with a conclusion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckRunState {
    /// Running: `status: in_progress`, no conclusion.
    InProgress,
    /// Done and passed.
    Success,
    /// Done and failed.
    Failure,
    /// Done, and waiting for someone to act.
    ActionRequired,
    /// Done, neither passed nor failed.
    Neutral,
    /// Done without running.
    Skipped,
}

impl CheckRunState {
    /// The run's `status` and `conclusion` for this state.
    fn status_conclusion(self) -> (&'static str, Option<&'static str>) {
        let done = |conclusion| ("completed", Some(conclusion));
        match self {
            Self::InProgress => ("in_progress", None),
            Self::Success => done("success"),
            Self::Failure => done("failure"),
            Self::ActionRequired => done("action_required"),
            Self::Neutral => done("neutral"),
            Self::Skipped => done("skipped"),
        }
    }
}

/// What a [`CheckRunWrites::set`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckRunOutcome {
    /// No run of the name was found, and one was created.
    Created,
    /// The run of the name was updated.
    Updated,
    /// The run of the name already had the state, title and summary; nothing was written.
    Unchanged,
}

/// The run a [`CheckRunWrites::set`] left on the commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckRunWrite {
    /// The run's id.
    pub id: u64,
    /// What the call did.
    pub outcome: CheckRunOutcome,
}

/// Why setting a check run failed. No variant carries a token or a body.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CheckRunError {
    /// The summary is longer than [`MAX_SUMMARY_CHARS`], refused before any request.
    #[error("a summary of {chars} characters is longer than {MAX_SUMMARY_CHARS}")]
    SummaryTooLong {
        /// The summary's length in characters.
        chars: usize,
    },
    /// The head is not a full commit id, or GitHub refused or failed a request, by the classes
    /// of the crate's other pull request writes.
    #[error(transparent)]
    Write(#[from] PullWriteError),
}

/// Sets the check runs of one repository as one App.
#[derive(Debug)]
pub struct CheckRunWrites {
    rest: Rest,
    owner: String,
    repo: String,
    app_id: u64,
    limiter: Arc<ContentLimiter>,
}

impl CheckRunWrites {
    /// Writes to `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)) as the App `app_id`, whose installation token the
    /// caller passes in, budgeted by `limiter`. It retries with the default [`RetryPolicy`] and
    /// pauses every later call after a rate limit that names a wait.
    pub fn new(
        api_base: &str,
        owner: &str,
        repo: &str,
        app_id: u64,
        limiter: Arc<ContentLimiter>,
    ) -> Result<Self, ClientError> {
        check_names(owner, repo)?;
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            app_id,
            limiter,
        })
    }

    /// The writes retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The permissions a token for these writes asks for: writing checks, and reading the
    /// repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::write(["checks"]).and(Permissions::read(["metadata"]))
    }

    /// Sets the check run `name` on commit `head` to `state` with `title` and `summary`: creates
    /// it when this App has none of the name on the commit, updates the one it has, or leaves it
    /// when it already holds the same state, title and summary.
    ///
    /// A `head` that is not a full commit id is [`PullWriteError::InvalidRev`], and a summary
    /// longer than [`MAX_SUMMARY_CHARS`] [`CheckRunError::SummaryTooLong`], both before any
    /// request. A create whose attempt may have landed is answered by the lookup, so the call
    /// never makes a second run.
    pub async fn set(
        &self,
        token: &Token,
        name: &str,
        head: &RevId,
        state: CheckRunState,
        title: &str,
        summary: &str,
    ) -> Result<CheckRunWrite, CheckRunError> {
        if !is_commit_id(&head.0) {
            return Err(PullWriteError::InvalidRev.into());
        }
        let chars = summary.chars().count();
        if chars > MAX_SUMMARY_CHARS {
            return Err(CheckRunError::SummaryTooLong { chars });
        }
        let (status, conclusion) = state.status_conclusion();
        let mut fields = serde_json::json!({
            "status": status,
            "output": { "title": title, "summary": summary },
        });
        if let Some(conclusion) = conclusion {
            fields["conclusion"] = conclusion.into();
        }
        let lookup = self.lookup_path(name, head);
        let listed = self.success(self.rest.get(&lookup, token, None).await)?;
        let found = first_run(&listed)?;
        if let Some(run) = found {
            let id = run_id(&run, &lookup)?;
            if same(&run, status, conclusion, title, summary) {
                return Ok(CheckRunWrite {
                    id,
                    outcome: CheckRunOutcome::Unchanged,
                });
            }
            let path = format!("{}/{id}", self.runs_path());
            self.grant().await;
            let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
            // Idempotent: the PATCH sets the run's fields whatever they held.
            let sent = self.rest.patch(&path, token, &fields, gate).await;
            let reply = self.success(sent)?;
            return Ok(CheckRunWrite {
                id: reply_id(&reply)?,
                outcome: CheckRunOutcome::Updated,
            });
        }
        fields["name"] = name.into();
        fields["head_sha"] = head.0.as_str().into();
        let path = self.runs_path();
        self.grant().await;
        let probe: Probe<'_> = Box::new(move || Box::pin(self.probe(token, name, head)));
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self.rest.create(&path, token, &fields, probe, gate).await;
        let reply = self.success(created)?;
        Ok(CheckRunWrite {
            id: reply_id(&reply)?,
            outcome: CheckRunOutcome::Created,
        })
    }

    /// Whether an earlier attempt to create run `name` on `head` landed: this App's run of the
    /// name on the commit. Any failed read is [`Landing::Unknown`].
    async fn probe(&self, token: &Token, name: &str, head: &RevId) -> Landing {
        let lookup = self.lookup_path(name, head);
        let Ok(reply) = self.rest.get(&lookup, token, None).await else {
            return Landing::Unknown;
        };
        if !reply.status.is_success() {
            return Landing::Unknown;
        }
        match first_run(&reply) {
            Ok(None) => Landing::NotLanded,
            Ok(Some(run)) => match serde_json::to_vec(&run) {
                Ok(body) => Landing::Landed(Reply {
                    status: StatusCode::CREATED,
                    body,
                    ..reply
                }),
                Err(_) => Landing::Unknown,
            },
            Err(_) => Landing::Unknown,
        }
    }

    /// The lookup of this App's latest run named `name` on `head`.
    fn lookup_path(&self, name: &str, head: &RevId) -> String {
        format!(
            "/repos/{}/{}/commits/{}/check-runs?check_name={}&app_id={}&filter=latest",
            self.owner,
            self.repo,
            head.0,
            path_segment(name),
            self.app_id
        )
    }

    fn runs_path(&self) -> String {
        format!("/repos/{}/{}/check-runs", self.owner, self.repo)
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }

    fn success(&self, sent: Result<Reply, Exhausted>) -> Result<Reply, CheckRunError> {
        Ok(pull_write_success(&self.limiter, sent)?)
    }
}

/// The first run of a lookup's `check_runs`, or `None` when it lists none.
fn first_run(reply: &Reply) -> Result<Option<Value>, PullWriteError> {
    let unexpected = || PullWriteError::Unexpected {
        endpoint: reply.endpoint.clone(),
    };
    let Ok(Value::Object(mut body)) = serde_json::from_slice::<Value>(&reply.body) else {
        return Err(unexpected());
    };
    match body.remove("check_runs") {
        Some(Value::Array(runs)) => Ok(runs.into_iter().next()),
        _ => Err(unexpected()),
    }
}

/// The `id` of `run`.
fn run_id(run: &Value, endpoint: &str) -> Result<u64, PullWriteError> {
    run.get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| PullWriteError::Unexpected {
            endpoint: format!("GET {endpoint}"),
        })
}

/// The `id` of the run a write's reply describes.
fn reply_id(reply: &Reply) -> Result<u64, CheckRunError> {
    serde_json::from_slice::<Value>(&reply.body)
        .ok()
        .and_then(|run| run.get("id").and_then(Value::as_u64))
        .ok_or_else(|| {
            PullWriteError::Unexpected {
                endpoint: reply.endpoint.clone(),
            }
            .into()
        })
}

/// Whether `run` already has `status`, `conclusion`, `title` and `summary`.
fn same(run: &Value, status: &str, conclusion: Option<&str>, title: &str, summary: &str) -> bool {
    let text = |pointer: &str| run.pointer(pointer).and_then(Value::as_str);
    text("/status") == Some(status)
        && text("/conclusion") == conclusion
        && text("/output/title") == Some(title)
        && text("/output/summary") == Some(summary)
}
