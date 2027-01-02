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
//! - `changes --changes-from ARTEFACT.md --base COMMIT` lists the glossary changes of a stage
//!   artefact against the glossary at the base commit, as the approval packages show them, and
//!   commits, pushes and sends nothing. It prints one JSON object, `{"status", "adds",
//!   "changes", "removes"}`, from [`mintswarm_rules::render::glossary::listing`], the listing the
//!   auto-approval comment renders, so a package and the comment list the same changes.
//!   `status` is `none` (the artefact proposes nothing), `changes`, `unusable-plan` (its
//!   frontmatter does not read) or `unusable-glossary` (the glossary at the base, [`FILE`] or the
//!   files under `.mintswarm/glossary/`, cannot be read, or the base does not resolve in the
//!   worktree's repository); the three lists are empty unless it is `changes`. Each `adds` entry
//!   holds `term`, `kind` and `definition`; each `changes` entry those of the new entry, with
//!   `old_definition`, `old_kind` (null when the kind is unchanged), and `gains` and `loses`,
//!   each a list of `{list, items}` for the `aliases`, `see`, `not` and `replaces` that changed;
//!   each `removes` entry `term` and `definition`, null when the base does not hold the term.
//!   The texts are as the artefact and the glossary hold them. A relative ARTEFACT.md resolves
//!   against the worktree. It exits 0 on every status, and 2, with one `glossary: ` line on
//!   stderr, on a usage error or an artefact that cannot be read.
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
//! the other entries' text stay as they are, and a PR's diff shows only what changed. The
//! edit itself and the PR's title and body are `mintswarm_glossary::apply`'s.
//!
//! `--changes-from` takes the changes from an approved stage artefact instead (an analysis, a
//! design document or a plan): its frontmatter's `glossary` key, as
//! `.mintswarm/pipelines/fragments/glossary.md` defines it, holds the changes in the changes file's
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

use mintswarm_domain::glossary::{self, Changes, Entry, FILE};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{
    self, BranchName, Identity, PushOutcome, Remote, RemoteHead, RepoPath, Vcs,
};
use mintswarm_github::{Clock, ContentLimiter, GITHUB_API, PullWrites};
use mintswarm_glossary::changes::parse_changes;
use mintswarm_glossary::{apply, body, decode, title};
use mintswarm_proto::frontmatter::KindFrontmatter;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter;
use mintswarm_rules::render::glossary::{Change, Listing, Removal, kind_name, listing};
use serde_json::json;

use super::tracker;
use crate::exec::git::{FileChange, GitStore, glossary_files};

/// The usage line, of both forms.
pub const USAGE: &str = "usage: mintswarm-runner tool glossary --worktree DIR propose (--changes FILE | --changes-from ARTEFACT.md) --base COMMIT --into BRANCH --branch mintswarm-glossary/NAME --repo OWNER/NAME --source URL [--title TITLE]; mintswarm-runner tool glossary --worktree DIR changes --changes-from ARTEFACT.md --base COMMIT";

/// The label a proposal's PR carries: decoration, so people can tell the workflow's PRs apart.
/// Nothing relies on it; the branch, under [`BRANCH_PREFIX`], is what qualifies a PR.
pub const LABEL: &str = "mintswarm:glossary";
/// The prefix of every branch a proposal pushes: a namespace only the runner App can write.
pub const BRANCH_PREFIX: &str = "mintswarm-glossary/";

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
    let (command, rest) = match args.as_slice() {
        [command @ ("propose" | "changes"), rest @ ..] => (*command, rest),
        _ => return usage(stderr, USAGE.to_owned()),
    };
    if command == "changes" {
        return match changes_args(rest) {
            None => usage(stderr, USAGE.to_owned()),
            Some((artefact, base)) => match list_changes(artefact, base, worktree) {
                Ok(listing) => {
                    let _ = writeln!(stdout, "{listing}");
                    let _ = stdout.flush();
                    Ok(Verdict::Clean)
                }
                Err(message) => usage(stderr, message),
            },
        };
    }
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
    let remote = Remote {
        name: "origin".to_owned(),
        url: format!("https://github.com/{owner}/{name}.git"),
    };
    let branch = BranchName(request.branch.clone());
    match store
        .push(
            &branch,
            &commit,
            RemoteHead::Absent,
            &remote,
            vcs::Token::new(token.expose()),
        )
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
    let kind = document.frontmatter.kind();
    let carries = matches!(
        document.frontmatter,
        KindFrontmatter::Analysis(_) | KindFrontmatter::Design(_) | KindFrontmatter::Plan(_)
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

/// `changes`' arguments: the artefact and the base, each given once.
fn changes_args<'a>(args: &[&'a str]) -> Option<(&'a str, &'a str)> {
    match args {
        ["--changes-from", artefact, "--base", base]
        | ["--base", base, "--changes-from", artefact] => Some((artefact, base)),
        _ => None,
    }
}

/// The JSON object `changes` prints for the artefact at `path`, against the glossary at `base`
/// in the repository of `worktree`; an artefact that cannot be read is an error.
fn list_changes(path: &str, base: &str, worktree: &Path) -> Result<String, String> {
    let document =
        std::fs::read(worktree.join(path)).map_err(|e| format!("cannot read {path}: {e}"))?;
    let files = GitStore::open_checkout(worktree).ok().and_then(|checkout| {
        let commit = checkout.store.resolve_rev(base).ok().flatten()?;
        glossary_files(&checkout.store, &commit).ok()
    });
    let json = match listing(&document, files.as_deref()) {
        Listing::UnusablePlan => changes_json("unusable-plan", &[], &[], &[]),
        Listing::NoChanges => changes_json("none", &[], &[], &[]),
        Listing::UnusableGlossary => changes_json("unusable-glossary", &[], &[], &[]),
        Listing::Changes {
            adds,
            changes,
            removes,
        } => changes_json("changes", &adds, &changes, &removes),
    };
    Ok(json.to_string())
}

/// The object `changes` prints.
fn changes_json(
    status: &str,
    adds: &[Entry],
    changes: &[Change],
    removes: &[Removal],
) -> serde_json::Value {
    let row = |entry: &Entry| {
        json!({
            "term": entry.term.as_str(),
            "kind": kind_name(entry.kind),
            "definition": entry.definition,
        })
    };
    let changes: Vec<serde_json::Value> = changes
        .iter()
        .map(|change| {
            let (mut gains, mut loses) = (Vec::new(), Vec::new());
            for (list, gained, lost) in change.lists() {
                if !gained.is_empty() {
                    gains.push(json!({"list": list, "items": gained}));
                }
                if !lost.is_empty() {
                    loses.push(json!({"list": list, "items": lost}));
                }
            }
            let mut value = row(&change.entry);
            let old_kind =
                (change.old.kind != change.entry.kind).then(|| kind_name(change.old.kind));
            let object = value.as_object_mut().expect("a row is an object");
            object.insert("old_definition".into(), json!(change.old.definition));
            object.insert("old_kind".into(), json!(old_kind));
            object.insert("gains".into(), json!(gains));
            object.insert("loses".into(), json!(loses));
            value
        })
        .collect();
    let removes: Vec<serde_json::Value> = removes
        .iter()
        .map(|removal| {
            json!({
                "term": removal.term.as_str(),
                "definition": removal.old.as_ref().map(|old| old.definition.as_str()),
            })
        })
        .collect();
    json!({
        "status": status,
        "adds": adds.iter().map(row).collect::<Vec<_>>(),
        "changes": changes,
        "removes": removes,
    })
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
