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
use mintswarm_domain::tracker::Login;
use mintswarm_github::{Clock, ContentLimiter, GitHubReads, IssueWrites, Kinds, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::run_gates::Env;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool artefact publish --repo OWNER/NAME --issue N --name NAME --file PATH";

/// The flags `publish` takes, every one required.
const FLAGS: [&str; 4] = ["--repo", "--issue", "--name", "--file"];

/// The variable the token is read from.
pub const TOKEN_VAR: &str = "MSW_TOKEN";

/// The bot login the reads are built with; listing artefacts never reads it.
const UNUSED_BOT: &str = "mintswarm-runner-tool";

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
    let args: Vec<&str> = argv
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<_>>()
        .ok_or_else(|| format!("arguments must be UTF-8; {USAGE}"))?;
    let ["publish", rest @ ..] = args.as_slice() else {
        return Err(USAGE.to_owned());
    };
    let values = flags(rest)?;
    let [repo, issue, name, file] = values;
    split_repo(repo)?;
    let issue = issue_number(issue)?;
    let body = std::fs::read_to_string(file).map_err(|e| format!("cannot read {file}: {e}"))?;
    let token = read_token(env)?;
    runtime()?.block_on(publish(repo, issue, name, &body, token, api_base))
}

/// The values of [`FLAGS`], in their order: each given once as `--flag value`, with a value that
/// is neither empty nor a flag name, and none unknown or missing.
fn flags<'a>(args: &[&'a str]) -> Result<[&'a str; 4], String> {
    let mut values: [Option<&'a str>; 4] = [None; 4];
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let at = FLAGS
            .iter()
            .position(|known| known == flag)
            .ok_or_else(|| format!("unknown argument {flag:?}; {USAGE}"))?;
        if values[at].is_some() {
            return Err(format!("{flag} given twice; {USAGE}"));
        }
        match rest.next() {
            Some(value) if !value.is_empty() && !FLAGS.contains(value) => values[at] = Some(value),
            _ => return Err(format!("{flag} needs a value; {USAGE}")),
        }
    }
    let missing: Vec<&str> = FLAGS
        .iter()
        .zip(values)
        .filter(|(_, value)| value.is_none())
        .map(|(flag, _)| *flag)
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing {}; {USAGE}", missing.join(", ")));
    }
    Ok(values.map(|value| value.unwrap_or_default()))
}

/// `--issue` as a positive decimal integer.
fn issue_number(text: &str) -> Result<IssueNumber, String> {
    let refused = || format!("--issue must be a positive decimal integer: {text:?}");
    if !text.starts_with(|c: char| matches!(c, '1'..='9'))
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(refused());
    }
    text.parse().map(IssueNumber).map_err(|_| refused())
}

/// `OWNER/NAME` as its owner and name.
pub(crate) fn split_repo(repo: &str) -> Result<(&str, &str), String> {
    repo.split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| "--repo must be OWNER/NAME".to_owned())
}

/// The token in [`TOKEN_VAR`]; an empty or absent one is an error naming the variable.
pub(crate) fn read_token(env: Env<'_>) -> Result<Token, String> {
    env(TOKEN_VAR)
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
        .map(|value| Token::new(value, 0))
        .ok_or_else(|| {
            format!("{TOKEN_VAR} holds no token: the runner requests one before it writes")
        })
}

/// A current-thread runtime for one tool run.
pub(crate) fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))
}

/// The reads a tracker write needs, of `owner/name` on `api_base`, with fixed issue kinds,
/// trusted logins and bot login, which neither tool's reads use.
pub(crate) fn reads(api_base: &str, owner: &str, name: &str) -> Result<GitHubReads, String> {
    GitHubReads::new(
        api_base,
        owner,
        name,
        Kinds::issue_types([]),
        Vec::new(),
        Login(UNUSED_BOT.to_owned()),
    )
    .map_err(|e| e.to_string())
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

    #[test]
    fn every_flag_is_required_once() {
        let full = [
            "--repo", "a/b", "--issue", "3", "--name", "plan", "--file", "p.md",
        ];
        assert_eq!(flags(&full), Ok(["a/b", "3", "plan", "p.md"]));
        assert!(flags(&full[2..]).is_err_and(|e| e.starts_with("missing --repo;")));
        let twice: Vec<&str> = full.iter().copied().chain(["--name", "x"]).collect();
        assert!(flags(&twice).is_err_and(|e| e.starts_with("--name given twice")));
        assert!(flags(&["--repo", "--issue"]).is_err_and(|e| e.starts_with("--repo needs")));
        assert!(flags(&["--extra", "x"]).is_err_and(|e| e.starts_with("unknown argument")));
    }

    #[test]
    fn the_issue_is_a_positive_decimal_integer() {
        assert_eq!(issue_number("941"), Ok(IssueNumber(941)));
        for bad in ["0", "034", "-3", "3a", "", "٣"] {
            assert!(issue_number(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_repo_is_owner_slash_name() {
        assert_eq!(split_repo("acme/w"), Ok(("acme", "w")));
        for bad in ["acme", "/w", "acme/", "a/b/c"] {
            assert!(split_repo(bad).is_err(), "{bad}");
        }
    }
}
