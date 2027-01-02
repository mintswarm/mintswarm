//! `mintswarm-runner tool pr`: opening a job's pull request, a tracker write with no Python
//! counterpart, over `mintswarm_github`. Its contract is in `.mintswarm/dogfood/README.md`.
//!
//! - `open --repo OWNER/NAME --head BRANCH --base BRANCH --title TITLE --body-file PATH
//!   [--labels NAMES]` opens a draft pull request from the head branch into the base, with the
//!   title and the UTF-8 text of PATH as its body, adds the comma-separated labels, each trimmed
//!   of surrounding whitespace, and prints the pull request's number alone. When the head
//!   already has an open pull request, it opens none: it adds the labels to the first one found
//!   and prints its number.
//!
//! It records no fact: the plane's `reconcile_pull` records the pull request's `pr_opened`.
//!
//! The arguments and the body file are checked first: both branches must be valid branch names
//! and differ, and no label name may be empty. Then the token is read from `MSW_TOKEN`, a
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
use std::sync::Arc;

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{Clock, ContentLimiter, PullWrites, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::plan_args::{self, Spec};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool pr --worktree DIR open --repo OWNER/NAME --head BRANCH --base BRANCH --title TITLE --body-file PATH [--labels NAMES]";

const SPEC: Spec = Spec {
    required: &["--repo", "--head", "--base", "--title", "--body-file"],
    optional: &["--labels"],
    usage: USAGE,
    issue: false,
};

/// Runs `tool pr` with the arguments after it, reading the environment through `env` and
/// sending to the API at `api_base`.
pub fn run(
    argv: &[OsString],
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match open_command(argv, env, api_base) {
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

fn open_command(argv: &[OsString], env: Env<'_>, api_base: &str) -> Result<u64, String> {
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
    let token = read_token(env)?;
    let runtime = runtime()?;
    runtime.block_on(open(
        repo,
        &BranchName(head.to_owned()),
        &BranchName(base.to_owned()),
        args.required("--title"),
        &body,
        &labels,
        token,
        api_base,
        true,
    ))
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
