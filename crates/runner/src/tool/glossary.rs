//! `mintswarm-runner tool glossary`: the project's glossary (`mintswarm_domain::glossary`).
//!
//! - `check` reads the glossary in the working directory, which is the top of the repository:
//!   `.mintswarm/glossary.yaml`, or every `*.yaml` under `.mintswarm/glossary/`. It prints one
//!   problem per line on stdout and exits 1 when there are problems, 0 when there are none or
//!   the repository has no glossary, and 2, with one `glossary: ` line on stderr, on a usage
//!   error. A file that isn't a glossary is a problem, not a usage error, so every file's
//!   problems are reported in one run.
//! - `propose --changes FILE --base COMMIT --into BRANCH --branch mintswarm-glossary/NAME
//!   --repo OWNER/NAME --source URL [--title TITLE]` applies a set of glossary changes to
//!   `.mintswarm/glossary.yaml` as it is at the base commit, checks the result, commits it on
//!   the base without touching the working tree, pushes the branch and opens a ready PR into
//!   BRANCH labelled `mintswarm:glossary`, citing the source. It prints the PR's URL. The token
//!   is a short-lived one of the runner App, from `MSW_TOKEN`; the tool never mints one. A
//!   result that fails the checks prints its problems and exits 1 with nothing committed.
//!
//! What qualifies a PR for the glossary workflow is its branch: a ruleset lets only the runner
//! App write `mintswarm-glossary/*` branches. The label is decoration, so people can tell the
//! workflow's PRs apart; anyone with triage can add a label, so nothing relies on it.
//!
//! The changes file holds `terms`, entries to add or replace (matched by term, ignoring case),
//! and `remove`, the terms to delete. The file is edited entry by entry, so its comments and
//! the other entries' text stay as they are, and a PR's diff shows only what changed.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use mintswarm_config::parse_yaml;
use mintswarm_domain::glossary::{self, DIR, Entry, FILE, Glossary, Problem, key};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::tenets::Line;
use mintswarm_domain::vcs::{BranchName, Identity, PushOutcome, Remote, RemoteHead, RepoPath, Vcs};
use mintswarm_github::{Clock, ContentLimiter, GITHUB_API, PullWrites, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde::Deserialize;
use serde_json::Value;

use crate::exec::git::{FileChange, GitStore};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool glossary check\n       mintswarm-runner tool glossary propose --changes FILE --base COMMIT --into BRANCH --branch mintswarm-glossary/NAME --repo OWNER/NAME --source URL [--title TITLE]";

/// The label a proposal's PR carries: decoration, so people can tell the workflow's PRs apart.
/// Nothing relies on it; the branch, under [`BRANCH_PREFIX`], is what qualifies a PR.
pub const LABEL: &str = "mintswarm:glossary";
/// The prefix of every branch a proposal pushes: a namespace only the runner App can write.
pub const BRANCH_PREFIX: &str = "mintswarm-glossary/";
/// The marker line every proposal's PR body carries.
pub const MARKER: &str = "<!-- mintswarm: glossary -->";

/// The glossary files of the repository at `root`, each with its path relative to the root, in
/// path order. Both a single file and a directory is a problem, as is a file that can't be read
/// or decoded; the files that do decode are returned with the problems.
pub fn load(root: &Path) -> (Vec<(String, Glossary)>, Vec<Problem>) {
    let mut paths = Vec::new();
    let mut problems = Vec::new();
    let single = root.join(FILE).is_file();
    let dir = root.join(DIR);
    if dir.is_dir() {
        let mut found: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".yaml"))
            .map(|name| format!("{DIR}/{name}"))
            .collect();
        found.sort();
        if single && !found.is_empty() {
            problems.push(Problem {
                file: FILE.to_owned(),
                term: None,
                message: format!("a glossary is one file or the files under {DIR}/, not both"),
            });
        }
        paths.extend(found);
    }
    if single {
        paths.insert(0, FILE.to_owned());
    }
    let mut files = Vec::new();
    for path in paths {
        match read(root, &path) {
            Ok(glossary) => files.push((path, glossary)),
            Err(message) => problems.push(Problem {
                file: path,
                term: None,
                message,
            }),
        }
    }
    (files, problems)
}

fn read(root: &Path, path: &str) -> Result<Glossary, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| format!("cannot read: {e}"))?;
    let value = parse_yaml(&text).map_err(|e| format!("not YAML: {e}"))?;
    // serde lets a struct deserialise from a list, field by field: require the mapping.
    if !matches!(value, Value::Object(_)) {
        return Err("must be a mapping with a terms list".to_owned());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// Every problem of the glossary at `root`: the files' own, then the rules that span entries.
pub fn problems(root: &Path) -> Vec<Problem> {
    let (files, mut problems) = load(root);
    problems.extend(glossary::check(&files, |path| root.join(path).exists()));
    problems
}

/// Runs `tool glossary` with the arguments after it.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let args: Vec<&str> = argv.iter().filter_map(|a| a.to_str()).collect();
    let usage = |stderr: &mut dyn Write, message: String| {
        let unusable = Unusable::new(message);
        let _ = writeln!(stderr, "glossary: {unusable}");
        Err(unusable)
    };
    if args.len() != argv.len() {
        return usage(stderr, USAGE.to_owned());
    }
    if let ["propose", rest @ ..] = args.as_slice() {
        return match propose_args(rest) {
            None => usage(stderr, USAGE.to_owned()),
            Some(request) => match propose(&request, cwd, stdout) {
                Ok(verdict) => Ok(verdict),
                Err(message) => usage(stderr, message),
            },
        };
    }
    if args != ["check"] {
        return usage(stderr, USAGE.to_owned());
    }
    let found = problems(cwd);
    for problem in &found {
        let _ = writeln!(stdout, "{problem}");
    }
    let _ = stdout.flush();
    if found.is_empty() {
        Ok(Verdict::Clean)
    } else {
        Ok(Verdict::Hit)
    }
}

/// `propose`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposeRequest {
    /// The changes file.
    pub changes: String,
    /// The base commit, a full id.
    pub base: String,
    /// The branch the PR merges into.
    pub into: String,
    /// The branch pushed, under [`BRANCH_PREFIX`].
    pub branch: String,
    /// `owner/name`.
    pub repo: String,
    /// The approval the change rests on, cited in the PR.
    pub source: String,
    /// The PR's title, or one built from the changes.
    pub title: Option<String>,
}

fn propose_args(args: &[&str]) -> Option<ProposeRequest> {
    let mut found: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let name = flag.strip_prefix("--")?;
        if ![
            "changes", "base", "into", "branch", "repo", "source", "title",
        ]
        .contains(&name)
            || found.insert(name, rest.next()?).is_some()
        {
            return None;
        }
    }
    let take = |name: &str| found.get(name).map(|v| (*v).to_owned());
    Some(ProposeRequest {
        changes: take("changes")?,
        base: take("base")?,
        into: take("into")?,
        branch: take("branch")?,
        repo: take("repo")?,
        source: take("source")?,
        title: take("title"),
    })
}

/// A proposal's changes file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    /// Entries to add, or to replace the entry with the same term.
    #[serde(default)]
    pub terms: Vec<Entry>,
    /// Terms to delete.
    #[serde(default)]
    pub remove: Vec<Line>,
}

/// What a set of changes did: the terms added, changed and removed, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Terms that are new.
    pub added: Vec<String>,
    /// Terms whose entry was replaced.
    pub changed: Vec<String>,
    /// Terms deleted.
    pub removed: Vec<String>,
}

/// `text`, a glossary file, with `changes` applied entry by entry, and what they did. The text
/// outside the edited entries (the header comment, the other entries) is kept byte for byte.
pub fn apply(text: &str, changes: &Changes) -> Result<(String, Summary), String> {
    let current = decode(text)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("  - term:"))
        .map(|(i, _)| i)
        .collect();
    if starts.len() != current.terms.len() {
        return Err(format!(
            "{FILE} is not laid out one `  - term:` block per entry, so it can't be edited entry by entry"
        ));
    }
    let header: String = lines[..starts.first().copied().unwrap_or(lines.len())].concat();
    let mut blocks: Vec<(String, String)> = starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts.get(i + 1).copied().unwrap_or(lines.len());
            let block = lines[start..end].concat();
            let block = block.trim_end().to_owned() + "\n";
            (key(current.terms[i].term.as_str()), block)
        })
        .collect();
    let mut summary = Summary::default();
    for term in &changes.remove {
        let at = blocks
            .iter()
            .position(|(k, _)| *k == key(term.as_str()))
            .ok_or_else(|| {
                format!(
                    "remove names {}, which the glossary doesn't have",
                    term.as_str()
                )
            })?;
        blocks.remove(at);
        summary.removed.push(term.as_str().to_owned());
    }
    for entry in &changes.terms {
        let block = entry_block(entry);
        match blocks
            .iter()
            .position(|(k, _)| *k == key(entry.term.as_str()))
        {
            Some(at) => {
                blocks[at].1 = block;
                summary.changed.push(entry.term.as_str().to_owned());
            }
            None => {
                blocks.push((key(entry.term.as_str()), block));
                summary.added.push(entry.term.as_str().to_owned());
            }
        }
    }
    let body: Vec<String> = blocks.into_iter().map(|(_, block)| block).collect();
    let mut out = header;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.contains("terms:") {
        out.push_str("terms:\n");
    }
    out.push_str(&body.join("\n"));
    Ok((out, summary))
}

fn decode(text: &str) -> Result<Glossary, String> {
    let value = parse_yaml(text).map_err(|e| format!("{FILE} is not YAML: {e}"))?;
    if !matches!(value, Value::Object(_)) {
        return Err(format!("{FILE} must be a mapping with a terms list"));
    }
    serde_json::from_value(value).map_err(|e| format!("{FILE}: {e}"))
}

/// An entry as a block in the glossary's own style: double-quoted strings, flow lists, and a
/// folded definition wrapped at 96 columns.
pub fn entry_block(entry: &Entry) -> String {
    let quote = |text: &str| serde_json::to_string(text).expect("a string always serialises");
    let list = |items: &mut dyn Iterator<Item = &str>| {
        let quoted: Vec<String> = items.map(quote).collect();
        format!("[{}]", quoted.join(", "))
    };
    let mut out = format!("  - term: {}\n", quote(entry.term.as_str()));
    if !entry.aliases.is_empty() {
        out.push_str(&format!(
            "    aliases: {}\n",
            list(&mut entry.aliases.iter().map(Line::as_str))
        ));
    }
    out.push_str("    definition: >-\n");
    let mut line = String::new();
    for word in entry.definition.split_whitespace() {
        if !line.is_empty() && 6 + line.len() + 1 + word.len() > 96 {
            out.push_str(&format!("      {line}\n"));
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    out.push_str(&format!("      {line}\n"));
    let kind = match entry.kind {
        glossary::TermKind::Domain => "domain",
        glossary::TermKind::Project => "project",
    };
    out.push_str(&format!("    kind: {}\n", quote(kind)));
    for (name, items) in [
        ("see", &entry.see),
        ("not", &entry.not),
        ("replaces", &entry.replaces),
    ] {
        if !items.is_empty() && name != "replaces" {
            out.push_str(&format!(
                "    {name}: {}\n",
                list(&mut items.iter().map(Line::as_str))
            ));
        }
    }
    for (name, items) in [("refs", &entry.refs), ("symbols", &entry.symbols)] {
        if !items.is_empty() {
            out.push_str(&format!(
                "    {name}: {}\n",
                list(&mut items.iter().map(String::as_str))
            ));
        }
    }
    if !entry.replaces.is_empty() {
        out.push_str(&format!(
            "    replaces: {}\n",
            list(&mut entry.replaces.iter().map(Line::as_str))
        ));
    }
    out
}

/// The PR title built from what the changes did.
pub fn title(summary: &Summary) -> String {
    let mut parts = Vec::new();
    for (verb, terms) in [
        ("add", &summary.added),
        ("change", &summary.changed),
        ("remove", &summary.removed),
    ] {
        if !terms.is_empty() {
            parts.push(format!("{verb} {}", terms.join(", ")));
        }
    }
    format!("docs(agents): glossary: {}", parts.join("; "))
}

/// The PR body: the marker, what changed, and the source.
pub fn body(summary: &Summary, source: &str) -> String {
    let mut out = format!(
        "{MARKER}\nGlossary changes, proposed by `mintswarm-runner tool glossary propose`.\n\n"
    );
    for (label, terms) in [
        ("Adds", &summary.added),
        ("Changes", &summary.changed),
        ("Removes", &summary.removed),
    ] {
        if !terms.is_empty() {
            let quoted: Vec<String> = terms.iter().map(|t| format!("`{t}`")).collect();
            out.push_str(&format!("- **{label}:** {}\n", quoted.join(", ")));
        }
    }
    out.push_str(&format!("\nSource: {source}\n"));
    out
}

/// Runs `propose`: everything up to the commit is checked before anything is sent.
fn propose(
    request: &ProposeRequest,
    cwd: &Path,
    stdout: &mut impl Write,
) -> Result<Verdict, String> {
    let token = std::env::var("MSW_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .ok_or("MSW_TOKEN holds no token: the runner requests one before it proposes")?;
    if !request.branch.starts_with(BRANCH_PREFIX) || !BranchName::is_valid(&request.branch) {
        return Err(format!(
            "--branch must be a valid branch under {BRANCH_PREFIX}"
        ));
    }
    if !BranchName::is_valid(&request.into) {
        return Err("--into must be a valid branch name".to_owned());
    }
    let (owner, name) = request
        .repo
        .split_once('/')
        .filter(|(o, n)| !o.is_empty() && !n.is_empty() && !n.contains('/'))
        .ok_or("--repo must be OWNER/NAME")?;
    let changes_text = std::fs::read_to_string(&request.changes)
        .map_err(|e| format!("cannot read {}: {e}", request.changes))?;
    let changes_value =
        parse_yaml(&changes_text).map_err(|e| format!("{} is not YAML: {e}", request.changes))?;
    if !matches!(changes_value, Value::Object(_)) {
        return Err(format!(
            "{} must be a mapping with terms and remove",
            request.changes
        ));
    }
    let changes: Changes =
        serde_json::from_value(changes_value).map_err(|e| format!("{}: {e}", request.changes))?;
    let checkout = GitStore::open_checkout(cwd).map_err(|e| e.to_string())?;
    let store = &checkout.store;
    let base = RevId(request.base.clone());
    let base_id = store
        .resolve(&request.base)
        .ok()
        .filter(|id| *id == base)
        .ok_or("--base must be the full id of a commit in the repository")?;
    let file = RepoPath(FILE.as_bytes().to_vec());
    let text = match store
        .read_blob(&base_id, &file)
        .map_err(|e| e.to_string())?
    {
        Some(bytes) => String::from_utf8(bytes).map_err(|_| format!("{FILE} is not UTF-8"))?,
        None => String::new(),
    };
    let (new_text, summary) = apply(&text, &changes)?;
    let paths: BTreeSet<Vec<u8>> = store
        .list_tree(&base_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|entry| entry.path.0)
        .collect();
    let exists = |path: &str| {
        let bytes = path.as_bytes();
        paths.contains(bytes)
            || paths
                .iter()
                .any(|p| p.starts_with(bytes) && p.get(bytes.len()) == Some(&b'/'))
    };
    let problems = glossary::check(&[(FILE.to_owned(), decode(&new_text)?)], exists);
    if !problems.is_empty() {
        for problem in &problems {
            let _ = writeln!(stdout, "{problem}");
        }
        return Ok(Verdict::Hit);
    }
    let who = identity(&checkout.top)?;
    let title = request.title.clone().unwrap_or_else(|| title(&summary));
    let message = format!("{title}\n\nSource: {}\n", request.source);
    let commit = store
        .commit_files(
            &base_id,
            &[FileChange {
                path: file,
                content: Some(new_text.into_bytes()),
            }],
            &message,
            &who,
        )
        .map_err(|e| e.to_string())?;
    let credential = Credential {
        token: token.clone(),
        expires_at: String::new(),
        permissions: Vec::new(),
    };
    let remote = Remote {
        name: "origin".to_owned(),
        url: format!("https://github.com/{owner}/{name}.git"),
    };
    let branch = BranchName(request.branch.clone());
    match store
        .push(&branch, &commit, RemoteHead::Absent, &remote, &credential)
        .map_err(|e| e.to_string())?
    {
        PushOutcome::Pushed(_) => {}
        PushOutcome::Rejected(_) => {
            return Err(format!(
                "{} already exists on GitHub at another commit",
                request.branch
            ));
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))?;
    let url = runtime.block_on(async {
        let limiter = Arc::new(ContentLimiter::new(Clock::system()));
        let pulls = PullWrites::new(GITHUB_API, owner, name, limiter).map_err(|e| e.to_string())?;
        let token = Token::new(token, 0);
        let pull = pulls
            .open(
                &token,
                &branch,
                &BranchName(request.into.clone()),
                &title,
                &body(&summary, &request.source),
            )
            .await
            .map_err(|e| e.to_string())?;
        pulls
            .add_labels(&token, pull.number, &[LABEL])
            .await
            .map_err(|e| e.to_string())?;
        Ok::<String, String>(pull.url)
    })?;
    let _ = writeln!(stdout, "{url}");
    Ok(Verdict::Clean)
}

/// The commit identity: the checkout's configured `user.name` and `user.email`, which is the
/// runner App's identity in a job's checkout.
fn identity(top: &Path) -> Result<Identity, String> {
    let get = |name: &str| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(top)
            .args(["config", "--get", name])
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && !value.is_empty() {
            Ok(value)
        } else {
            Err(format!("the checkout has no {name} to commit as"))
        }
    };
    Ok(Identity {
        name: get("user.name")?,
        email: get("user.email")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn outcome(root: &Path, args: &[&str]) -> (Outcome, String) {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome = run(&argv, root, &mut out, &mut err);
        (outcome, String::from_utf8(out).expect("UTF-8"))
    }

    #[test]
    fn no_glossary_is_clean() {
        let dir = tempfile::tempdir().expect("a directory");
        assert_eq!(outcome(dir.path(), &["check"]).0, Ok(Verdict::Clean));
    }

    #[test]
    fn a_valid_glossary_is_clean() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), "docs/k.md", "k\n");
        write(
            dir.path(),
            FILE,
            "terms:\n  - term: \"keeper\"\n    definition: \"Merges.\"\n    kind: \"project\"\n    refs: [\"docs/k.md\"]\n    replaces: [\"steward\"]\n",
        );
        assert_eq!(
            outcome(dir.path(), &["check"]),
            (Ok(Verdict::Clean), String::new())
        );
    }

    #[test]
    fn every_file_is_checked_and_problems_are_hits() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), &format!("{DIR}/a.yaml"), "- not a mapping\n");
        write(
            dir.path(),
            &format!("{DIR}/b.yaml"),
            "terms:\n  - term: \"bee\"\n    definition: \"Files.\"\n    kind: \"project\"\n    see: [\"nowhere\"]\n",
        );
        let (verdict, out) = outcome(dir.path(), &["check"]);
        assert_eq!(verdict, Ok(Verdict::Hit));
        assert!(
            out.contains(".mintswarm/glossary/a.yaml: must be a mapping"),
            "{out}"
        );
        assert!(
            out.contains(".mintswarm/glossary/b.yaml: bee: see names nowhere"),
            "{out}"
        );
    }

    #[test]
    fn a_file_and_a_directory_is_a_problem() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), FILE, "terms: []\n");
        write(dir.path(), &format!("{DIR}/a.yaml"), "terms: []\n");
        let (verdict, out) = outcome(dir.path(), &["check"]);
        assert_eq!(verdict, Ok(Verdict::Hit));
        assert!(out.contains("not both"), "{out}");
    }

    #[test]
    fn anything_but_check_is_a_usage_error() {
        let dir = tempfile::tempdir().expect("a directory");
        assert!(outcome(dir.path(), &[]).0.is_err());
        assert!(outcome(dir.path(), &["check", "extra"]).0.is_err());
    }

    const SEED: &str = "# The vocabulary.\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n\n  - term: \"keeper\"\n    definition: >-\n      Merges.\n    kind: \"project\"\n    replaces: [\"steward\"]\n";

    fn changes(text: &str) -> Changes {
        serde_json::from_value(parse_yaml(text).expect("YAML")).expect("changes")
    }

    #[test]
    fn changes_edit_only_their_own_entries() {
        let (out, summary) = apply(
            SEED,
            &changes("terms:\n  - { term: \"Keeper\", definition: \"Merges at the approved head.\", kind: \"project\", replaces: [\"steward\"] }\n  - { term: \"decision\", definition: \"A standing choice.\", kind: \"project\", see: [\"keeper\"] }\n"),
        )
        .expect("applied");
        assert_eq!(summary.changed, ["Keeper"]);
        assert_eq!(summary.added, ["decision"]);
        assert!(
            out.starts_with(
                "# The vocabulary.\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n"
            ),
            "{out}"
        );
        assert!(out.contains("  - term: \"Keeper\"\n    definition: >-\n      Merges at the approved head.\n    kind: \"project\"\n    replaces: [\"steward\"]\n"), "{out}");
        assert!(out.ends_with("  - term: \"decision\"\n    definition: >-\n      A standing choice.\n    kind: \"project\"\n    see: [\"keeper\"]\n"), "{out}");
        let parsed = decode(&out).expect("still a glossary");
        assert_eq!(parsed.terms.len(), 3);
        assert!(glossary::check(&[(FILE.to_owned(), parsed)], |_| true).is_empty());
    }

    #[test]
    fn removals_delete_their_block() {
        let (out, summary) = apply(SEED, &changes("remove: [\"BEE\"]\n")).expect("applied");
        assert_eq!(summary.removed, ["BEE"]);
        assert!(!out.contains("\"bee\""), "{out}");
        assert_eq!(decode(&out).expect("a glossary").terms.len(), 1);
        assert!(apply(SEED, &changes("remove: [\"nobody\"]\n")).is_err());
    }

    #[test]
    fn long_definitions_are_folded_at_96_columns() {
        let words = "word ".repeat(40);
        let entry: Entry = serde_json::from_value(serde_json::json!({
            "term": "long", "definition": words.trim(), "kind": "domain"
        }))
        .expect("an entry");
        let block = entry_block(&entry);
        assert!(block.lines().all(|line| line.len() <= 96), "{block}");
        let reparsed = decode(&format!("terms:\n{block}")).expect("a glossary");
        assert_eq!(reparsed.terms[0].definition, words.trim());
    }

    #[test]
    fn titles_and_bodies_say_what_changed_and_cite_the_source() {
        let summary = Summary {
            added: vec!["decision".to_owned()],
            changed: vec!["keeper".to_owned()],
            removed: Vec::new(),
        };
        assert_eq!(
            title(&summary),
            "docs(agents): glossary: add decision; change keeper"
        );
        let text = body(
            &summary,
            "https://github.com/acme/w/issues/7#issuecomment-1",
        );
        assert!(text.starts_with(MARKER), "{text}");
        assert!(text.contains("Source: https://github.com/acme/w/issues/7#issuecomment-1"));
    }

    #[test]
    fn propose_needs_every_argument_and_a_token() {
        assert_eq!(propose_args(&["--changes", "c.yaml"]), None);
        let full = [
            "--changes",
            "c.yaml",
            "--base",
            "abc",
            "--into",
            "work",
            "--branch",
            "mintswarm-glossary/x",
            "--repo",
            "acme/w",
            "--source",
            "https://x",
        ];
        assert!(propose_args(&full).is_some());
        let dir = tempfile::tempdir().expect("a directory");
        let argv: Vec<OsString> = std::iter::once("propose")
            .chain(full)
            .map(OsString::from)
            .collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        if std::env::var_os("MSW_TOKEN").is_none() {
            assert!(run(&argv, dir.path(), &mut out, &mut err).is_err());
            assert!(String::from_utf8_lossy(&err).contains("MSW_TOKEN"));
        }
    }
}
