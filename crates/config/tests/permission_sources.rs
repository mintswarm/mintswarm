//! The sources of the permission policy: what `read_grants` reads of the permission tree and what
//! it refuses, what `refused_stage_files` finds, and the policy `project_policy` builds.

#![cfg(test)]

use std::collections::BTreeMap;
use std::future::{Future, ready};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use mintswarm_config::{
    GrantsError, LocationReader, project_policy, read_grants, refused_stage_files,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::{Host, RepoReadError};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::permissions::{
    Ceiling, CeilingFile, Effect, Matcher, PolicyBuild, ShellMatcher,
};
use mintswarm_domain::project::Location;
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};

const COMMIT: &str = "1111111111111111111111111111111111111111";
const PLAN: &str = "---\nname: plan\ndescription: Plans.\ncapabilities: [read, shell, shell]\n\
                    tier: strong\n---\nPlan.\n";
const REVIEW: &str = "---\nname: review\ndescription: Reviews.\ncapabilities: [read]\n\
                      tier: strong\n---\nReview.\n";

/// A reader that lists `entries`, whatever it is asked, or fails, and reads `files`.
#[derive(Default)]
struct Tree {
    files: BTreeMap<Vec<u8>, Vec<u8>>,
    entries: Vec<Entry>,
    /// Files the listing names whatever path it is asked for.
    strays: Vec<RepoPath>,
    list_error: Option<RepoReadError>,
    read_error: Option<RepoReadError>,
}

impl Tree {
    fn file(mut self, path: &[u8], text: &str) -> Tree {
        self.files.insert(path.to_vec(), text.as_bytes().to_vec());
        self.entry(path, EntryKind::File)
    }

    fn entry(mut self, path: &[u8], kind: EntryKind) -> Tree {
        self.entries.push(Entry {
            path: RepoPath(path.to_vec()),
            kind,
        });
        self
    }
}

impl LocationReader for Tree {
    fn read(
        &self,
        _: &Location,
        _: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        ready(match &self.read_error {
            Some(error) => Err(error.clone()),
            None => Ok(self.files.get(&path.0).cloned()),
        })
    }

    fn list(
        &self,
        _: &Location,
        _: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send {
        let mut listing = Listing::of_entries(path, self.entries.clone());
        listing.files.extend(self.strays.clone());
        ready(self.list_error.clone().map_or(Ok(listing), Err))
    }
}

/// The grants of `tree` with the settings location at `at`.
fn grants(tree: &Tree, at: &str) -> Result<BTreeMap<String, Vec<u8>>, GrantsError> {
    let location = Location {
        host: Host::Github,
        repository: "acme/widgets".to_owned(),
        git_ref: BranchName("main".to_owned()),
        path: at.to_owned(),
        installation_id: None,
    };
    let commit = RevId(COMMIT.to_owned());
    let mut future = pin!(read_grants(tree, &location, &commit));
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

/// A grant of `plan` for `shell` at the path its matcher `text` asks for, and its document.
fn shell_grant(effect: &str, text: &str) -> (String, String) {
    let matcher = Matcher::Shell(ShellMatcher::parse(text, false).expect("a matcher"));
    (
        format!("permissions/plan/shell/{}", matcher.file_name()),
        format!("version: 1\neffect: {effect}\nmatch: \"{text}\"\n"),
    )
}

/// The policy of the stages `plan` and `review` with `files` as grants.
fn policy(ceiling: Option<&CeilingFile>, files: &[(&str, &[u8])]) -> PolicyBuild {
    let grants = files
        .iter()
        .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
        .collect();
    let stage_file = |name: &str| {
        let text = match name {
            "pipelines/agents/plan.md" => PLAN,
            "pipelines/agents/review.md" => REVIEW,
            _ => return None,
        };
        Some((format!(".mintswarm/{name}"), text.as_bytes()))
    };
    project_policy(stage_file, ceiling, &grants).expect("the stage files parse")
}

#[test]
fn grants_are_read_by_their_paths_under_the_location() {
    let (path, text) = shell_grant("deny", "git push");
    for (at, prefix) in [(".mintswarm", ".mintswarm/"), ("", "")] {
        let tree = Tree::default()
            .file(format!("{prefix}{path}").as_bytes(), &text)
            .file(format!("{prefix}settings.yaml").as_bytes(), "{}\n");
        let read = grants(&tree, at).expect("the grants read");
        assert_eq!(
            read,
            BTreeMap::from([(path.clone(), text.as_bytes().to_vec())]),
            "{at:?}"
        );
        let build = policy(None, &[(&path, read[&path].as_slice())]);
        assert!(build.errors.is_empty(), "{:?}", build.errors);
        let plan = build.policy.agent("plan").expect("an agent");
        assert_eq!(plan.deny[0].source.path(), path);
    }
    // Nothing at the tree's path is a project without grants.
    let none = Tree::default().file(b".mintswarm/settings.yaml", "{}\n");
    assert_eq!(grants(&none, ".mintswarm"), Ok(BTreeMap::new()));
}

#[test]
fn no_entry_of_another_kind_is_lost() {
    let under: &[u8] = b".mintswarm/permissions/plan/shell/x.yaml";
    let tree: &[u8] = b".mintswarm/permissions";
    for kind in [
        EntryKind::Link,
        EntryKind::Submodule,
        EntryKind::NestedRepository,
        EntryKind::EmptyDirectory,
        EntryKind::Other,
    ] {
        for at in [under, tree, b".mintswarm"] {
            let error = grants(&Tree::default().entry(at, kind), ".mintswarm");
            let refused = Entry {
                path: RepoPath(at.to_vec()),
                kind,
            };
            assert_eq!(error, Err(GrantsError::Refused(vec![refused])), "{kind}");
        }
    }
    // A file in the tree's place, and every refused entry at once.
    let file = Tree::default().file(tree, "x");
    assert!(matches!(
        grants(&file, ".mintswarm"),
        Err(GrantsError::Refused(_))
    ));
    let two = Tree::default()
        .entry(b".mintswarm/permissions/a", EntryKind::Link)
        .file(b".mintswarm/permissions/b/shell/x.yaml", "x")
        .entry(b".mintswarm/permissions/c", EntryKind::Submodule);
    let Err(GrantsError::Refused(entries)) = grants(&two, ".mintswarm") else {
        panic!("the entries are refused");
    };
    assert_eq!(entries.len(), 2);
}

#[test]
fn a_tree_that_cannot_be_read_is_an_error() {
    let file: &[u8] = b"permissions/plan/shell/x.yaml";
    let limited = || RepoReadError::RateLimited { retry_after: None };
    let case = |tree: Tree, path: &str, error: RepoReadError| {
        let path = path.to_owned();
        assert_eq!(grants(&tree, ""), Err(GrantsError::Read { path, error }));
    };
    let listing_fails = Tree {
        list_error: Some(RepoReadError::OutOfRepository),
        ..Tree::default()
    };
    case(listing_fails, "permissions", RepoReadError::OutOfRepository);
    let read_fails = Tree {
        read_error: Some(limited()),
        ..Tree::default()
    };
    let named = "permissions/plan/shell/x.yaml";
    case(read_fails.file(file, "x"), named, limited());
    // Listed, and absent when read.
    let gone = Tree::default().entry(file, EntryKind::File);
    case(gone, named, RepoReadError::Unexpected);
    let not_text = Tree::default().file(b"permissions/\xff", "x");
    case(not_text, "permissions/\u{fffd}", RepoReadError::InvalidPath);
}

#[test]
fn a_path_outside_the_tree_is_an_untolerated_error() {
    for stray in ["elsewhere/x.yaml", ".mintswarm-old/permissions/x.yaml"] {
        let mut tree = Tree::default();
        tree.files.insert(stray.into(), b"x".to_vec());
        tree.strays.push(RepoPath(stray.into()));
        let read = grants(&tree, ".mintswarm").expect("the file reads");
        assert_eq!(read.keys().collect::<Vec<_>>(), [stray]);
        let build = policy(None, &[(stray, b"x")]);
        assert_eq!(build.errors.len(), 1);
        assert_eq!(build.errors[0].code(), "UnreadableRule");
        assert!(!build.errors[0].is_tolerated());
        assert!(build.dropped.is_empty());
    }
}

#[test]
fn a_grant_that_does_not_parse_may_be_a_deny() {
    let path = "permissions/plan/shell/x.yaml";
    for (bytes, effect) in [
        (&b"\xff\xfe"[..], None),
        (b"effect: [\n", None),
        (b"", None),
        (b"effect: deny\n", Some(Effect::Deny)),
        (b"effect: allow\n", Some(Effect::Allow)),
    ] {
        let build = policy(None, &[(path, bytes)]);
        let [error] = build.errors.as_slice() else {
            panic!("{bytes:?}: {:?}", build.errors);
        };
        assert_eq!(error.code(), "UnreadableRule");
        assert_eq!(error.effect, effect, "{bytes:?}");
        assert_eq!(error.is_tolerated(), effect == Some(Effect::Allow));
    }
}

#[test]
fn the_policy_takes_capabilities_from_the_stage_files_and_the_ceiling_limits_them() {
    let ceiling = CeilingFile {
        path: ".mintswarm/ceiling.yaml".to_owned(),
        blob: sha256_hex(b"ceiling"),
        ceiling: Ceiling::load(Some(serde_json::json!({"capabilities": ["read"]})))
            .expect("a ceiling"),
    };
    let build = policy(Some(&ceiling), &[]);
    let names: Vec<&str> = build.policy.agents().map(|(name, _)| name).collect();
    assert_eq!(names, ["plan", "review"]);
    let [error] = build.errors.as_slice() else {
        panic!("{:?}", build.errors);
    };
    assert_eq!(error.code(), "CapabilityBeyondCeiling");
    assert_eq!(error.file, ".mintswarm/pipelines/agents/plan.md");
    assert_eq!(error.agent.as_deref(), Some("plan"));
    assert!(!error.is_tolerated());

    let broken = project_policy(
        |name| (name == "pipelines/agents/plan.md").then(|| (name.to_owned(), &b"# Plan\n"[..])),
        None,
        &BTreeMap::new(),
    )
    .expect_err("no stage definition");
    assert_eq!(broken.path, "pipelines/agents/plan.md");
}

#[test]
fn what_stands_in_a_stage_files_place_is_found_once() {
    let entry = |path: &str, kind| Entry {
        path: RepoPath(path.as_bytes().to_vec()),
        kind,
    };
    let plain = entry(".mintswarm/pipelines/agents/review.md", EntryKind::File);
    let find = |odd: Entry| {
        let dir = RepoPath(b".mintswarm".to_vec());
        refused_stage_files(
            &Listing::of_entries(&dir, [plain.clone(), odd]),
            ".mintswarm",
        )
    };
    for odd in [
        entry(".mintswarm/pipelines/agents/plan.md", EntryKind::Link),
        entry(".mintswarm/pipelines/agents/plan.md", EntryKind::Submodule),
        // On the way to every stage file, and named once.
        entry(".mintswarm/pipelines/agents", EntryKind::Link),
        entry(".mintswarm", EntryKind::Link),
    ] {
        assert_eq!(find(odd.clone()), [odd]);
    }
    let directory = find(entry(
        ".mintswarm/pipelines/agents/plan.md/x",
        EntryKind::File,
    ));
    assert_eq!(
        directory,
        [entry(
            ".mintswarm/pipelines/agents/plan.md",
            EntryKind::Directory
        )]
    );
    // A link that is in no stage file's way.
    assert!(
        find(entry(
            ".mintswarm/pipelines/agents/README.md",
            EntryKind::Link
        ))
        .is_empty()
    );
}
