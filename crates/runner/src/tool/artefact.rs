//! `mintswarm-runner tool artefact`: publishing a stage artefact on a tracker issue, a tracker
//! write with no Python counterpart, over `mintswarm_github`. Its contract is in
//! `.mintswarm/dogfood/README.md`.
//!
//! - `publish --repo OWNER/NAME --issue N --name NAME --file PATH` publishes the UTF-8 text of
//!   PATH as the artefact named NAME on issue N: it updates the one artefact with that name in
//!   place, or creates it when there is none, and prints the artefact's URL.
//!
//! The arguments and the file are checked first, then the token is read from `MSW_TOKEN`, a
//! short-lived one of the runner App with `issues` write; an empty one is no token, and the tool
//! never mints one. Nothing is sent before all of these pass. It exits 0 once the artefact is
//! published, and 2, with one `artefact: ` line on stderr, on a usage error, an unreadable file,
//! a missing token, a name GitHub refuses or that two artefacts carry, or any GitHub or transport
//! failure. It has no verdict, so it never exits 1, and it runs no subprocess.
//!
//! The URL is read back from the issue's artefact list, never from the create reply, whose shape
//! is unverified. The read's issue kinds, trusted logins and bot login are fixed, since listing
//! artefacts uses none of them.

use std::ffi::OsString;
use std::io::Write;
use std::sync::Arc;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::{Clock, ContentLimiter, IssueWrites, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::py::repr_str;

use super::plan_args::{self, Spec};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool artefact publish --repo OWNER/NAME --issue N --name NAME --file PATH";

/// The flags `publish` takes, every one required, and its `--issue` a positive decimal integer.
const SPEC: Spec = Spec {
    required: &["--repo", "--issue", "--name", "--file"],
    optional: &[],
    usage: USAGE,
    issue: true,
};

/// Runs `tool artefact` with the arguments after it, reading the environment through `env` and
/// sending to the API at `api_base`.
pub fn run(
    argv: &[OsString],
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match publish_command(argv, env, api_base) {
        Ok(url) => {
            let _ = writeln!(stdout, "{url}");
            Ok(Verdict::Clean)
        }
        Err(message) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "artefact: {unusable}");
            Err(unusable)
        }
    }
}

fn publish_command(argv: &[OsString], env: Env<'_>, api_base: &str) -> Result<String, String> {
    let Some((command, rest)) = argv.split_first() else {
        return Err(USAGE.to_owned());
    };
    match command.to_str() {
        Some("publish") => {}
        Some(_) => return Err(USAGE.to_owned()),
        None => return Err(format!("arguments must be UTF-8; {USAGE}")),
    }
    let args = plan_args::parse(rest, &SPEC).map_err(|unusable| unusable.message().to_owned())?;
    let repo = args.required("--repo");
    let name = args.required("--name");
    let file = args.required("--file");
    split_repo(repo)?;
    let issue = issue_number(args.required("--issue"))?;
    let body = std::fs::read_to_string(file).map_err(|e| format!("cannot read {file}: {e}"))?;
    let token = read_token(env)?;
    runtime()?.block_on(publish(repo, issue, name, &body, token, api_base))
}

/// `--issue`, which [`plan_args::parse`] has checked is `[1-9][0-9]*`, as a number; one too large
/// for a `u64` gets the same refusal.
fn issue_number(text: &str) -> Result<IssueNumber, String> {
    text.parse().map(IssueNumber).map_err(|_| {
        format!(
            "--issue must be a positive decimal integer: {}",
            repr_str(text)
        )
    })
}

/// Publishes `body` as the artefact named `name` on `issue` of `repo` (`OWNER/NAME`), on the API
/// at `api_base`, and returns its URL from the issue's artefact list.
pub async fn publish(
    repo: &str,
    issue: IssueNumber,
    name: &str,
    body: &str,
    token: Token,
    api_base: &str,
) -> Result<String, String> {
    let number = issue.0;
    let (owner, repo_name) = split_repo(repo)?;
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let writes =
        IssueWrites::new(api_base, owner, repo_name, limiter).map_err(|e| e.to_string())?;
    writes
        .create_or_update_artifact(&token, IssueNumber(number), name, body)
        .await
        .map_err(|e| e.to_string())?;
    let listed = reads(api_base, owner, repo_name)?
        .list_artifacts(&token, IssueNumber(number))
        .await
        .map_err(|e| e.to_string())?;
    let mut named = listed.into_iter().filter(|artefact| artefact.name == name);
    match (named.next(), named.next()) {
        (Some(artefact), None) => Ok(artefact.url),
        (None, _) => Err(format!(
            "issue {}'s artefact list has no artefact named {name:?} after publishing",
            number
        )),
        (Some(_), Some(_)) => Err(format!(
            "issue {} has more than one artefact named {name:?}",
            number
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mintswarm_rules::exit::code;

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn refusal(args: &[&str]) -> String {
        plan_args::parse(&argv(args), &SPEC)
            .expect_err("the arguments are refused")
            .message()
            .to_owned()
    }

    #[test]
    fn every_flag_is_required_once() {
        let full = [
            "--repo", "a/b", "--issue", "3", "--name", "plan", "--file", "p.md",
        ];
        let args = plan_args::parse(&argv(&full), &SPEC).expect("usable arguments");
        assert_eq!(
            ["--repo", "--issue", "--name", "--file"].map(|flag| args.get(flag)),
            [Some("a/b"), Some("3"), Some("plan"), Some("p.md")]
        );
        assert!(refusal(&full[2..]).starts_with("missing --repo;"));
        let twice: Vec<&str> = full.iter().copied().chain(["--name", "x"]).collect();
        assert!(refusal(&twice).starts_with("--name given twice"));
        assert!(refusal(&["--repo", "--issue"]).starts_with("--repo needs"));
        assert!(refusal(&["--extra", "x"]).starts_with("unknown argument"));
    }

    #[test]
    fn the_issue_is_a_positive_decimal_integer() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("p.md");
        std::fs::write(&file, "plan").expect("the file is written");
        let file = file.to_str().expect("a UTF-8 path");
        let outcome = |issue: &str| {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            let argv = argv(&[
                "publish", "--repo", "a/b", "--issue", issue, "--name", "plan", "--file", file,
            ]);
            let outcome = run(
                &argv,
                &|_| None,
                "http://127.0.0.1:9",
                &mut stdout,
                &mut stderr,
            );
            assert_eq!(code(&outcome), 2, "{issue:?}");
            assert!(stdout.is_empty(), "{issue:?}");
            String::from_utf8(stderr).expect("UTF-8 stderr")
        };
        for bad in ["0", "034", "-3", "3a", "٣"] {
            assert!(
                outcome(bad).starts_with("artefact: --issue must be a positive decimal integer"),
                "{bad:?}"
            );
        }
        assert!(outcome("").starts_with("artefact: --issue needs a value"));
        assert_eq!(
            outcome("99999999999999999999999"),
            "artefact: --issue must be a positive decimal integer: '99999999999999999999999'\n"
        );
        assert!(outcome("941").starts_with("artefact: MSW_TOKEN"));
    }
}
