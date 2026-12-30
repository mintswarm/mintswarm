//! `mintswarm-runner tool intake-trust`: whether an issue is eligible for work and its text may be
//! handed to a job, the check a session makes before it starts a job for the issue and before it
//! reads the issue again. The tool hands over the text it judged, so the text used is the text
//! judged. It has no Python counterpart.
//!
//! - `--issue N --base COMMIT --repo OWNER/NAME` judges the issue by [`Trust::accepts`]: it carries
//!   a label of `tracker.ingest.trusted.labels` that a trusted actor set, as the plane's
//!   [`Trust::eligible`] asks, and every later edit of its title and body is a trusted actor's.
//!   Who wrote the issue does not count.
//! - `--issue-text FILE` receives the judged issue as JSON, `{"number", "title", "body",
//!   "labels", "components"}`, the labels as names and the components the declared component
//!   names its labels map to through `tracker.components` of the config at the base, in label
//!   order, empty unless the components are read from labels. It is required, so an issue is
//!   never accepted without its judged text.
//! - `--parent-text FILE` also judges the issue's parent, and receives its text in the same form,
//!   or `null` when the issue has no parent. Without a trusted label a trusted actor set, a
//!   parent's text counts from its creation by a trusted actor.
//!
//! Both files are removed before anything is read, and written only once everything asked for is
//! accepted, so a run that does not accept leaves neither.
//!
//! The trusted labels and people come from the project config's intake trust at the base commit,
//! and the components from the checkout repository's view of it, both from one read
//! ([`super::fact::item::base_intake`]), never from the worktree's files. A labels-mode
//! `tracker.components` block that does not resolve, such as one whose template lacks `{name}`,
//! stops the run. Its permission
//! rule is not applied, as the plane does not apply it. The keeper's and the bee's logins, trusted
//! without being listed, come from their App configs, `MSW_KEEPER_CONFIG` and `MSW_APP_CONFIG`, or
//! their files under `HOME`. Both are read before any request, so a config that cannot be read
//! stops every run, whoever set the label.
//!
//! Each issue's text, labels and history are one read
//! ([`GitHubReads::read_issue_text`](mintswarm_github::GitHubReads)), and the parent is found with
//! `GET issues/N/parent`, where a 404 means there is none. All use `MSW_TOKEN`, the only
//! credential, which the tool never mints. It writes nothing on GitHub.
//!
//! What is accepted is one line each on stdout, naming what made it count, and exit 0. A refusal
//! is `refused: ` with its code, [`REFUSAL`] or [`TEXT_REFUSAL`], and one line with the reason on
//! stderr, and exit 1. Anything that keeps the tool from an answer is one `intake-trust: ` line on
//! stderr, without a refusal code, and exit 2. No line holds any text of an issue.

use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use mintswarm_config::{Acceptance, StartedAt, TextEdit, TextPart, TextStart, Trust};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::issue_text::{IssueText, TextEvent};
use mintswarm_domain::tracker::{Login, SetBy, deciding_change};
use mintswarm_github::{AppConfig, GitHubReads, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::{Value, json};

use super::atomic_write;
use super::fact::item::base_intake;
use super::plan_args::{self, Args, Spec};
use super::run_gates::Env;
use super::tracker::{app_login, read_token, reads, runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool intake-trust --worktree DIR --issue N --base COMMIT --repo OWNER/NAME --issue-text FILE [--parent-text FILE]";

/// The code of the refusal of an issue without a trusted label that a trusted actor set, on a
/// line of its own after `refused: `.
pub const REFUSAL: &str = "issue-not-eligible";

/// The code of the refusal of a title and body that no trusted actor took in or wrote, or that
/// someone else edited since.
pub const TEXT_REFUSAL: &str = "issue-text-not-accepted";

/// What to do about a label that does not count.
const REMEDY: &str = "a trusted actor must remove the label and set it again";

const SPEC: Spec = Spec {
    required: &["--issue", "--base", "--repo", "--issue-text"],
    optional: &["--parent-text"],
    usage: USAGE,
    issue: true,
};

/// What the rule says of an issue's text.
pub(crate) enum Answer {
    /// It may be handed to a job, for this reason.
    Accepted(String),
    /// It may not.
    Refused(Refusal),
}

/// Why a text may not be handed to a job.
pub(crate) struct Refusal {
    /// [`REFUSAL`] or [`TEXT_REFUSAL`].
    code: &'static str,
    reason: String,
}

impl Refusal {
    /// The refusal's two lines, its code and its reason.
    pub(crate) fn write(&self, stderr: &mut impl Write) {
        let _ = writeln!(stderr, "refused: {}\n{}", self.code, self.reason);
    }
}

/// What a run found.
enum Judged {
    /// Everything asked for is accepted: the reasons, the issue's text, and the parent's when it
    /// was asked for, `null` for no parent.
    Accepted {
        reasons: Vec<String>,
        issue: Value,
        parent: Option<Value>,
    },
    Refused(Refusal),
}

/// The files the judged text goes to.
struct Outputs {
    issue: PathBuf,
    parent: Option<PathBuf>,
}

impl Outputs {
    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.issue).chain(&self.parent)
    }

    /// Removes the files; a missing one is fine.
    fn remove(&self) -> Result<(), Unusable> {
        for path in self.paths() {
            match fs::remove_file(path) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(Unusable::new(format!(
                        "cannot remove {}: {error}",
                        path.display()
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Writes the texts, all or none.
    fn write(&self, issue: &Value, parent: Option<&Value>) -> Result<(), Unusable> {
        let written = || -> io::Result<()> {
            let staged = self
                .paths()
                .zip(std::iter::once(issue).chain(parent))
                .map(|(path, text)| atomic_write::stage(path, format!("{text}\n").as_bytes()))
                .collect::<io::Result<Vec<_>>>()?;
            staged.into_iter().try_for_each(|file| file.persist())
        };
        written().map_err(|error| {
            let failed = format!("cannot write the judged text: {error}");
            match self.remove() {
                Ok(()) => Unusable::new(failed),
                Err(removal) => Unusable::new(format!("{failed}; {removal}")),
            }
        })
    }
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
    match judge_and_write(argv, worktree, env, api_base).await {
        Ok(Ok(reasons)) => {
            for reason in reasons {
                let _ = writeln!(stdout, "{reason}");
            }
            Ok(Verdict::Clean)
        }
        Ok(Err(refusal)) => {
            refusal.write(stderr);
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

/// The reasons the texts are accepted, once they are written, or the refusal.
async fn judge_and_write(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
) -> Result<Result<Vec<String>, Refusal>, Unusable> {
    let args = plan_args::parse(argv, &SPEC)?;
    let outputs = Outputs {
        issue: worktree.join(args.required("--issue-text")),
        parent: args.get("--parent-text").map(|path| worktree.join(path)),
    };
    if outputs.parent.as_ref() == Some(&outputs.issue) {
        return Err(Unusable::new(
            "--issue-text and --parent-text name the same file",
        ));
    }
    outputs.remove()?;
    match judge(&args, worktree, env, api_base).await? {
        Judged::Accepted {
            reasons,
            issue,
            parent,
        } => {
            outputs.write(&issue, parent.as_ref())?;
            Ok(Ok(reasons))
        }
        Judged::Refused(refusal) => Ok(Err(refusal)),
    }
}

async fn judge(
    args: &Args,
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
) -> Result<Judged, Unusable> {
    let (owner, repo) = split_repo(args.required("--repo")).map_err(Unusable::new)?;
    let number = args
        .required("--issue")
        .parse::<u64>()
        .map_err(|_| Unusable::new(format!("--issue is out of range; {USAGE}")))?;
    let (ingest, config) = base_intake(worktree, args.required("--base"))
        .await
        .map_err(Unusable::new)?;
    let labels_mode = config
        .value()
        .pointer("/tracker/components/source")
        .and_then(Value::as_str)
        == Some("labels");
    let components = match config.component_labels() {
        Ok(components) => Some(components).filter(|c| c.reads_labels()),
        Err(error) if labels_mode => return Err(Unusable::new(error.to_string())),
        Err(_) => None,
    };
    let named = |text: &IssueText| -> Vec<String> {
        components.as_ref().map_or_else(Vec::new, |components| {
            components.names_of(&text.labels, config.components().keys())
        })
    };
    let trust = Trust {
        labels: ingest.labels,
        authors: ingest.authors,
        own: own_logins(env).map_err(Unusable::new)?.into(),
    };
    let reads = reads(api_base, owner, repo).map_err(Unusable::new)?;
    let token = read_token(env).map_err(Unusable::new)?;

    let text = read_text(&reads, &token, number).await?;
    let mut reasons = match judge_issue(&trust, &text)? {
        Answer::Accepted(reason) => vec![reason],
        Answer::Refused(refusal) => return Ok(Judged::Refused(refusal)),
    };
    let parent = if args.get("--parent-text").is_some() {
        match read_parent(&reads, &token, number).await? {
            None => Some(Value::Null),
            Some(parent) => match judge_parent(&trust, &parent, number)? {
                Answer::Accepted(reason) => {
                    reasons.push(reason);
                    Some(handed_over(&parent, &named(&parent)))
                }
                Answer::Refused(refusal) => return Ok(Judged::Refused(refusal)),
            },
        }
    } else {
        None
    };
    Ok(Judged::Accepted {
        reasons,
        issue: handed_over(&text, &named(&text)),
        parent,
    })
}

async fn read_text(reads: &GitHubReads, token: &Token, number: u64) -> Result<IssueText, Unusable> {
    reads
        .read_issue_text(token, IssueNumber(number))
        .await
        .map_err(|error| Unusable::new(format!("cannot read the text of #{number}: {error}")))
}

/// The text of the parent of `number`; `None` when it has none.
async fn read_parent(
    reads: &GitHubReads,
    token: &Token,
    number: u64,
) -> Result<Option<IssueText>, Unusable> {
    let reply = reads
        .read_parent_reply(token, IssueNumber(number))
        .await
        .map_err(|error| Unusable::new(format!("cannot read the parent of #{number}: {error}")))?;
    let Some(reply) = reply else {
        return Ok(None);
    };
    let parent = reply
        .get("number")
        .and_then(Value::as_u64)
        .filter(|parent| *parent > 0)
        .ok_or_else(|| Unusable::new(format!("the parent of #{number} has no issue number")))?;
    read_text(reads, token, parent).await.map(Some)
}

/// The part of `text` a job is given, with the `components` its labels name.
fn handed_over(text: &IssueText, components: &[String]) -> Value {
    json!({
        "number": text.number.0,
        "title": text.title,
        "body": text.body,
        "labels": text.labels,
        "components": components,
    })
}

/// Whether the issue of `text` may enter work with that text.
fn judge_issue(trust: &Trust, text: &IssueText) -> Result<Answer, Unusable> {
    let number = text.number.0;
    let subject = format!("#{number}");
    answer(trust, text, TextStart::Label, &subject, |from| {
        format!("#{number} is eligible: {from}")
    })
    .map(|answer| {
        answer.unwrap_or_else(|| {
            Answer::Refused(Refusal {
                code: REFUSAL,
                reason: not_eligible(trust, text),
            })
        })
    })
}

/// Whether a job for `child` may be given `text`, its parent's.
pub(crate) fn judge_parent(
    trust: &Trust,
    text: &IssueText,
    child: u64,
) -> Result<Answer, Unusable> {
    let subject = format!("#{}, the parent of #{child}", text.number.0);
    answer(trust, text, TextStart::LabelOrAuthor, &subject, |from| {
        format!("{subject}, is accepted: {from}")
    })
    .map(|answer| {
        answer.unwrap_or_else(|| {
            let label = trust.carried(&text.labels).into_iter().next();
            Answer::Refused(Refusal {
                code: TEXT_REFUSAL,
                reason: format!(
                    "{subject}: no trusted actor set a trusted label on it or wrote it; {}",
                    remedy(trust, label.as_deref())
                ),
            })
        })
    })
}

/// What the rule says of `text`, that of `subject`, from `start` on; `None` when no trusted actor
/// took it in. `accepted` says it is accepted, given what made it count.
fn answer(
    trust: &Trust,
    text: &IssueText,
    start: TextStart,
    subject: &str,
    accepted: impl FnOnce(&str) -> String,
) -> Result<Option<Answer>, Unusable> {
    match trust.accepts(text, start) {
        Acceptance::Accepted(StartedAt::Label { label, setter }) => Ok(Some(Answer::Accepted(
            accepted(&format!("label {label:?} set by {}", setter.0)),
        ))),
        Acceptance::Accepted(StartedAt::Creation(author)) => Ok(Some(Answer::Accepted(accepted(
            &format!("written by {}", author.0),
        )))),
        Acceptance::NotTakenIn => Ok(None),
        Acceptance::Edited { edit, from } => Ok(Some(Answer::Refused(Refusal {
            code: TEXT_REFUSAL,
            reason: edited(trust, text, subject, &edit, &from),
        }))),
        Acceptance::Hidden(from) => {
            let label = match &from {
                StartedAt::Label { label, .. } => Some(label.clone()),
                StartedAt::Creation(_) => trust.carried(&text.labels).into_iter().next(),
            };
            Ok(Some(Answer::Refused(Refusal {
                code: TEXT_REFUSAL,
                reason: format!(
                    "{subject}: GitHub does not show an event made after it was created, which \
                     may have changed its title; {}",
                    remedy(trust, label.as_deref())
                ),
            })))
        }
        Acceptance::Unread => {
            let part = if !text.title_accounted {
                "its title"
            } else {
                "its body"
            };
            Err(Unusable::new(format!(
                "the history GitHub gives of {subject} does not account for {part}"
            )))
        }
    }
}

/// Why `edit`, made since `from`, keeps the text of `subject` from a job.
fn edited(
    trust: &Trust,
    text: &IssueText,
    subject: &str,
    edit: &TextEdit,
    from: &StartedAt,
) -> String {
    let part = match edit.part {
        TextPart::Title => "title was changed",
        TextPart::Body => "body was edited",
    };
    let (editor, again) = match &edit.editor {
        Some(login) => (login.0.as_str(), login.0.as_str()),
        None => ("an account GitHub does not name", "that account"),
    };
    let (since, label) = match from {
        StartedAt::Label { label, .. } => ("the trusted label was set", Some(label.clone())),
        StartedAt::Creation(_) => (
            "it was created",
            trust.carried(&text.labels).into_iter().next(),
        ),
    };
    format!(
        "{subject}: its {part} by {editor} at {}, after {since}, and {again} is not a trusted \
         actor; {}",
        edit.at,
        remedy(trust, label.as_deref())
    )
}

/// How a text is taken in: by setting the trusted `label` it carries again, or any trusted one.
fn remedy(trust: &Trust, label: Option<&str>) -> String {
    let set = label.map_or_else(
        || format!("sets a trusted label ({})", named(&trust.labels)),
        |label| format!("removes the label {label:?} and sets it again"),
    );
    format!("a trusted actor reads the text as it stands, then {set} to take it in")
}

/// The logins mintswarm's own Apps act as, the keeper's and the bee's.
pub(crate) fn own_logins(env: Env<'_>) -> Result<[Login; 2], String> {
    let keeper = app_login(env, "keeper", "MSW_KEEPER_CONFIG", AppConfig::keeper_path)?;
    let bee = app_login(env, "bee", "MSW_APP_CONFIG", AppConfig::default_path)?;
    Ok([Login(keeper), Login(bee)])
}

/// Why no label the issue of `text` carries makes it eligible.
fn not_eligible(trust: &Trust, text: &IssueText) -> String {
    let number = text.number.0;
    let carried = trust.carried(&text.labels);
    if carried.is_empty() {
        return format!(
            "#{number} carries no trusted label ({}): a trusted actor must set one",
            named(&trust.labels)
        );
    }
    let labels: Vec<String> = carried
        .iter()
        .map(|label| {
            let changes = text.events.iter().filter_map(TextEvent::label_change);
            match SetBy::of(deciding_change(label, changes)) {
                SetBy::Known(setter) => format!(
                    "label {label:?} was set by {}, who is not trusted",
                    setter.login.0
                ),
                SetBy::Unknown => format!("who set label {label:?} is unknown"),
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_second_rename_leaves_no_judged_text() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let outputs = Outputs {
            issue: dir.path().join("issue.json"),
            parent: Some(dir.path().join("parent")),
        };
        // a directory that is not empty takes no file's place
        fs::create_dir_all(dir.path().join("parent/kept")).expect("a directory");
        assert!(outputs.write(&json!({}), Some(&Value::Null)).is_err());
        let left: Vec<_> = fs::read_dir(dir.path())
            .expect("the directory is readable")
            .map(|entry| entry.expect("an entry is readable").file_name())
            .collect();
        assert_eq!(left, ["parent"]);
    }
}
