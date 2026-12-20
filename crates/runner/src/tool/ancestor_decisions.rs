//! `mintswarm-runner tool ancestor-decisions`: the maintainer decisions recorded on an issue's
//! ancestors, written to `.mintswarm/job/inputs/ancestors.md` for the stages that judge its
//! criteria. `fetch` saves the GitHub responses and `assemble` writes the file from them. It is
//! the port of `github/ancestor-decisions.py`, both halves, and is checked by `rust-test`.
//!
//! `fetch --repo OWNER/NAME --issue N [--out DIR]` reads GitHub through
//! [`mintswarm_github::GitHubReads`] and only reads: GETs, and one read-only GraphQL query per
//! ancestor: of the parent, the nearest, its title and body with the history intake trust judges
//! them by, and of each further one the time of the body's last edit. DIR defaults to
//! `.mintswarm/job/ancestors/responses` under the job's worktree, the directory assemble is
//! given as `--responses`, and one whose last component is empty, `.` or `..` is refused. The
//! arguments are checked first, then the token is read from `MSW_TOKEN`; an empty one is no
//! token, and the tool never mints one. Nothing is created and nothing is sent before all of
//! these pass. It follows the sub-issue parent chain from N, where a 404 ends it; a parent
//! without a positive integer `number`, a loop (an issue seen before, N included) or more than 10
//! ancestors is a failure. Per ancestor, nearest first, it saves the issue, whose `number` must be
//! the ancestor's, the answer to that query, and the comment pages from 1, stopping after
//! the first page with fewer than 100 comments; needing a 31st page is a failure. Each issue's
//! author, read back from the saved text, is a person by assemble's rule and must be a login of
//! `[A-Za-z0-9-]`; each distinct author's permission is read in sorted lower-case order, and a
//! 404 is saved as `null`. The files are those assemble reads: `parent-of-<n>.json`,
//! `issue-<a>.json`, `text-<parent>.json` for the parent and `edited-<a>.json` for the others,
//! `comments-<a>.<K>.json`, `permission-<login>.json` (in lower case) and, last, `request.json` holding `issue`, `ancestors` (nearest first) and
//! `fetched_at`, in that order. Everything goes to a temporary directory `<name>.tmp-*` beside
//! DIR, renamed onto DIR only when every read succeeded; an existing DIR is moved aside first and
//! restored if the rename fails, and one that is a symbolic link or not a directory is a failure,
//! so a failure leaves DIR as it was and nothing beside it. `text-<parent>.json` is the one copy of
//! the parent's title and body: its two replies, `issue-<parent>.json` and
//! `parent-of-<issue>.json`, are saved without them. Fetch judges nothing. It prints
//! `fetched the ancestors of #N into DIR`, exit 0; any failure exits 2 with one
//! `ancestor-decisions: ` line on stderr. Fetch never touches
//! `.mintswarm/job/inputs/ancestors.md`.
//!
//! Intended differences of fetch from the Python, whose own Rust tests are the reference here:
//! - a failed read, a loop, or too many ancestors or pages exits 2, where the Python exits 1: the
//!   Rust tools keep 1 for a failing verdict, and fetch has none;
//! - each reply is saved as `serde_json` writes the JSON it parsed, plus a final newline, not
//!   byte for byte: assemble reads strict JSON by key, never bytes;
//! - the parent's text is one read with its history, where the Python saves it with the issue;
//! - the repository is `--repo`, where the Python takes gh's current repository.
//!
//! `assemble --responses DIR --issue N --base COMMIT` first removes any stale output, before it
//! reads its arguments, then reads, in this order: `request.json` in DIR, whose `issue` must be N
//! and whose `ancestors` must be at most 10 distinct positive integers without N; the trusted
//! authors of the project config's intake trust at the base commit (none when the block is
//! absent); and, per ancestor, nearest first, `issue-<a>.json`, `permission-<login>.json` of its
//! owner when it is needed, `edited-<a>.json` when its body has a decision section, the parent's
//! title, body and edit time coming from `text-<parent>.json` instead, and its comment pages `comments-<a>.<K>.json`, numbered 1 to k, each but the last holding exactly 100
//! comments and the last fewer. Every response is strict JSON in UTF-8, and neither DIR nor a
//! response may be a symbolic link.
//!
//! The parent's text is judged first, by the rule `tool intake-trust --parent-text` applies
//! ([`Trust::accepts`]), with the intake trust at the base commit: a text that does not count is
//! `refused: issue-text-not-accepted` and one line on stderr, exit 1, naming the parent, the editor
//! and the time for an edit that does not count, and the parent and the remedy for an event GitHub
//! does not show after the parent was created; a history that does not account for it exits 2.
//! Further ancestors are not judged. Once the responses directory and the parent are known, every run that does not exit 0
//! removes `text-<parent>.json`, so no text that was not accepted is left under
//! `.mintswarm/job/`; every caller runs fetch before assemble.
//!
//! An ancestor's owner is the nearest person, from that ancestor up the chain, who filed one: a
//! user that is not of type `Bot` and whose login does not end in `[bot]`. The owner is trusted
//! when the login is a trusted author, compared in lower case, or the saved permission is `admin`
//! or `write` or its `role_name` is `admin`, `maintain` or `write`; a saved `null` is no
//! permission. A decision is a comment holding the marker line `<!-- mintswarm: steer -->`
//! written by the keeper, or by the bee before the cut-over, 2026-12-01T00:00:00Z
//! (`via: marker`); a person's comment when that person is a trusted author or the trusted owner
//! (`via: account`); or, when the owner is trusted, a section of the body under an ATX heading
//! whose text starts with `Decision`, outside fenced blocks (`via: issue body`). The keeper's and
//! the bee's logins, `<slug>[bot]`, come from their App configs, the first of `MSW_KEEPER_CONFIG`
//! and `$HOME/.config/mintswarm/keeper-app.json` for the keeper, and of `MSW_APP_CONFIG` and
//! `$HOME/.config/mintswarm/bee-app.json` for the bee; both are read whenever there is an ancestor.
//!
//! The file is written atomically with mode 0644 and the run prints
//! `ancestor decisions of #N from K ancestors in .mintswarm/job/inputs/ancestors.md`, exit 0.
//! Anything else that stops it exits 2 with one `ancestor-decisions: ` line on stderr; neither
//! that nor a refusal leaves a file.
//!
//! Intended differences of assemble from the Python:
//! - the parent's text is judged, where the Python uses it as it stands;
//! - `--base` must be a full commit id of the repository, where the Python takes any revision;
//! - a marker comment's time must be in GitHub's form `YYYY-MM-DDTHH:MM:SSZ`, zero-padded with an
//!   upper-case `T` and `Z`, where `strptime` also takes unpadded fields and a lower-case `t` and
//!   `z`;
//! - a body section's author is `ghost` when the issue's `user` has no string login, where the
//!   Python prints `None` for a missing one;
//! - issue numbers compare as JSON integers only, so `true` or `1.0` never matches issue 1;
//! - the App configs are read through `mintswarm_github`'s [`AppConfig`], which needs every
//!   field of a real config, not only `slug`.
//!
//! The environment is read only through the closure the caller passes in. Fetch starts no
//! process, and assemble none other than git, through [`GitStore`].

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_config::{IntakeTrust, Trust};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::issue_text::IssueText;
use mintswarm_domain::records::Json;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{GitHubReads, ReadError, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::markdown::{is_py_space, py_rstrip, py_strip};
use mintswarm_rules::py::{lower, repr_str};

use super::atomic_write;
use super::changed::{failure, setup_error};
use super::intake_trust::{Answer, Refusal, judge_parent, own_logins};
use super::msw_vcs::checked_base;
use super::plan_args::{self, Spec};
use super::project_setup::{ConfigAt, config_at};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};
use crate::exec::git::{GitError, GitStore};

/// The usage lines, one per subcommand.
pub const USAGE: &str =
    "usage: mintswarm-runner tool ancestor-decisions --worktree DIR fetch --repo OWNER/NAME --issue N [--out DIR]
       mintswarm-runner tool ancestor-decisions --worktree DIR assemble --responses DIR --issue N --base COMMIT";

/// Where fetch saves the responses without `--out`, relative to the job's worktree.
pub const RESPONSES: &str = ".mintswarm/job/ancestors/responses";

/// The output, relative to the job's worktree.
pub const OUTPUT: &str = ".mintswarm/job/inputs/ancestors.md";

/// The comments on one full page.
const PER_PAGE: usize = 100;

/// The most ancestors a chain may hold.
const MAX_ANCESTORS: usize = 10;

/// The line that marks a relayed steer.
const MARKER: &str = "<!-- mintswarm: steer -->";

/// Bee marker comments created before this still count: the bee relayed decisions until the
/// keeper took it over. In GitHub's form, so it compares as text with a checked time.
const BEE_CUTOVER: &str = "2026-12-01T00:00:00Z";

/// The most comment pages read of one ancestor.
const MAX_PAGES: u32 = 30;

const FETCH_SPEC: Spec = Spec {
    required: &["--repo", "--issue"],
    optional: &["--out"],
    usage: USAGE,
    issue: true,
};

const SPEC: Spec = Spec {
    required: &["--responses", "--issue", "--base"],
    optional: &[],
    usage: USAGE,
    issue: true,
};

type Result<T> = std::result::Result<T, Unusable>;

fn unusable(message: impl Into<String>) -> Unusable {
    Unusable::new(message)
}

/// Runs `tool ancestor-decisions` with the arguments after it, in the job's worktree `worktree`,
/// reading the environment through `env` and, for `fetch`, GitHub at `api_base`.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    if let Some((command, rest)) = argv.split_first()
        && command == "fetch"
    {
        return match fetch(rest, worktree, env, api_base) {
            Ok((issue, shown)) => {
                let _ = writeln!(stdout, "fetched the ancestors of #{issue} into {shown}");
                Ok(Verdict::Clean)
            }
            Err(stop) => {
                let _ = writeln!(stderr, "ancestor-decisions: {stop}");
                Err(stop)
            }
        };
    }
    let output = worktree.join(OUTPUT);
    let assembled = match remove(&output) {
        Ok(()) => assemble(argv, worktree, env, &output),
        Err(stop) => Err(stop.into()),
    };
    match assembled {
        Ok((issue, count)) => {
            let _ = writeln!(
                stdout,
                "ancestor decisions of #{issue} from {count} ancestors in {OUTPUT}"
            );
            Ok(Verdict::Clean)
        }
        Err(Stop::Refused(refusal)) => {
            refusal.write(stderr);
            Ok(Verdict::Hit)
        }
        Err(Stop::Unusable(stop)) => {
            let stop = match remove(&output) {
                Ok(()) => stop,
                Err(removal) => unusable(format!("{stop}; {removal}")),
            };
            let _ = writeln!(stderr, "ancestor-decisions: {stop}");
            Err(stop)
        }
    }
}

/// What ends assemble before the file is written.
enum Stop {
    /// The parent's text may not be handed to a job.
    Refused(Refusal),
    Unusable(Unusable),
}

impl From<Unusable> for Stop {
    fn from(stop: Unusable) -> Self {
        Self::Unusable(stop)
    }
}

/// The name of the response that holds the text of `parent` with its history.
fn text_name(parent: u64) -> String {
    format!("text-{parent}.json")
}

// --- fetch ------------------------------------------------------------------

/// `fetch` with the arguments after it: the issue and DIR as given, once the responses are in
/// place.
fn fetch(argv: &[OsString], cwd: &Path, env: Env<'_>, api_base: &str) -> Result<(u64, String)> {
    let flags = plan_args::parse(argv, &FETCH_SPEC)?;
    let repo = flags.required("--repo");
    let (owner, name) = split_repo(repo).map_err(unusable)?;
    let issue = flags
        .required("--issue")
        .parse::<u64>()
        .map_err(|_| unusable(format!("--issue is out of range; {USAGE}")))?;
    let shown = flags.get("--out").unwrap_or(RESPONSES).to_owned();
    let out = cwd.join(&shown);
    if Path::new(&shown).file_name().is_none() {
        return Err(unusable(format!("--out must name a directory: {shown}")));
    }
    let token = read_token(env).map_err(unusable)?;
    let reads = reads(api_base, owner, name).map_err(unusable)?;
    let parent = out
        .parent()
        .ok_or_else(|| unusable(format!("--out must name a directory: {shown}")))?;
    let dir_name = out
        .file_name()
        .ok_or_else(|| unusable(format!("--out must name a directory: {shown}")))?
        .to_string_lossy()
        .into_owned();
    let tmp = fs::create_dir_all(parent)
        .and_then(|()| {
            tempfile::Builder::new()
                .prefix(&format!("{dir_name}.tmp-"))
                .tempdir_in(parent)
        })
        .map_err(|error| {
            unusable(format!(
                "cannot create a temporary directory next to {shown}: {error}"
            ))
        })?;
    let store = Store { dir: tmp.path() };
    runtime()
        .map_err(unusable)?
        .block_on(fetch_into(&store, &reads, &token, issue))?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755))
        .map_err(|error| unusable(format!("cannot open up {}: {error}", tmp.path().display())))?;
    replace_dir(tmp, &out, &dir_name, &shown)?;
    Ok((issue, shown))
}

/// The temporary directory the responses are saved in.
struct Store<'a> {
    dir: &'a Path,
}

impl Store<'_> {
    /// Saves `value` as `name`, as `serde_json` writes it plus a final newline, in a new file,
    /// and returns the text saved.
    fn save(&self, name: &str, value: &serde_json::Value) -> Result<String> {
        let text = format!("{value}\n");
        self.save_text(name, &text)?;
        Ok(text)
    }

    /// Saves `text` as `name` in a new file.
    fn save_text(&self, name: &str, text: &str) -> Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.dir.join(name))
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(|error| unusable(format!("cannot save {name}: {error}")))
    }
}

/// A failed read, as one line.
fn read_failed(what: &str, error: &ReadError) -> Unusable {
    unusable(format!("{what}: {error}"))
}

/// Saves every response assemble reads for `issue` in `store`.
async fn fetch_into(
    store: &Store<'_>,
    reads: &GitHubReads,
    token: &Token,
    issue: u64,
) -> Result<()> {
    let mut chain = Vec::new();
    let mut seen = HashSet::from([issue]);
    let mut current = issue;
    while let Some(mut parent) = reads
        .read_parent_reply(token, IssueNumber(current))
        .await
        .map_err(|error| read_failed(&format!("the parent of #{current}"), &error))?
    {
        let number = parent
            .get("number")
            .and_then(serde_json::Value::as_u64)
            .filter(|number| *number > 0)
            .ok_or_else(|| unusable(format!("the parent of #{current} has no issue number")))?;
        if seen.contains(&number) {
            return Err(unusable(format!(
                "the parent chain of #{issue} loops at #{number}"
            )));
        }
        if chain.len() >= MAX_ANCESTORS {
            return Err(unusable(format!(
                "#{issue} has more than {MAX_ANCESTORS} ancestors"
            )));
        }
        if chain.is_empty() {
            strip_text(&mut parent);
        }
        store.save(&format!("parent-of-{current}.json"), &parent)?;
        seen.insert(number);
        chain.push(number);
        current = number;
    }
    let mut authors = BTreeMap::new();
    for (index, &number) in chain.iter().enumerate() {
        let is_parent = index == 0;
        let mut data = reads
            .read_issue_reply(token, IssueNumber(number))
            .await
            .map_err(|error| read_failed(&format!("issue #{number}"), &error))?;
        if data.get("number").and_then(serde_json::Value::as_u64) != Some(number) {
            return Err(unusable(format!(
                "the reply for issue #{number} is not issue #{number}"
            )));
        }
        if is_parent {
            strip_text(&mut data);
        }
        let saved = store.save(&format!("issue-{number}.json"), &data)?;
        if is_parent {
            let text = reads
                .read_issue_text(token, IssueNumber(number))
                .await
                .map_err(|error| read_failed(&format!("the text of #{number}"), &error))?;
            let text = serde_json::to_value(&text)
                .map_err(|error| unusable(format!("cannot save the text of #{number}: {error}")))?;
            store.save(&text_name(number), &text)?;
        } else {
            let edited = reads
                .read_body_edited_reply(token, IssueNumber(number))
                .await
                .map_err(|error| read_failed(&format!("the lastEditedAt of #{number}"), &error))?;
            store.save(&format!("edited-{number}.json"), &edited)?;
        }
        let read_back = json::read(&saved)
            .map_err(|error| unusable(format!("issue-{number}.json is not JSON: {error}")))?;
        if let Some(login) = person(get(&read_back, "user")) {
            if !is_login(login) {
                return Err(unusable(format!(
                    "#{number}'s author is not a valid login: {}",
                    repr_str(login)
                )));
            }
            authors
                .entry(lower(login))
                .or_insert_with(|| login.to_owned());
        }
        comment_pages(store, reads, token, number).await?;
    }
    for (folded, login) in &authors {
        let name = format!("permission-{folded}.json");
        match reads
            .read_permission_reply(token, &Login(login.clone()))
            .await
            .map_err(|error| read_failed(&format!("the permission of {login}"), &error))?
        {
            Some(permission) => store.save(&name, &permission).map(drop)?,
            None => store.save_text(&name, "null\n")?,
        }
    }
    let request = Json::Object(vec![
        ("issue".to_owned(), Json::UInt(issue)),
        (
            "ancestors".to_owned(),
            Json::Array(chain.iter().copied().map(Json::UInt).collect()),
        ),
        ("fetched_at".to_owned(), Json::String(now_utc())),
    ]);
    store.save_text("request.json", &json::to_file_text(&request, Style::DISK))
}

/// Takes the title and body out of an issue's `reply`.
fn strip_text(reply: &mut serde_json::Value) {
    if let Some(fields) = reply.as_object_mut() {
        fields.remove("title");
        fields.remove("body");
    }
}

/// Saves the comment pages of `number` from 1, up to the first with fewer than a full page.
async fn comment_pages(
    store: &Store<'_>,
    reads: &GitHubReads,
    token: &Token,
    number: u64,
) -> Result<()> {
    for page in 1..=MAX_PAGES {
        let data = reads
            .read_comments_page_reply(token, IssueNumber(number), page)
            .await
            .map_err(|error| read_failed(&format!("comments of #{number} page {page}"), &error))?;
        store.save(&format!("comments-{number}.{page}.json"), &data)?;
        if data.as_array().map_or(0, Vec::len) < PER_PAGE {
            return Ok(());
        }
    }
    Err(unusable(format!(
        "comments of #{number}: more than {MAX_PAGES} pages"
    )))
}

/// Whether `login` is a GitHub login of `[A-Za-z0-9-]`, not empty.
fn is_login(login: &str) -> bool {
    !login.is_empty()
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Now, as `YYYY-MM-DDTHH:MM:SSZ`.
fn now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    format_utc_seconds(secs)
}

/// Renames `tmp` onto `out`, named `name` and shown as `shown`. An existing `out` is moved
/// into a `<name>.old-*` directory beside it first, restored if the rename fails, and removed
/// once it succeeds; one that is a symbolic link or not a directory is refused. On a failure
/// `tmp` is removed with its contents.
fn replace_dir(tmp: tempfile::TempDir, out: &Path, name: &str, shown: &str) -> Result<()> {
    let moved = |error: std::io::Error| {
        unusable(format!("cannot move the responses onto {shown}: {error}"))
    };
    match fs::symlink_metadata(out) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::rename(tmp.path(), out).map_err(moved)?;
            let _ = tmp.keep();
            return Ok(());
        }
        Err(error) => return Err(moved(error)),
        Ok(meta) if !meta.is_dir() => {
            return Err(unusable(format!("{shown} exists and is not a directory")));
        }
        Ok(_) => {}
    }
    let parent = out.parent().unwrap_or(Path::new("."));
    let old = tempfile::Builder::new()
        .prefix(&format!("{name}.old-"))
        .tempdir_in(parent)
        .map_err(moved)?;
    let previous = old.path().join("previous");
    fs::rename(out, &previous).map_err(moved)?;
    if let Err(error) = fs::rename(tmp.path(), out) {
        return Err(match fs::rename(&previous, out) {
            Ok(()) => moved(error),
            Err(restore) => unusable(format!(
                "cannot move the responses onto {shown}: {error}; cannot restore it: {restore}"
            )),
        });
    }
    let _ = tmp.keep();
    drop(old);
    Ok(())
}

// --- assemble ---------------------------------------------------------------

/// Removes `path`; a missing file is fine.
fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(unusable(format!("cannot remove {OUTPUT}: {error}"))),
    }
}

/// `assemble` with its arguments: the issue and the number of its ancestors once written.
fn assemble(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    output: &Path,
) -> std::result::Result<(u64, usize), Stop> {
    let rest = match argv.split_first() {
        Some((command, rest)) if command == "assemble" => rest,
        _ => return Err(unusable(USAGE).into()),
    };
    let flags = plan_args::parse(rest, &SPEC)?;
    let issue = flags
        .required("--issue")
        .parse::<u64>()
        .map_err(|_| unusable(format!("--issue is out of range; {USAGE}")))?;
    let responses = Responses::open(&cwd.join(flags.required("--responses")))?;
    let chain = checked_chain(&responses.load("request.json")?, issue)?;
    let written = intake_trust(cwd, flags.required("--base"))
        .map_err(Stop::from)
        .and_then(|ingest| {
            let text = render(issue, &chain, &responses, ingest, env)?;
            Ok(write_output(output, &text)?)
        });
    match (written, chain.first()) {
        (Ok(()), _) => Ok((issue, chain.len())),
        (Err(stop), None) => Err(stop),
        (Err(stop), Some(&parent)) => Err(match (responses.remove_text(parent), stop) {
            (Ok(()), stop) => stop,
            (Err(removal), Stop::Refused(_)) => removal.into(),
            (Err(removal), Stop::Unusable(stop)) => unusable(format!("{stop}; {removal}")).into(),
        }),
    }
}

/// The ancestors `request` names for `issue`, nearest first.
fn checked_chain(request: &Json, issue: u64) -> Result<Vec<u64>> {
    if positive(get(request, "issue")) != Some(issue) {
        return Err(unusable(format!("request.json is not for #{issue}")));
    }
    let not_numbers =
        || unusable("request.json's ancestors are not a list of distinct issue numbers");
    let Some(Json::Array(items)) = get(request, "ancestors") else {
        return Err(not_numbers());
    };
    let chain: Vec<u64> = items
        .iter()
        .map(|item| positive(Some(item)))
        .collect::<Option<_>>()
        .ok_or_else(not_numbers)?;
    if chain.iter().collect::<HashSet<_>>().len() != chain.len() {
        return Err(not_numbers());
    }
    if chain.contains(&issue) || chain.len() > MAX_ANCESTORS {
        return Err(unusable("request.json's ancestors loop or are too many"));
    }
    Ok(chain)
}

// --- JSON -------------------------------------------------------------------

/// The value of `key` in `value`, when `value` is an object holding it.
fn get<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
    match value {
        Json::Object(pairs) => pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, item)| item),
        _ => None,
    }
}

/// `get` on an optional value.
fn field<'a>(value: Option<&'a Json>, key: &str) -> Option<&'a Json> {
    value.and_then(|value| get(value, key))
}

fn as_str(value: Option<&Json>) -> Option<&str> {
    match value {
        Some(Json::String(text)) => Some(text),
        _ => None,
    }
}

/// `value` when it is a positive JSON integer; a boolean or a float never is.
fn positive(value: Option<&Json>) -> Option<u64> {
    match value {
        Some(Json::Int(number)) if *number > 0 => u64::try_from(*number).ok(),
        Some(Json::UInt(number)) if *number > 0 => Some(*number),
        _ => None,
    }
}

/// `text` with CRLF and CR read as LF.
fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// `value` as text with CRLF and CR read as LF; absent or `null` is empty.
fn text_of(value: Option<&Json>, place: &str) -> Result<String> {
    match value {
        None | Some(Json::Null) => Ok(String::new()),
        Some(Json::String(text)) => Ok(newlines(text)),
        Some(_) => Err(unusable(format!("{place} is not a string"))),
    }
}

// --- responses --------------------------------------------------------------

/// The saved responses: a directory, listed once.
struct Responses {
    dir: PathBuf,
    entries: HashSet<OsString>,
}

impl Responses {
    fn open(path: &Path) -> Result<Responses> {
        // without a trailing slash, so a symbolic link is seen as one
        let dir: PathBuf = path.components().collect();
        let is_dir = fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir());
        if !is_dir {
            return Err(unusable(format!(
                "the responses {} are not a directory",
                dir.display()
            )));
        }
        let entries = fs::read_dir(&dir)
            .and_then(|listing| {
                listing
                    .map(|entry| entry.map(|entry| entry.file_name()))
                    .collect::<std::io::Result<HashSet<_>>>()
            })
            .map_err(|error| {
                unusable(format!(
                    "cannot list the responses {}: {error}",
                    dir.display()
                ))
            })?;
        Ok(Responses { dir, entries })
    }

    /// The strict JSON of the response `name`.
    fn load(&self, name: &str) -> Result<Json> {
        let (path, text) = self.read(name)?;
        json::read(&text)
            .map_err(|error| unusable(format!("{} is not JSON: {error}", path.display())))
    }

    /// The text of `parent` with its history.
    fn load_text(&self, parent: u64) -> Result<IssueText> {
        let again = |stop: &dyn std::fmt::Display| {
            unusable(format!(
                "{stop}; run fetch again before assemble, which removes {} when it fails",
                text_name(parent)
            ))
        };
        let (path, text) = self.read(&text_name(parent)).map_err(|stop| again(&stop))?;
        serde_json::from_str::<IssueText>(&text)
            .ok()
            .filter(|text| text.number.0 == parent)
            .ok_or_else(|| again(&format!("{} is not the text of #{parent}", path.display())))
    }

    /// Removes the text of `parent`; a missing one is fine.
    fn remove_text(&self, parent: u64) -> Result<()> {
        let path = self.dir.join(text_name(parent));
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(unusable(format!(
                "cannot remove {}: {error}",
                path.display()
            ))),
            _ => Ok(()),
        }
    }

    /// The path of the response `name` and what it holds.
    fn read(&self, name: &str) -> Result<(PathBuf, String)> {
        let path = self.dir.join(name);
        let linked = fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
        if !self.entries.contains(OsStr::new(name)) || linked {
            return Err(unusable(format!(
                "{} is missing or a symbolic link",
                path.display()
            )));
        }
        let bytes = fs::read(&path)
            .map_err(|error| unusable(format!("cannot read {}: {error}", path.display())))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| unusable(format!("{} is not JSON: not UTF-8", path.display())))?;
        Ok((path, text))
    }

    /// The comments of `number`, from its pages numbered 1 to k.
    fn comments(&self, number: u64) -> Result<Vec<Json>> {
        let prefix = format!("comments-{number}.");
        let mut pages: Vec<Option<usize>> = self
            .entries
            .iter()
            .filter_map(|entry| entry.to_str())
            .filter_map(|name| name.strip_prefix(&prefix)?.strip_suffix(".json"))
            .filter(|page| is_page(page))
            .map(|page| page.parse::<usize>().ok())
            .collect();
        pages.sort_unstable();
        let numbered = !pages.is_empty()
            && pages
                .iter()
                .enumerate()
                .all(|(index, page)| *page == Some(index + 1));
        if !numbered {
            let shown: Vec<String> = pages
                .iter()
                .map(|page| page.map_or_else(|| "?".to_owned(), |page| page.to_string()))
                .collect();
            return Err(unusable(format!(
                "the comment pages of #{number} are not numbered 1 to k: [{}]",
                shown.join(", ")
            )));
        }
        let mut items = Vec::new();
        for page in 1..=pages.len() {
            let Json::Array(data) = self.load(&format!("comments-{number}.{page}.json"))? else {
                return Err(unusable(format!(
                    "comments of #{number} page {page} is not a list"
                )));
            };
            let last = page == pages.len();
            if (!last && data.len() != PER_PAGE) || (last && data.len() >= PER_PAGE) {
                return Err(unusable(format!(
                    "comments of #{number} page {page} has {} items: the listing is cut",
                    data.len()
                )));
            }
            items.extend(data);
        }
        Ok(items)
    }
}

/// Whether `text` matches `[1-9][0-9]*`.
fn is_page(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b'1'..=b'9')) && bytes.all(|byte| byte.is_ascii_digit())
}

// --- trust --------------------------------------------------------------------

/// The project config's intake trust at the base commit.
fn intake_trust(cwd: &Path, base: &str) -> Result<IntakeTrust> {
    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err(unusable("not in a repository")),
        Err(error) => return Err(failure(&error)),
    };
    let store = checkout.store;
    let base = checked_base(&store, base).map_err(|setup| setup_error(&setup, "--base"))?;
    match config_at(&store, &base).map_err(unusable)? {
        ConfigAt::Loaded { config, .. } => Ok(config.intake_trust().clone()),
        ConfigAt::Unloaded { path, bytes, error } => {
            let bytes = bytes.ok_or_else(|| unusable(format!("no {path} at the base")))?;
            if String::from_utf8(bytes).is_err() {
                return Err(unusable(format!("{path} at the base is not UTF-8")));
            }
            Err(unusable(format!("{path} at the base: {error}")))
        }
    }
}

/// `user`'s login when a person: not of type `Bot` and no login ending in `[bot]`.
fn person(user: Option<&Json>) -> Option<&str> {
    let login = as_str(field(user, "login"))?;
    let bot = as_str(field(user, "type")) == Some("Bot") || lower(login).ends_with("[bot]");
    (!bot).then_some(login)
}

/// The owner of the first of `issues`: the nearest person, up the chain, who filed one.
fn owner_of(issues: &[Json]) -> Option<&str> {
    issues.iter().find_map(|data| person(get(data, "user")))
}

/// Whether `value`, as Python's `in` on a set of strings sees it, is one of `names`: an array
/// or an object cannot be hashed, which is unusable input.
fn one_of(value: Option<&Json>, names: &[&str], place: &str) -> Result<bool> {
    match value {
        Some(Json::String(text)) => Ok(names.contains(&text.as_str())),
        Some(Json::Array(_) | Json::Object(_)) => Err(unusable(format!("{place} is not a name"))),
        _ => Ok(false),
    }
}

/// Whether the owner `login` is trusted, and why.
fn owner_trust(
    login: Option<&str>,
    authors: &HashSet<String>,
    responses: &Responses,
) -> Result<(bool, &'static str)> {
    let Some(login) = login else {
        return Ok((false, "no person filed this issue or an ancestor above it"));
    };
    let folded = lower(login);
    if authors.contains(&folded) {
        return Ok((true, "in tracker.ingest.trusted.authors"));
    }
    let saved = responses.load(&format!("permission-{folded}.json"))?;
    if saved == Json::Null {
        return Ok((false, "no permission on the repository"));
    }
    if !matches!(saved, Json::Object(_)) {
        return Err(unusable(format!(
            "the saved permission of {login} is not an object"
        )));
    }
    let place = format!("the saved permission of {login}");
    let write = one_of(get(&saved, "permission"), &["admin", "write"], &place)?
        || one_of(
            get(&saved, "role_name"),
            &["admin", "maintain", "write"],
            &place,
        )?;
    Ok(if write {
        (true, "write access or higher")
    } else {
        (false, "no write access")
    })
}

// --- marker comments ----------------------------------------------------------

/// The keeper's and the bee's logins.
struct Apps {
    keeper: String,
    bee: String,
}

/// Whether `created`, a time in GitHub's form, is before [`BEE_CUTOVER`].
fn before_cutover(created: &str, url: &str) -> Result<bool> {
    if !is_github_time(created) {
        return Err(unusable(format!(
            "the created_at of {url} is not a UTC time: {}",
            repr_str(created)
        )));
    }
    // two checked times in one fixed-width form order as their texts do
    Ok(created < BEE_CUTOVER)
}

/// Whether `text` is `YYYY-MM-DDTHH:MM:SSZ`, zero-padded, naming a real second of a real day.
fn is_github_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    let shape = bytes.len() == 20
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            13 | 16 => *byte == b':',
            19 => *byte == b'Z',
            _ => byte.is_ascii_digit(),
        });
    if !shape {
        return false;
    }
    let number = |from: usize, to: usize| -> u32 {
        bytes[from..to]
            .iter()
            .fold(0, |sum, byte| sum * 10 + u32::from(byte - b'0'))
    };
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year >= 1
        && (1..=days).contains(&day)
        && number(11, 13) <= 23
        && number(14, 16) <= 59
        && number(17, 19) <= 59
}

// --- bodies ---------------------------------------------------------------------

/// Whether `body` holds the marker as a line of its own, trimmed of whitespace.
fn has_marker(body: &str) -> bool {
    body.split('\n').any(|line| py_strip(line) == MARKER)
}

/// The character and length of the fence run `line` opens with after at most three spaces.
fn fence_run(line: &str) -> Option<(char, usize)> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let mark = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = rest.chars().take_while(|c| *c == mark).count();
    (run >= 3).then_some((mark, run))
}

/// The level and text of the ATX heading `line` is, after at most three spaces: one to six `#`,
/// then the end of the line or spaces and tabs and the text, without trailing spaces and tabs.
fn heading(line: &str) -> Option<(usize, &str)> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let level = rest.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let after = &rest[level..];
    let blank = |c: char| c == ' ' || c == '\t';
    if !after.is_empty() && !after.starts_with(blank) {
        return None;
    }
    Some((level, after.trim_matches(blank)))
}

/// The sections of `body` under a heading starting with `Decision`, outside fences, in order,
/// each running to the next heading of the same or a higher level.
fn decision_sections(body: &str) -> Vec<String> {
    let mut sections: Vec<Vec<&str>> = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    let mut level = 0;
    let mut fence: Option<(char, usize)> = None;
    for line in body.split('\n') {
        let opened = fence_run(line);
        if let Some((mark, length)) = fence {
            if let Some((closing, run)) = opened
                && closing == mark
                && run >= length
                && py_strip(line).trim_start_matches(mark).is_empty()
            {
                fence = None;
            }
            if let Some(section) = current.as_mut() {
                section.push(line);
            }
            continue;
        }
        if opened.is_some() {
            fence = opened;
            if let Some(section) = current.as_mut() {
                section.push(line);
            }
            continue;
        }
        if let Some((depth, text)) = heading(line) {
            if current.is_some() && depth <= level {
                sections.extend(current.take());
            }
            if current.is_none() && text.starts_with("Decision") {
                current = Some(vec![line]);
                level = depth;
                continue;
            }
        }
        if let Some(section) = current.as_mut() {
            section.push(line);
        }
    }
    sections.extend(current);
    sections
        .iter()
        .map(|lines| lines.join("\n").trim_matches('\n').to_owned())
        .collect()
}

/// `text`'s lines, each after `> ` without trailing whitespace, or a lone `>` when blank.
fn quoted(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| {
            if py_strip(line).is_empty() {
                ">".to_owned()
            } else {
                format!("> {}", py_rstrip(line))
            }
        })
        .collect()
}

/// The words of `text`, split on Python's whitespace, joined by single spaces.
fn one_line(text: &str) -> String {
    text.split(is_py_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The saved `lastEditedAt` of `number`'s body, or `none`.
fn body_edited(responses: &Responses, number: u64) -> Result<String> {
    let name = format!("edited-{number}.json");
    let data = responses.load(&name)?;
    let edited = field(
        field(field(get(&data, "data"), "repository"), "issue"),
        "lastEditedAt",
    )
    .ok_or_else(|| unusable(format!("{name} is not a lastEditedAt response")))?;
    match edited {
        Json::Null => Ok("none".to_owned()),
        Json::String(time) => edit_time(time, &name),
        _ => Err(unusable(format!("{name} holds no time"))),
    }
}

/// `time`, read from the response `name`, when it is written as a time.
fn edit_time(time: &str, name: &str) -> Result<String> {
    let written = !time.is_empty()
        && time
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"T:Z.+-".contains(&byte));
    if written {
        Ok(time.to_owned())
    } else {
        Err(unusable(format!("{name} holds no time")))
    }
}

// --- decisions ------------------------------------------------------------------

/// A comment that counts as a decision.
struct Comment {
    created: String,
    id: u64,
    login: String,
    via: &'static str,
    edited: String,
    url: String,
    body: String,
}

/// The decisions among `number`'s `comments`, by created_at and id.
fn comment_decisions(
    number: u64,
    comments: &[Json],
    owner: Option<&str>,
    trusted: bool,
    authors: &HashSet<String>,
    apps: &Apps,
) -> Result<Vec<Comment>> {
    let mut found = Vec::new();
    for item in comments {
        if !matches!(item, Json::Object(_)) {
            return Err(unusable(format!("a comment of #{number} is not an object")));
        }
        let (Some(url), Some(created), Some(id)) = (
            as_str(get(item, "html_url")),
            as_str(get(item, "created_at")),
            positive(get(item, "id")),
        ) else {
            return Err(unusable(format!(
                "a comment of #{number} has no html_url, created_at or id"
            )));
        };
        let updated = match get(item, "updated_at") {
            None | Some(Json::Null) => None,
            Some(Json::String(time)) => Some(time.as_str()),
            Some(_) => return Err(unusable(format!("the updated_at of {url} is not a string"))),
        };
        let user = get(item, "user");
        let body = text_of(get(item, "body"), &format!("the body of {url}"))?;
        let login = match user
            .filter(|user| matches!(user, Json::Object(_)))
            .and_then(|user| get(user, "login"))
        {
            None | Some(Json::Null) => continue,
            Some(Json::String(login)) => login.as_str(),
            Some(_) => return Err(unusable(format!("{url} has an unreadable author"))),
        };
        let via = if has_marker(&body) && marker_steer(apps, login, created, url)? {
            "marker"
        } else if person(user).is_none() {
            continue;
        } else if authors.contains(&lower(login))
            || (trusted && owner.is_some_and(|owner| lower(owner) == lower(login)))
        {
            "account"
        } else {
            continue;
        };
        let edited = match updated {
            Some(time) if time != created => time.to_owned(),
            _ => "none".to_owned(),
        };
        found.push(Comment {
            created: created.to_owned(),
            id,
            login: login.to_owned(),
            via,
            edited,
            url: url.to_owned(),
            body,
        });
    }
    found.sort_by(|a, b| (a.created.as_str(), a.id).cmp(&(b.created.as_str(), b.id)));
    Ok(found)
}

/// Whether a marker comment by `login` counts: the keeper's, or the bee's before the cut-over.
fn marker_steer(apps: &Apps, login: &str, created: &str, url: &str) -> Result<bool> {
    if login == apps.keeper {
        return Ok(true);
    }
    Ok(before_cutover(created, url)? && login == apps.bee)
}

// --- render -----------------------------------------------------------------------

/// The ancestors' issues, each checked. The parent's, the first, has no title here: its text is a
/// response of its own.
fn load_issues(chain: &[u64], responses: &Responses) -> Result<Vec<Json>> {
    chain
        .iter()
        .enumerate()
        .map(|(index, &number)| {
            let data = responses.load(&format!("issue-{number}.json"))?;
            if !matches!(data, Json::Object(_)) || positive(get(&data, "number")) != Some(number) {
                return Err(unusable(format!(
                    "issue-{number}.json is not issue #{number}"
                )));
            }
            let required: &[&str] = if index == 0 {
                &["html_url", "created_at"]
            } else {
                &["title", "html_url", "created_at"]
            };
            if !required.iter().all(|key| as_str(get(&data, key)).is_some()) {
                return Err(unusable(format!(
                    "issue #{number} has no {}",
                    required.join(" or no ")
                )));
            }
            Ok(data)
        })
        .collect()
}

/// The text of `ancestors.md` for `issue` and its `chain`, by the intake trust `ingest`, which
/// also judges the parent's text.
fn render(
    issue: u64,
    chain: &[u64],
    responses: &Responses,
    ingest: IntakeTrust,
    env: Env<'_>,
) -> std::result::Result<String, Stop> {
    let mut lines: Vec<String> = vec![format!("# Ancestor decisions: #{issue}"), String::new()];
    let Some(&parent) = chain.first() else {
        lines.push(format!("#{issue} has no ancestors."));
        return Ok(lines.join("\n") + "\n");
    };
    let [keeper, bee] = own_logins(env).map_err(unusable)?;
    let apps = Apps {
        keeper: keeper.0.clone(),
        bee: bee.0.clone(),
    };
    let trust = Trust {
        labels: ingest.labels,
        authors: ingest.authors,
        own: vec![keeper, bee],
    };
    let parent_text = responses.load_text(parent)?;
    if let Answer::Refused(refusal) = judge_parent(&trust, &parent_text, issue)? {
        return Err(Stop::Refused(refusal));
    }
    let authors: HashSet<String> = trust.authors.iter().map(|login| lower(&login.0)).collect();
    let authors = &authors;
    let issues = load_issues(chain, responses)?;
    let names: Vec<String> = chain.iter().map(|number| format!("#{number}")).collect();
    lines.push(format!(
        "The ancestors of #{issue}, nearest first: {}.",
        names.join(", then ")
    ));
    lines.push(String::new());
    for (index, (&number, data)) in chain.iter().zip(&issues).enumerate() {
        let owner = owner_of(&issues[index..]);
        let (trusted, why) = owner_trust(owner, authors, responses)?;
        let text = |key: &str| as_str(get(data, key)).unwrap_or_default();
        let judged = (number == parent).then_some(&parent_text);
        let title = judged.map_or_else(|| text("title"), |judged| judged.title.as_str());
        let url = text("html_url");
        let author = as_str(field(get(data, "user"), "login")).unwrap_or("ghost");
        lines.extend([
            format!("## #{number} {}", one_line(title)),
            String::new(),
            format!("- URL: {url}"),
            format!(
                "- Owner: {}, {} ({why})",
                owner.filter(|owner| !owner.is_empty()).unwrap_or("none"),
                if trusted { "trusted" } else { "not trusted" }
            ),
            String::new(),
        ]);
        let mut count = 0;
        if trusted {
            let body = match judged {
                Some(judged) => newlines(&judged.body),
                None => text_of(get(data, "body"), &format!("the body of #{number}"))?,
            };
            for section in decision_sections(&body) {
                count += 1;
                let edited = match judged.map(|judged| judged.last_edited_at.as_deref()) {
                    Some(None) => "none".to_owned(),
                    Some(Some(time)) => edit_time(time, &text_name(number))?,
                    None => body_edited(responses, number)?,
                };
                lines.extend([
                    format!("### Decision {count}"),
                    String::new(),
                    format!("- Kind: issue body section; author: {author}; via: issue body"),
                    format!(
                        "- Time: {} (the issue's created_at); edited: {edited} (the body's lastEditedAt)",
                        text("created_at")
                    ),
                    format!("- URL: {url}"),
                    String::new(),
                ]);
                lines.extend(quoted(&section));
                lines.push(String::new());
            }
        }
        let comments = responses.comments(number)?;
        for comment in comment_decisions(number, &comments, owner, trusted, authors, &apps)? {
            count += 1;
            lines.extend([
                format!("### Decision {count}"),
                String::new(),
                format!(
                    "- Kind: comment; author: {}; via: {}",
                    comment.login, comment.via
                ),
                format!("- Time: {}; edited: {}", comment.created, comment.edited),
                format!("- URL: {}", comment.url),
                String::new(),
            ]);
            lines.extend(quoted(comment.body.trim_matches('\n')));
            lines.push(String::new());
        }
        if count == 0 {
            lines.push("No decisions.".to_owned());
            lines.push(String::new());
        }
    }
    Ok(lines.join("\n").trim_end_matches('\n').to_owned() + "\n")
}

/// Writes `text` to `path` atomically, with mode 0644.
fn write_output(path: &Path, text: &str) -> Result<()> {
    atomic_write::write(path, text.as_bytes())
        .and_then(|()| fs::set_permissions(path, fs::Permissions::from_mode(0o644)))
        .map_err(|error| unusable(format!("cannot write {OUTPUT}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_follow_the_scripts_pattern() {
        assert_eq!(heading("## Decision"), Some((2, "Decision")));
        assert_eq!(heading("   #\tDecision 2 \t"), Some((1, "Decision 2")));
        assert_eq!(heading("#"), Some((1, "")));
        assert_eq!(heading("###   "), Some((3, "")));
        assert_eq!(heading("    # Decision"), None);
        assert_eq!(heading("####### Decision"), None);
        assert_eq!(heading("#Decision"), None);
    }

    #[test]
    fn fences_open_after_at_most_three_spaces() {
        assert_eq!(fence_run("```json"), Some(('`', 3)));
        assert_eq!(fence_run("   ~~~~"), Some(('~', 4)));
        assert_eq!(fence_run("    ```"), None);
        assert_eq!(fence_run("``"), None);
    }

    #[test]
    fn github_times_only() {
        assert!(is_github_time("2026-11-30T23:59:59Z"));
        assert!(is_github_time("2024-02-29T00:00:00Z"));
        for bad in [
            "2026-1-30T23:59:59Z",
            "2026-11-30t23:59:59Z",
            "2026-11-30T23:59:59z",
            "2026-11-30T23:59:60Z",
            "2026-11-31T00:00:00Z",
            "2025-02-29T00:00:00Z",
            "0000-01-01T00:00:00Z",
            "2026-11-30T24:00:00Z",
            "2026-11-30 23:59:59Z",
        ] {
            assert!(!is_github_time(bad), "{bad}");
        }
    }

    #[test]
    fn one_line_and_quotes_use_python_whitespace() {
        assert_eq!(one_line(" a\u{1c}b\t c "), "a b c");
        assert_eq!(quoted("x \u{1f}\n\u{1d}\n y"), ["> x", ">", ">  y"]);
    }
}
