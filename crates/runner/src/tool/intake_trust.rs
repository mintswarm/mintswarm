//! `mintswarm-runner tool intake-trust`: whether an issue is eligible for work, the check a
//! session makes before it starts a job for the issue. It has no Python counterpart.
//!
//! - `--issue N --base COMMIT --repo OWNER/NAME` judges the issue by [`Trust::eligible`], the rule
//!   the plane applies: it carries a label of `tracker.ingest.trusted.labels` that a trusted actor
//!   set. Who wrote the issue does not count.
//!
//! The trusted labels and people come from the project config's intake trust at the base commit
//! ([`super::fact::item::base_intake_trust`]), never from the worktree's files. Its permission
//! rule is not applied, as the plane does not apply it. The keeper's and the bee's logins, trusted without being listed, come from their App configs, `MSW_KEEPER_CONFIG`
//! and `MSW_APP_CONFIG`, or their files under `HOME`. Both are read before any request, so a
//! config that cannot be read stops every run, whoever set the label.
//!
//! The issue's labels are one `GET issues/N`, and who set the trusted ones is read from its whole
//! label history ([`GitHubReads::read_label_setters`](mintswarm_github::GitHubReads)); an issue
//! with no trusted label makes no second request. Both use `MSW_TOKEN`, the only credential,
//! which the tool never mints. It writes nothing on GitHub.
//!
//! An eligible issue is one line on stdout naming the label and who set it, and exit 0. Any other
//! is `refused: issue-not-eligible` and one line with the reason on stderr, and exit 1. Anything
//! that keeps the tool from an answer is one `intake-trust: ` line on stderr, without a refusal
//! code, and exit 2.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_config::{Eligibility, Trust};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{LabelSetters, Login, SetBy};
use mintswarm_github::AppConfig;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::fact::item::base_intake_trust;
use super::plan_args::{self, Spec};
use super::run_gates::Env;
use super::tracker::{app_login, read_token, reads, runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool intake-trust --worktree DIR --issue N --base COMMIT --repo OWNER/NAME";

/// The code of the one refusal, on a line of its own after `refused: `.
pub const REFUSAL: &str = "issue-not-eligible";

/// What to do about a label that does not count.
const REMEDY: &str = "a trusted actor must remove the label and set it again";

const SPEC: Spec = Spec {
    required: &["--issue", "--base", "--repo"],
    optional: &[],
    usage: USAGE,
    issue: true,
};

/// What the tool found of an issue.
enum Answer {
    /// It is eligible, for this reason.
    Eligible(String),
    /// It is not, for this reason.
    Refused(String),
}

/// Runs `tool intake-trust` with the arguments after it, in the checkout `worktree`, reading the
/// environment through `env` and sending to the API at `api_base`, on a runtime of its own.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match runtime() {
        Ok(runtime) => runtime.block_on(check(argv, worktree, env, api_base, stdout, stderr)),
        Err(message) => unusable(Unusable::new(message), stderr),
    }
}

/// `tool intake-trust` with the arguments after it, as [`run`] runs it, on the caller's runtime.
pub async fn check(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match judge(argv, worktree, env, api_base).await {
        Ok(Answer::Eligible(reason)) => {
            let _ = writeln!(stdout, "{reason}");
            Ok(Verdict::Clean)
        }
        Ok(Answer::Refused(reason)) => {
            let _ = writeln!(stderr, "refused: {REFUSAL}\n{reason}");
            Ok(Verdict::Hit)
        }
        Err(error) => unusable(error, stderr),
    }
}

/// The outcome of `error`, with its one line on `stderr`.
fn unusable(error: Unusable, stderr: &mut impl Write) -> Outcome {
    let _ = writeln!(stderr, "intake-trust: {error}");
    Err(error)
}

async fn judge(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
) -> Result<Answer, Unusable> {
    let args = plan_args::parse(argv, &SPEC)?;
    let (owner, repo) = split_repo(args.required("--repo")).map_err(Unusable::new)?;
    let number = args
        .required("--issue")
        .parse::<u64>()
        .map_err(|_| Unusable::new(format!("--issue is out of range; {USAGE}")))?;
    let ingest = base_intake_trust(worktree, args.required("--base"))
        .await
        .map_err(Unusable::new)?;
    let trust = Trust {
        labels: ingest.labels,
        authors: ingest.authors,
        own: own_logins(env).map_err(Unusable::new)?,
    };
    let reads = reads(api_base, owner, repo).map_err(Unusable::new)?;
    let token = read_token(env).map_err(Unusable::new)?;

    let issue = IssueNumber(number);
    let labels = reads
        .read_issue_alone(&token, issue.clone())
        .await
        .map_err(|error| Unusable::new(format!("cannot read #{number}: {error}")))?
        .labels;
    let carried = trust.carried(&labels);
    if carried.is_empty() {
        return Ok(Answer::Refused(format!(
            "#{number} carries no trusted label ({}): a trusted actor must set one",
            named(&trust.labels)
        )));
    }
    let setters = reads
        .read_label_setters(&token, issue, &carried)
        .await
        .map_err(|error| {
            Unusable::new(format!("cannot read who set #{number}'s labels: {error}"))
        })?;
    match trust.eligible(&labels, &setters) {
        Eligibility::Trusted => Ok(Answer::Eligible(eligible(
            number, &trust, &carried, &setters,
        ))),
        Eligibility::Untrusted => Ok(Answer::Refused(refused(number, &carried, &setters))),
        Eligibility::Unread => Err(Unusable::new(format!(
            "the label history of #{number} does not say who set its labels"
        ))),
    }
}

/// The logins mintswarm's own Apps act as, the keeper's and the bee's.
fn own_logins(env: Env<'_>) -> Result<Vec<Login>, String> {
    let keeper = app_login(env, "keeper", "MSW_KEEPER_CONFIG", AppConfig::keeper_path)?;
    let bee = app_login(env, "bee", "MSW_APP_CONFIG", AppConfig::default_path)?;
    Ok(vec![Login(keeper), Login(bee)])
}

/// The first of the `carried` labels that makes the issue eligible, and who set it.
fn eligible(number: u64, trust: &Trust, carried: &[String], setters: &LabelSetters) -> String {
    let trusted = carried.iter().find_map(|label| {
        let alone = std::slice::from_ref(label);
        match setters.get(label) {
            Some(SetBy::Known(setter))
                if trust.eligible(alone, setters) == Eligibility::Trusted =>
            {
                Some(format!("label {label:?} set by {}", setter.login.0))
            }
            _ => None,
        }
    });
    format!("#{number} is eligible: {}", trusted.unwrap_or_default())
}

/// Why none of the `carried` labels makes the issue eligible.
fn refused(number: u64, carried: &[String], setters: &LabelSetters) -> String {
    let labels: Vec<String> = carried
        .iter()
        .map(|label| match setters.get(label) {
            Some(SetBy::Known(setter)) => {
                format!(
                    "label {label:?} was set by {}, who is not trusted",
                    setter.login.0
                )
            }
            _ => format!("who set label {label:?} is unknown"),
        })
        .collect();
    format!("#{number}: {}; {REMEDY}", labels.join(", "))
}

/// `labels` as a list for a message.
fn named(labels: &[String]) -> String {
    if labels.is_empty() {
        return "the config lists none".to_owned();
    }
    let quoted: Vec<String> = labels.iter().map(|label| format!("{label:?}")).collect();
    quoted.join(", ")
}
