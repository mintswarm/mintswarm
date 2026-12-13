//! `mintswarm-runner tool glossary`: proposing changes to the project's glossary
//! (`mintswarm_domain::glossary`).
//!
//! - `propose (--changes FILE | --changes-from ARTEFACT.md) --base COMMIT --into BRANCH --branch
//!   mintswarm-glossary/NAME --repo OWNER/NAME --source URL [--title TITLE]` applies a set of
//!   glossary changes to
//!   `.mintswarm/glossary.yaml` as it is at the base commit, checks the result, commits it on
//!   the base without touching the working tree, pushes the branch and opens a ready PR into
//!   BRANCH labelled `mintswarm:glossary`, citing the source. It prints the PR's URL. The token
//!   is a short-lived one of the runner App, from `MSW_TOKEN`; the tool never mints one. A
//!   result that fails the checks prints its problems and exits 1 with nothing committed. It
//!   exits 0 once the PR is open, and 2, with one `glossary: ` line on stderr, on a usage error
//!   or any other failure.
//!
//! Checking a repository's glossary is `mintswarm-glossary check`'s, in its own crate: a runner
//! tool authors glossary PRs, and the checks it applies to a proposal are that crate's.
//!
//! What qualifies a PR for the glossary workflow is its branch: a ruleset lets only the runner
//! App write `mintswarm-glossary/*` branches. The label is decoration, so people can tell the
//! workflow's PRs apart; anyone with triage can add a label, so nothing relies on it.
//!
//! The changes file holds `terms`, entries to add or replace (matched by term, ignoring case),
//! and `remove`, the terms to delete. The file is edited entry by entry, so its comments and
//! the other entries' text stay as they are, and a PR's diff shows only what changed.
//!
//! `--changes-from` takes the changes from an approved stage artefact instead (an analysis, a
//! design document or a plan): its frontmatter's `glossary` key, as
//! `.mintswarm/stages/fragments/glossary.md` defines it, holds the changes in the changes file's
//! format. The frontmatter is read through `mintswarm_rules::frontmatter::read`, which `tool
//! plan-decision` shares to list a plan's changes, before anything else, token included. Empty
//! `terms` and `remove` print that there is nothing to propose and exit 0, committing and pushing
//! nothing. A frontmatter the reader refuses, a kind that carries no `glossary` key, and a
//! document without the key, as a failed reply may be, are usage errors naming the problem.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use mintswarm_domain::glossary::{self, Changes, Entry, FILE, Glossary, key};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::tenets::Line;
use mintswarm_domain::vcs::{BranchName, Identity, PushOutcome, Remote, RemoteHead, RepoPath, Vcs};
use mintswarm_github::{Clock, ContentLimiter, GITHUB_API, PullWrites};
use mintswarm_glossary::changes::parse_changes;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter;

use super::tracker;
use crate::exec::git::{FileChange, GitStore};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool glossary --worktree DIR propose (--changes FILE | --changes-from ARTEFACT.md) --base COMMIT --into BRANCH --branch mintswarm-glossary/NAME --repo OWNER/NAME --source URL [--title TITLE]";

/// The label a proposal's PR carries: decoration, so people can tell the workflow's PRs apart.
/// Nothing relies on it; the branch, under [`BRANCH_PREFIX`], is what qualifies a PR.
pub const LABEL: &str = "mintswarm:glossary";
/// The prefix of every branch a proposal pushes: a namespace only the runner App can write.
pub const BRANCH_PREFIX: &str = "mintswarm-glossary/";
/// The marker line every proposal's PR body carries.
pub const MARKER: &str = "<!-- mintswarm: glossary -->";

/// Runs `tool glossary` with the arguments after it.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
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
    let ["propose", rest @ ..] = args.as_slice() else {
        return usage(stderr, USAGE.to_owned());
    };
    match propose_args(rest) {
        None => usage(stderr, USAGE.to_owned()),
        Some(request) => match propose(&request, worktree, stdout) {
            Ok(verdict) => Ok(verdict),
            Err(message) => usage(stderr, message),
        },
    }
}

/// `propose`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposeRequest {
    /// Where the changes come from.
    pub changes: ChangesFrom,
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

/// Where `propose` reads its changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesFrom {
    /// `--changes`: a changes file.
    File(String),
    /// `--changes-from`: the `glossary` frontmatter key of a stage artefact.
    Artefact(String),
}

fn propose_args(args: &[&str]) -> Option<ProposeRequest> {
    let mut found: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let name = flag.strip_prefix("--")?;
        if ![
            "changes",
            "changes-from",
            "base",
            "into",
            "branch",
            "repo",
            "source",
            "title",
        ]
        .contains(&name)
            || found.insert(name, rest.next()?).is_some()
        {
            return None;
        }
    }
    let take = |name: &str| found.get(name).map(|v| (*v).to_owned());
    let changes = match (take("changes"), take("changes-from")) {
        (Some(file), None) => ChangesFrom::File(file),
        (None, Some(artefact)) => ChangesFrom::Artefact(artefact),
        _ => return None,
    };
    Some(ProposeRequest {
        changes,
        base: take("base")?,
        into: take("into")?,
        branch: take("branch")?,
        repo: take("repo")?,
        source: take("source")?,
        title: take("title"),
    })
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
    mintswarm_glossary::parse(text).map_err(|e| format!("{FILE}: {e}"))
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
    let from_artefact = match &request.changes {
        ChangesFrom::File(_) => None,
        ChangesFrom::Artefact(path) => {
            let changes = artefact_changes(path)?;
            if changes.is_empty() {
                let _ = writeln!(
                    stdout,
                    "{path}: `glossary` proposes no changes, so there is nothing to propose"
                );
                return Ok(Verdict::Clean);
            }
            Some(changes)
        }
    };
    let token = tracker::read_token(&|name| std::env::var_os(name))?;
    if !request.branch.starts_with(BRANCH_PREFIX) || !BranchName::is_valid(&request.branch) {
        return Err(format!(
            "--branch must be a valid branch under {BRANCH_PREFIX}"
        ));
    }
    if !BranchName::is_valid(&request.into) {
        return Err("--into must be a valid branch name".to_owned());
    }
    let (owner, name) = tracker::split_repo(&request.repo)?;
    let changes = match (from_artefact, &request.changes) {
        (Some(changes), _) => changes,
        (None, ChangesFrom::File(path)) => {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
            parse_changes(&text, path)?
        }
        (None, ChangesFrom::Artefact(_)) => unreachable!("an artefact's changes are read first"),
    };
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
        token: token.expose().to_owned(),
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
    let url = tracker::runtime()?.block_on(async {
        let limiter = Arc::new(ContentLimiter::new(Clock::system()));
        let pulls = PullWrites::new(GITHUB_API, owner, name, limiter).map_err(|e| e.to_string())?;
        let pull = pulls
            .open(
                &token,
                &branch,
                &BranchName(request.into.clone()),
                &title,
                &body(&summary, &request.source),
                false,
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

/// The glossary changes of the artefact at `path`, from its frontmatter's `glossary` key.
fn artefact_changes(path: &str) -> Result<Changes, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let document = frontmatter::read(&text).map_err(|e| format!("{path}: {e}"))?;
    let kind = document.frontmatter.header().artefact;
    let carries = matches!(
        document.frontmatter,
        mintswarm_domain::KindFrontmatter::Analysis(_)
            | mintswarm_domain::KindFrontmatter::Design(_)
            | mintswarm_domain::KindFrontmatter::Plan(_)
    );
    if !carries {
        return Err(format!(
            "{path}: a {} carries no glossary key; only an analysis, a design or a plan does",
            kind.as_str()
        ));
    }
    document
        .frontmatter
        .glossary()
        .cloned()
        .ok_or_else(|| format!("{path}: the frontmatter has no glossary key"))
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
    use mintswarm_config::parse_yaml;

    fn outcome(root: &Path, args: &[&str]) -> (Outcome, String) {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome = run(&argv, root, &mut out, &mut err);
        (outcome, String::from_utf8(err).expect("UTF-8"))
    }

    #[test]
    fn anything_but_propose_is_a_usage_error() {
        let dir = tempfile::tempdir().expect("a directory");
        for args in [&[][..], &["check"], &["pr-check", "--base", "abc"]] {
            let (verdict, err) = outcome(dir.path(), args);
            assert!(verdict.is_err(), "{args:?}");
            assert!(err.starts_with("glossary: usage:"), "{err}");
        }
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

    /// The complete bytes `apply`, `entry_block`, `title` and `body` give, for the inputs of the
    /// tests above and for inputs that use every field of an entry. The literals are the output
    /// of the code as it was before it moved into `mintswarm-glossary`.
    #[test]
    fn apply_title_and_body_give_these_exact_bytes() {
        let summary = |added: &[&str], changed: &[&str], removed: &[&str]| Summary {
            added: added.iter().map(|t| (*t).to_owned()).collect(),
            changed: changed.iter().map(|t| (*t).to_owned()).collect(),
            removed: removed.iter().map(|t| (*t).to_owned()).collect(),
        };

        let (out, done) = apply(
            SEED,
            &changes("terms:\n  - { term: \"Keeper\", definition: \"Merges at the approved head.\", kind: \"project\", replaces: [\"steward\"] }\n  - { term: \"decision\", definition: \"A standing choice.\", kind: \"project\", see: [\"keeper\"] }\n"),
        )
        .expect("applied");
        assert_eq!(
            out,
            "# The vocabulary.\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n\n  - term: \"Keeper\"\n    definition: >-\n      Merges at the approved head.\n    kind: \"project\"\n    replaces: [\"steward\"]\n\n  - term: \"decision\"\n    definition: >-\n      A standing choice.\n    kind: \"project\"\n    see: [\"keeper\"]\n"
        );
        assert_eq!(done, summary(&["decision"], &["Keeper"], &[]));

        let (out, done) = apply(SEED, &changes("remove: [\"BEE\"]\n")).expect("applied");
        assert_eq!(
            out,
            "# The vocabulary.\nterms:\n  - term: \"keeper\"\n    definition: >-\n      Merges.\n    kind: \"project\"\n    replaces: [\"steward\"]\n"
        );
        assert_eq!(done, summary(&[], &[], &["BEE"]));

        let words = "word ".repeat(40);
        let entry: Entry = serde_json::from_value(serde_json::json!({
            "term": "long", "definition": words.trim(), "kind": "domain"
        }))
        .expect("an entry");
        assert_eq!(
            entry_block(&entry),
            "  - term: \"long\"\n    definition: >-\n      word word word word word word word word word word word word word word word word word word\n      word word word word word word word word word word word word word word word word word word\n      word word word word\n    kind: \"domain\"\n"
        );

        let done = summary(&["decision"], &["keeper"], &[]);
        assert_eq!(
            title(&done),
            "docs(agents): glossary: add decision; change keeper"
        );
        assert_eq!(
            body(&done, "https://github.com/acme/w/issues/7#issuecomment-1"),
            "<!-- mintswarm: glossary -->\nGlossary changes, proposed by `mintswarm-runner tool glossary propose`.\n\n- **Adds:** `decision`\n- **Changes:** `keeper`\n\nSource: https://github.com/acme/w/issues/7#issuecomment-1\n"
        );

        let (out, done) = apply(
            SEED,
            &changes("remove: [\"bee\"]\nterms:\n  - { term: \"Keeper\", definition: \"Merges at the approved head.\", kind: \"project\", replaces: [\"steward\"] }\n  - { term: \"worker\", aliases: [\"hand\", \"Workers\"], definition: \"A process that takes one job at a time from the queue, runs its stage in a fresh worktree, and reports the outcome back to the plane.\", kind: \"domain\", see: [\"keeper\"], not: [\"bee\"], refs: [\"docs/architecture/runner.md\"], symbols: [\"Worker\", \"run_job\"], replaces: [\"drone\"] }\n"),
        )
        .expect("applied");
        assert_eq!(
            out,
            "# The vocabulary.\nterms:\n  - term: \"Keeper\"\n    definition: >-\n      Merges at the approved head.\n    kind: \"project\"\n    replaces: [\"steward\"]\n\n  - term: \"worker\"\n    aliases: [\"hand\", \"Workers\"]\n    definition: >-\n      A process that takes one job at a time from the queue, runs its stage in a fresh worktree,\n      and reports the outcome back to the plane.\n    kind: \"domain\"\n    see: [\"keeper\"]\n    not: [\"bee\"]\n    refs: [\"docs/architecture/runner.md\"]\n    symbols: [\"Worker\", \"run_job\"]\n    replaces: [\"drone\"]\n"
        );
        assert_eq!(done, summary(&["worker"], &["Keeper"], &["bee"]));
        assert_eq!(
            title(&done),
            "docs(agents): glossary: add worker; change Keeper; remove bee"
        );
        assert_eq!(
            body(&done, "https://github.com/acme/w/issues/9#issuecomment-2"),
            "<!-- mintswarm: glossary -->\nGlossary changes, proposed by `mintswarm-runner tool glossary propose`.\n\n- **Adds:** `worker`\n- **Changes:** `Keeper`\n- **Removes:** `bee`\n\nSource: https://github.com/acme/w/issues/9#issuecomment-2\n"
        );

        let add =
            changes("terms:\n  - { term: \"bee\", definition: \"Pushes.\", kind: \"project\" }\n");
        assert!(apply("", &add).is_err());
        let (out, done) = apply("# Nothing yet.\nterms : []\n", &add).expect("applied");
        assert_eq!(
            out,
            "# Nothing yet.\nterms : []\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n"
        );
        assert_eq!(done, summary(&["bee"], &[], &[]));

        let (out, done) = apply("# Nothing yet.\nterms: []", &add).expect("applied");
        assert_eq!(
            out,
            "# Nothing yet.\nterms: []\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n"
        );
        assert_eq!(done, summary(&["bee"], &[], &[]));
    }

    /// A plan whose frontmatter holds `glossary`, or no `glossary` key when it is `None`.
    fn plan(status: &str, glossary: Option<&str>) -> String {
        let key = glossary.map_or(String::new(), |g| format!("glossary: {g}\n"));
        format!(
            "---\nstatus: {status}\nartefact: plan\nquestions: []\nreason: \"An input is missing.\"\n\
             footprint: {{files: [a.md], estimated_lines: 1, production_lines: 1}}\n\
             size: {{value: XS, reasons: [One line.]}}\n{key}---\n# Plan: x\n\nOne line.\n"
        )
    }

    /// `propose --changes-from` on `text`, written to a file, with every other argument given.
    fn propose_from(text: &str) -> (Outcome, String, String) {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("artefact.md");
        std::fs::write(&path, text).expect("written");
        let argv: Vec<OsString> = [
            "propose",
            "--changes-from",
            path.to_str().expect("UTF-8"),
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
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome = run(&argv, dir.path(), &mut out, &mut err);
        (
            outcome,
            String::from_utf8(out).expect("UTF-8"),
            String::from_utf8(err).expect("UTF-8"),
        )
    }

    #[test]
    fn changes_from_an_artefact_without_changes_exits_0_with_nothing_sent() {
        for glossary in ["{terms: [], remove: []}", "{}"] {
            let (outcome, out, _) = propose_from(&plan("complete", Some(glossary)));
            assert_eq!(outcome, Ok(Verdict::Clean), "{glossary}");
            assert!(out.contains("nothing to propose"), "{out}");
        }
    }

    #[test]
    fn changes_from_an_artefact_read_its_frontmatter_first() {
        for (text, says) in [
            (
                "# Plan: x\n\n## Glossary\n\nNone.\n".to_owned(),
                "does not open with a --- line",
            ),
            (
                plan("complete", Some("{terms: [{term: x}]}")),
                "the frontmatter does not read",
            ),
            (plan("complete", None), "needs glossary"),
            (plan("failed", None), "the frontmatter has no glossary key"),
            (
                "---\nstatus: complete\nartefact: decomposition\nreason: \"\"\n\
                 children: [{key: a, kind: implementation, title: A}]\n---\n"
                    .to_owned(),
                "a decomposition carries no glossary key",
            ),
        ] {
            let (outcome, _, err) = propose_from(&text);
            assert!(outcome.is_err(), "{text}");
            assert!(err.starts_with("glossary: "), "{err}");
            assert!(err.contains(says), "{says}: {err}");
            assert!(!err.contains("MSW_TOKEN"), "{err}");
        }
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
        assert_eq!(
            propose_args(&full).map(|r| r.changes),
            Some(ChangesFrom::File("c.yaml".to_owned()))
        );
        let mut from = full;
        from[0] = "--changes-from";
        assert_eq!(
            propose_args(&from).map(|r| r.changes),
            Some(ChangesFrom::Artefact("c.yaml".to_owned()))
        );
        let both: Vec<&str> = full
            .iter()
            .copied()
            .chain(["--changes-from", "p.md"])
            .collect();
        assert_eq!(propose_args(&both), None);
        assert_eq!(propose_args(&full[2..]), None);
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
