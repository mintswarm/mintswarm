//! `mintswarm-runner tool approval-record`: the keeper's record of an approval, a changes request
//! or a rejection for the session to post, rendered by [`mintswarm_rules::render::decision::record`] and
//! [`mintswarm_rules::render::decision::judged_record`], the functions the plane renders its
//! records with, so the same facts and template give the same bytes. Its contract is in
//! `.mintswarm/dogfood/README.md`.
//!
//! A person's record:
//!
//! - `--package PATH` holds the approval package's body, `--package-url URL` its comment's URL;
//!   the package must have a well-formed digest line. Its binding list, as
//!   [`mintswarm_rules::command::bindings`] reads it, is repeated in the record.
//! - `--ruling approved|changes_requested|rejected`, `--approver LOGIN` and `--time TIME` are the
//!   decision's facts.
//! - `--answer ID` is the command comment the record answers; without it the record answers no
//!   command, as one for an approval given in the session.
//! - `--command PATH` holds the command comment's body: the note is the one
//!   [`mintswarm_rules::command::read`] gives, blank for a bare `approve`, and the command must
//!   be the ruling's (`approve` for `approved`, `changes` for `changes_requested`, a `reject`
//!   naming no target for `rejected`).
//!   `--note TEXT` gives the note as is instead. With neither, the note is blank.
//!
//! For `approved`, the package must have a binding list that reads (check 11), and each entry is
//! read by its number from the issue with `MSW_TOKEN` and its canonical sha256 compared with the
//! entry's (check 12), as the plane checks it; the tool stores nothing. A mismatch, or a listed
//! number with no artefact on the issue, exits 1 with one `approval-record: ` line on stderr and
//! nothing on stdout. A `changes_requested` or `rejected` ruling reads nothing and needs no token.
//!
//! A judged-80 record, `--policy judged-80 --data PATH`, `--policy` first, since the first
//! argument chooses the form: the JSON object at PATH gives `kind`
//! (`plan` or `decomposition`), `keeper`, the keeper's login, `time`, `package_url`, `sha256`,
//! `confidence`, `assessment_url`, `shadow_url` for a plan, and `exemption`, whether the plan's
//! experimental exemption applies. The record names the policy in its `decided` line and binds
//! only its digest. The tool reads nothing on GitHub: the judged skills check the digests before.
//! A value that is empty or not one line, a sha256 that is not 64 lowercase hexadecimal
//! characters and a URL with white space exit 2.
//!
//! Either form takes `--definitions DIR`, a project's definitions directory, whose edited
//! message templates (`record.md`, `judged-record.md`) it reads at each call. A missing edited
//! template gives the default; one that cannot be read, does not parse, does not render or drops
//! or moves a line code reads back gives the default with one `approval-record: ` line on stderr
//! naming it, and so does a DIR that is no directory; the record is printed and the exit is 0.
//!
//! On success the record goes to stdout exactly as rendered, and the tool exits 0. Exit 2, with
//! one `approval-record: ` line, is a usage error, an unreadable file, a package that is no
//! current approval package or has no usable list for an approval, a command that is not the
//! ruling's, judged data that does not read, a missing token, any other GitHub or transport
//! failure, or a default template that does not render. It runs no subprocess.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{ReadError, Token};
use mintswarm_rules::command::{
    self, BindingEntry, Command, PackageKind, PackageRead, Reading, bindings,
};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{self, JUDGED_POLICY, JudgedRecord, Record, Ruling};
use mintswarm_rules::render::message::{Messages, Rendered};
use mintswarm_rules::template::RenderFault;
use serde::Deserialize;

use super::plan_args::{self, Spec};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};

/// The usage lines: a person's record, then a judged-80 record.
pub const USAGE: &str = "usage: mintswarm-runner tool approval-record --repo OWNER/NAME --issue N --package PATH --package-url URL --ruling approved|changes_requested|rejected --approver LOGIN --time TIME [--answer ID] [--command PATH | --note TEXT] [--definitions DIR]\n       mintswarm-runner tool approval-record --policy judged-80 --data PATH [--definitions DIR]";

/// The flags a person's record takes.
const SPEC: Spec = Spec {
    required: &[
        "--repo",
        "--issue",
        "--package",
        "--package-url",
        "--ruling",
        "--approver",
        "--time",
    ],
    optional: &["--answer", "--command", "--note", "--definitions"],
    usage: USAGE,
    issue: true,
};

/// The flags a judged-80 record takes.
const JUDGED_SPEC: Spec = Spec {
    required: &["--policy", "--data"],
    optional: &["--definitions"],
    usage: USAGE,
    issue: false,
};

/// Why no record was printed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Failure {
    /// Nothing usable: arguments, files, token, or GitHub. Exit 2.
    Unusable(String),
    /// A listed artefact cannot be approved as listed. Exit 1.
    Mismatch(String),
}

/// Runs `tool approval-record` with the arguments after it, reading the environment through
/// `env` and the artefacts from the API at `api_base`.
pub fn run(
    argv: &[OsString],
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let judged = argv.first().is_some_and(|arg| arg == "--policy");
    let printed = if judged {
        judged_command(argv)
    } else {
        command(argv, env, api_base)
    };
    match printed {
        Ok((record, faults)) => {
            for fault in faults {
                let _ = writeln!(stderr, "approval-record: {fault}");
            }
            let _ = write!(stdout, "{record}");
            Ok(Verdict::Clean)
        }
        Err(Failure::Mismatch(message)) => {
            let _ = writeln!(stderr, "approval-record: {message}");
            Ok(Verdict::Hit)
        }
        Err(Failure::Unusable(message)) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "approval-record: {unusable}");
            Err(unusable)
        }
    }
}

/// The record and the faults of the edited templates its defaults stood in for.
type Printed = (String, Vec<String>);

/// The message templates of `--definitions`, or the defaults alone without it.
fn messages(definitions: Option<&str>) -> Messages {
    definitions.map_or_else(Messages::builtin, |dir| Messages::read(Path::new(dir)))
}

/// The record rendered by `render` with `messages`, with every fault of an edited template.
fn printed(
    messages: &Messages,
    render: impl FnOnce(&Messages) -> Result<Rendered, RenderFault>,
) -> Result<Printed, Failure> {
    let rendered = render(messages).map_err(|fault| {
        Failure::Unusable(format!("the default template does not render: {fault}"))
    })?;
    let mut faults: Vec<String> = messages.faults().iter().map(ToString::to_string).collect();
    faults.extend(rendered.fault.iter().map(ToString::to_string));
    Ok((rendered.text, faults))
}

fn command(argv: &[OsString], env: Env<'_>, api_base: &str) -> Result<Printed, Failure> {
    let unusable = |message: String| Failure::Unusable(message);
    let args =
        plan_args::parse(argv, &SPEC).map_err(|refused| unusable(refused.message().to_owned()))?;
    let repo = args.required("--repo");
    split_repo(repo).map_err(unusable)?;
    let issue: u64 = args.required("--issue").parse().map_err(|_| {
        unusable(format!(
            "--issue must be a positive decimal integer; {USAGE}"
        ))
    })?;
    let ruling = match args.required("--ruling") {
        "approved" => Ruling::Approved,
        "changes_requested" => Ruling::ChangesRequested,
        "rejected" => Ruling::Rejected,
        _ => {
            return Err(unusable(format!(
                "--ruling must be approved, changes_requested or rejected; {USAGE}"
            )));
        }
    };
    let answer = args
        .get("--answer")
        .map(|id| {
            id.parse::<u64>()
                .ok()
                .filter(|_| id.bytes().all(|c| c.is_ascii_digit()))
                .ok_or_else(|| unusable(format!("--answer must be a comment id; {USAGE}")))
        })
        .transpose()?;
    let read = |path: &str| {
        std::fs::read_to_string(path).map_err(|e| unusable(format!("cannot read {path}: {e}")))
    };
    let note = match (args.get("--command"), args.get("--note")) {
        (Some(_), Some(_)) => {
            return Err(unusable(format!(
                "give --command or --note, not both; {USAGE}"
            )));
        }
        (Some(path), None) => command_note(&read(path)?, ruling).map_err(unusable)?,
        (None, Some(text)) => text.to_owned(),
        (None, None) => String::new(),
    };
    let package = read(args.required("--package"))?;
    let Some(PackageRead::Current { kind, sha256 }) = command::package(&package) else {
        return Err(unusable(
            "--package is no approval package with a well-formed digest line".to_owned(),
        ));
    };
    let entries = match (bindings(&package), ruling) {
        (Ok(entries), Ruling::Approved) if entries.is_empty() => {
            return Err(unusable(
                "the approval package has no binding list, so it cannot be approved".to_owned(),
            ));
        }
        (Err(error), Ruling::Approved) => {
            return Err(unusable(format!(
                "the approval package's binding list does not read: {error}"
            )));
        }
        (Ok(entries), _) => entries,
        (Err(_), Ruling::ChangesRequested | Ruling::Rejected) => Vec::new(),
    };
    if ruling == Ruling::Approved {
        let token = read_token(env).map_err(unusable)?;
        runtime()
            .map_err(unusable)?
            .block_on(check(repo, issue, &entries, &token, api_base))?;
    }
    let facts = Facts {
        kind,
        ruling,
        answer,
        approver: Login(args.required("--approver").to_owned()),
        time: args.required("--time"),
        package_url: args.required("--package-url"),
        sha256: &sha256,
        entries: &entries,
        note: &note,
    };
    printed(&messages(args.get("--definitions")), |messages| {
        render(messages, &facts)
    })
}

/// The judged-80 record of the data `--data` names.
fn judged_command(argv: &[OsString]) -> Result<Printed, Failure> {
    let unusable = |message: String| Failure::Unusable(message);
    let args = plan_args::parse(argv, &JUDGED_SPEC)
        .map_err(|refused| unusable(refused.message().to_owned()))?;
    if args.required("--policy") != JUDGED_POLICY {
        return Err(unusable(format!(
            "--policy must be {JUDGED_POLICY}; {USAGE}"
        )));
    }
    let path = args.required("--data");
    let text =
        std::fs::read_to_string(path).map_err(|e| unusable(format!("cannot read {path}: {e}")))?;
    let data: JudgedData =
        serde_json::from_str(&text).map_err(|e| unusable(format!("{path} does not read: {e}")))?;
    let record = data.record().map_err(unusable)?;
    printed(&messages(args.get("--definitions")), |messages| {
        decision::judged_record(messages, &record)
    })
}

/// The data of a judged-80 record, as the judged skills write it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JudgedData {
    kind: String,
    keeper: String,
    time: String,
    package_url: String,
    sha256: String,
    confidence: String,
    assessment_url: String,
    #[serde(default)]
    shadow_url: Option<String>,
    exemption: bool,
}

impl JudgedData {
    /// The record the data gives, or why it is refused.
    fn record(&self) -> Result<JudgedRecord<'_>, String> {
        let kind = match self.kind.as_str() {
            "plan" => PackageKind::Plan,
            "decomposition" => PackageKind::Decomposition,
            _ => return Err("kind must be plan or decomposition".to_owned()),
        };
        for (key, value) in [
            ("keeper", &self.keeper),
            ("time", &self.time),
            ("confidence", &self.confidence),
        ] {
            one_line(key, value)?;
        }
        for (key, value) in [
            ("package_url", &self.package_url),
            ("assessment_url", &self.assessment_url),
        ] {
            url(key, value)?;
        }
        let digest = self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        if !digest {
            return Err("sha256 must be 64 lowercase hexadecimal characters".to_owned());
        }
        let shadow_url = match (kind, &self.shadow_url) {
            (PackageKind::Plan, Some(shadow)) => {
                url("shadow_url", shadow)?;
                Some(shadow.as_str())
            }
            (PackageKind::Plan, None) => {
                return Err("a plan's record needs shadow_url".to_owned());
            }
            (_, Some(_)) => return Err("only a plan's record has a shadow_url".to_owned()),
            (_, None) => None,
        };
        if self.exemption && kind != PackageKind::Plan {
            return Err("only a plan's record has an experimental exemption".to_owned());
        }
        Ok(JudgedRecord {
            kind,
            keeper: &self.keeper,
            time: &self.time,
            package_url: &self.package_url,
            sha256: &self.sha256,
            confidence: &self.confidence,
            assessment_url: &self.assessment_url,
            shadow_url,
            exemption: self.exemption,
        })
    }
}

/// `value` of `key`, refused when it is empty or not one line.
fn one_line(key: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.contains(['\n', '\r']) {
        Err(format!("{key} must be one line of text"))
    } else {
        Ok(())
    }
}

/// The URL `value` of `key`, refused when it is empty or holds white space.
fn url(key: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        Err(format!("{key} must be a URL without white space"))
    } else {
        Ok(())
    }
}

/// What a record is rendered from.
struct Facts<'a> {
    kind: PackageKind,
    ruling: Ruling,
    answer: Option<u64>,
    approver: Login,
    time: &'a str,
    package_url: &'a str,
    sha256: &'a str,
    entries: &'a [BindingEntry],
    note: &'a str,
}

fn render(messages: &Messages, facts: &Facts<'_>) -> Result<Rendered, RenderFault> {
    decision::record(
        messages,
        &Record {
            kind: facts.kind,
            ruling: facts.ruling,
            answer: facts.answer,
            approver: &facts.approver,
            time: facts.time,
            package_url: facts.package_url,
            sha256: facts.sha256,
            entries: facts.entries,
            note: facts.note,
        },
    )
}

/// The note of the command comment `body`, which must give the command of `ruling`.
fn command_note(body: &str, ruling: Ruling) -> Result<String, String> {
    let wanted = match ruling {
        Ruling::Approved => Command::Approve,
        Ruling::ChangesRequested => Command::Changes,
        Ruling::Rejected => Command::Reject,
    };
    match command::read(body) {
        Some(Reading::Command {
            command,
            target: None,
            note,
        }) if command == wanted => Ok(note),
        _ => Err(format!(
            "--command holds no `{}` command, which the ruling needs",
            wanted.word()
        )),
    }
}

/// Check 12 for every entry: read by number from `issue` of `repo`, canonical sha256 compared.
async fn check(
    repo: &str,
    issue: u64,
    entries: &[BindingEntry],
    token: &Token,
    api_base: &str,
) -> Result<(), Failure> {
    let (owner, name) = split_repo(repo).map_err(Failure::Unusable)?;
    let reads = reads(api_base, owner, name).map_err(Failure::Unusable)?;
    for entry in entries {
        let kind = entry.kind.as_str();
        let number = entry.number;
        let body = match reads.read_artifact(token, IssueNumber(issue), number).await {
            Ok(artefact) => artefact.body,
            Err(ReadError::NotFound { .. }) => {
                return Err(Failure::Mismatch(format!(
                    "the binding list's `{kind}` entry names artefact {number}, which the issue \
                     does not have"
                )));
            }
            Err(error) => {
                return Err(Failure::Unusable(format!(
                    "`{kind}` artefact {number} read: {error}"
                )));
            }
        };
        let actual = sha256_hex(canonical(&body).as_bytes());
        if actual != entry.sha256 {
            return Err(Failure::Mismatch(format!(
                "the `{kind}` artefact {number} has sha256 {actual}, not the {} its binding entry \
                 lists",
                entry.sha256
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_must_be_the_rulings() {
        assert_eq!(
            command_note("approve\n\nfine", Ruling::Approved),
            Ok("fine".to_owned())
        );
        assert_eq!(command_note("approve", Ruling::Approved), Ok(String::new()));
        assert!(command_note("approve", Ruling::Rejected).is_err());
        assert_eq!(
            command_note("changes\nSplit it.", Ruling::ChangesRequested),
            Ok("Split it.".to_owned())
        );
        assert!(command_note("reject", Ruling::ChangesRequested).is_err());
        assert!(command_note("changes", Ruling::Rejected).is_err());
        assert!(command_note("looks fine", Ruling::Approved).is_err());
    }
}
