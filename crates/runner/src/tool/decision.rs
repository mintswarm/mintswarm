//! `mintswarm-runner tool decision`: the presets that file and change Decision issues (#764,
//! "Decisions") as the bee, over [`mintswarm_github::IssueFiling`] and the field writes `tool
//! field` uses. They carry out an outcome already decided: agents and the session never change a
//! decision's state or body except through them. This tool's wording is the reference; it has no
//! Python counterpart.
//!
//! - `file --statement TEXT --sections FILE --source URL --components X,Y --base COMMIT [--part
//!   ID] [--supersedes N]` files a standing decision, born closed as completed, once for the key
//!   [`decision_key`] derives from `--source` and `--part`. With `--supersedes N`, N is then set
//!   to superseded and closed as a duplicate of the new decision. N must be standing, or already
//!   superseded on a rerun, when the key is already filed; a decision another one superseded is
//!   refused before any write.
//! - `cite N --source URL --base COMMIT` adds a source to N's Sources section.
//! - `reword N [--statement TEXT] [--sections FILE] --base COMMIT` replaces N's title, its
//!   wording sections, or both, in place.
//! - `revoke N --reason TEXT --base COMMIT` writes N's Revoked section, sets it revoked and closes
//!   it as not planned.
//! - `list [--component X,Y] --base COMMIT` prints the standing decisions, one
//!   `N<TAB>statement<TAB>components<TAB>updated` line each, sorted by number.
//!
//! The tools work on the project's decision tracker, read from the setup file at `--base`, never
//! the worktree's: its mapping must name `kinds.decision` and hold a `decision` section. The
//! component labels come from `tracker.components` of the checkout repository's view at the base,
//! as `tool issue file` reads them. `--sections` is a JSON object of `context`, `rejected`,
//! `depends_on` and `gate`, each a string; `file` needs `context`, and `reword` replaces only the
//! keys given, a null or blank value clearing an optional one. The body is the template of
//! [`DecisionBody`], defined in `mintswarm_domain`.
//!
//! A filing gets the Decision type (or the kind label), the component labels, `standing` (the
//! field value, or its label) and the close as completed. The state of an existing decision is
//! read and written through its `state` module; its body is replaced whole through
//! [`IssueWrites::update_issue_text`], keeping the key marker. Nothing reopens an issue: no
//! request sends an open state. A supersede files first, then changes the old decision, so a
//! rerun finishes a part-done one and never leaves N superseded with no replacement.
//!
//! Each unusable input exits 2 with one `decision <sub>: ` line on stderr before any request:
//! bad arguments, a text that breaks the template, a component the config does not name, a setup
//! file, mapping or config that cannot be read or lacks the kind or the section, a bee App config
//! with no usable slug (`MSW_APP_CONFIG`, else under `HOME`, for `file` and `list`), and a
//! missing `MSW_TOKEN`, a bee installation token the tool never mints. A failure once requests
//! have started exits 1 with one such line, naming the issue: N that is no Decision or is in a
//! state the command does not take, a body that does not read as the template, no field id
//! (naming `msw-state.py fields resolve`), and any GitHub failure.
//!
//! `file` prints `N URL`, then `superseded M` after a supersede, and exits 0 when it filed or 3
//! when it found the decision by its key. `cite` and `reword` print `N URL` and exit 3 when the
//! body already holds what they would write, writing nothing; `revoke` prints `N URL` and exits
//! 0.
//!
//! The environment is read only through the closure the caller passes in, and the tool starts no
//! process other than git, through [`GitStore`].

mod state;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use mintswarm_config::{DecisionSettings, TrackerMapping};
use mintswarm_domain::corpus::document::DecisionState;
use mintswarm_domain::decision::{DecisionBody, check_line, check_text, decision_key, split_key};
use mintswarm_domain::field::{FieldRead, FieldSource, LabelPattern, read_labels};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::issue_key::{IssueKey, key_of, with_key};
use mintswarm_domain::tracker::{Issue, KindSource, Kinds, Login};
use mintswarm_github::{
    AppConfig, Clock, Closed, ContentLimiter, FieldClient, Filing, FilingError, IssueClose,
    IssueFiling, IssueQuery, IssueState, IssueWrites, Outcome as FilingOutcome, Token,
};
use mintswarm_rules::pr_labels::{self, COMPONENT_PLACEHOLDER, View};
use serde_json::Value;

use self::state::States;
use super::changed::{failure, setup_error};
use super::field_ids::{RunnerFieldIds, cache_path};
use super::msw_vcs::checked_base;
use super::plan_args::{self, Args, Spec};
use super::project_setup::{ConfigAt, checkout_view, config_at, record_at, tracker_mapping_at};
use super::run_gates::Env;
use super::tracker::{app_login, read_token, reads, runtime, split_repo};
use crate::exec::git::{GitError, GitStore};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool decision --worktree DIR <file|cite|reword|revoke|list> … --base COMMIT";

/// The usage line of `file`.
const FILE_USAGE: &str = "usage: mintswarm-runner tool decision --worktree DIR file --statement TEXT --sections FILE --source URL --components X,Y --base COMMIT [--part ID] [--supersedes N]";
/// The usage line of `cite`.
const CITE_USAGE: &str =
    "usage: mintswarm-runner tool decision --worktree DIR cite N --source URL --base COMMIT";
/// The usage line of `reword`.
const REWORD_USAGE: &str = "usage: mintswarm-runner tool decision --worktree DIR reword N [--statement TEXT] [--sections FILE] --base COMMIT";
/// The usage line of `revoke`.
const REVOKE_USAGE: &str =
    "usage: mintswarm-runner tool decision --worktree DIR revoke N --reason TEXT --base COMMIT";
/// The usage line of `list`.
const LIST_USAGE: &str =
    "usage: mintswarm-runner tool decision --worktree DIR list [--component X,Y] --base COMMIT";

/// The exit code of a filing that found its decision by its key, and of a `cite` or `reword`
/// that had nothing to write.
pub const FOUND: u8 = 3;

const FILE_SPEC: Spec = Spec {
    required: &[
        "--statement",
        "--sections",
        "--source",
        "--components",
        "--base",
    ],
    optional: &["--part", "--supersedes"],
    usage: FILE_USAGE,
    issue: false,
};

const CITE_SPEC: Spec = Spec {
    required: &["--source", "--base"],
    optional: &[],
    usage: CITE_USAGE,
    issue: false,
};

const REWORD_SPEC: Spec = Spec {
    required: &["--base"],
    optional: &["--statement", "--sections"],
    usage: REWORD_USAGE,
    issue: false,
};

const REVOKE_SPEC: Spec = Spec {
    required: &["--reason", "--base"],
    optional: &[],
    usage: REVOKE_USAGE,
    issue: false,
};

const LIST_SPEC: Spec = Spec {
    required: &["--base"],
    optional: &["--component"],
    usage: LIST_USAGE,
    issue: false,
};

/// Why a run stopped: input it cannot use, exit 2, or a failure once requests started, exit 1.
#[derive(Debug)]
enum Stop {
    Unusable(String),
    Failed(String),
}

impl From<mintswarm_rules::exit::Unusable> for Stop {
    fn from(unusable: mintswarm_rules::exit::Unusable) -> Self {
        Stop::Unusable(unusable.message().to_owned())
    }
}

/// A subcommand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sub {
    File,
    Cite,
    Reword,
    Revoke,
    List,
}

impl Sub {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "file" => Sub::File,
            "cite" => Sub::Cite,
            "reword" => Sub::Reword,
            "revoke" => Sub::Revoke,
            "list" => Sub::List,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Sub::File => "file",
            Sub::Cite => "cite",
            Sub::Reword => "reword",
            Sub::Revoke => "revoke",
            Sub::List => "list",
        }
    }

    fn spec(self) -> &'static Spec {
        match self {
            Sub::File => &FILE_SPEC,
            Sub::Cite => &CITE_SPEC,
            Sub::Reword => &REWORD_SPEC,
            Sub::Revoke => &REVOKE_SPEC,
            Sub::List => &LIST_SPEC,
        }
    }

    /// Whether the subcommand names an existing decision as its first operand.
    fn takes_issue(self) -> bool {
        matches!(self, Sub::Cite | Sub::Reword | Sub::Revoke)
    }
}

/// What a run printed and how it ended: exit 0, or [`FOUND`].
struct Done {
    lines: Vec<String>,
    found: bool,
}

/// Runs `tool decision` with the arguments after its `--worktree`, in the job's worktree
/// `worktree`, reading the environment through `env` and sending to the API at `api_base`; the
/// exit code.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let sub = argv
        .first()
        .and_then(|first| first.to_str())
        .and_then(Sub::parse);
    let Some(sub) = sub else {
        let _ = writeln!(stderr, "decision: {USAGE}");
        return 2;
    };
    match command(sub, &argv[1..], worktree, env, api_base) {
        Ok(done) => {
            for line in done.lines {
                let _ = writeln!(stdout, "{line}");
            }
            if done.found { FOUND } else { 0 }
        }
        Err(Stop::Unusable(message)) => {
            let _ = writeln!(stderr, "decision {}: {message}", sub.name());
            2
        }
        Err(Stop::Failed(message)) => {
            let _ = writeln!(stderr, "decision {}: {message}", sub.name());
            1
        }
    }
}

/// The wording sections a `--sections` file gives: for each key, `None` when it is absent, and
/// `Some(None)` when it is null or blank.
#[derive(Debug, Default, PartialEq, Eq)]
struct Wording {
    context: Option<Option<String>>,
    rejected: Option<Option<String>>,
    depends_on: Option<Option<String>>,
    gate: Option<Option<String>>,
}

/// What the arguments ask for, checked before any request.
enum Ask {
    File {
        statement: String,
        body: DecisionBody,
        key: IssueKey,
        labels: Vec<String>,
        supersedes: Option<u64>,
    },
    Cite {
        issue: u64,
        source: String,
    },
    Reword {
        issue: u64,
        statement: Option<String>,
        wording: Wording,
    },
    Revoke {
        issue: u64,
        reason: String,
    },
    List {
        /// The labels of the components asked for, empty for every component.
        labels: Vec<String>,
        view: View,
    },
}

fn command(
    sub: Sub,
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
) -> Result<Done, Stop> {
    let spec = sub.spec();
    let (issue, rest) = if sub.takes_issue() {
        let Some((first, rest)) = argv.split_first() else {
            return Err(Stop::Unusable(spec.usage.to_owned()));
        };
        let issue = first
            .to_str()
            .ok_or_else(|| Stop::Unusable(spec.usage.to_owned()))
            .and_then(|text| positive(text, "N"))?;
        (issue, rest)
    } else {
        (0, argv)
    };
    let flags = plan_args::parse(rest, spec)?;
    let (store, base) = base_commit(worktree, flags.required("--base"))?;
    // The config loader runs a runtime of its own, so the component view is read before ours.
    let ask = match sub {
        Sub::File => file_ask(&flags, worktree, &store, &base)?,
        Sub::Cite => {
            let source = flags.required("--source").to_owned();
            check_line(&source).map_err(|e| Stop::Unusable(format!("--source: {e}")))?;
            Ask::Cite { issue, source }
        }
        Sub::Reword => {
            let statement = flags.get("--statement").map(str::to_owned);
            if let Some(statement) = &statement {
                check_line(statement).map_err(|e| Stop::Unusable(format!("--statement: {e}")))?;
            }
            let wording = match flags.get("--sections") {
                Some(path) => read_wording(worktree, path)?,
                None => Wording::default(),
            };
            if statement.is_none() && flags.get("--sections").is_none() {
                return Err(Stop::Unusable(format!(
                    "reword needs --statement, --sections or both; {REWORD_USAGE}"
                )));
            }
            if wording.context == Some(None) {
                return Err(Stop::Unusable(
                    "--sections: context cannot be cleared".to_owned(),
                ));
            }
            Ask::Reword {
                issue,
                statement,
                wording,
            }
        }
        Sub::Revoke => {
            let reason = flags.required("--reason").trim().to_owned();
            if reason.is_empty() {
                return Err(Stop::Unusable("--reason is blank".to_owned()));
            }
            check_text(&reason).map_err(|e| Stop::Unusable(format!("--reason: {e}")))?;
            Ask::Revoke { issue, reason }
        }
        Sub::List => {
            let view = component_view(&store, &base)?;
            let components = names(flags.get("--component"), "--component")?;
            let labels = component_labels(&view, &components, "--component")?;
            Ask::List { labels, view }
        }
    };
    let runtime = runtime().map_err(Stop::Unusable)?;
    runtime.block_on(send(ask, &store, &base, env, api_base))
}

/// The `file` request: the template's body, the key and the component labels.
fn file_ask(flags: &Args, worktree: &Path, store: &GitStore, base: &RevId) -> Result<Ask, Stop> {
    let statement = flags.required("--statement").to_owned();
    check_line(&statement).map_err(|e| Stop::Unusable(format!("--statement: {e}")))?;
    let source = flags.required("--source").to_owned();
    check_line(&source).map_err(|e| Stop::Unusable(format!("--source: {e}")))?;
    let part = flags.get("--part");
    if let Some(part) = part {
        check_line(part).map_err(|e| Stop::Unusable(format!("--part: {e}")))?;
    }
    let supersedes = flags
        .get("--supersedes")
        .map(|text| positive(text, "--supersedes"))
        .transpose()?;
    let wording = read_wording(worktree, flags.required("--sections"))?;
    let Some(Some(context)) = wording.context else {
        return Err(Stop::Unusable(
            "--sections must give a non-blank context".to_owned(),
        ));
    };
    let components = names(Some(flags.required("--components")), "--components")?;
    let view = component_view(store, base)?;
    let labels = component_labels(&view, &components, "--components")?;
    let body = DecisionBody {
        context,
        rejected: wording.rejected.flatten(),
        depends_on: wording.depends_on.flatten(),
        gate: wording.gate.flatten(),
        components,
        sources: vec![source.clone()],
        revoked: None,
    };
    body.check()
        .map_err(|e| Stop::Unusable(format!("the decision's text: {e}")))?;
    Ok(Ask::File {
        statement,
        body,
        key: decision_key(&source, part),
        labels,
        supersedes,
    })
}

/// The decision tracker a run works on, with its mapping's kind and section, the token and the
/// clients bound to it.
struct Tracker {
    owner: String,
    name: String,
    kinds: Kinds,
    decision: String,
    settings: DecisionSettings,
    token: Token,
    api_base: String,
    limiter: Arc<ContentLimiter>,
    ids: RunnerFieldIds,
}

impl Tracker {
    /// The project's decision tracker at `base`, its mapping checked for the decision kind and
    /// section.
    async fn at(
        store: &GitStore,
        base: &RevId,
        env: Env<'_>,
        api_base: &str,
    ) -> Result<Tracker, Stop> {
        let record =
            record_at(store, base, &base.0).map_err(|error| Stop::Unusable(error.at(&base.0)))?;
        let key = record.decision_tracker();
        let locator = record
            .trackers()
            .iter()
            .find(|tracker| &tracker.tracker_key == key)
            .map(|tracker| tracker.locator.clone())
            .ok_or_else(|| {
                Stop::Unusable(format!(
                    "the decision tracker {} is no tracker of the project",
                    key
                ))
            })?;
        let (owner, name) = split_repo(&locator).map_err(|_| {
            Stop::Unusable(format!(
                "the decision tracker's repository {locator:?} is not OWNER/NAME"
            ))
        })?;
        let (owner, name) = (owner.to_owned(), name.to_owned());
        let mapping: TrackerMapping = tracker_mapping_at(store, base, &locator)
            .await
            .map_err(Stop::Unusable)?;
        let kinds = mapping.kinds().cloned().ok_or_else(|| {
            Stop::Unusable(
                "the decision tracker's mapping at the base has no kinds section".to_owned(),
            )
        })?;
        let decision = kinds
            .decision()
            .ok_or_else(|| {
                Stop::Unusable("tracker.kinds at the base names no decision".to_owned())
            })?
            .to_owned();
        let settings = mapping.decision().cloned().ok_or_else(|| {
            Stop::Unusable(
                "the decision tracker's mapping at the base has no decision section".to_owned(),
            )
        })?;
        let token = read_token(env).map_err(Stop::Unusable)?;
        let ids = RunnerFieldIds {
            api_base: api_base.to_owned(),
            owner: owner.clone(),
            repo: name.clone(),
            token: token.clone(),
            cache: cache_path(env),
        };
        Ok(Tracker {
            owner,
            name,
            kinds,
            decision,
            settings,
            token,
            api_base: api_base.to_owned(),
            limiter: Arc::new(ContentLimiter::new(Clock::system())),
            ids,
        })
    }

    fn writes(&self) -> Result<IssueWrites, Stop> {
        IssueWrites::new(
            &self.api_base,
            &self.owner,
            &self.name,
            Arc::clone(&self.limiter),
        )
        .map_err(|e| Stop::Unusable(format!("the decision tracker: {e}")))
    }

    fn fields(&self) -> Result<FieldClient, Stop> {
        FieldClient::new(&self.api_base, &self.owner, &self.name)
            .map_err(|e| Stop::Unusable(format!("the decision tracker: {e}")))
    }

    /// The label that names `state` in labels mode, `None` in field mode.
    fn state_label(&self, state: DecisionState) -> Option<String> {
        match &self.settings.source {
            FieldSource::Labels { label } => {
                LabelPattern::new(label).map(|pattern| pattern.label(state.as_str()))
            }
            FieldSource::Field { .. } => None,
        }
    }

    /// Whether `issue` is a Decision: its type, or in labels mode a label, is the kind's name.
    fn is_decision(&self, issue: &Issue) -> bool {
        match self.kinds.source() {
            KindSource::IssueTypes => issue
                .type_name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&self.decision)),
            KindSource::Labels => issue
                .labels
                .iter()
                .any(|label| label.eq_ignore_ascii_case(&self.decision)),
        }
    }

    /// The decision `issue`, read whole, refused when it is no Decision.
    async fn read_decision(&self, issue: u64) -> Result<Issue, Stop> {
        let reads = reads(&self.api_base, &self.owner, &self.name).map_err(Stop::Unusable)?;
        let read = reads
            .read_issue_alone(&self.token, IssueNumber(issue))
            .await
            .map_err(|e| Stop::Failed(format!("#{issue}: {e}")))?;
        if !self.is_decision(&read) {
            return Err(Stop::Failed(format!(
                "#{issue} is not a {} issue",
                self.decision
            )));
        }
        Ok(read)
    }

    /// The state of the decision `issue`, refused unless it is one of `allowed`.
    async fn state_among(
        &self,
        states: &States<'_>,
        issue: u64,
        allowed: &[DecisionState],
    ) -> Result<DecisionState, Stop> {
        let state = states.read(issue).await.map_err(Stop::Failed)?;
        match state {
            Some(state) if allowed.contains(&state) => Ok(state),
            other => {
                let wanted: Vec<&str> = allowed.iter().map(|state| state.as_str()).collect();
                Err(Stop::Failed(format!(
                    "#{issue} is {}, not {}",
                    other.map_or("in no decision state", DecisionState::as_str),
                    wanted.join(" or ")
                )))
            }
        }
    }
}

async fn send(
    ask: Ask,
    store: &GitStore,
    base: &RevId,
    env: Env<'_>,
    api_base: &str,
) -> Result<Done, Stop> {
    let tracker = Tracker::at(store, base, env, api_base).await?;
    match ask {
        Ask::File {
            statement,
            body,
            key,
            labels,
            supersedes,
        } => {
            let creator = bee(env)?;
            file(
                &tracker, &creator, &statement, &body, &key, labels, supersedes,
            )
            .await
        }
        Ask::Cite { issue, source } => cite(&tracker, issue, &source).await,
        Ask::Reword {
            issue,
            statement,
            wording,
        } => reword(&tracker, issue, statement, wording).await,
        Ask::Revoke { issue, reason } => revoke(&tracker, issue, &reason).await,
        Ask::List { labels, view } => {
            let creator = bee(env)?;
            list(&tracker, &creator, &labels, &view).await
        }
    }
}

/// The bee's login, from its App config.
fn bee(env: Env<'_>) -> Result<Login, Stop> {
    app_login(env, "bee", "MSW_APP_CONFIG", AppConfig::default_path)
        .map(Login)
        .map_err(Stop::Unusable)
}

/// Files the decision, then supersedes `supersedes` with it.
async fn file(
    tracker: &Tracker,
    creator: &Login,
    statement: &str,
    body: &DecisionBody,
    key: &IssueKey,
    mut labels: Vec<String>,
    supersedes: Option<u64>,
) -> Result<Done, Stop> {
    let fields_client = tracker.fields()?;
    let states = States {
        fields: &fields_client,
        token: &tracker.token,
        ids: &tracker.ids,
        settings: &tracker.settings,
    };
    let mut type_name = None;
    match tracker.kinds.source() {
        KindSource::IssueTypes => type_name = Some(tracker.decision.clone()),
        KindSource::Labels => push_label(&mut labels, tracker.decision.clone()),
    }
    let mut fields = Vec::new();
    match &tracker.settings.source {
        FieldSource::Field { name } => {
            fields.push((name.clone(), DecisionState::Standing.as_str().to_owned()));
        }
        FieldSource::Labels { .. } => {
            if let Some(label) = tracker.state_label(DecisionState::Standing) {
                push_label(&mut labels, label);
            }
        }
    }
    if let Some(old) = supersedes {
        tracker.read_decision(old).await?;
        let state = tracker
            .state_among(
                &states,
                old,
                &[DecisionState::Standing, DecisionState::Superseded],
            )
            .await?;
        // A superseded N is taken only on a rerun: this filing's key is already filed, so the
        // supersede that left N superseded was this one's. Another decision's replacement stands.
        if state == DecisionState::Superseded && !filed_already(tracker, creator, key).await? {
            return Err(Stop::Failed(format!(
                "#{old} is already superseded by another decision; supersede its replacement \
                 instead"
            )));
        }
    }
    let rendered = body.render();
    let filing = IssueFiling::new(tracker.writes()?, tracker.fields()?);
    let request = Filing {
        key,
        title: statement,
        body: &rendered,
        type_name: type_name.as_deref(),
        labels: &labels,
        milestone: None,
        fields: &fields,
        closed: Some(Closed::Completed),
    };
    // The whole listing: a decision filed long ago still carries its key.
    let filed = filing
        .file(&tracker.token, &request, &tracker.ids, creator, UNIX_EPOCH)
        .await
        .map_err(|e| match e {
            FilingError::NoFieldId { .. } => Stop::Failed(format!(
                "{e}: set the field on one issue in GitHub, then run `msw-state.py fields \
                 resolve ISSUE`, and run again to finish the filing"
            )),
            e => Stop::Failed(e.to_string()),
        })?;
    let mut lines = vec![format!("{} {}", filed.number.0, filed.url)];
    if let Some(old) = supersedes {
        let writes = tracker.writes()?;
        let new = writes
            .read_issue(&tracker.token, filed.number.clone())
            .await
            .map_err(|e| Stop::Failed(format!("#{}: {e}", filed.number.0)))?;
        states
            .set(old, DecisionState::Superseded)
            .await
            .map_err(Stop::Failed)?;
        let closed = writes
            .close_issue(
                &tracker.token,
                IssueNumber(old),
                IssueClose::Duplicate { of: new.id },
            )
            .await
            .map_err(|e| Stop::Failed(format!("#{old}: {e}")))?;
        if closed.state != "closed" || closed.state_reason.as_deref() != Some("duplicate") {
            return Err(Stop::Failed(format!(
                "#{old}: GitHub did not keep the close as a duplicate"
            )));
        }
        lines.push(format!("superseded {old}"));
    }
    Ok(Done {
        lines,
        found: filed.outcome == FilingOutcome::Found,
    })
}

/// Whether one of `creator`'s issues already carries `key`, from the whole creator listing.
async fn filed_already(tracker: &Tracker, creator: &Login, key: &IssueKey) -> Result<bool, Stop> {
    let listed = tracker
        .writes()?
        .recent_issues(&tracker.token, creator, UNIX_EPOCH)
        .await
        .map_err(|e| Stop::Failed(format!("cannot list the issues for the key {key}: {e}")))?;
    Ok(listed
        .iter()
        .any(|issue| key_of(&issue.body).as_ref() == Some(key)))
}

/// The body of the decision `issue` as the template reads it, with its key.
fn parsed(issue: &Issue) -> Result<(DecisionBody, Option<IssueKey>), Stop> {
    let (text, key) = split_key(&issue.body);
    let body = DecisionBody::parse(text)
        .map_err(|e| Stop::Failed(format!("#{}: the body: {e}", issue.number.0)))?;
    Ok((body, key))
}

/// The body text of `body`, with `key`'s marker when it has one.
fn marked(body: &DecisionBody, key: Option<&IssueKey>) -> String {
    let rendered = body.render();
    match key {
        Some(key) => with_key(&rendered, key),
        None => rendered,
    }
}

/// Replaces the text of `issue`, and checks GitHub kept it.
async fn write_text(
    tracker: &Tracker,
    issue: u64,
    title: Option<&str>,
    body: &str,
) -> Result<(), Stop> {
    let edited = tracker
        .writes()?
        .update_issue_text(&tracker.token, IssueNumber(issue), title, body)
        .await
        .map_err(|e| Stop::Failed(format!("#{issue}: {e}")))?;
    if edited.body != body || title.is_some_and(|title| edited.title != title) {
        return Err(Stop::Failed(format!(
            "#{issue}: GitHub did not keep the text sent"
        )));
    }
    Ok(())
}

/// Adds `source` to the decision `issue`'s Sources.
async fn cite(tracker: &Tracker, issue: u64, source: &str) -> Result<Done, Stop> {
    let read = tracker.read_decision(issue).await?;
    let (mut body, key) = parsed(&read)?;
    let line = format!("{issue} {}", read.url);
    if !body.add_source(source) {
        return Ok(Done {
            lines: vec![line],
            found: true,
        });
    }
    write_text(tracker, issue, None, &marked(&body, key.as_ref())).await?;
    Ok(Done {
        lines: vec![line],
        found: false,
    })
}

/// Rewords the standing decision `issue`: its title and the wording sections given.
async fn reword(
    tracker: &Tracker,
    issue: u64,
    statement: Option<String>,
    wording: Wording,
) -> Result<Done, Stop> {
    let read = tracker.read_decision(issue).await?;
    let (old, key) = parsed(&read)?;
    let fields_client = tracker.fields()?;
    let states = States {
        fields: &fields_client,
        token: &tracker.token,
        ids: &tracker.ids,
        settings: &tracker.settings,
    };
    tracker
        .state_among(&states, issue, &[DecisionState::Standing])
        .await?;
    let mut body = old.clone();
    if let Some(Some(context)) = wording.context {
        body.context = context;
    }
    if let Some(rejected) = wording.rejected {
        body.rejected = rejected;
    }
    if let Some(depends_on) = wording.depends_on {
        body.depends_on = depends_on;
    }
    if let Some(gate) = wording.gate {
        body.gate = gate;
    }
    let line = format!("{issue} {}", read.url);
    let title = statement.filter(|statement| *statement != read.title);
    if body == old && title.is_none() {
        return Ok(Done {
            lines: vec![line],
            found: true,
        });
    }
    write_text(
        tracker,
        issue,
        title.as_deref(),
        &marked(&body, key.as_ref()),
    )
    .await?;
    Ok(Done {
        lines: vec![line],
        found: false,
    })
}

/// Revokes the decision `issue` with `reason`: the Revoked section, the state, then the close as
/// not planned.
async fn revoke(tracker: &Tracker, issue: u64, reason: &str) -> Result<Done, Stop> {
    let read = tracker.read_decision(issue).await?;
    let (mut body, key) = parsed(&read)?;
    let fields_client = tracker.fields()?;
    let states = States {
        fields: &fields_client,
        token: &tracker.token,
        ids: &tracker.ids,
        settings: &tracker.settings,
    };
    tracker
        .state_among(
            &states,
            issue,
            &[DecisionState::Standing, DecisionState::Revoked],
        )
        .await?;
    if body.revoked.as_deref() != Some(reason) {
        body.revoked = Some(reason.to_owned());
        write_text(tracker, issue, None, &marked(&body, key.as_ref())).await?;
    }
    states
        .set(issue, DecisionState::Revoked)
        .await
        .map_err(Stop::Failed)?;
    let not_planned = mintswarm_domain::tracker::NOT_PLANNED;
    if !(read.state == "closed" && read.state_reason.as_deref() == Some(not_planned)) {
        let closed = tracker
            .writes()?
            .close_issue(&tracker.token, IssueNumber(issue), IssueClose::NotPlanned)
            .await
            .map_err(|e| Stop::Failed(format!("#{issue}: {e}")))?;
        if closed.state != "closed" || closed.state_reason.as_deref() != Some(not_planned) {
            return Err(Stop::Failed(format!(
                "#{issue}: GitHub did not keep the close as not planned"
            )));
        }
    }
    Ok(Done {
        lines: vec![format!("{issue} {}", read.url)],
        found: false,
    })
}

/// The standing decisions the bee filed that carry one of `labels`, any when there are none.
async fn list(
    tracker: &Tracker,
    creator: &Login,
    labels: &[String],
    view: &View,
) -> Result<Done, Stop> {
    let reads = reads(&tracker.api_base, &tracker.owner, &tracker.name).map_err(Stop::Unusable)?;
    let standing_label = tracker.state_label(DecisionState::Standing);
    let mut query_labels = Vec::new();
    if tracker.kinds.source() == KindSource::Labels {
        query_labels.push(tracker.decision.clone());
    }
    query_labels.extend(standing_label.iter().cloned());
    let query = IssueQuery {
        state: IssueState::All,
        since: None,
        labels: query_labels,
        creator: Some(creator.clone()),
    };
    let listed = reads
        .list_issues(&tracker.token, &query)
        .await
        .map_err(|e| Stop::Failed(format!("the bee's issue listing: {e}")))?;
    let mut lines: BTreeMap<u64, String> = BTreeMap::new();
    for issue in &listed.issues {
        if !tracker.is_decision(issue) {
            continue;
        }
        let standing = match &tracker.settings.source {
            FieldSource::Field { name } => listed
                .details
                .get(&issue.number)
                .and_then(|details| details.fields.get(name))
                .is_some_and(|value| value == DecisionState::Standing.as_str()),
            FieldSource::Labels { label } => {
                let held: Vec<&str> = issue.labels.iter().map(String::as_str).collect();
                matches!(
                    read_labels(label, &held),
                    FieldRead::Value(value) if value.name == DecisionState::Standing.as_str()
                )
            }
        };
        if !standing {
            continue;
        }
        if !labels.is_empty()
            && !issue
                .labels
                .iter()
                .any(|held| labels.iter().any(|label| label.eq_ignore_ascii_case(held)))
        {
            continue;
        }
        let components: Vec<&str> = view
            .paths
            .keys()
            .filter(|component| {
                let label = view.label.replace(COMPONENT_PLACEHOLDER, component);
                issue
                    .labels
                    .iter()
                    .any(|held| held.eq_ignore_ascii_case(&label))
            })
            .map(String::as_str)
            .collect();
        let components = if components.is_empty() {
            "-".to_owned()
        } else {
            components.join(",")
        };
        lines.insert(
            issue.number.0,
            format!(
                "{}\t{}\t{components}\t{}",
                issue.number.0,
                issue.title,
                issue.updated_at.as_deref().unwrap_or("-")
            ),
        );
    }
    Ok(Done {
        lines: lines.into_values().collect(),
        found: false,
    })
}

/// Adds `label` to `labels` unless it is there already, ignoring ASCII case.
fn push_label(labels: &mut Vec<String>, label: String) {
    if !labels.iter().any(|held| held.eq_ignore_ascii_case(&label)) {
        labels.push(label);
    }
}

/// The component labels view of the checkout repository's config at `base`.
fn component_view(store: &GitStore, base: &RevId) -> Result<View, Stop> {
    match config_at(store, base).map_err(Stop::Unusable)? {
        ConfigAt::Loaded { config, repository } => pr_labels::view_of(
            checkout_view(&config, &repository)
                .map_err(Stop::Unusable)?
                .config(),
        )
        .map_err(|e| Stop::from(mintswarm_rules::exit::Unusable::from(e))),
        ConfigAt::Unloaded { error, .. } => {
            Err(Stop::Unusable(format!("the config at the base: {error}")))
        }
    }
}

/// The labels of `components` through `view`; each must be a component the config names.
fn component_labels(view: &View, components: &[String], flag: &str) -> Result<Vec<String>, Stop> {
    components
        .iter()
        .map(|component| {
            if !view.paths.contains_key(component) {
                return Err(Stop::Unusable(format!(
                    "{flag}: the config at the base names no component {component:?}"
                )));
            }
            Ok(view.label.replace(COMPONENT_PLACEHOLDER, component))
        })
        .collect()
}

/// The repository at `cwd` and `base`, which must be a full commit id of it.
fn base_commit(cwd: &Path, base: &str) -> Result<(GitStore, RevId), Stop> {
    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => {
            return Err(Stop::Unusable("not in a repository".to_owned()));
        }
        Err(error) => return Err(failure(&error).into()),
    };
    let base =
        checked_base(&checkout.store, base).map_err(|setup| setup_error(&setup, "--base"))?;
    Ok((checkout.store, base))
}

/// `text` as a positive decimal integer, given as `flag`.
fn positive(text: &str, flag: &str) -> Result<u64, Stop> {
    text.parse::<u64>()
        .ok()
        .filter(|value| *value > 0 && text.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| Stop::Unusable(format!("{flag} must be a positive decimal integer")))
}

/// `value` split on `,`, given as `flag`; an empty name is refused.
fn names(value: Option<&str>, flag: &str) -> Result<Vec<String>, Stop> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .split(',')
        .map(|name| {
            let name = name.trim();
            if name.is_empty() {
                Err(Stop::Unusable(format!("{flag} holds an empty name")))
            } else {
                Ok(name.to_owned())
            }
        })
        .collect()
}

/// The wording sections in the JSON object at `path`, relative to `worktree` unless absolute.
fn read_wording(worktree: &Path, path: &str) -> Result<Wording, Stop> {
    let path = worktree.join(path);
    let text = std::fs::read(&path)
        .map_err(|_| Stop::Unusable(format!("cannot read --sections {}", path.display())))
        .and_then(|bytes| {
            String::from_utf8(bytes).map_err(|_| Stop::Unusable("--sections is not UTF-8".into()))
        })?;
    wording(&text)
}

/// The wording sections of a `--sections` text.
fn wording(text: &str) -> Result<Wording, Stop> {
    let invalid = || {
        Stop::Unusable(
            "--sections must hold a JSON object of context, rejected, depends_on and gate, each \
             a string"
                .to_owned(),
        )
    };
    let Ok(Value::Object(entries)) = serde_json::from_str::<Value>(text) else {
        return Err(invalid());
    };
    let mut wording = Wording::default();
    for (key, value) in entries {
        let text = match value {
            Value::Null => None,
            Value::String(text) => {
                let text = text.trim().to_owned();
                check_text(&text).map_err(|e| Stop::Unusable(format!("--sections: {key}: {e}")))?;
                (!text.is_empty()).then_some(text)
            }
            _ => return Err(invalid()),
        };
        let slot = match key.as_str() {
            "context" => &mut wording.context,
            "rejected" => &mut wording.rejected,
            "depends_on" => &mut wording.depends_on,
            "gate" => &mut wording.gate,
            _ => return Err(invalid()),
        };
        *slot = Some(text);
    }
    Ok(wording)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wording_reads_given_keys_and_clears_null_or_blank_ones() {
        let read = wording(r#"{"context": " Why. ", "rejected": null, "gate": ""}"#).unwrap();
        assert_eq!(
            read,
            Wording {
                context: Some(Some("Why.".to_owned())),
                rejected: Some(None),
                depends_on: None,
                gate: Some(None),
            }
        );
        for bad in [
            "[]",
            r#"{"context": 3}"#,
            r#"{"other": "x"}"#,
            r#"{"context": "a\n## b"}"#,
            "not json",
        ] {
            assert!(matches!(wording(bad), Err(Stop::Unusable(_))), "{bad}");
        }
    }

    #[test]
    fn subcommands_read_by_name() {
        for sub in [Sub::File, Sub::Cite, Sub::Reword, Sub::Revoke, Sub::List] {
            assert_eq!(Sub::parse(sub.name()), Some(sub));
        }
        assert_eq!(Sub::parse("supersede"), None);
    }
}
