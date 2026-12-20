//! Setting a check run on a commit by its name, as an App installation, with a token the caller
//! passes in.
//!
//! GitHub lets only the App that created a check run update it, so the run is looked up among
//! the calling App's own: `commits/{sha}/check-runs` with the run's `check_name`, the App's
//! `app_id` and `filter=latest`. A write carries a [`CheckRunContent`]: a title, a summary, and
//! optionally a text, an external id, a details URL and annotations. A run found with the same
//! state, title and summary, the same text, external id and details URL where the write sets
//! them, and an `output.annotations_count` that covers the write's annotations is left as it
//! is. A run whose fields differ and whose count covers the annotations is PATCHed with the
//! fields alone, which sets them whatever they held and so is safe to repeat. With no run found,
//! one is created: a create is not safe to repeat, since GitHub would make a second run with the
//! same name, so it is sent as [`Retrying::create`](crate::retry) with the same lookup as its
//! probe. Every write takes a grant of the [`ContentLimiter`] first.
//!
//! GitHub appends a request's annotations to the run's, so annotations go in batches of
//! [`ANNOTATION_BATCH`], each riding a request that also carries the fields: batch k holds
//! annotations 50·k to 50·k+49, and is sent only while the run's `annotations_count` is 50·k.
//! The create carries batch 0, and every later batch is a PATCH sent as
//! [`Retrying::patch_probed`](crate::retry), whose probe reads the run's count again before any
//! retry: a count that covers the batch is the batch landed, a count of 50·k is the batch not
//! landed, and any other ends the write. The next batch is the one the reply's count gives, so
//! a write interrupted after some batches, run again, sends only the rest. A count that matches
//! no batch ends the write in [`CheckRunError::AnnotationsOutOfStep`], after its fields are set,
//! rather than resend or drop annotations.
//!
//! [`CheckRunWrites::set`] writes over whatever the run holds. [`CheckRunWrites::replace`] writes
//! only over a state and content its caller names, and leaves a run that holds anything else:
//! every writer of the App shares its one run, so the content alone tells whose write it holds.
//! It takes its grant and waits out a pause before its look-up, and looks the run up again before
//! every resend of the update, so no wait lies between a look-up and the update that follows it.
//! GitHub's update takes no precondition, so a write by someone else between the last look-up and
//! the moment GitHub applies the update is still overwritten, also when GitHub applies it after
//! the client gave up on its reply. A create is not conditional either.
//!
//! A content may also set the run's buttons, as [`CheckRunAction`]s from the closed table
//! [`CHECK_RUN_ACTIONS`]. GitHub's run object does not return a run's actions, so a run can
//! never be found already holding them: a write whose content sets actions is always sent.

use std::sync::Arc;

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::retry::{Exhausted, RetryPolicy};

use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::repo::is_commit_id;
use crate::rest::{ClientError, Reply, Rest, check_names, path_segment};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// The most characters a check run's title, summary or text may hold; GitHub's limit on the
/// summary and the text.
pub const MAX_SUMMARY_CHARS: usize = 65_535;

/// The most annotations GitHub takes in one request.
pub const ANNOTATION_BATCH: usize = 50;

/// The most actions GitHub takes on one check run.
pub const MAX_CHECK_RUN_ACTIONS: usize = 3;

/// The most characters GitHub takes in an action's label.
pub const MAX_ACTION_LABEL_CHARS: usize = 20;

/// The most characters GitHub takes in an action's description.
pub const MAX_ACTION_DESCRIPTION_CHARS: usize = 40;

/// The most characters GitHub takes in an action's identifier.
pub const MAX_ACTION_IDENTIFIER_CHARS: usize = 20;

/// A button on a check run: its identifier, which a click names, its label and its description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckRunAction {
    /// The identifier a click names, at most [`MAX_ACTION_IDENTIFIER_CHARS`] characters.
    pub identifier: &'static str,
    /// The button's label, at most [`MAX_ACTION_LABEL_CHARS`] characters.
    pub label: &'static str,
    /// The button's description, at most [`MAX_ACTION_DESCRIPTION_CHARS`] characters.
    pub description: &'static str,
}

impl CheckRunAction {
    /// Runs the stage again on the pull request's head.
    pub const RERUN: Self = Self {
        identifier: "rerun",
        label: "Re-run",
        description: "Run this stage again on the PR head",
    };

    /// Addresses the findings and reviews one more round.
    pub const CONTINUE: Self = Self {
        identifier: "continue",
        label: "Continue",
        description: "Address and review one more round",
    };

    /// Accepts the findings, which is not an approval.
    pub const ACCEPT: Self = Self {
        identifier: "accept",
        label: "Accept",
        description: "Accept findings; not an approval",
    };

    /// The action in GitHub's shape.
    fn to_json(self) -> Value {
        serde_json::json!({
            "label": self.label,
            "description": self.description,
            "identifier": self.identifier,
        })
    }
}

/// The closed table of the buttons a check run may carry, in order.
pub const CHECK_RUN_ACTIONS: [CheckRunAction; 3] = [
    CheckRunAction::RERUN,
    CheckRunAction::CONTINUE,
    CheckRunAction::ACCEPT,
];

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

/// The level of an annotation, as GitHub's `annotation_level`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationLevel {
    /// A note.
    Notice,
    /// A warning.
    Warning,
    /// A failure.
    Failure,
}

impl AnnotationLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Failure => "failure",
        }
    }
}

/// One line annotation of a check run: a path, a span of lines, a level, an optional title and
/// a message. It reads from JSON with these field names and no others.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Annotation {
    /// The file's path in the repository.
    pub path: String,
    /// The first line, from 1.
    pub start_line: u32,
    /// The last line, at least `start_line`.
    pub end_line: u32,
    /// The level.
    pub level: AnnotationLevel,
    /// The title, if any.
    #[serde(default)]
    pub title: Option<String>,
    /// The message.
    pub message: String,
}

impl Annotation {
    /// The annotation in GitHub's shape.
    fn to_json(&self) -> Value {
        let mut json = serde_json::json!({
            "path": self.path,
            "start_line": self.start_line,
            "end_line": self.end_line,
            "annotation_level": self.level.as_str(),
            "message": self.message,
        });
        if let Some(title) = &self.title {
            json["title"] = title.as_str().into();
        }
        json
    }
}

/// What a [`CheckRunWrites::set`] or a [`CheckRunWrites::replace`] writes on a run. An optional field left unset is neither sent
/// nor compared, so the run keeps what it holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckRunContent {
    /// The run's `output.title`, at most [`MAX_SUMMARY_CHARS`] characters.
    pub title: String,
    /// The run's `output.summary`, at most [`MAX_SUMMARY_CHARS`] characters.
    pub summary: String,
    /// The run's `output.text`, at most [`MAX_SUMMARY_CHARS`] characters.
    pub text: Option<String>,
    /// The run's `external_id`.
    pub external_id: Option<String>,
    /// The run's `details_url`.
    pub details_url: Option<String>,
    /// The run's annotations, sent in batches of [`ANNOTATION_BATCH`].
    pub annotations: Vec<Annotation>,
    /// The run's buttons, at most [`MAX_CHECK_RUN_ACTIONS`]: `None` leaves the run's buttons as
    /// they are, an empty list clears them, and a list sets them. A content that sets them is
    /// always written, since GitHub does not return a run's actions to compare.
    pub actions: Option<Vec<CheckRunAction>>,
}

impl CheckRunContent {
    /// A content of `title` and `summary` alone.
    pub fn new(title: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            summary: summary.into(),
            ..Self::default()
        }
    }

    /// Refuses a title longer than [`MAX_SUMMARY_CHARS`] ([`CheckRunError::TitleTooLong`]), a
    /// summary longer than it ([`CheckRunError::SummaryTooLong`]), a text longer than it
    /// ([`CheckRunError::TextTooLong`]), an annotation whose `start_line` is 0 or whose
    /// `end_line` is below its `start_line` ([`CheckRunError::InvalidAnnotation`]), more than
    /// [`MAX_CHECK_RUN_ACTIONS`] actions ([`CheckRunError::TooManyActions`]), and an action whose
    /// identifier, label or description is longer than its limit
    /// ([`CheckRunError::ActionIdentifierTooLong`], [`CheckRunError::ActionLabelTooLong`],
    /// [`CheckRunError::ActionDescriptionTooLong`]), checked in that order for each action.
    pub fn check(&self) -> Result<(), CheckRunError> {
        let chars = self.title.chars().count();
        if chars > MAX_SUMMARY_CHARS {
            return Err(CheckRunError::TitleTooLong { chars });
        }
        let chars = self.summary.chars().count();
        if chars > MAX_SUMMARY_CHARS {
            return Err(CheckRunError::SummaryTooLong { chars });
        }
        if let Some(text) = &self.text {
            let chars = text.chars().count();
            if chars > MAX_SUMMARY_CHARS {
                return Err(CheckRunError::TextTooLong { chars });
            }
        }
        let bad = |annotation: &Annotation| {
            annotation.start_line == 0 || annotation.end_line < annotation.start_line
        };
        if let Some(index) = self.annotations.iter().position(bad) {
            return Err(CheckRunError::InvalidAnnotation { index });
        }
        let actions = self.actions.as_deref().unwrap_or_default();
        if actions.len() > MAX_CHECK_RUN_ACTIONS {
            return Err(CheckRunError::TooManyActions {
                count: actions.len(),
            });
        }
        for (index, action) in actions.iter().enumerate() {
            let chars = action.identifier.chars().count();
            if chars > MAX_ACTION_IDENTIFIER_CHARS {
                return Err(CheckRunError::ActionIdentifierTooLong { index, chars });
            }
            let chars = action.label.chars().count();
            if chars > MAX_ACTION_LABEL_CHARS {
                return Err(CheckRunError::ActionLabelTooLong { index, chars });
            }
            let chars = action.description.chars().count();
            if chars > MAX_ACTION_DESCRIPTION_CHARS {
                return Err(CheckRunError::ActionDescriptionTooLong { index, chars });
            }
        }
        Ok(())
    }

    /// The fields a write sets, with `status` and `conclusion` and without annotations; the
    /// actions whenever the content sets them, an empty list included.
    fn fields(&self, status: &str, conclusion: Option<&str>) -> Value {
        let mut fields = serde_json::json!({
            "status": status,
            "output": { "title": self.title, "summary": self.summary },
        });
        if let Some(conclusion) = conclusion {
            fields["conclusion"] = conclusion.into();
        }
        if let Some(text) = &self.text {
            fields["output"]["text"] = text.as_str().into();
        }
        if let Some(external_id) = &self.external_id {
            fields["external_id"] = external_id.as_str().into();
        }
        if let Some(details_url) = &self.details_url {
            fields["details_url"] = details_url.as_str().into();
        }
        if let Some(actions) = &self.actions {
            fields["actions"] = actions.iter().map(|a| a.to_json()).collect();
        }
        fields
    }
}

/// What a [`CheckRunWrites::set`] or a [`CheckRunWrites::replace`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckRunOutcome {
    /// No run of the name was found, and one was created.
    Created,
    /// The run of the name was updated.
    Updated,
    /// The run of the name already had the content and the annotations; nothing was written.
    Unchanged,
    /// The run of the name held neither the expected content nor the wanted one, and was left as
    /// it is; only [`CheckRunWrites::replace`] answers it.
    Left,
}

/// The run a [`CheckRunWrites::set`] or a [`CheckRunWrites::replace`] left on the commit.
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
    /// The title is longer than [`MAX_SUMMARY_CHARS`], refused before any request.
    #[error("a title of {chars} characters is longer than {MAX_SUMMARY_CHARS}")]
    TitleTooLong {
        /// The title's length in characters.
        chars: usize,
    },
    /// The text is longer than [`MAX_SUMMARY_CHARS`], refused before any request.
    #[error("a text of {chars} characters is longer than {MAX_SUMMARY_CHARS}")]
    TextTooLong {
        /// The text's length in characters.
        chars: usize,
    },
    /// The annotation at `index` has a `start_line` of 0 or an `end_line` below it, refused
    /// before any request.
    #[error("annotation {index} has no valid span of lines")]
    InvalidAnnotation {
        /// The annotation's place in the content, from 0.
        index: usize,
    },
    /// The content carries more than [`MAX_CHECK_RUN_ACTIONS`] actions, refused before any
    /// request.
    #[error("{count} actions are more than {MAX_CHECK_RUN_ACTIONS}")]
    TooManyActions {
        /// How many actions the content carries.
        count: usize,
    },
    /// The identifier of the action at `index` is longer than [`MAX_ACTION_IDENTIFIER_CHARS`],
    /// refused before any request.
    #[error(
        "action {index} has an identifier of {chars} characters, longer than {MAX_ACTION_IDENTIFIER_CHARS}"
    )]
    ActionIdentifierTooLong {
        /// The action's place in the content, from 0.
        index: usize,
        /// The identifier's length in characters.
        chars: usize,
    },
    /// The label of the action at `index` is longer than [`MAX_ACTION_LABEL_CHARS`], refused
    /// before any request.
    #[error(
        "action {index} has a label of {chars} characters, longer than {MAX_ACTION_LABEL_CHARS}"
    )]
    ActionLabelTooLong {
        /// The action's place in the content, from 0.
        index: usize,
        /// The label's length in characters.
        chars: usize,
    },
    /// The description of the action at `index` is longer than
    /// [`MAX_ACTION_DESCRIPTION_CHARS`], refused before any request.
    #[error(
        "action {index} has a description of {chars} characters, longer than {MAX_ACTION_DESCRIPTION_CHARS}"
    )]
    ActionDescriptionTooLong {
        /// The action's place in the content, from 0.
        index: usize,
        /// The description's length in characters.
        chars: usize,
    },
    /// The run's `annotations_count` matches no batch of the write's annotations, so the write
    /// neither resends nor drops any; its fields were set.
    #[error("the run holds {count} annotations, out of step with a write of {annotations}")]
    AnnotationsOutOfStep {
        /// The run's `annotations_count`.
        count: u64,
        /// How many annotations the write carries.
        annotations: usize,
    },
    /// The head is not a full commit id, or GitHub refused or failed a request, by the classes
    /// of the crate's other pull request writes.
    #[error(transparent)]
    Write(#[from] PullWriteError),
}

/// The run a write's batches go to: its name and head, which the probe's lookup takes, and its
/// path.
#[derive(Clone, Copy, Debug)]
struct RunRef<'a> {
    name: &'a str,
    head: &'a RevId,
    path: &'a str,
}

/// A state and content a run may hold.
type Held<'a> = (CheckRunState, &'a CheckRunContent);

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

    /// Sets the check run `name` on commit `head` to `state` with `content`: creates it when
    /// this App has none of the name on the commit, updates the one it has, or leaves it when it
    /// already holds the content and its annotations, as the module documentation describes.
    ///
    /// A `head` that is not a full commit id is [`PullWriteError::InvalidRev`], and a content
    /// that [`CheckRunContent::check`] refuses is its error, both before any request. A create
    /// or a batch whose attempt may have landed is answered by the lookup, so the call never
    /// makes a second run or sends a batch twice.
    pub async fn set(
        &self,
        token: &Token,
        name: &str,
        head: &RevId,
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> Result<CheckRunWrite, CheckRunError> {
        self.write(token, name, head, None, state, content).await
    }

    /// Sets the check run `name` on commit `head` to `state` with `content`, as
    /// [`set`](Self::set) does, but writes over no run that holds anything else than the
    /// `expected` state and content: such a run is [`CheckRunOutcome::Left`]. A run that already
    /// holds `state` and `content` is [`CheckRunOutcome::Unchanged`], also when an update of
    /// this call put them there and its reply was lost, and with no run one is created.
    ///
    /// The run is looked up after every wait: after the limiter's grant, after a pause of these
    /// writes, and before each resend of the update. `content` carries no annotations, since
    /// their batches are not conditional.
    pub async fn replace(
        &self,
        token: &Token,
        name: &str,
        head: &RevId,
        expected: (CheckRunState, &CheckRunContent),
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> Result<CheckRunWrite, CheckRunError> {
        self.write(token, name, head, Some(expected), state, content)
            .await
    }

    /// [`set`](Self::set) with no `expected` content, [`replace`](Self::replace) with one.
    async fn write(
        &self,
        token: &Token,
        name: &str,
        head: &RevId,
        expected: Option<Held<'_>>,
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> Result<CheckRunWrite, CheckRunError> {
        if !is_commit_id(&head.0) {
            return Err(PullWriteError::InvalidRev.into());
        }
        content.check()?;
        let (status, conclusion) = state.status_conclusion();
        let fields = content.fields(status, conclusion);
        let annotations = &content.annotations;
        let lookup = self.lookup_path(name, head);
        if expected.is_some() {
            // Before the look-up, so that no wait for a grant follows it.
            self.first_grant("PATCH", &self.runs_path()).await?;
        }
        let listed = loop {
            let listed = self.success(self.rest.get(&lookup, token, None).await)?;
            // A pause that another call started meanwhile would hold back the write: the next
            // look-up waits it out instead.
            if expected.is_none() || self.rest.pause_remaining().is_zero() {
                break listed;
            }
        };
        let found = first_run(&listed)?;
        if let Some(run) = found {
            let id = run_id(&run, &lookup)?;
            let count = annotations_count(&run);
            let equal = same(&run, state, content);
            let path = format!("{}/{id}", self.runs_path());
            let pending = count < annotations.len() as u64;
            if !pending && equal {
                return Ok(CheckRunWrite {
                    id,
                    outcome: CheckRunOutcome::Unchanged,
                });
            }
            if let Some(expected) = expected {
                if !same(&run, expected.0, expected.1) {
                    return Ok(CheckRunWrite {
                        id,
                        outcome: CheckRunOutcome::Left,
                    });
                }
                if !pending {
                    let wanted = (state, content);
                    return self
                        .patch_expected(token, &lookup, &path, &fields, expected, wanted)
                        .await;
                }
            }
            if !pending || !count.is_multiple_of(ANNOTATION_BATCH as u64) {
                let mut id = id;
                if !equal {
                    self.first_grant("PATCH", &path).await?;
                    let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
                    // Idempotent: the PATCH sets the run's fields whatever they held, and
                    // carries no annotations.
                    let sent = self.rest.patch(&path, token, &fields, gate).await;
                    id = reply_id(&self.success(sent)?)?;
                }
                if pending {
                    return Err(CheckRunError::AnnotationsOutOfStep {
                        count,
                        annotations: annotations.len(),
                    });
                }
                return Ok(CheckRunWrite {
                    id,
                    outcome: CheckRunOutcome::Updated,
                });
            }
            let run = RunRef {
                name,
                head,
                path: &path,
            };
            let id = self
                .batches(token, run, &fields, annotations, count)
                .await?;
            return Ok(CheckRunWrite {
                id,
                outcome: CheckRunOutcome::Updated,
            });
        }
        let mut create = fields.clone();
        create["name"] = name.into();
        create["head_sha"] = head.0.as_str().into();
        if !annotations.is_empty() {
            create["output"]["annotations"] = batch(annotations, 0);
        }
        let path = self.runs_path();
        if expected.is_none() {
            self.first_grant("POST", &path).await?;
        }
        let probe: Probe<'_> = Box::new(move || Box::pin(self.probe(token, name, head, None)));
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self.rest.create(&path, token, &create, probe, gate).await;
        let reply = self.success(created)?;
        let id = reply_id(&reply)?;
        let count = reply_count(&reply, 0, annotations.len())?;
        if count < annotations.len() as u64 {
            let path = format!("{path}/{id}");
            let run = RunRef {
                name,
                head,
                path: &path,
            };
            self.batches(token, run, &fields, annotations, count)
                .await?;
        }
        Ok(CheckRunWrite {
            id,
            outcome: CheckRunOutcome::Created,
        })
    }

    /// Sends `fields` to the run at `path`, which the `lookup` just found holding `expected`, and
    /// looks it up again before every resend: the first look-up that finds anything else ends
    /// the call with what [`look_again`](Self::look_again) says of it.
    async fn patch_expected(
        &self,
        token: &Token,
        lookup: &str,
        path: &str,
        fields: &Value,
        expected: Held<'_>,
        wanted: Held<'_>,
    ) -> Result<CheckRunWrite, CheckRunError> {
        let (end, mut ended) = mpsc::channel(1);
        let gate: Gate<'_> = Box::new(move || {
            let end = end.clone();
            Box::pin(async move {
                self.grant().await;
                if let Some(result) = self.look_again(token, lookup, expected, wanted).await {
                    // The receiver lives as long as the PATCH this gate belongs to, and takes
                    // the result before the gate could send another.
                    let _ = end.send(result).await;
                    // The gate never opens, so nothing is sent again.
                    std::future::pending::<()>().await;
                }
            })
        });
        // Taking a result drops the PATCH's future, which cancels no request. Only the gate
        // sends a result, and the retry layer runs a gate only between two attempts: it awaits
        // the gate after the attempt before has ended and before it starts the next one, never
        // beside one. After its result the gate stays pending, so no later attempt starts.
        tokio::select! {
            biased;
            Some(result) = ended.recv() => result,
            // Idempotent: the PATCH sets the run's fields whatever they held, and carries no
            // annotations.
            sent = self.rest.patch(path, token, fields, gate) => {
                let id = reply_id(&self.success(sent)?)?;
                Ok(CheckRunWrite {
                    id,
                    outcome: CheckRunOutcome::Updated,
                })
            }
        }
    }

    /// Looks the run up before a resend of an update. `None`, send again, when it still holds
    /// `expected` or is not listed; otherwise the result that ends the write: the run already
    /// holds `wanted`, it holds something else, or the look-up failed.
    async fn look_again(
        &self,
        token: &Token,
        lookup: &str,
        expected: Held<'_>,
        wanted: Held<'_>,
    ) -> Option<Result<CheckRunWrite, CheckRunError>> {
        let look = async {
            let listed = self.success(self.rest.get(lookup, token, None).await)?;
            let Some(run) = first_run(&listed)? else {
                return Ok(None);
            };
            // The wanted content first: an earlier attempt may have landed.
            let outcome = if same(&run, wanted.0, wanted.1) {
                CheckRunOutcome::Unchanged
            } else if same(&run, expected.0, expected.1) {
                return Ok(None);
            } else {
                CheckRunOutcome::Left
            };
            let id = run_id(&run, lookup)?;
            Ok(Some(CheckRunWrite { id, outcome }))
        };
        look.await.transpose()
    }

    /// Sends the batches of `annotations` from the one `count` gives, each in a probed PATCH of
    /// `run` with `fields`, and answers the run's id from the last reply.
    async fn batches(
        &self,
        token: &Token,
        run: RunRef<'_>,
        fields: &Value,
        annotations: &[Annotation],
        mut count: u64,
    ) -> Result<u64, CheckRunError> {
        let total = annotations.len();
        loop {
            let start = usize::try_from(count).unwrap_or(usize::MAX);
            let end = (start + ANNOTATION_BATCH).min(total);
            let mut body = fields.clone();
            body["output"]["annotations"] = batch(annotations, start);
            self.first_grant("PATCH", run.path).await?;
            let probe: Probe<'_> = Box::new(move || {
                let batch = Some((start as u64, end as u64));
                Box::pin(self.probe(token, run.name, run.head, batch))
            });
            let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
            // Not idempotent: GitHub appends the batch's annotations, so a retry asks the probe
            // whether the batch landed.
            let sent = self
                .rest
                .patch_probed(run.path, token, &body, probe, gate)
                .await;
            let reply = self.success(sent)?;
            let id = reply_id(&reply)?;
            count = reply_count(&reply, start, total)?;
            if count >= total as u64 {
                return Ok(id);
            }
        }
    }

    /// Whether an earlier attempt landed. For a create (`batch` `None`): this App's run of
    /// `name` on `head`, as a 201 reply. For the batch of annotations `start..end`: the run as a
    /// 200 reply when its count is at least `end`, not landed when it is `start`, and unknown
    /// otherwise. Any failed read is [`Landing::Unknown`].
    async fn probe(
        &self,
        token: &Token,
        name: &str,
        head: &RevId,
        batch: Option<(u64, u64)>,
    ) -> Landing {
        let lookup = self.lookup_path(name, head);
        let Ok(reply) = self.rest.get(&lookup, token, None).await else {
            return Landing::Unknown;
        };
        if !reply.status.is_success() {
            return Landing::Unknown;
        }
        let run = match (first_run(&reply), batch) {
            (Ok(None), None) => return Landing::NotLanded,
            (Ok(Some(run)), None) => run,
            (Ok(Some(run)), Some((start, end))) => {
                let count = annotations_count(&run);
                if count == start {
                    return Landing::NotLanded;
                }
                if count < end {
                    return Landing::Unknown;
                }
                run
            }
            (Ok(None), Some(_)) | (Err(_), _) => return Landing::Unknown,
        };
        let status = if batch.is_none() {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        match serde_json::to_vec(&run) {
            Ok(body) => Landing::Landed(Reply {
                status,
                body,
                ..reply
            }),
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

    /// Waits for the limiter's grant of the first attempt of `method` `path`, for at most the
    /// total of one call; a longer wait ends the write unsent.
    async fn first_grant(&self, method: &str, path: &str) -> Result<(), PullWriteError> {
        self.limiter
            .first_grant(self.rest.total(), method, path)
            .await?;
        Ok(())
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

/// The annotations of `annotations` from `start`, one batch, in GitHub's shape.
fn batch(annotations: &[Annotation], start: usize) -> Value {
    annotations
        .iter()
        .skip(start)
        .take(ANNOTATION_BATCH)
        .map(Annotation::to_json)
        .collect()
}

/// The `output.annotations_count` of `run`, 0 when absent.
fn annotations_count(run: &Value) -> u64 {
    run.pointer("/output/annotations_count")
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// The count a batch's reply gives, after the batch from `start` of a write of `total`: one
/// that covers `total`, or the start of a later batch. A reply that does not advance past
/// `start`, or that matches no batch, is [`CheckRunError::AnnotationsOutOfStep`].
fn reply_count(reply: &Reply, start: usize, total: usize) -> Result<u64, CheckRunError> {
    let count = serde_json::from_slice::<Value>(&reply.body)
        .map(|run| annotations_count(&run))
        .unwrap_or(0);
    let total = total as u64;
    if count >= total {
        return Ok(count);
    }
    if count <= start as u64 || !count.is_multiple_of(ANNOTATION_BATCH as u64) {
        return Err(CheckRunError::AnnotationsOutOfStep {
            count,
            annotations: total as usize,
        });
    }
    Ok(count)
}

/// Whether `run` already has `state`'s status and conclusion, the content's title and summary, and the
/// content's text, external id and details URL where it sets them. A content that sets actions
/// is never the same: GitHub's run object does not return a run's actions, so they cannot be
/// compared.
fn same(run: &Value, state: CheckRunState, content: &CheckRunContent) -> bool {
    let (status, conclusion) = state.status_conclusion();
    let text = |pointer: &str| run.pointer(pointer).and_then(Value::as_str);
    let unset_or = |pointer: &str, wanted: &Option<String>| {
        wanted
            .as_deref()
            .is_none_or(|wanted| text(pointer) == Some(wanted))
    };
    content.actions.is_none()
        && text("/status") == Some(status)
        && text("/conclusion") == conclusion
        && text("/output/title") == Some(content.title.as_str())
        && text("/output/summary") == Some(content.summary.as_str())
        && unset_or("/output/text", &content.text)
        && unset_or("/external_id", &content.external_id)
        && unset_or("/details_url", &content.details_url)
}
