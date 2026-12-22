//! `mintswarm-runner tool landing-facts --worktree DIR fetch`, the port of
//! `landing/collect-facts.py fetch`: it saves a pull request's GitHub pages for `assemble`.
//!
//! ```text
//! mintswarm-runner tool landing-facts --worktree DIR fetch --repo OWNER/NAME --pr N --issue N --head SHA
//!     [--out DIR]
//! ```
//!
//! The repository comes from `--repo`, and the token from `MSW_TOKEN`, read once the arguments
//! are checked and before anything is created or sent. It sends GETs only: the pull request,
//! then each of the script's six listings page by page from 1, `per_page=100`, up to the first
//! page with fewer than 100 items; a listing whose 30th page is full is a failure, and no 31st
//! page is asked for. Each page is parsed only to check its shape, count its items and find their
//! authors, and is saved byte for byte as GitHub sent it, as `DIR/<name>.<K>.json`, beside
//! `DIR/request.json` with `pr`, `issue`, `head` and `fetched_at`.
//!
//! Beyond the script, it then asks for the repository permission of each person who wrote an item
//! of the four comment and review listings, once a login whatever its case, and saves the roles by
//! lower-case login in `DIR/permissions.json`. A permission it cannot read is left out, with a
//! `landing-facts: ` line on stderr, and does not fail the fetch: `assemble` takes that person's
//! steers as untrusted unless the config trusts them.
//!
//! Everything is written into a `DIR.tmp-*`
//! directory beside DIR, which replaces DIR only once every page is saved; on any failure DIR is
//! left as it was and the temporary directory is removed. Should DIR, once moved aside for the
//! swap, fail to move back, it is kept in a `DIR.old-*` directory that the failure names.
//!
//! Exits 0 when saved, 2 on bad arguments or a missing or empty `MSW_TOKEN`, and 1 on any later
//! failure: a GitHub or transport failure, a reply that is not JSON of the expected shape, too
//! many pages, or a failed save or swap. Those exit 1 as in the script, unlike
//! `ancestor-decisions fetch`, whose failures exit 2. Each failure prints one `landing-facts: `
//! line on stderr. No process runs.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::records::Json;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::tracker::{Login, RepoRole, is_bot};
use mintswarm_github::{GitHubReads, ReadError, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::landing_facts::PERMISSIONS;
use mintswarm_rules::py::repr_str;
use serde_json::Value;

use crate::tool::plan_args::{self, Spec};
use crate::tool::push::Lookup;
use crate::tool::tracker::{read_token, reads, runtime, split_repo};

/// The usage line of `fetch`.
pub const FETCH_USAGE: &str = "usage: mintswarm-runner tool landing-facts --worktree DIR fetch --repo OWNER/NAME \
                               --pr N --issue N --head SHA [--out DIR]";

/// Where the pages are saved without `--out`, relative to the job's worktree.
pub const RESPONSES: &str = ".mintswarm/job/landing/responses";

/// The items on one full page.
const PER_PAGE: usize = 100;

/// The most pages read of one listing.
const MAX_PAGES: u32 = 30;

/// The listings after the pull request, in the script's order: the saved name, the path under
/// the repository with `{pr}`, `{issue}` and `{head}` to fill in, and the key the items are
/// under, or `None` for a page that is itself the list, which holds what people wrote.
const LISTINGS: [(&str, &str, Option<&str>); 6] = [
    (
        "check-runs",
        "commits/{head}/check-runs?filter=latest",
        Some("check_runs"),
    ),
    ("status", "commits/{head}/status", Some("statuses")),
    ("pr-comments", "issues/{pr}/comments", None),
    ("reviews", "pulls/{pr}/reviews", None),
    ("review-comments", "pulls/{pr}/comments", None),
    ("issue-comments", "issues/{issue}/comments", None),
];

const SPEC: Spec = Spec {
    required: &["--repo", "--pr", "--issue", "--head"],
    optional: &["--out"],
    usage: FETCH_USAGE,
    issue: false,
};

/// Why a fetch stopped: input it cannot use, exit 2, or a failure after the arguments were
/// checked, exit 1.
enum Stop {
    Unusable(Unusable),
    Failed(String),
}

impl From<Unusable> for Stop {
    fn from(unusable: Unusable) -> Self {
        Self::Unusable(unusable)
    }
}

type Result<T> = std::result::Result<T, Stop>;

fn refused(message: impl Into<String>) -> Stop {
    Stop::Unusable(Unusable::new(message))
}

fn failed(message: impl Into<String>) -> Stop {
    Stop::Failed(message.into())
}

/// What the pages are fetched for.
struct Request {
    pr: u64,
    issue: u64,
    head: String,
}

/// Runs `fetch` with `argv`, the arguments after `fetch`, in the job's worktree `cwd`, with
/// the environment `env` and GitHub at `api_base`. Failures to write stdout or stderr are
/// ignored.
pub(super) fn fetch(
    argv: &[OsString],
    cwd: &Path,
    env: Lookup<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match fetch_pages(argv, cwd, env, api_base) {
        Ok((Saved { pages, unread }, shown)) => {
            for (login, error) in unread {
                let _ = writeln!(
                    stderr,
                    "landing-facts: cannot read the permission of {login}, whose steers count as \
                     untrusted unless the config trusts them: {error}"
                );
            }
            let _ = writeln!(stdout, "fetched {pages} pages into {shown}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(Stop::Unusable(unusable)) => {
            let _ = writeln!(stderr, "landing-facts: {unusable}");
            Err(unusable)
        }
        Err(Stop::Failed(message)) => {
            let _ = writeln!(stderr, "landing-facts: {message}");
            Ok(Verdict::Hit)
        }
    }
}

/// A positive decimal integer of `[1-9][0-9]*` that fits a `u64`, `name` being its option.
fn positive(value: &str, name: &str) -> Result<u64> {
    let digits = value.bytes().all(|byte| byte.is_ascii_digit());
    match value.parse::<u64>() {
        Ok(number) if digits && !value.starts_with('0') => Ok(number),
        _ => Err(refused(format!(
            "{name} must be a positive integer, got {}",
            repr_str(value)
        ))),
    }
}

/// Whether `head` is a full commit id: 40 or 64 lower-case hex digits.
fn is_full_hash(head: &str) -> bool {
    matches!(head.len(), 40 | 64)
        && head
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// What a fetch saved.
struct Saved {
    pages: usize,
    /// The logins whose permission could not be read, each with why.
    unread: Vec<(String, ReadError)>,
}

/// Saves the pages and the permissions; what was saved and DIR as given.
fn fetch_pages(
    argv: &[OsString],
    cwd: &Path,
    env: Lookup<'_>,
    api_base: &str,
) -> Result<(Saved, String)> {
    let flags = plan_args::parse(argv, &SPEC)?;
    let (owner, name) = split_repo(flags.required("--repo")).map_err(refused)?;
    let request = Request {
        pr: positive(flags.required("--pr"), "--pr")?,
        issue: positive(flags.required("--issue"), "--issue")?,
        head: flags.required("--head").to_owned(),
    };
    if !is_full_hash(&request.head) {
        return Err(refused(format!(
            "--head must be a full commit hash, got {}",
            repr_str(&request.head)
        )));
    }
    let shown = flags.get("--out").unwrap_or(RESPONSES).to_owned();
    let out = cwd.join(&shown);
    let not_a_dir = || refused(format!("--out must name a directory: {shown}"));
    let dir_name = Path::new(&shown)
        .file_name()
        .ok_or_else(not_a_dir)?
        .to_string_lossy()
        .into_owned();
    let parent = out.parent().ok_or_else(not_a_dir)?;
    let token = read_token(env).map_err(refused)?;
    let reads = reads(api_base, owner, name).map_err(failed)?;
    let tmp = fs::create_dir_all(parent)
        .and_then(|()| {
            tempfile::Builder::new()
                .prefix(&format!("{dir_name}.tmp-"))
                .tempdir_in(parent)
        })
        .map_err(|error| {
            failed(format!(
                "cannot create a temporary directory next to {shown}: {error}"
            ))
        })?;
    let saved =
        runtime()
            .map_err(failed)?
            .block_on(fetch_into(tmp.path(), &reads, &token, &request))?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755))
        .map_err(|error| failed(format!("cannot open up {}: {error}", tmp.path().display())))?;
    replace_dir(tmp, &out, &dir_name, &shown)?;
    Ok((saved, shown))
}

/// Saves `bytes` as `name` in `dir`, in a new file.
fn save(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(name))
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| failed(format!("cannot save {name}: {error}")))
}

/// A failed read of `what`, as one line.
fn read_failed(what: &str, error: &ReadError) -> Stop {
    failed(format!("{what}: {error}"))
}

/// `bytes` as JSON, or a failure naming `what`.
fn parse(bytes: &[u8], what: &str) -> Result<Value> {
    serde_json::from_slice(bytes).map_err(|error| failed(format!("{what}: not JSON: {error}")))
}

/// Saves every page into `dir`, then the permissions of the people who wrote their items.
async fn fetch_into(
    dir: &Path,
    reads: &GitHubReads,
    token: &Token,
    request: &Request,
) -> Result<Saved> {
    let pr = request.pr;
    let pull_path = format!("pulls/{pr}");
    let raw = reads
        .read_raw_reply(token, &pull_path)
        .await
        .map_err(|error| read_failed(&format!("GET {pull_path}"), &error))?;
    if !parse(&raw, &format!("GET {pull_path}"))?.is_object() {
        return Err(failed(format!(
            "GET {pull_path}: the response is not an object"
        )));
    }
    save(dir, "pull.1.json", &raw)?;
    let mut pages = 1;
    let mut people = BTreeMap::new();
    for (name, template, key) in LISTINGS {
        let path = template
            .replace("{pr}", &pr.to_string())
            .replace("{issue}", &request.issue.to_string())
            .replace("{head}", &request.head);
        pages += listing(dir, reads, token, name, &path, key, &mut people).await?;
    }
    let unread = permissions(dir, reads, token, people).await?;
    save(dir, "request.json", request_text(request).as_bytes())?;
    Ok(Saved { pages, unread })
}

/// Saves the role on the repository of each of `people`, read once each; those that could not be
/// read, which the saved file leaves out.
async fn permissions(
    dir: &Path,
    reads: &GitHubReads,
    token: &Token,
    people: BTreeMap<String, Login>,
) -> Result<Vec<(String, ReadError)>> {
    let mut roles: BTreeMap<String, RepoRole> = BTreeMap::new();
    let mut unread = Vec::new();
    for (folded, login) in people {
        match reads.read_permission(token, &login).await {
            Ok(role) => {
                roles.insert(folded, role);
            }
            Err(error) => unread.push((login.0, error)),
        }
    }
    let text = serde_json::to_vec(&roles)
        .map_err(|error| failed(format!("cannot write {PERMISSIONS}: {error}")))?;
    save(dir, PERMISSIONS, &text)?;
    Ok(unread)
}

/// Saves the pages of the listing `name` at `path` from 1, up to the first with fewer than a
/// full page of items under `key`; the number of pages saved. The authors of a listing without a
/// `key` who are people go to `people`, by lower-case login.
async fn listing(
    dir: &Path,
    reads: &GitHubReads,
    token: &Token,
    name: &str,
    path: &str,
    key: Option<&str>,
    people: &mut BTreeMap<String, Login>,
) -> Result<usize> {
    for page in 1..=MAX_PAGES {
        let what = format!("{name} page {page}");
        let raw = reads
            .read_raw_page(token, path, page)
            .await
            .map_err(|error| read_failed(&what, &error))?;
        let data = parse(&raw, &what)?;
        let items = page_items(&data, key).ok_or_else(|| {
            let shape = key.map_or_else(
                || "a list".to_owned(),
                |key| format!("an object with a {key} list"),
            );
            failed(format!("{what}: the response is not {shape}"))
        })?;
        save(dir, &format!("{name}.{page}.json"), &raw)?;
        if key.is_none() {
            for login in data.as_array().into_iter().flatten().filter_map(person) {
                people
                    .entry(login.to_ascii_lowercase())
                    .or_insert_with(|| Login(login.to_owned()));
            }
        }
        if items < PER_PAGE {
            return Ok(page as usize);
        }
    }
    Err(failed(format!("{name}: more than {MAX_PAGES} pages")))
}

/// The login of `item`'s author when a person: not a bot, and not a deleted user.
fn person(item: &Value) -> Option<&str> {
    let user = item.get("user")?;
    let login = user.get("login")?.as_str()?;
    let user_type = user.get("type").and_then(Value::as_str);
    (!login.is_empty() && !is_bot(login, user_type)).then_some(login)
}

/// The number of a page's items: the page itself when `key` is `None`, else the list under
/// `key` of an object; `None` when the page is not of that shape.
fn page_items(data: &Value, key: Option<&str>) -> Option<usize> {
    match key {
        None => data.as_array().map(Vec::len),
        Some(key) => data.get(key).and_then(Value::as_array).map(Vec::len),
    }
}

/// `request.json` as the script writes it: `json.dumps(indent=2)` plus a newline.
fn request_text(request: &Request) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let value = Json::Object(vec![
        ("pr".to_owned(), Json::UInt(request.pr)),
        ("issue".to_owned(), Json::UInt(request.issue)),
        ("head".to_owned(), Json::String(request.head.clone())),
        (
            "fetched_at".to_owned(),
            Json::String(format_utc_seconds(secs)),
        ),
    ]);
    json::to_file_text(&value, Style::DISK)
}

/// Renames `tmp` onto `out`, named `name` and shown as `shown`. An existing `out` is moved into
/// a `<name>.old-*` directory beside it first, restored if the rename fails, and removed once it
/// succeeds; one that is a symbolic link or not a directory is refused. On a failure `tmp` is
/// removed with its contents, except that when the restore fails too, the `<name>.old-*`
/// directory is kept, holding the previous `out` as `previous`, and the failure names it.
fn replace_dir(tmp: tempfile::TempDir, out: &Path, name: &str, shown: &str) -> Result<()> {
    replace_dir_with(tmp, out, name, shown, |from, to| fs::rename(from, to))
}

/// [`replace_dir`] with its renames done by `rename`.
fn replace_dir_with(
    tmp: tempfile::TempDir,
    out: &Path,
    name: &str,
    shown: &str,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let moved =
        |error: std::io::Error| failed(format!("cannot move the responses onto {shown}: {error}"));
    match fs::symlink_metadata(out) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            rename(tmp.path(), out).map_err(moved)?;
            let _ = tmp.keep();
            return Ok(());
        }
        Err(error) => return Err(moved(error)),
        Ok(meta) if !meta.is_dir() => {
            return Err(failed(format!("{shown} exists and is not a directory")));
        }
        Ok(_) => {}
    }
    let parent = out.parent().unwrap_or(Path::new("."));
    let old = tempfile::Builder::new()
        .prefix(&format!("{name}.old-"))
        .tempdir_in(parent)
        .map_err(moved)?;
    let previous = old.path().join("previous");
    rename(out, &previous).map_err(moved)?;
    if let Err(error) = rename(tmp.path(), out) {
        return Err(match rename(&previous, out) {
            Ok(()) => moved(error),
            Err(restore) => {
                // the previous responses now live only here, so they are kept
                let kept = old.keep();
                failed(format!(
                    "cannot move the responses onto {shown}: {error}; cannot restore it: \
                     {restore}; the previous responses are kept in {}",
                    kept.join("previous").display()
                ))
            }
        });
    }
    let _ = tmp.keep();
    drop(old);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_positive_decimals_without_a_leading_zero() {
        assert!(matches!(positive("52", "--pr"), Ok(52)));
        for bad in [
            "0",
            "07",
            "-1",
            "+1",
            "1e3",
            " 1",
            "",
            "99999999999999999999",
        ] {
            assert!(positive(bad, "--pr").is_err(), "{bad}");
        }
    }

    #[test]
    fn heads_are_full_lower_case_hashes() {
        assert!(is_full_hash(&"a".repeat(40)));
        assert!(is_full_hash(&"0".repeat(64)));
        for bad in ["HEAD", &"A".repeat(40), &"a".repeat(39), &"a".repeat(41)] {
            assert!(!is_full_hash(bad), "{bad}");
        }
    }

    /// A temporary directory to swap and a DIR beside it holding `saved.json`.
    fn swap_fixture() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("responses");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("saved.json"), "previous\n").unwrap();
        let tmp = tempfile::Builder::new()
            .prefix("responses.tmp-")
            .tempdir_in(root.path())
            .unwrap();
        fs::write(tmp.path().join("saved.json"), "new\n").unwrap();
        (root, tmp, out)
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut found: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        found.sort_unstable();
        found
    }

    #[test]
    fn a_failed_restore_keeps_the_previous_responses() {
        let (root, tmp, out) = swap_fixture();
        let calls = std::cell::Cell::new(0);
        // the first rename moves DIR aside; the swap and the restore fail
        let rename = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                fs::rename(from, to)
            } else {
                Err(std::io::Error::other("refused"))
            }
        };
        let Err(Stop::Failed(message)) = replace_dir_with(tmp, &out, "responses", "DIR", rename)
        else {
            panic!("the swap did not fail");
        };
        assert_eq!(calls.get(), 3);
        let left = names(root.path());
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].starts_with("responses.old-"), "{left:?}");
        let previous = root.path().join(&left[0]).join("previous");
        assert_eq!(
            fs::read_to_string(previous.join("saved.json")).unwrap(),
            "previous\n"
        );
        assert!(
            message.contains(&previous.display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn a_failed_swap_restores_dir() {
        let (root, tmp, out) = swap_fixture();
        let calls = std::cell::Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                Err(std::io::Error::other("refused"))
            } else {
                fs::rename(from, to)
            }
        };
        let result = replace_dir_with(tmp, &out, "responses", "DIR", rename);
        assert!(matches!(result, Err(Stop::Failed(_))));
        assert_eq!(names(root.path()), ["responses".to_owned()]);
        assert_eq!(
            fs::read_to_string(out.join("saved.json")).unwrap(),
            "previous\n"
        );
    }

    #[test]
    fn page_items_follow_the_scripts_rule() {
        let list = serde_json::json!([1, 2]);
        let object = serde_json::json!({ "check_runs": [1], "total_count": 1 });
        assert_eq!(page_items(&list, None), Some(2));
        assert_eq!(page_items(&object, Some("check_runs")), Some(1));
        assert_eq!(page_items(&object, None), None);
        assert_eq!(page_items(&list, Some("check_runs")), None);
        assert_eq!(page_items(&object, Some("statuses")), None);
    }
}
