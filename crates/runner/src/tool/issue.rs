//! `mintswarm-runner tool issue file`: files one issue as the bee, once for an idempotency key,
//! over [`mintswarm_github::IssueFiling`], whose module doc holds the algorithm. This tool's
//! wording is the reference; it has no Python counterpart.
//!
//! - `file --title TEXT --body-file FILE --key KEY --base COMMIT --repo OWNER/NAME [--kind
//!   design|plan|implementation|goal|idea] [--labels A,B] [--components X,Y] [--milestone N]
//!   [--fields FILE] [--closed completed|not_planned|duplicate] [--duplicate-of N] [--since
//!   YYYY-MM-DDTHH:MM:SSZ]` files the issue `--title` with the body in `--body-file`, marked with
//!   `--key`, unless one of the bee's issues already carries the key.
//!
//! The kind's GitHub type, or in labels mode its label, comes from `tracker.kinds` of the mapping
//! of the project's tracker on `--repo`, read at `--base`, never the worktree's. Each component
//! becomes a label through `tracker.components` of the checkout repository's view at `--base`,
//! as `tool pr-labels` reads it. `--labels` are added as given. `--milestone` is the milestone's
//! number. `--fields` is a JSON object of field name to string value, written where the issue
//! holds no value, with ids resolved as `tool field` resolves them. `--closed duplicate` takes
//! `--duplicate-of`, the duplicated issue's number, and the other reasons take none. `--since`
//! trims the key lookup to the bee's issues created since then; without it the lookup reads the
//! whole listing.
//!
//! Before any request, each of these refusals exits 2 with one `issue file: ` line on stderr:
//! bad arguments, a key that is not 1 to 128 characters of ASCII letters, digits and `. _ / :
//! -`, a body that holds a key marker line, `--duplicate-of` without `--closed duplicate` or the
//! reverse, a kind or component the config at the base does not name, a mapping or config that
//! cannot be read, a bee App config with no usable slug (`MSW_APP_CONFIG`, else under `HOME`),
//! and a missing `MSW_TOKEN`. The tool never mints a token: `MSW_TOKEN` is a short-lived
//! installation token of the bee, requested just before the filing.
//!
//! On success it prints `N URL`, the issue's number and URL, and exits 0 when it filed the issue
//! or 3 when it found one that carried the key. Any failure once requests have started exits 1
//! with one `issue file: ` line, naming the issue once it exists, so a re-run with the same key
//! finds it and finishes it.
//!
//! The environment is read only through the closure the caller passes in, and the tool starts
//! no process other than git, through [`GitStore`].

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::issue_key::{IssueKey, holds_key_marker};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{IssueType, KindSource, Login};
use mintswarm_github::{
    AppConfig, Clock, Closed, ContentLimiter, FieldClient, Filing, IssueFiling, IssueWrites,
    Outcome as FilingOutcome,
};
use mintswarm_rules::pr_labels::{self, COMPONENT_PLACEHOLDER};
use serde_json::Value;

use super::changed::{failure, setup_error};
use super::field_ids::{RunnerFieldIds, cache_path};
use super::msw_vcs::checked_base;
use super::plan_args::{self, Spec};
use super::project_setup::{ConfigAt, checkout_view, config_at, tracker_mapping_at};
use super::run_gates::Env;
use super::tracker::{app_login, read_token, runtime, split_repo};
use crate::exec::git::{GitError, GitStore};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool issue --worktree DIR file --title TEXT --body-file FILE --key KEY --base COMMIT --repo OWNER/NAME [--kind design|plan|implementation|goal|idea] [--labels A,B] [--components X,Y] [--milestone N] [--fields FILE] [--closed completed|not_planned|duplicate] [--duplicate-of N] [--since YYYY-MM-DDTHH:MM:SSZ]";

/// The exit code of a filing that found an issue carrying its key.
pub const FOUND: u8 = 3;

const SPEC: Spec = Spec {
    required: &["--title", "--body-file", "--key", "--base", "--repo"],
    optional: &[
        "--kind",
        "--labels",
        "--components",
        "--milestone",
        "--fields",
        "--closed",
        "--duplicate-of",
        "--since",
    ],
    usage: USAGE,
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

/// Runs `tool issue` with the arguments after its `--worktree`, in the job's worktree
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
    match file(argv, worktree, env, api_base) {
        Ok((number, url, outcome)) => {
            let _ = writeln!(stdout, "{} {url}", number.0);
            match outcome {
                FilingOutcome::Filed => 0,
                FilingOutcome::Found => FOUND,
            }
        }
        Err(Stop::Unusable(message)) => {
            let _ = writeln!(stderr, "issue file: {message}");
            2
        }
        Err(Stop::Failed(message)) => {
            let _ = writeln!(stderr, "issue file: {message}");
            1
        }
    }
}

/// What the arguments ask for, checked.
struct Request {
    owner: String,
    name: String,
    repo: String,
    title: String,
    body: String,
    key: IssueKey,
    kind: Option<Kind>,
    labels: Vec<String>,
    milestone: Option<u64>,
    fields: Vec<(String, String)>,
    closed: Option<Closed>,
    since: SystemTime,
}

/// A kind the tool files: a work kind, a goal or an idea.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Work(IssueType),
    Goal,
    Idea,
}

impl Kind {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "design" => Kind::Work(IssueType::Design),
            "plan" => Kind::Work(IssueType::Plan),
            "implementation" => Kind::Work(IssueType::Implementation),
            "goal" => Kind::Goal,
            "idea" => Kind::Idea,
            _ => return None,
        })
    }
}

fn file(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
) -> Result<(IssueNumber, String, FilingOutcome), Stop> {
    let Some((first, rest)) = argv.split_first() else {
        return Err(Stop::Unusable(USAGE.to_owned()));
    };
    if first.to_str() != Some("file") {
        return Err(Stop::Unusable(USAGE.to_owned()));
    }
    let flags = plan_args::parse(rest, &SPEC)?;
    let repo = flags.required("--repo");
    let (owner, name) = split_repo(repo).map_err(Stop::Unusable)?;
    let key = IssueKey::parse(flags.required("--key"))
        .map_err(|e| Stop::Unusable(format!("--key: {e}")))?;
    let body = read_body(worktree, flags.required("--body-file"))?;
    if holds_key_marker(&body) {
        return Err(Stop::Unusable(
            "--body-file already holds a key marker line; the tool adds the key's own".to_owned(),
        ));
    }
    let closed = closed(flags.get("--closed"), flags.get("--duplicate-of"))?;
    let milestone = flags
        .get("--milestone")
        .map(|text| positive(text, "--milestone"))
        .transpose()?;
    let fields = flags
        .get("--fields")
        .map(|path| read_fields(worktree, path))
        .transpose()?
        .unwrap_or_default();
    let since = match flags.get("--since") {
        None => UNIX_EPOCH,
        Some(text) => parse_utc_seconds(text)
            .map(|secs| UNIX_EPOCH + Duration::from_secs(secs))
            .ok_or_else(|| {
                Stop::Unusable(format!("--since must be YYYY-MM-DDTHH:MM:SSZ; {USAGE}"))
            })?,
    };
    let kind = flags
        .get("--kind")
        .map(|text| {
            Kind::parse(text).ok_or_else(|| {
                Stop::Unusable(format!(
                    "--kind must be design, plan, implementation, goal or idea; {USAGE}"
                ))
            })
        })
        .transpose()?;
    let mut labels = names(flags.get("--labels"), "--labels")?;
    let components = names(flags.get("--components"), "--components")?;

    let (store, base) = base_commit(worktree, flags.required("--base"))?;
    // The clients check the repository's owner and name as GitHub names them.
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let writes = IssueWrites::new(api_base, owner, name, limiter)
        .map_err(|e| Stop::Unusable(format!("--repo: {e}")))?;
    let field_client = FieldClient::new(api_base, owner, name)
        .map_err(|e| Stop::Unusable(format!("--repo: {e}")))?;
    // The config loader runs a runtime of its own, so the components are read before ours.
    for label in component_labels(&store, &base, &components)? {
        push_label(&mut labels, label);
    }
    let request = Request {
        owner: owner.to_owned(),
        name: name.to_owned(),
        repo: repo.to_owned(),
        title: flags.required("--title").to_owned(),
        body,
        key,
        kind,
        labels,
        milestone,
        fields,
        closed,
        since,
    };
    let runtime = runtime().map_err(Stop::Unusable)?;
    runtime.block_on(send(
        request,
        &store,
        &base,
        env,
        api_base,
        IssueFiling::new(writes, field_client),
    ))
}

/// Reads the kind at the base, the bee's login and the token, then files the request.
async fn send(
    mut request: Request,
    store: &GitStore,
    base: &RevId,
    env: Env<'_>,
    api_base: &str,
    filing: IssueFiling,
) -> Result<(IssueNumber, String, FilingOutcome), Stop> {
    let mut type_name = None;
    if let Some(kind) = request.kind {
        let mapping = tracker_mapping_at(store, base, &request.repo)
            .await
            .map_err(Stop::Unusable)?;
        let kinds = mapping.kinds().ok_or_else(|| {
            Stop::Unusable("the tracker mapping at the base has no kinds section".to_owned())
        })?;
        let named = match kind {
            Kind::Work(kind) => kinds.name_of(kind),
            Kind::Goal => kinds.goal(),
            Kind::Idea => kinds.idea(),
        }
        .ok_or_else(|| {
            Stop::Unusable(format!(
                "tracker.kinds at the base names no {}",
                kind_name(kind)
            ))
        })?
        .to_owned();
        match kinds.source() {
            KindSource::IssueTypes => type_name = Some(named),
            KindSource::Labels => push_label(&mut request.labels, named),
        }
    }
    let creator =
        app_login(env, "bee", "MSW_APP_CONFIG", AppConfig::default_path).map_err(Stop::Unusable)?;
    let token = read_token(env).map_err(Stop::Unusable)?;
    let ids = RunnerFieldIds {
        api_base: api_base.to_owned(),
        owner: request.owner.clone(),
        repo: request.name.clone(),
        token: token.clone(),
        cache: cache_path(env),
    };
    let filing_request = Filing {
        key: &request.key,
        title: &request.title,
        body: &request.body,
        type_name: type_name.as_deref(),
        labels: &request.labels,
        milestone: request.milestone,
        fields: &request.fields,
        closed: request.closed.clone(),
    };
    let filed = filing
        .file(
            &token,
            &filing_request,
            &ids,
            &Login(creator),
            request.since,
        )
        .await
        .map_err(|e| Stop::Failed(e.to_string()))?;
    Ok((filed.number, filed.url, filed.outcome))
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Work(IssueType::Design) => "design",
        Kind::Work(IssueType::Plan) => "plan",
        Kind::Work(IssueType::Implementation) => "implementation",
        Kind::Goal => "goal",
        Kind::Idea => "idea",
    }
}

/// Adds `label` to `labels` unless it is there already, ignoring ASCII case.
fn push_label(labels: &mut Vec<String>, label: String) {
    if !labels.iter().any(|held| held.eq_ignore_ascii_case(&label)) {
        labels.push(label);
    }
}

/// The labels of `components`, through `tracker.components` of the checkout repository's view at
/// `base`; each must be a component the config names. Nothing is read when there are none.
fn component_labels(
    store: &GitStore,
    base: &RevId,
    components: &[String],
) -> Result<Vec<String>, Stop> {
    if components.is_empty() {
        return Ok(Vec::new());
    }
    let view = match config_at(store, base).map_err(Stop::Unusable)? {
        ConfigAt::Loaded { config, repository } => pr_labels::view_of(
            checkout_view(&config, &repository)
                .map_err(Stop::Unusable)?
                .config(),
        )
        .map_err(|e| Stop::from(mintswarm_rules::exit::Unusable::from(e)))?,
        ConfigAt::Unloaded { error, .. } => {
            return Err(Stop::Unusable(format!("the config at the base: {error}")));
        }
    };
    components
        .iter()
        .map(|component| {
            if !view.paths.contains_key(component) {
                return Err(Stop::Unusable(format!(
                    "--components: the config at the base names no component {component:?}"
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

/// The closed state `--closed` and `--duplicate-of` ask for.
fn closed(reason: Option<&str>, of: Option<&str>) -> Result<Option<Closed>, Stop> {
    match (reason, of) {
        (None, None) => Ok(None),
        (Some("completed"), None) => Ok(Some(Closed::Completed)),
        (Some("not_planned"), None) => Ok(Some(Closed::NotPlanned)),
        (Some("duplicate"), Some(of)) => Ok(Some(Closed::Duplicate {
            of: IssueNumber(positive(of, "--duplicate-of")?),
        })),
        (Some("duplicate"), None) => Err(Stop::Unusable(format!(
            "--closed duplicate needs --duplicate-of; {USAGE}"
        ))),
        (Some("completed" | "not_planned"), Some(_)) | (None, Some(_)) => Err(Stop::Unusable(
            format!("--duplicate-of goes only with --closed duplicate; {USAGE}"),
        )),
        (Some(_), _) => Err(Stop::Unusable(format!(
            "--closed must be completed, not_planned or duplicate; {USAGE}"
        ))),
    }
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

/// The file at `path`, relative to `worktree` unless absolute, as UTF-8 text.
fn read_text(worktree: &Path, path: &str, flag: &str) -> Result<String, Stop> {
    let path = worktree.join(path);
    let bytes = std::fs::read(&path)
        .map_err(|_| Stop::Unusable(format!("cannot read {flag} {}", path.display())))?;
    String::from_utf8(bytes).map_err(|_| Stop::Unusable(format!("{flag} is not UTF-8")))
}

fn read_body(worktree: &Path, path: &str) -> Result<String, Stop> {
    read_text(worktree, path, "--body-file")
}

/// The field values in the JSON object at `path`, by name, each a non-empty string.
fn read_fields(worktree: &Path, path: &str) -> Result<Vec<(String, String)>, Stop> {
    let text = read_text(worktree, path, "--fields")?;
    let invalid = || {
        Stop::Unusable(
            "--fields must hold a JSON object of field names to non-empty strings".to_owned(),
        )
    };
    let Ok(Value::Object(entries)) = serde_json::from_str::<Value>(&text) else {
        return Err(invalid());
    };
    entries
        .into_iter()
        .map(|(name, value)| match value {
            Value::String(value) if !name.is_empty() && !value.trim().is_empty() => {
                Ok((name, value))
            }
            _ => Err(invalid()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closed_state_and_its_target_go_together() {
        assert!(matches!(closed(None, None), Ok(None)));
        assert!(matches!(
            closed(Some("completed"), None),
            Ok(Some(Closed::Completed))
        ));
        assert!(matches!(
            closed(Some("not_planned"), None),
            Ok(Some(Closed::NotPlanned))
        ));
        assert!(matches!(
            closed(Some("duplicate"), Some("12")),
            Ok(Some(Closed::Duplicate {
                of: IssueNumber(12)
            }))
        ));
        for (reason, of) in [
            (Some("duplicate"), None),
            (None, Some("12")),
            (Some("completed"), Some("12")),
            (Some("done"), None),
            (Some("duplicate"), Some("0")),
            (Some("duplicate"), Some("+1")),
        ] {
            assert!(
                matches!(closed(reason, of), Err(Stop::Unusable(_))),
                "{reason:?} {of:?}"
            );
        }
    }

    #[test]
    fn names_refuse_an_empty_one() {
        assert_eq!(
            names(Some("a, b"), "--labels").ok(),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        assert!(names(Some("a,,b"), "--labels").is_err());
        assert!(names(None, "--labels").unwrap().is_empty());
    }
}
