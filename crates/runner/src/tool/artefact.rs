//! `mintswarm-runner tool artefact`: the one verifying publisher of stage artefacts on a tracker
//! issue, a tracker write with no Python counterpart, over `mintswarm_github`. Its contract is in
//! `.mintswarm/dogfood/README.md`.
//!
//! - `publish --repo OWNER/NAME --issue N --result PATH` publishes a saved output. PATH ends in
//!   `.result.json` and holds a result record with exactly one output; the body is the bytes of
//!   the `.md` beside it, sent unchanged, and their sha256 must equal the output's.
//! - `publish --repo OWNER/NAME --issue N --kind KIND --file PATH` publishes an output no saver
//!   records: the body is the canonical form of PATH's text, and its sha256 is the one bound.
//! - `state --repo OWNER/NAME --issue N --file PATH` creates or updates, in place, the issue's
//!   [`PIPELINE_STATE`] artefact with PATH's text, and prints its URL.
//!
//! **Names and rounds.** A published artefact is named by
//! [`mintswarm_rules::render::artefact::name`], the rule `tool artefact-name` prints, with its
//! round counted per issue and kind. The issue's artefacts are listed once and every name from
//! round 1 to the list's length + 1 is rendered. An artefact under one of those names whose body
//! has the bound canonical sha256 is reused, with no write; otherwise the artefact is created
//! under the first name no artefact carries. An artefact is never overwritten.
//!
//! **Read-back.** A created artefact is found again in the issue's list, for its number and URL,
//! and read by number; the canonical sha256 of GitHub's body must equal the bound one. Then one
//! binding line goes to stdout, `<kind> <sha256> <number> <html_url>`, and the tool exits 0. On a
//! mismatch it exits 1 with one `artefact: ` line naming both digests and the number, and
//! nothing on stdout.
//!
//! The arguments and the files are checked first, then the token is read from `MSW_TOKEN`; an
//! empty one is no token, and the tool never mints one. Nothing is sent before all of these pass.
//! Exit 2, with one `artefact: ` line on stderr, is a usage error, an unreadable or inconsistent
//! record or file, a missing token, two artefacts under one candidate name, or any GitHub or
//! transport failure. It runs no subprocess.

use std::ffi::OsString;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::ArtifactSummary;
use mintswarm_github::{Clock, ContentLimiter, GitHubReads, IssueWrites, Token};
use mintswarm_proto::frontmatter::artefact_kind;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::output::{canonical, read_record};
use mintswarm_rules::py::repr_str;
use mintswarm_rules::render::artefact::name;

use super::artefact_name::kind_named;
use super::plan_args::{self, Spec};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool artefact publish --repo OWNER/NAME --issue N (--result PATH | --kind KIND --file PATH) | mintswarm-runner tool artefact state --repo OWNER/NAME --issue N --file PATH";

/// The name of the issue's status document.
///
/// The one artefact name not rendered from a kind: the pipeline state is a status document
/// updated in place, not a saved stage output, and has no artefact kind, so it is exempt from
/// the rendered names of `tool artefact-name` (#863, plan question q1).
pub const PIPELINE_STATE: &str = "Pipeline state";

/// The suffix of a result record.
const RECORD_SUFFIX: &str = ".result.json";

/// The flags `publish` takes.
const PUBLISH: Spec = Spec {
    required: &["--repo", "--issue"],
    optional: &["--result", "--kind", "--file"],
    usage: USAGE,
    issue: true,
};

/// The flags `state` takes.
const STATE: Spec = Spec {
    required: &["--repo", "--issue", "--file"],
    optional: &[],
    usage: USAGE,
    issue: true,
};

/// Where a published body comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A saved output's result record; the body is the `.md` beside it.
    Record(PathBuf),
    /// An output no saver records, with its kind given; the body is its file's canonical form.
    Kind(ArtefactKind, PathBuf),
}

/// What a publish binds: the kind, the canonical sha256, the artefact's number on its issue and
/// its URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub kind: ArtefactKind,
    pub sha256: String,
    pub number: u64,
    pub url: String,
}

impl fmt::Display for Binding {
    /// The binding line, `<kind> <sha256> <number> <html_url>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} {}",
            self.kind.as_str(),
            self.sha256,
            self.number,
            self.url
        )
    }
}

/// Why a publish printed no binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Nothing usable: arguments, files, token, or GitHub. Exit 2.
    Unusable(String),
    /// The artefact was created, but GitHub's body does not have the bound sha256. Exit 1.
    Mismatch(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Unusable(message) | Failure::Mismatch(message) => f.write_str(message),
        }
    }
}

/// A body ready to send, with its kind and the sha256 it binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub kind: ArtefactKind,
    pub body: String,
    pub sha256: String,
}

/// Runs `tool artefact` with the arguments after it, reading the environment through `env` and
/// sending to the API at `api_base`.
pub fn run(
    argv: &[OsString],
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match command(argv, env, api_base) {
        Ok(line) => {
            let _ = writeln!(stdout, "{line}");
            Ok(Verdict::Clean)
        }
        Err(Failure::Mismatch(message)) => {
            let _ = writeln!(stderr, "artefact: {message}");
            Ok(Verdict::Hit)
        }
        Err(Failure::Unusable(message)) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "artefact: {unusable}");
            Err(unusable)
        }
    }
}

fn command(argv: &[OsString], env: Env<'_>, api_base: &str) -> Result<String, Failure> {
    let unusable = |message: String| Failure::Unusable(message);
    let Some((command, rest)) = argv.split_first() else {
        return Err(unusable(USAGE.to_owned()));
    };
    let state = match command.to_str() {
        Some("publish") => false,
        Some("state") => true,
        Some(_) => return Err(unusable(USAGE.to_owned())),
        None => return Err(unusable(format!("arguments must be UTF-8; {USAGE}"))),
    };
    let spec = if state { &STATE } else { &PUBLISH };
    let args =
        plan_args::parse(rest, spec).map_err(|refused| unusable(refused.message().to_owned()))?;
    let repo = args.required("--repo");
    split_repo(repo).map_err(unusable)?;
    let issue = issue_number(args.required("--issue")).map_err(unusable)?;
    if state {
        let file = args.required("--file");
        let body = std::fs::read_to_string(file)
            .map_err(|e| unusable(format!("cannot read {file}: {e}")))?;
        let token = read_token(env).map_err(unusable)?;
        return runtime()
            .map_err(unusable)?
            .block_on(publish_state(repo, issue, &body, token, api_base))
            .map_err(unusable);
    }
    let source =
        source(args.get("--result"), args.get("--kind"), args.get("--file")).map_err(unusable)?;
    let prepared = prepare(&source).map_err(unusable)?;
    let token = read_token(env).map_err(unusable)?;
    let binding = runtime()
        .map_err(unusable)?
        .block_on(publish_prepared(repo, issue, &prepared, token, api_base))?;
    Ok(binding.to_string())
}

/// The source the `publish` flags name: `--result` alone, or `--kind` with `--file`.
fn source(result: Option<&str>, kind: Option<&str>, file: Option<&str>) -> Result<Source, String> {
    match (result, kind, file) {
        (Some(result), None, None) => Ok(Source::Record(PathBuf::from(result))),
        (None, Some(kind), Some(file)) => Ok(Source::Kind(kind_named(kind)?, PathBuf::from(file))),
        _ => Err(format!(
            "give --result alone, or --kind with --file; {USAGE}"
        )),
    }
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

/// The body `source` names, its kind and the sha256 it binds, checked before any request.
pub fn prepare(source: &Source) -> Result<Prepared, String> {
    match source {
        Source::Record(record) => prepare_record(record),
        Source::Kind(kind, file) => {
            let shown = file.display();
            let text =
                std::fs::read_to_string(file).map_err(|e| format!("cannot read {shown}: {e}"))?;
            let body = canonical(&text);
            Ok(Prepared {
                kind: *kind,
                sha256: sha256_hex(body.as_bytes()),
                body,
            })
        }
    }
}

fn prepare_record(record: &Path) -> Result<Prepared, String> {
    let shown = record.display().to_string();
    let document = shown
        .strip_suffix(RECORD_SUFFIX)
        .filter(|stem| !stem.is_empty() && !stem.ends_with('/'))
        .map(|stem| PathBuf::from(format!("{stem}.md")))
        .ok_or_else(|| format!("{shown} is not a result record: it must end in {RECORD_SUFFIX}"))?;
    let text = std::fs::read_to_string(record).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let outcome = read_record(&text).map_err(|e| format!("{shown} is not a result record: {e}"))?;
    let [output] = outcome.outputs.as_slice() else {
        return Err(format!(
            "{shown} lists {} outputs; a published record lists exactly one",
            outcome.outputs.len()
        ));
    };
    let saved = document.display();
    let bytes = std::fs::read(&document).map_err(|e| format!("cannot read {saved}: {e}"))?;
    let sha256 = sha256_hex(&bytes);
    if sha256 != output.sha256 {
        return Err(format!(
            "{saved} has sha256 {sha256}, but {shown} records {}",
            output.sha256
        ));
    }
    let body = String::from_utf8(bytes).map_err(|_| format!("{saved} is not UTF-8"))?;
    let kind = artefact_kind(output.kind)
        .ok_or_else(|| format!("{shown} is not a result record: its output has no kind"))?;
    Ok(Prepared { kind, body, sha256 })
}

/// Whether `body`'s canonical form has the sha256 `sha256`.
pub fn canonical_matches(body: &str, sha256: &str) -> bool {
    sha256_hex(canonical(body).as_bytes()) == sha256
}

/// Publishes what `source` names on `issue` of `repo` (`OWNER/NAME`), on the API at `api_base`,
/// and returns its binding: the composites' entry, with the same checks as `publish`.
pub async fn publish_saved(
    repo: &str,
    issue: IssueNumber,
    source: &Source,
    token: Token,
    api_base: &str,
) -> Result<Binding, Failure> {
    let prepared = prepare(source).map_err(Failure::Unusable)?;
    publish_prepared(repo, issue, &prepared, token, api_base).await
}

/// Publishes `prepared` on `issue` of `repo` under its rendered name, as the module doc says.
pub async fn publish_prepared(
    repo: &str,
    issue: IssueNumber,
    prepared: &Prepared,
    token: Token,
    api_base: &str,
) -> Result<Binding, Failure> {
    let unusable = Failure::Unusable;
    let (owner, repo_name) = split_repo(repo).map_err(unusable)?;
    let reads = reads(api_base, owner, repo_name).map_err(unusable)?;
    let listed = list(&reads, &token, &issue).await?;
    let kind = prepared.kind;
    let bind = |summary: &ArtifactSummary| Binding {
        kind,
        sha256: prepared.sha256.clone(),
        number: summary.number,
        url: summary.url.clone(),
    };
    let mut free = None;
    let mut taken = Vec::new();
    for round in 1..=listed.len() + 1 {
        let round = u32::try_from(round)
            .map_err(|_| unusable(format!("issue {} lists too many artefacts", issue.0)))?;
        let candidate = name(kind, &issue, round);
        let mut named = listed.iter().filter(|summary| summary.name == candidate);
        match (named.next(), named.next()) {
            (None, _) => {
                free.get_or_insert(candidate);
            }
            (Some(summary), None) => taken.push(summary),
            (Some(_), Some(_)) => {
                return Err(unusable(format!(
                    "issue {} has more than one artefact named {candidate:?}",
                    issue.0
                )));
            }
        }
    }
    for summary in taken {
        let body = read(&reads, &token, &issue, summary.number).await?;
        if canonical_matches(&body, &prepared.sha256) {
            return Ok(bind(summary));
        }
    }
    let Some(free) = free else {
        return Err(unusable(format!(
            "issue {} has no free name for a {} artefact",
            issue.0,
            kind.as_str()
        )));
    };
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let writes = IssueWrites::new(api_base, owner, repo_name, limiter)
        .map_err(|e| unusable(e.to_string()))?;
    writes
        .create_artifact(&token, IssueNumber(issue.0), &free, &prepared.body)
        .await
        .map_err(|e| unusable(e.to_string()))?;
    let summary = named_once(&list(&reads, &token, &issue).await?, &free, &issue)?;
    let body = read(&reads, &token, &issue, summary.number).await?;
    let found = sha256_hex(canonical(&body).as_bytes());
    if found != prepared.sha256 {
        return Err(Failure::Mismatch(format!(
            "artefact {} ({free:?}) on issue {} reads back with canonical sha256 {found}, not the bound {}",
            summary.number, issue.0, prepared.sha256
        )));
    }
    Ok(bind(&summary))
}

/// Creates or updates, in place, the issue's [`PIPELINE_STATE`] artefact with `body`, and returns
/// its URL from the issue's artefact list.
pub async fn publish_state(
    repo: &str,
    issue: IssueNumber,
    body: &str,
    token: Token,
    api_base: &str,
) -> Result<String, String> {
    let (owner, repo_name) = split_repo(repo)?;
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let writes =
        IssueWrites::new(api_base, owner, repo_name, limiter).map_err(|e| e.to_string())?;
    writes
        .create_or_update_artifact(&token, IssueNumber(issue.0), PIPELINE_STATE, body)
        .await
        .map_err(|e| e.to_string())?;
    let reads = reads(api_base, owner, repo_name)?;
    let listed = list(&reads, &token, &issue)
        .await
        .map_err(|e| e.to_string())?;
    named_once(&listed, PIPELINE_STATE, &issue)
        .map(|summary| summary.url)
        .map_err(|e| e.to_string())
}

async fn list(
    reads: &GitHubReads,
    token: &Token,
    issue: &IssueNumber,
) -> Result<Vec<ArtifactSummary>, Failure> {
    reads
        .list_artifacts(token, IssueNumber(issue.0))
        .await
        .map_err(|e| Failure::Unusable(e.to_string()))
}

async fn read(
    reads: &GitHubReads,
    token: &Token,
    issue: &IssueNumber,
    number: u64,
) -> Result<String, Failure> {
    reads
        .read_artifact(token, IssueNumber(issue.0), number)
        .await
        .map(|artefact| artefact.body)
        .map_err(|e| Failure::Unusable(e.to_string()))
}

/// The one artefact named `wanted` in `listed`.
fn named_once(
    listed: &[ArtifactSummary],
    wanted: &str,
    issue: &IssueNumber,
) -> Result<ArtifactSummary, Failure> {
    let mut named = listed.iter().filter(|summary| summary.name == wanted);
    match (named.next(), named.next()) {
        (Some(summary), None) => Ok(summary.clone()),
        (None, _) => Err(Failure::Unusable(format!(
            "issue {}'s artefact list has no artefact named {wanted:?} after publishing",
            issue.0
        ))),
        (Some(_), Some(_)) => Err(Failure::Unusable(format!(
            "issue {} has more than one artefact named {wanted:?}",
            issue.0
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mintswarm_rules::exit::code;

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// Runs the tool with no token and an unreachable API: what it refuses offline.
    fn offline(args: &[&str]) -> (u8, String, String) {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let outcome = run(
            &argv(args),
            &|_| None,
            "http://127.0.0.1:9",
            &mut stdout,
            &mut stderr,
        );
        (
            code(&outcome),
            String::from_utf8(stdout).expect("UTF-8 stdout"),
            String::from_utf8(stderr).expect("UTF-8 stderr"),
        )
    }

    fn refused(args: &[&str]) -> String {
        let (code, stdout, stderr) = offline(args);
        assert_eq!(code, 2, "{args:?}");
        assert!(stdout.is_empty(), "{args:?}");
        assert!(stderr.starts_with("artefact: "), "{args:?}: {stderr}");
        stderr
    }

    /// A saved document and its record in `dir`, the record listing `outputs` outputs with the
    /// sha256 `sha` (the document's own when `None`).
    fn saved(dir: &Path, document: &str, outputs: usize, sha: Option<&str>) -> PathBuf {
        let md = dir.join("plan.md");
        std::fs::write(&md, document).expect("the document is written");
        let sha = sha.map_or_else(|| sha256_hex(document.as_bytes()), str::to_owned);
        let output = serde_json::json!({ "kind": "plan", "path": "plan.md", "sha256": sha });
        let record = serde_json::json!({
            "status": "complete",
            "artefact": "plan",
            "round": 1,
            "outputs": vec![output; outputs],
            "questions": [],
            "reason": "",
            "commit": null,
            "pr_title": null,
        });
        let path = dir.join("plan.result.json");
        std::fs::write(&path, record.to_string()).expect("the record is written");
        path
    }

    #[test]
    fn the_flags_name_one_source() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("x.md");
        std::fs::write(&file, "x").expect("written");
        let file = file.to_str().expect("UTF-8");
        let base = ["publish", "--repo", "a/b", "--issue", "3"];
        let with = |extra: &[&str]| -> Vec<String> {
            base.iter().chain(extra).map(|s| (*s).to_owned()).collect()
        };
        for extra in [
            &[][..],
            &["--file", file],
            &["--kind", "plan"],
            &[
                "--result",
                "r.result.json",
                "--kind",
                "plan",
                "--file",
                file,
            ],
            &["--result", "r.result.json", "--file", file],
            &["--name", "Handoff", "--file", file],
            &["--kind", "nonsense", "--file", file],
        ] {
            let args = with(extra);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            refused(&args);
        }
        assert!(refused(&["show"]).starts_with("artefact: usage:"));
        assert!(refused(&[]).starts_with("artefact: usage:"));
        assert!(refused(&["state", "--repo", "a/b", "--issue", "3"]).contains("missing --file"));
        // a usable call reaches the token
        assert!(
            refused(
                &with(&["--kind", "plan", "--file", file])
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
            )
            .contains("MSW_TOKEN")
        );
        assert!(
            refused(&["state", "--repo", "a/b", "--issue", "3", "--file", file])
                .contains("MSW_TOKEN")
        );
    }

    #[test]
    fn the_issue_is_a_positive_decimal_integer() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("p.md");
        std::fs::write(&file, "plan").expect("the file is written");
        let file = file.to_str().expect("a UTF-8 path");
        let outcome = |issue: &str| {
            refused(&[
                "publish", "--repo", "a/b", "--issue", issue, "--kind", "plan", "--file", file,
            ])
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

    #[test]
    fn a_record_is_checked_before_any_request() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let document = "---\nartefact: plan\n---\n# Plan\n";
        let good = saved(dir.path(), document, 1, None);
        let prepared = prepare(&Source::Record(good.clone())).expect("a usable record");
        assert_eq!(prepared.kind, ArtefactKind::Plan);
        assert_eq!(prepared.body, document);
        assert_eq!(prepared.sha256, sha256_hex(document.as_bytes()));

        let wrong_suffix = dir.path().join("plan.json");
        std::fs::copy(&good, &wrong_suffix).expect("copied");
        assert!(prepare(&Source::Record(wrong_suffix)).is_err());
        let two = tempfile::tempdir().expect("a temporary directory");
        assert!(prepare(&Source::Record(saved(two.path(), document, 2, None))).is_err());
        let none = tempfile::tempdir().expect("a temporary directory");
        assert!(prepare(&Source::Record(saved(none.path(), document, 0, None))).is_err());
        let other = tempfile::tempdir().expect("a temporary directory");
        let mismatched = saved(other.path(), document, 1, Some(&"0".repeat(64)));
        assert!(prepare(&Source::Record(mismatched.clone())).is_err());
        let shown = mismatched.to_str().expect("UTF-8").to_owned();
        let stderr = refused(&[
            "publish", "--repo", "a/b", "--issue", "3", "--result", &shown,
        ]);
        assert!(!stderr.contains("MSW_TOKEN"), "{stderr}");
        let not_json = dir.path().join("bad.result.json");
        std::fs::write(&not_json, "{").expect("written");
        assert!(prepare(&Source::Record(not_json)).is_err());
    }

    #[test]
    fn an_explicit_kind_sends_the_canonical_form() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("decision.json");
        std::fs::write(&file, "{\"a\": 1}\r\n\r\n").expect("written");
        let prepared = prepare(&Source::Kind(ArtefactKind::Decision, file)).expect("a usable file");
        assert_eq!(prepared.body, "{\"a\": 1}\n");
        assert_eq!(prepared.sha256, sha256_hex(b"{\"a\": 1}\n"));
        assert_eq!(prepared.kind, ArtefactKind::Decision);
    }

    #[test]
    fn the_comparison_is_over_the_canonical_form() {
        let sha = sha256_hex(b"# Plan\n\nText.\n");
        assert!(canonical_matches("# Plan\n\nText.\n", &sha));
        assert!(canonical_matches("# Plan\r\n\r\nText.\r\n", &sha));
        assert!(canonical_matches("# Plan\n\nText.", &sha));
        assert!(!canonical_matches("# Plan\n\nOther.\n", &sha));
    }

    #[test]
    fn the_binding_line_has_four_fields() {
        let binding = Binding {
            kind: ArtefactKind::Handoff,
            sha256: "ab".to_owned(),
            number: 3,
            url: "https://example.invalid/3".to_owned(),
        };
        assert_eq!(
            binding.to_string(),
            "handoff ab 3 https://example.invalid/3"
        );
    }
}
