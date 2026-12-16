//! The landing floor's reads: the fresh object store with a head, the single merge base and the
//! root listings, the `--unified=0` hunks mapped to the raw changes, the landing bundle with the
//! facts read, and the landing decision's binding, on job repositories whose trees are built with
//! plumbing.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::BaseRef;
use mintswarm_domain::vcs::{DiffOpts, FileChange, Vcs};
use mintswarm_rules::binding::digest;
use mintswarm_rules::landing_floor::{self, Hunk};
use tempfile::TempDir;

use super::super::bundle::{
    BundleError, LandingInputs, landing_decision_binding, landing_floor_bundle, read_facts,
};
use super::super::diff::{self, Block};
use super::super::read;
use super::super::{FreshStore, FreshStoreError, GitError};
use super::{commit_with, fixture_command, fixture_git, git_probe, run_fixture, text};

/// A gitlink target that is not in any repository.
const GITLINK_A: &str = "0123456789abcdef0123456789abcdef01234567";
/// Another one.
const GITLINK_B: &str = "1123456789abcdef0123456789abcdef01234567";

/// One entry to put in a tree: its path, its mode and its object id.
type Entry = (Vec<u8>, String, String);

/// One file of a tree: its path, its mode and its bytes (the target id, for a gitlink).
type File<'a> = (&'a [u8], &'a str, &'a [u8]);

/// A job repository with a working tree, whose commits are built with plumbing so their trees
/// may hold gitlinks and names that are not UTF-8.
struct Repo {
    _dir: TempDir,
    work: PathBuf,
    commits: std::cell::Cell<u64>,
}

impl Repo {
    fn new() -> Repo {
        let dir = TempDir::new().unwrap();
        let work = dir.path().join("work");
        run_fixture(
            fixture_command(None),
            &[
                OsString::from("init"),
                OsString::from("-q"),
                OsString::from("-b"),
                OsString::from("master"),
                work.clone().into_os_string(),
            ],
            b"",
        );
        Repo {
            _dir: dir,
            work,
            commits: std::cell::Cell::new(0),
        }
    }

    fn git_dir(&self) -> PathBuf {
        self.work.join(".git")
    }

    fn plumb(&self, args: &[&str], stdin: &[u8]) -> String {
        text(&run_fixture(
            fixture_command(Some(&self.git_dir())),
            args,
            stdin,
        ))
    }

    /// The tree of `files`, built level by level with `mktree`.
    fn tree(&self, files: &[Entry]) -> String {
        let mut here: Vec<(String, Vec<u8>, String)> = Vec::new();
        let mut dirs: BTreeMap<Vec<u8>, Vec<Entry>> = BTreeMap::new();
        for (path, mode, id) in files {
            match path.iter().position(|&byte| byte == b'/') {
                Some(slash) => dirs.entry(path[..slash].to_vec()).or_default().push((
                    path[slash + 1..].to_vec(),
                    mode.clone(),
                    id.clone(),
                )),
                None => here.push((mode.clone(), path.clone(), id.clone())),
            }
        }
        for (name, entries) in dirs {
            here.push(("040000".to_owned(), name, self.tree(&entries)));
        }
        let mut input = Vec::new();
        for (mode, name, id) in &here {
            let kind = match mode.as_str() {
                "040000" => "tree",
                "160000" => "commit",
                _ => "blob",
            };
            input.extend_from_slice(format!("{mode} {kind} {id}\t").as_bytes());
            input.extend_from_slice(name);
            input.push(0);
        }
        self.plumb(&["mktree", "-z", "--missing"], &input)
    }

    /// A commit of `files` on `parents`, with a branch of its own so the job repository
    /// advertises it.
    fn commit(&self, files: &[File<'_>], parents: &[&str]) -> String {
        let entries: Vec<Entry> = files
            .iter()
            .map(|(path, mode, data)| {
                let id = if *mode == "160000" {
                    String::from_utf8(data.to_vec()).unwrap()
                } else {
                    self.plumb(&["hash-object", "-w", "--stdin"], data)
                };
                (path.to_vec(), (*mode).to_owned(), id)
            })
            .collect();
        let tree = self.tree(&entries);
        let n = self.commits.get() + 1;
        self.commits.set(n);
        let id = commit_with(
            &self.git_dir(),
            &tree,
            parents,
            format!("commit {n}").as_bytes(),
            None,
            1_700_000_000 + n,
        )
        .0;
        fixture_git(
            &self.git_dir(),
            &["update-ref", &format!("refs/heads/c{n}"), &id],
        );
        id
    }

    fn fresh(&self, base: &str, head: &str) -> Result<FreshStore, FreshStoreError> {
        FreshStore::from_checkout_with_head(&self.work, base, head, &git_probe(Some("2.45.0")))
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.work.join(name), bytes).unwrap();
    }
}

/// The config's source path: the in-tree definitions directory's `config.yaml`.
fn config_path() -> String {
    format!(
        "{}/{}",
        mintswarm_config::DEFINITIONS_DIR,
        mintswarm_config::CONFIG_FILE
    )
}

fn file<'a>(path: &'a str, data: &'a [u8]) -> File<'a> {
    (path.as_bytes(), "100644", data)
}

/// The raw changes with numstat counts from `from` to `to` in the fresh store.
fn changes(fresh: &FreshStore, from: &RevId, to: &RevId) -> Vec<FileChange> {
    let opts = DiffOpts {
        numstat: true,
        added: false,
        raw: true,
        patch: false,
    };
    fresh.store().diff(from, to, opts, &[]).unwrap().files
}

fn hunk(old_start: u64, old_lines: u64, new_start: u64, new_lines: u64) -> Hunk {
    Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
    }
}

// --- the fresh store with a head ------------------------------------------------------------

#[test]
fn a_fresh_store_with_a_head_fetches_and_peels_both() {
    let repo = Repo::new();
    let base = repo.commit(&[file("a.txt", b"a\n")], &[]);
    let head = repo.commit(&[file("a.txt", b"b\n")], &[&base]);
    // an annotated tag of the head, which must be peeled
    repo.plumb(&["tag", "-a", "-m", "v", "v-head", &head], b"");
    let fresh = repo.fresh(&base, "v-head").unwrap();
    assert_eq!(fresh.base().commit.0, base);
    let got = fresh.head().unwrap();
    assert_eq!(got.reference, "v-head");
    assert_eq!(got.commit.0, head);
    assert_eq!(
        fresh
            .store()
            .read_blob(&got.commit, &super::path(b"a.txt"))
            .unwrap(),
        Some(b"b\n".to_vec())
    );
    assert_eq!(
        fresh
            .store()
            .read_blob(&fresh.base().commit, &super::path(b"a.txt"))
            .unwrap(),
        Some(b"a\n".to_vec())
    );
    // the plan floor's constructor holds no head
    assert!(repo.fresh_base_only(&base).head().is_none());
}

impl Repo {
    fn fresh_base_only(&self, base: &str) -> FreshStore {
        FreshStore::from_checkout(&self.work, base, &git_probe(Some("2.45.0"))).unwrap()
    }
}

#[test]
fn an_unresolved_head_is_named_as_the_head() {
    let repo = Repo::new();
    let base = repo.commit(&[file("a.txt", b"a\n")], &[]);
    let refused = repo.fresh(&base, "no-such-head").unwrap_err();
    assert!(
        matches!(refused, FreshStoreError::HeadUnresolved(_)),
        "{refused:?}"
    );
    assert_eq!(
        refused.to_string(),
        "head ref 'no-such-head' does not resolve to a commit"
    );
    // an unresolved base keeps the base's text
    let refused = repo.fresh("no-such-base", &base).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "base ref 'no-such-base' does not resolve to a commit"
    );
}

#[test]
fn a_replace_ref_on_the_head_does_not_reach_the_store() {
    let repo = Repo::new();
    let base = repo.commit(&[file("a.txt", b"a\n")], &[]);
    let head = repo.commit(&[file("a.txt", b"head\n")], &[&base]);
    let decoy = repo.commit(&[file("a.txt", b"decoy\n")], &[&base]);
    fixture_git(
        &repo.git_dir(),
        &["update-ref", &format!("refs/replace/{head}"), &decoy],
    );
    assert_eq!(
        fixture_git(
            &repo.git_dir(),
            &["cat-file", "blob", &format!("{head}:a.txt")]
        ),
        b"decoy\n",
        "plain git follows the replace ref"
    );
    let fresh = repo.fresh(&base, &head).unwrap();
    let got = &fresh.head().unwrap().commit;
    assert_eq!(got.0, head);
    assert_eq!(
        fresh
            .store()
            .read_blob(got, &super::path(b"a.txt"))
            .unwrap(),
        Some(b"head\n".to_vec())
    );
}

// --- merge base and listings ----------------------------------------------------------------

#[test]
fn a_criss_cross_history_has_gits_single_merge_base() {
    let repo = Repo::new();
    let root = repo.commit(&[file("f", b"0\n")], &[]);
    let x = repo.commit(&[file("f", b"x\n")], &[&root]);
    let y = repo.commit(&[file("f", b"y\n")], &[&root]);
    // each side merges the other: two best common ancestors
    let left = repo.commit(&[file("f", b"l\n")], &[&x, &y]);
    let right = repo.commit(&[file("f", b"r\n")], &[&y, &x]);
    let fresh = repo.fresh(&left, &right).unwrap();
    let store = fresh.store();
    let (a, b) = (RevId(left.clone()), RevId(right.clone()));
    let all = store.merge_bases(&a, &b).unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    let one = read::merge_base(store, &a, &b).unwrap().unwrap();
    assert!(all.contains(&one));
    let git = text(&fixture_git(
        &repo.git_dir(),
        &["merge-base", &left, &right],
    ));
    assert_eq!(one.0, git);
}

#[test]
fn unrelated_histories_have_no_merge_base() {
    let repo = Repo::new();
    let one = repo.commit(&[file("f", b"1\n")], &[]);
    let other = repo.commit(&[file("g", b"2\n")], &[]);
    let fresh = repo.fresh(&one, &other).unwrap();
    assert_eq!(
        read::merge_base(fresh.store(), &RevId(one), &RevId(other)).unwrap(),
        None
    );
}

#[test]
fn a_root_listing_gives_each_kind_and_raw_names() {
    let repo = Repo::new();
    let base = repo.commit(
        &[
            file("README", b"r\n"),
            file("dir/inner", b"i\n"),
            (b"sub", "160000", GITLINK_A.as_bytes()),
            (b"odd\xffname", "100644", b"o\n"),
        ],
        &[],
    );
    let fresh = repo.fresh(&base, &base).unwrap();
    let listing = read::tree_entries(fresh.store(), &base).unwrap();
    let got: Vec<(&str, &[u8])> = listing
        .iter()
        .map(|item| (item.kind.as_str(), item.name.as_slice()))
        .collect();
    assert_eq!(
        got,
        [
            ("blob", b"README".as_slice()),
            ("tree", b"dir".as_slice()),
            ("blob", b"odd\xffname".as_slice()),
            ("commit", b"sub".as_slice()),
        ]
    );
    let dir = &listing[1];
    let inner = read::tree_entries(fresh.store(), &dir.id).unwrap();
    assert_eq!(inner.len(), 1);
    assert_eq!(inner[0].name, b"inner");
    assert!(matches!(
        read::tree_entries(fresh.store(), "HEAD"),
        Err(GitError::RevisionSyntax(_))
    ));
}

// --- hunks ----------------------------------------------------------------------------------

const RUST_BASE: &[u8] = b"fn main() {\n    let a = 1;\n    let b = 2;\n}\n";
const RUST_HEAD: &[u8] = b"fn main() {\n    let a = 1;\n    let b = 3;\n}\n";

/// A base and a head with every kind of change the hunks must map.
fn every_change(repo: &Repo) -> (String, String) {
    let base = repo.commit(
        &[
            file("a.txt", b"one\ntwo\nthree\n"),
            file("bin2link", b"\0bin"),
            file("data.bin", b"\0\x01"),
            file("gone.txt", b"bye\n"),
            file("lib.rs", RUST_BASE),
            file("mode.sh", b"#!/bin/sh\n"),
            file("nonl", b"x"),
            (b"sub", "160000", GITLINK_A.as_bytes()),
            file("tolink", b"x\ny\n"),
            file("zz.txt", b"z\n"),
        ],
        &[],
    );
    let head = repo.commit(
        &[
            file("a.txt", b"one\nTWO\nthree\nfour\n"),
            file("added.txt", b"diff --git a/x b/x\nplain\n"),
            (b"bin2link", "120000", b"tgt"),
            file("data.bin", b"\0\x02"),
            file("lib.rs", RUST_HEAD),
            (b"mode.sh", "100755", b"#!/bin/sh\n"),
            file("nonl", b"x\ny"),
            ("q\"é.txt".as_bytes(), "100644", b"new\n"),
            (b"sub", "160000", GITLINK_B.as_bytes()),
            (b"tolink", "120000", b"target"),
            file("zz.txt", b"Z\n"),
        ],
        &[&base],
    );
    (base, head)
}

#[test]
fn every_kind_of_change_maps_to_its_hunks() {
    let repo = Repo::new();
    let (base, head) = every_change(&repo);
    let fresh = repo.fresh(&base, &head).unwrap();
    let (from, to) = (RevId(base), RevId(head));
    let changes = changes(&fresh, &from, &to);
    let hunks = diff::hunks(fresh.store(), &from, &to, &changes).unwrap();
    assert_eq!(hunks.len(), changes.len());
    let by_path: BTreeMap<String, Option<Vec<Hunk>>> = changes
        .iter()
        .zip(&hunks)
        .map(|(change, hunks)| {
            (
                String::from_utf8(change.path.0.clone()).unwrap(),
                hunks.clone(),
            )
        })
        .collect();
    let want: BTreeMap<String, Option<Vec<Hunk>>> = [
        // a text edit: one changed line and one appended
        ("a.txt", Some(vec![hunk(2, 1, 2, 1), hunk(3, 0, 4, 1)])),
        // an added file whose content line starts with `diff --git`
        ("added.txt", Some(vec![hunk(0, 0, 1, 2)])),
        // a binary file replaced by a symlink: two blocks, not measured
        ("bin2link", None),
        // a binary file
        ("data.bin", None),
        // a deleted file
        ("gone.txt", Some(vec![hunk(1, 1, 0, 0)])),
        // a heading after the closing `@@`
        ("lib.rs", Some(vec![hunk(3, 1, 3, 1)])),
        // a mode-only change: no index line, no hunks
        ("mode.sh", Some(vec![])),
        // a missing final newline on both sides
        ("nonl", Some(vec![hunk(1, 1, 1, 2)])),
        // a non-ASCII path with a quote, quoted in the patch's headers
        ("q\"é.txt", Some(vec![hunk(0, 0, 1, 1)])),
        // a gitlink, measured as one line
        ("sub", Some(vec![hunk(1, 1, 1, 1)])),
        // a text file replaced by a symlink: two blocks merged into one hunk
        ("tolink", Some(vec![hunk(1, 2, 1, 1)])),
        // the entry after the type changes still maps
        ("zz.txt", Some(vec![hunk(1, 1, 1, 1)])),
    ]
    .into_iter()
    .map(|(path, hunks)| (path.to_owned(), hunks))
    .collect();
    assert_eq!(by_path, want);
    // the hunk totals are numstat's counts wherever numstat measures
    for (change, hunks) in changes.iter().zip(&hunks) {
        match (change.lines, hunks) {
            (Some((added, deleted)), Some(hunks)) => {
                assert_eq!(hunks.iter().map(|h| h.new_lines).sum::<u64>(), added);
                assert_eq!(hunks.iter().map(|h| h.old_lines).sum::<u64>(), deleted);
            }
            (None, None) => {}
            other => panic!("{:?}: {other:?}", change.path),
        }
    }
}

#[test]
fn a_binary_file_replaced_by_a_symlink_takes_two_blocks() {
    let repo = Repo::new();
    let base = repo.commit(&[file("b", b"\0bin"), file("c", b"1\n")], &[]);
    let head = repo.commit(&[(b"b", "120000", b"tgt"), file("c", b"2\n")], &[&base]);
    let fresh = repo.fresh(&base, &head).unwrap();
    let (from, to) = (RevId(base), RevId(head));
    let changes = changes(&fresh, &from, &to);
    assert_eq!(changes[0].lines, None, "numstat does not measure it");
    let hunks = diff::hunks(fresh.store(), &from, &to, &changes).unwrap();
    assert_eq!(hunks, [None, Some(vec![hunk(1, 1, 1, 1)])]);
}

#[test]
fn a_hunk_header_ending_with_a_heading_parses() {
    let patch = b"diff --git a/x b/x\nindex aaaa..bbbb 100644\n--- a/x\n+++ b/x\n\
                  @@ -1,0 +2 @@ x\n+y\n@@ -5 +6,0 @@ fn heading() {\n-gone\n";
    let blocks = diff::parse_patch(patch).unwrap();
    assert_eq!(
        blocks,
        [Block {
            index: Some((b"aaaa".to_vec(), b"bbbb".to_vec())),
            hunks: vec![hunk(1, 0, 2, 1), hunk(5, 1, 6, 0)],
        }]
    );
    // the Rust file of `every_change` gets its heading from git
    let repo = Repo::new();
    let base = repo.commit(&[file("lib.rs", RUST_BASE)], &[]);
    let head = repo.commit(&[file("lib.rs", RUST_HEAD)], &[&base]);
    let fresh = repo.fresh(&base, &head).unwrap();
    let raw = fresh
        .store()
        .git([
            "diff",
            "--unified=0",
            "--no-color",
            base.as_str(),
            head.as_str(),
            "--",
        ])
        .unwrap();
    assert!(
        String::from_utf8_lossy(&raw).contains("@@ -3 +3 @@ fn main() {"),
        "{}",
        String::from_utf8_lossy(&raw)
    );
}

#[test]
fn a_patch_that_does_not_fit_is_a_parse_error() {
    for patch in [
        // a hunk that ends before its counts
        b"diff --git a/x b/x\nindex a..b\n@@ -1,2 +1 @@\n-one\n".as_slice(),
        // a context line in a patch without context
        b"diff --git a/x b/x\nindex a..b\n@@ -1 +1 @@\n one\n+two\n",
        // output before the first block
        b"index a..b\n",
        // a header line after a hunk
        b"diff --git a/x b/x\nindex a..b\n@@ -1 +1 @@\n-a\n+b\nold mode 100644\n",
        // a malformed hunk header
        b"diff --git a/x b/x\nindex a..b\n@@ -1 +1 @\n",
        // an unknown header line
        b"diff --git a/x b/x\nsimilarity index 90%\n",
    ] {
        assert!(
            matches!(diff::parse_patch(patch), Err(GitError::Parse { .. })),
            "{}",
            String::from_utf8_lossy(patch)
        );
    }
}

#[test]
fn blocks_that_do_not_match_the_raw_changes_are_a_parse_error() {
    let repo = Repo::new();
    let base = repo.commit(&[file("a", b"1\n"), file("b", b"x\n")], &[]);
    let head = repo.commit(&[file("a", b"2\n"), file("b", b"y\n")], &[&base]);
    let fresh = repo.fresh(&base, &head).unwrap();
    let changes = changes(&fresh, &RevId(base), &RevId(head));
    let zero = "0".repeat(40);
    let block = |change: &FileChange| Block {
        index: Some((
            change.old_blob.as_ref().unwrap().0.as_bytes().to_vec(),
            change.new_blob.as_ref().unwrap().0.as_bytes().to_vec(),
        )),
        hunks: vec![hunk(1, 1, 1, 1)],
    };
    let good = vec![block(&changes[0]), block(&changes[1])];
    assert!(diff::map_blocks(&changes, good.clone(), &zero).is_ok());
    // swapped blocks: the index ids give them away
    let swapped = vec![good[1].clone(), good[0].clone()];
    assert!(matches!(
        diff::map_blocks(&changes, swapped, &zero),
        Err(GitError::Parse { .. })
    ));
    // too few and too many blocks
    assert!(diff::map_blocks(&changes, good[..1].to_vec(), &zero).is_err());
    let mut more = good.clone();
    more.push(good[0].clone());
    assert!(diff::map_blocks(&changes, more, &zero).is_err());
}

// --- the landing bundle ---------------------------------------------------------------------

/// A base config with a landing section in `mode`.
fn config(mode: &str) -> String {
    format!(
        "components:
  core:
    paths: [\"crates/core/**\"]
pipeline:
  plan:
    approval:
      mode: shadow
      limits: {{ files: 10, lines: 500, new_files: 3 }}
  non_production: [\"**/tests/**\"]
  gates:
    run:
      - name: lint
        command: \"scripts/lint.sh\"
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  review: {{ max_rounds: 5 }}
  landing:
    mode: {mode}
    require_human:
      paths: [\"secrets/**\"]
    footprint: {{ lines_factor: 1.15 }}
"
    )
}

fn plan(files: &[&str], new_files: &[&str]) -> String {
    let list = |paths: &[&str]| {
        paths
            .iter()
            .map(|path| format!("\"{path}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n\
         footprint: {{\"files\": [{}], \"new_files\": [{}], \"estimated_lines\": 100, \
         \"production_lines\": 80, \"new_dependencies\": [], \"external_steps\": [], \
         \"gate_changes\": [], \"overridden_assumptions\": []}}\n\
         size: {{value: M, reasons: [One change.]}}\nglossary: {{terms: [], remove: []}}\n---\n# Plan\n\n## Steps\n1. Change it.\n",
        list(files),
        list(new_files)
    )
}

fn facts(base: &str, head: &str, plan_sha: &str) -> String {
    serde_json::json!({
        "tool": "mintswarm-landing-facts",
        "version": 3,
        "pr": 1,
        "issue": 2,
        "head": head,
        "base": base,
        "fetched_at": "2026-12-01T00:00:00Z",
        "checks": [
            { "name": "rust-test", "conclusion": "success", "source": "check-run", "app": "github-actions" }
        ],
        "gate_rounds": [],
        "review_rounds": [
            { "round": 1, "commit": head, "current": true, "verdict": "pass" }
        ],
        "steers": [],
        "review_requests": [],
        "approval": {
            "approver": "zmij",
            "approved_at": "2026-12-01T00:00:00Z",
            "approval_ref": null,
            "decision": {
                "path": "decision.json",
                "sha256": "e".repeat(64),
                "record": {
                    "tool": "mintswarm-approval-decision",
                    "approval": "plan",
                    "decision": "human",
                    "subject": { "plan": { "sha256": plan_sha } }
                }
            }
        }
    })
    .to_string()
}

const LIB: &str = "crates/core/src/lib.rs";
const NEW: &str = "crates/core/src/new.rs";

/// A landing case: the base holds the config and the library, the head edits the library with a
/// comment line and adds a file, and loosens the config; the plan and the facts are written in
/// the working tree.
fn landing_case(repo: &Repo) -> (String, String) {
    let base = repo.commit(
        &[
            file(&config_path(), config("shadow").as_bytes()),
            file(LIB, b"fn a() {}\n"),
            file(".github/dependabot.yml", b"version: 2\n"),
        ],
        &[],
    );
    let head = repo.commit(
        &[
            file(&config_path(), b"loosened: true\n"),
            file(LIB, b"// a comment\nfn a() {}\nfn b() {}\n"),
            file(NEW, b"fn c() {}\n"),
            file(".github/dependabot.yml", b"version: 2\n"),
        ],
        &[&base],
    );
    let plan = plan(&[config_path().as_str(), LIB, NEW], &[NEW]);
    repo.write("plan.md", plan.as_bytes());
    repo.write(
        "facts.json",
        facts(&base, &head, &digest(plan.as_bytes())).as_bytes(),
    );
    (base, head)
}

fn bundle_of(repo: &Repo, fresh: &FreshStore) -> Result<landing_floor::Bundle, BundleError> {
    let components = vec!["core".to_owned()];
    landing_floor_bundle(
        fresh.store(),
        &config_path(),
        fresh.base().clone(),
        fresh.head().unwrap().clone(),
        &repo.work,
        &LandingInputs {
            plan: "plan.md",
            facts: "facts.json",
            components: &components,
        },
    )
}

#[test]
fn the_landing_bundle_passes_the_floor_checks() {
    let repo = Repo::new();
    let (base, head) = landing_case(&repo);
    let fresh = repo.fresh(&base, &head).unwrap();
    let bundle = bundle_of(&repo, &fresh).unwrap();
    assert_eq!(bundle.merge_base.0, base);
    assert_eq!(bundle.added, [NEW]);
    let lib = bundle.diff.iter().find(|entry| entry.path == LIB).unwrap();
    assert_eq!(lib.counts, Some((2, 0)));
    assert_eq!(lib.hunks, Some(vec![hunk(0, 0, 1, 1), hunk(1, 0, 3, 1)]));
    assert_eq!(lib.old_mode, "100644");
    let new = bundle.diff.iter().find(|entry| entry.path == NEW).unwrap();
    assert_eq!(new.old_mode, "000000");
    assert_eq!(new.old_blob, "0".repeat(40));
    assert!(bundle.contents.contains_key(&lib.new_blob));
    assert!(bundle.probes.contains_key(&lib.old_blob));
    assert_eq!(bundle.base_github[".github"], ["dependabot.yml"]);
    assert!(
        bundle
            .base_root
            .iter()
            .any(|entry| entry.kind == "tree" && entry.name == ".github")
    );
    let floor = landing_floor::floor(&bundle).unwrap();
    assert_eq!(floor.record().mode.name(), "shadow");
}

#[test]
fn the_landing_bundle_reads_the_config_at_the_base() {
    let repo = Repo::new();
    let (base, head) = landing_case(&repo);
    // a loosened config in the working tree too
    std::fs::create_dir_all(repo.work.join(mintswarm_config::DEFINITIONS_DIR)).unwrap();
    repo.write(&config_path(), b"loosened: worktree\n");
    let fresh = repo.fresh(&base, &head).unwrap();
    let bundle = bundle_of(&repo, &fresh).unwrap();
    assert_eq!(bundle.config.bytes, config("shadow").as_bytes());
    assert_eq!(bundle.config.path, config_path());
}

#[test]
fn a_config_that_does_not_load_gives_no_hunks_and_no_contents() {
    let repo = Repo::new();
    let (base, head) = landing_case(&repo);
    let fresh = repo.fresh(&base, &head).unwrap();
    let components = vec!["nosuch".to_owned()];
    let bundle = landing_floor_bundle(
        fresh.store(),
        &config_path(),
        fresh.base().clone(),
        fresh.head().unwrap().clone(),
        &repo.work,
        &LandingInputs {
            plan: "plan.md",
            facts: "facts.json",
            components: &components,
        },
    )
    .unwrap();
    assert!(bundle.diff.iter().all(|entry| entry.hunks.is_none()));
    assert!(bundle.contents.is_empty());
    assert!(landing_floor::floor(&bundle).is_err());
}

#[test]
fn a_hostile_store_config_changes_neither_entries_nor_hunks() {
    let repo = Repo::new();
    let (base, head) = every_change(&repo);
    let observe = |fresh: &FreshStore| {
        let (from, to) = (RevId(base.clone()), RevId(head.clone()));
        let changes = changes(fresh, &from, &to);
        let hunks = diff::hunks(fresh.store(), &from, &to, &changes).unwrap();
        format!("{changes:?}\n{hunks:?}")
    };
    let plain = observe(&repo.fresh(&base, &head).unwrap());

    let hostile = repo.fresh(&base, &head).unwrap();
    let marker = repo.work.join("external-ran");
    let external = repo.work.join("external.sh");
    super::script(&external, &format!("touch '{}'", marker.display()));
    let store = hostile.store().path();
    for (key, value) in [
        ("diff.external", external.to_str().unwrap()),
        ("diff.ignoreSubmodules", "all"),
        ("diff.noprefix", "true"),
        ("diff.context", "5"),
        ("diff.algorithm", "patience"),
        ("diff.relative", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.suppressBlankEmpty", "true"),
    ] {
        fixture_git(store, &["config", key, value]);
    }
    assert_eq!(observe(&hostile), plain);
    assert!(!marker.exists(), "the external diff ran");
}

/// A base commit whose root, or whose `.github` tree, holds a name that is not UTF-8.
#[test]
fn a_non_utf8_name_in_the_base_root_or_github_listing_is_refused() {
    for odd in [b"odd\xffname".as_slice(), b".github/odd\xffname"] {
        let repo = Repo::new();
        let base = repo.commit(
            &[
                file(&config_path(), config("shadow").as_bytes()),
                file(".github/ok.yml", b"ok\n"),
                (odd, "100644", b"x\n"),
            ],
            &[],
        );
        let head = repo.commit(
            &[
                file(&config_path(), config("shadow").as_bytes()),
                file(".github/ok.yml", b"ok\n"),
                (odd, "100644", b"x\n"),
                file(LIB, b"fn a() {}\n"),
            ],
            &[&base],
        );
        repo.write("plan.md", plan(&[LIB], &[LIB]).as_bytes());
        repo.write("facts.json", facts(&base, &head, "x").as_bytes());
        let fresh = repo.fresh(&base, &head).unwrap();
        let refused = bundle_of(&repo, &fresh).unwrap_err();
        assert!(
            matches!(refused, BundleError::Path { .. }),
            "{}: {refused:?}",
            String::from_utf8_lossy(odd)
        );
    }
}

#[test]
fn a_non_utf8_diff_path_is_refused() {
    let repo = Repo::new();
    let base = repo.commit(&[file(&config_path(), config("shadow").as_bytes())], &[]);
    let head = repo.commit(
        &[
            file(&config_path(), config("shadow").as_bytes()),
            (b"crates/core/odd\xff.rs", "100644", b"x\n"),
        ],
        &[&base],
    );
    repo.write("plan.md", plan(&[], &[]).as_bytes());
    repo.write("facts.json", facts(&base, &head, "x").as_bytes());
    let fresh = repo.fresh(&base, &head).unwrap();
    let refused = bundle_of(&repo, &fresh).unwrap_err();
    assert!(
        matches!(refused, BundleError::Path { what: "diff", .. }),
        "{refused:?}"
    );
    assert_eq!(
        refused.to_string(),
        "the diff holds a name that is not UTF-8: 'crates/core/odd\u{fffd}.rs'"
    );
}

#[test]
fn unrelated_base_and_head_have_no_merge_base() {
    let repo = Repo::new();
    let base = repo.commit(&[file(&config_path(), config("shadow").as_bytes())], &[]);
    let head = repo.commit(&[file(LIB, b"x\n")], &[]);
    repo.write("plan.md", b"plan");
    repo.write("facts.json", b"{}");
    let fresh = repo.fresh(&base, &head).unwrap();
    assert!(matches!(
        bundle_of(&repo, &fresh),
        Err(BundleError::NoMergeBase { .. })
    ));
}

// --- the facts read -------------------------------------------------------------------------

fn facts_dir() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_owned();
    std::fs::write(root.join("facts.json"), b"{\"tool\": 1}\n").unwrap();
    (dir, root)
}

#[test]
fn a_regular_facts_file_is_read_and_bound() {
    let (_dir, root) = facts_dir();
    let item = read_facts(&root, "facts.json").unwrap();
    assert_eq!(item.path, "facts.json");
    assert_eq!(item.bytes, b"{\"tool\": 1}\n");
    assert_eq!(item.sha256, digest(b"{\"tool\": 1}\n"));
    // a link among the directories above it is followed
    std::fs::create_dir(root.join("real")).unwrap();
    std::fs::write(root.join("real/facts.json"), b"{}").unwrap();
    std::os::unix::fs::symlink(root.join("real"), root.join("linked")).unwrap();
    assert_eq!(read_facts(&root, "linked/facts.json").unwrap().bytes, b"{}");
}

#[test]
fn a_facts_symlink_directory_or_fifo_is_refused() {
    let (_dir, root) = facts_dir();
    std::os::unix::fs::symlink(root.join("facts.json"), root.join("link.json")).unwrap();
    std::fs::create_dir(root.join("dir.json")).unwrap();
    let fifo = root.join("fifo.json");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo failed: {status}");
    for name in ["link.json", "dir.json", "fifo.json"] {
        let refused = read_facts(&root, name).unwrap_err();
        assert!(
            matches!(refused, BundleError::Facts(_)),
            "{name}: {refused:?}"
        );
        assert_eq!(
            refused.to_string(),
            format!("the facts '{name}' is a symbolic link or not a regular file")
        );
    }
    let missing = read_facts(&root, "missing.json").unwrap_err();
    assert!(
        matches!(missing, BundleError::Document { what: "facts", .. }),
        "{missing:?}"
    );
}

/// The base given to the bundle keeps its reference.
#[test]
fn the_bundle_keeps_the_references_as_given() {
    let repo = Repo::new();
    let (base, head) = landing_case(&repo);
    fixture_git(
        &repo.git_dir(),
        &["update-ref", "refs/heads/the-head", &head],
    );
    let fresh = repo.fresh(&base, "the-head").unwrap();
    let bundle = bundle_of(&repo, &fresh).unwrap();
    assert_eq!(
        bundle.head,
        BaseRef {
            reference: "the-head".to_owned(),
            commit: RevId(head),
        }
    );
    assert_eq!(bundle.base.reference, base);
}

// --- the landing decision's binding ---------------------------------------------------------

#[test]
fn the_decision_binding_resolves_both_and_reads_the_config_at_the_base() {
    let repo = Repo::new();
    let (base, head) = landing_case(&repo);
    // a loosened config in the working tree too
    std::fs::create_dir_all(repo.work.join(mintswarm_config::DEFINITIONS_DIR)).unwrap();
    repo.write(&config_path(), b"loosened: worktree\n");
    let fresh = repo.fresh(&base, &head).unwrap();
    let binding = landing_decision_binding(
        fresh.store(),
        &config_path(),
        fresh.base().clone(),
        fresh.head().unwrap().clone(),
    )
    .unwrap();
    assert_eq!(binding.config.path, config_path());
    assert_eq!(binding.config.bytes, config("shadow").as_bytes());
    assert_eq!(binding.base.commit.0, base);
    assert_eq!(binding.head.commit.0, head);
    assert_eq!(binding.merge_base, Some(RevId(base)));
}

#[test]
fn the_decision_binding_of_unrelated_histories_has_no_merge_base() {
    let repo = Repo::new();
    let one = repo.commit(&[file(&config_path(), config("shadow").as_bytes())], &[]);
    let other = repo.commit(&[file("g", b"2\n")], &[]);
    let fresh = repo.fresh(&one, &other).unwrap();
    let binding = landing_decision_binding(
        fresh.store(),
        &config_path(),
        fresh.base().clone(),
        fresh.head().unwrap().clone(),
    )
    .unwrap();
    assert_eq!(binding.merge_base, None);
    assert_eq!(binding.head.commit.0, other);
}

#[test]
fn the_decision_binding_refuses_a_base_with_no_config() {
    let repo = Repo::new();
    let base = repo.commit(&[file("f", b"1\n")], &[]);
    let head = repo.commit(&[file("f", b"2\n")], &[&base]);
    let fresh = repo.fresh(&base, &head).unwrap();
    let refused = landing_decision_binding(
        fresh.store(),
        &config_path(),
        fresh.base().clone(),
        fresh.head().unwrap().clone(),
    )
    .unwrap_err();
    assert!(
        matches!(refused, BundleError::NoConfig { .. }),
        "{refused:?}"
    );
}
