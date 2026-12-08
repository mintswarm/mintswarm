//! `mintswarm-runner tool approval-record`: the keeper's approval or rejection record for the
//! session to post, rendered by [`mintswarm_rules::render::decision::record`], the function the
//! plane posts its records with, so the same package and approval facts give the same bytes. Its
//! contract is in `.mintswarm/dogfood/README.md`.
//!
//! - `--package PATH` holds the approval package's body, `--package-url URL` its comment's URL;
//!   the package must have a well-formed digest line. Its binding list, as
//!   [`mintswarm_rules::command::bindings`] reads it, is repeated in the record.
//! - `--ruling approved|rejected`, `--approver LOGIN` and `--time TIME` are the decision's facts.
//! - `--answer ID` is the command comment the record answers; without it the record answers no
//!   command, as one for an approval given in the session.
//! - `--command PATH` holds the command comment's body: the note is the one
//!   [`mintswarm_rules::command::read`] gives, blank for a bare `approve`, and the command must
//!   be the ruling's (`approve` for `approved`, a `reject` naming no target for `rejected`). `--note TEXT` gives the
//!   note as is instead. With neither, the note is blank.
//!
//! For `approved`, the package must have a binding list that reads (check 11), and each entry is
//! read by its number from the issue with `MSW_TOKEN` and its canonical sha256 compared with the
//! entry's (check 12), as the plane checks it; the tool stores nothing. A mismatch, or a listed
//! number with no artefact on the issue, exits 1 with one `approval-record: ` line on stderr and
//! nothing on stdout. A `rejected` ruling reads nothing and needs no token.
//!
//! On success the record goes to stdout exactly as rendered, and the tool exits 0. Exit 2, with
//! one `approval-record: ` line, is a usage error, an unreadable file, a package that is no
//! current approval package or has no usable list for an approval, a command that is not the
//! ruling's, a missing token, or any other GitHub or transport failure. It runs no subprocess.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{ReadError, Token};
use mintswarm_rules::command::{
    self, BindingEntry, Command, PackageKind, PackageRead, Reading, bindings,
};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{self, Record, Ruling};

use super::plan_args::{self, Spec};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool approval-record --repo OWNER/NAME --issue N --package PATH --package-url URL --ruling approved|rejected --approver LOGIN --time TIME [--answer ID] [--command PATH | --note TEXT]";

/// The flags the tool takes.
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
    optional: &["--answer", "--command", "--note"],
    usage: USAGE,
    issue: true,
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
    match command(argv, env, api_base) {
        Ok(record) => {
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

fn command(argv: &[OsString], env: Env<'_>, api_base: &str) -> Result<String, Failure> {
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
        "rejected" => Ruling::Rejected,
        _ => {
            return Err(unusable(format!(
                "--ruling must be approved or rejected; {USAGE}"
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
        (Err(_), Ruling::Rejected) => Vec::new(),
    };
    if ruling == Ruling::Approved {
        let token = read_token(env).map_err(unusable)?;
        runtime()
            .map_err(unusable)?
            .block_on(check(repo, issue, &entries, &token, api_base))?;
    }
    Ok(render(&Facts {
        kind,
        ruling,
        answer,
        approver: Login(args.required("--approver").to_owned()),
        time: args.required("--time"),
        package_url: args.required("--package-url"),
        sha256: &sha256,
        entries: &entries,
        note: &note,
    }))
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

fn render(facts: &Facts<'_>) -> String {
    decision::record(&Record {
        kind: facts.kind,
        ruling: facts.ruling,
        answer: facts.answer,
        approver: &facts.approver,
        time: facts.time,
        package_url: facts.package_url,
        sha256: facts.sha256,
        entries: facts.entries,
        note: facts.note,
    })
}

/// The note of the command comment `body`, which must give the command of `ruling`.
fn command_note(body: &str, ruling: Ruling) -> Result<String, String> {
    let wanted = match ruling {
        Ruling::Approved => Command::Approve,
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
        assert!(command_note("looks fine", Ruling::Approved).is_err());
    }
}
