//! `mintswarm-runner tool pr`: opening a job's pull request, a tracker write with no Python
//! counterpart, over `mintswarm_github`. Its contract is in `.mintswarm/dogfood/README.md`.
//!
//! - `open --repo OWNER/NAME --head BRANCH --base BRANCH --title TITLE --body-file PATH
//!   --issue N --config-commit COMMIT [--labels NAMES]` opens a draft pull request from the
//!   head branch into the base, with the title and the UTF-8 text of PATH as its body, adds the
//!   comma-separated labels, each trimmed of surrounding whitespace, and prints the pull
//!   request's number alone. When the head already has an open pull request, it opens
//!   none: it adds the labels to the first one found and prints its number.
//!
//! Once the pull request is open and labelled, found or new, it records it: it reads issue N
//! (`GET issues/N`) for the fact's item, through [`fact::item`] and the repository config at
//! `--config-commit` (a full commit id of the repository at the job's worktree; `--base`
//! stays the target branch), read through the definitions location of the setup file at that
//! commit as `tool field` reads its mapping, and appends `pr_opened` with the number and
//! `mintswarm.pr.authored_by: factory` to the fact journal (`MINTSWARM_JOURNAL`, else under
//! `HOME`), `live` from `tool`. A found pull request derives the same fact id, so a rerun adds no
//! new fact. A failed read or append exits 2 with one `pr: PR #N is open but pr_opened was not
//! recorded: …` line.
//!
//! The arguments and the body file are checked first: both branches must be valid branch names
//! and differ, no label name may be empty, `--issue` must be a positive integer and the config
//! must load at `--config-commit`. Then the token is read from `MSW_TOKEN`, a
//! short-lived one of the runner App with `pull_requests` and `issues` write; an empty one is no
//! token, and the tool never mints one. Nothing is sent before all of these pass. It exits 0
//! once the pull request is open and labelled, found or new, and 2, with one `pr: ` line on
//! stderr, on a usage error, an unreadable file, a missing token, or any GitHub or transport
//! failure. It has no verdict, so it never exits 1, and it runs no subprocess. A pull request
//! opened whose labelling failed exits 2, and a rerun finds and labels it.
//!
//! The lookup's issue kinds, trusted logins and bot login are fixed, since listing pull requests
//! uses none of them. Marking the pull request ready, requesting reviews and assigning it are
//! not this tool's.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use mintswarm_config::RepoConfig;
use mintswarm_domain::facts::catalogue::{
    Pr, PrAuthor, Provenance, ProvenanceKind, ProvenanceSource,
};
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{Clock, ContentLimiter, PullWrites, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::fact;
use super::plan_args::{self, Spec};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};
use crate::journal::{self, JOURNAL_ENV};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool pr --worktree DIR open --repo OWNER/NAME --head BRANCH --base BRANCH --title TITLE --body-file PATH --issue N --config-commit COMMIT [--labels NAMES]";

const SPEC: Spec = Spec {
    required: &[
        "--repo",
        "--head",
        "--base",
        "--title",
        "--body-file",
        "--issue",
        "--config-commit",
    ],
    optional: &["--labels"],
    usage: USAGE,
    issue: true,
};

/// Runs `tool pr` with the arguments after it, in the job's worktree `worktree`, reading the
/// environment through `env` and sending to the API at `api_base`.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match open_command(argv, worktree, env, api_base) {
        Ok(number) => {
            let _ = writeln!(stdout, "{number}");
            Ok(Verdict::Clean)
        }
        Err(message) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "pr: {unusable}");
            Err(unusable)
        }
    }
}

fn open_command(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    api_base: &str,
) -> Result<u64, String> {
    let Some((first, rest)) = argv.split_first() else {
        return Err(USAGE.to_owned());
    };
    if first != "open" {
        return Err(USAGE.to_owned());
    }
    let args = plan_args::parse(rest, &SPEC).map_err(|e| e.message().to_owned())?;
    let repo = args.required("--repo");
    split_repo(repo)?;
    let head = args.required("--head");
    let base = args.required("--base");
    for (flag, branch) in [("--head", head), ("--base", base)] {
        if !BranchName::is_valid(branch) {
            return Err(format!("{flag} must be a valid branch name: {branch:?}"));
        }
    }
    if head == base {
        return Err(format!("--head and --base are both {head:?}"));
    }
    let labels = labels(args.get("--labels"))?;
    let path = args.required("--body-file");
    let body = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let issue = args
        .required("--issue")
        .parse::<u64>()
        .map_err(|_| "--issue is out of range".to_owned())?;
    let config = fact::item::base_config(cwd, args.required("--config-commit"))
        .map_err(|e| format!("--config-commit: {e}"))?;
    let token = read_token(env)?;
    let runtime = runtime()?;
    let number = runtime.block_on(open(
        repo,
        &BranchName(head.to_owned()),
        &BranchName(base.to_owned()),
        args.required("--title"),
        &body,
        &labels,
        token.clone(),
        api_base,
        true,
    ))?;
    runtime
        .block_on(record_opened(
            repo, issue, number, &config, &token, api_base, env,
        ))
        .map_err(|e| not_recorded(number, &e))?;
    Ok(number)
}

/// Records `pr_opened` for PR `number` of issue `issue`, with the config at `commit` of the
/// repository at `cwd` and the token in `env`, on `runtime`.
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is one input of the record"
)]
pub(crate) fn recorded_with(
    cwd: &Path,
    commit: &str,
    repo: &str,
    issue: u64,
    number: u64,
    env: Env<'_>,
    api_base: &str,
    runtime: &tokio::runtime::Runtime,
) -> Result<String, String> {
    let config = fact::item::base_config(cwd, commit)?;
    let token = read_token(env)?;
    runtime.block_on(record_opened(
        repo, issue, number, &config, &token, api_base, env,
    ))
}

/// The failure of a PR opened whose `pr_opened` was not recorded.
pub(crate) fn not_recorded(number: u64, error: &str) -> String {
    format!("PR #{number} is open but pr_opened was not recorded: {error}")
}

/// Appends `pr_opened` for PR `number`, written by the factory, on issue `issue` of `repo`, read
/// with `token` for the item under `config`, to the journal `env` names; the fact id.
pub(crate) async fn record_opened(
    repo: &str,
    issue: u64,
    number: u64,
    config: &RepoConfig,
    token: &Token,
    api_base: &str,
    env: Env<'_>,
) -> Result<String, String> {
    let (owner, name) = split_repo(repo)?;
    let reads = reads(api_base, owner, name)?;
    let resolved = fact::item::read(&reads, token, config, owner, name, issue).await?;
    let dir = journal::directory(env(JOURNAL_ENV).as_deref(), env("HOME").as_deref())
        .map_err(|e| e.to_string())?;
    let time = fact::now_nanos(SystemTime::now()).map_err(|e| e.message().to_owned())?;
    let opened = Fact::PrOpened(LogFact {
        item: resolved.item,
        time,
        concerns: None,
        attributes: kinds::PrOpened {
            provenance: Provenance {
                kind: ProvenanceKind::Live,
                source: ProvenanceSource::Tool,
                gaps: None,
            },
            pr: Pr {
                number,
                authored_by: PrAuthor::Factory,
            },
        },
    });
    fact::write(&opened, &dir, &fact::origin(), SystemTime::now).map_err(|e| e.message().to_owned())
}

/// `--labels` split on `,`, each name trimmed of surrounding whitespace, so `a, b` names `a`
/// and `b`; a name that is empty after trimming is refused. No `--labels` is no labels.
fn labels(names: Option<&str>) -> Result<Vec<String>, String> {
    let labels: Vec<String> = names
        .map(|names| {
            names
                .split(',')
                .map(|name| name.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    if labels.iter().any(String::is_empty) {
        return Err("--labels must not name an empty label".to_owned());
    }
    Ok(labels)
}

/// Opens a pull request from `head` into `base` of `repo` (`OWNER/NAME`) on the API at
/// `api_base`, as a draft when `draft` is true, or finds the head's open one, adds `labels` when
/// there are any, and returns its number.
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is one of the command's flags"
)]
pub async fn open(
    repo: &str,
    head: &BranchName,
    base: &BranchName,
    title: &str,
    body: &str,
    labels: &[String],
    token: Token,
    api_base: &str,
    draft: bool,
) -> Result<u64, String> {
    let (owner, name) = split_repo(repo)?;
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let writes = PullWrites::new(api_base, owner, name, limiter).map_err(|e| e.to_string())?;
    let found = reads(api_base, owner, name)?
        .list_open_pulls_from(&token, head)
        .await
        .map_err(|e| e.to_string())?;
    let number = match found.first() {
        Some(pull) => pull.number.0,
        None => {
            writes
                .open(&token, head, base, title, body, draft)
                .await
                .map_err(|e| e.to_string())?
                .number
                .0
        }
    };
    if !labels.is_empty() {
        let names: Vec<&str> = labels.iter().map(String::as_str).collect();
        writes
            .add_labels(&token, PrNumber(number), &names)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_names_are_trimmed_and_none_may_be_empty() {
        assert_eq!(labels(None), Ok(Vec::new()));
        assert_eq!(
            labels(Some("mintswarm, component:runner ")),
            Ok(vec!["mintswarm".to_owned(), "component:runner".to_owned()])
        );
        for bad in ["mintswarm,", "a, ,b", " "] {
            assert!(labels(Some(bad)).is_err(), "{bad:?}");
        }
    }
}
