//! The git reads of the version rule, each through the git adapter's neutral environment and
//! nothing else: the repository is opened from the pack root, `--base` is resolved to a commit,
//! and the single merge base of it and `HEAD` is found. A pack is changed when
//! `git diff --name-only --no-renames -z <merge base>` against the worktree, or
//! `git ls-files --others --exclude-standard -z`, lists a path in its directory; a changed pack's
//! `pack.yaml` is read at the merge base.
//!
//! The repository's own `.gitignore` files and `info/exclude` decide what is ignored; the
//! neutral environment leaves out the user's global excludes file.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::guideline_pack::{Histories, History};
use mintswarm_rules::py::repr_str;

use super::super::changed::failure;
use super::super::msw_vcs::{JobScope, Setup};
use crate::exec::git::{Checkout, GitError, GitStore};

/// The repository of a pack root and the merge base its packs are compared with.
pub struct Base {
    checkout: Checkout,
    /// The pack root relative to the top of the work tree, `/`-separated; empty at the top.
    prefix: String,
    merge_base: RevId,
}

impl Base {
    /// Opens the repository whose work tree holds `root`, shown as `shown`, and finds the single
    /// merge base of `reference` and `HEAD`.
    pub fn open(root: &Path, shown: &str, reference: &str) -> Result<Base, Unusable> {
        let checkout = match GitStore::open_checkout(root) {
            Ok(checkout) => checkout,
            Err(GitError::NotInRepository(_)) => {
                return Err(Unusable::new(format!(
                    "--base needs {} inside a git work tree",
                    repr_str(shown)
                )));
            }
            Err(error) => return Err(failure(&error)),
        };
        let prefix = prefix(root, &checkout.top)?;
        let unresolved = || {
            Unusable::new(format!(
                "--base {} does not resolve to a commit",
                repr_str(reference)
            ))
        };
        let base = match checkout.store.resolve_rev(reference) {
            Ok(Some(base)) => base,
            Ok(None) | Err(GitError::RevisionSyntax(_)) => return Err(unresolved()),
            Err(error) => return Err(failure(&error)),
        };
        let no_merge_base = || {
            Unusable::new(format!(
                "no single merge base of {} and HEAD",
                repr_str(reference)
            ))
        };
        let head = checkout.head.clone().ok_or_else(no_merge_base)?;
        let scope = match JobScope::new(&checkout.store, base, head) {
            Ok(scope) => scope,
            Err(Setup::MergeBase) => return Err(no_merge_base()),
            Err(_) => return Err(super::super::changed::vcs_failure()),
        };
        Ok(Base {
            checkout,
            prefix,
            merge_base: scope.merge_base,
        })
    }

    /// The history of each of the packs `ids`.
    pub fn histories(&self, ids: &[String]) -> Result<Histories, Unusable> {
        let changed = self.changed_packs()?;
        let mut histories = Histories::new();
        for id in ids.iter().filter(|id| changed.contains(*id)) {
            let path = self.repo_path(&format!("{id}/pack.yaml"));
            let blob = self
                .checkout
                .store
                .read_blob(&self.merge_base, &RepoPath(path.clone().into_bytes()))
                .map_err(|error| failure(&error))?;
            let history = match blob {
                None => History::New,
                Some(pack_yaml) => History::Changed {
                    name: format!("{}:{path}", self.merge_base.0),
                    pack_yaml,
                },
            };
            histories.insert(id.clone(), history);
        }
        Ok(histories)
    }

    /// `rel`, a path under the pack root, relative to the top of the work tree.
    fn repo_path(&self, rel: &str) -> String {
        if self.prefix.is_empty() {
            rel.to_owned()
        } else {
            format!("{}/{rel}", self.prefix)
        }
    }

    /// The first path segment under the pack root of every changed or untracked path.
    fn changed_packs(&self) -> Result<BTreeSet<String>, Unusable> {
        let pathspec: Vec<&str> = if self.prefix.is_empty() {
            Vec::new()
        } else {
            vec!["--", self.prefix.as_str()]
        };
        let mut diff = vec![
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &self.merge_base.0,
        ];
        diff.extend(&pathspec);
        let mut others = vec!["ls-files", "--others", "--exclude-standard", "-z"];
        others.extend(&pathspec);
        let mut packs = BTreeSet::new();
        for args in [diff, others] {
            for path in self.records(&args)? {
                let path = String::from_utf8_lossy(&path).into_owned();
                let under = if self.prefix.is_empty() {
                    Some(path.as_str())
                } else {
                    path.strip_prefix(&self.prefix)
                        .and_then(|rest| rest.strip_prefix('/'))
                };
                if let Some((id, _)) = under.and_then(|rest| rest.split_once('/')) {
                    packs.insert(id.to_owned());
                }
            }
        }
        Ok(packs)
    }

    /// The NUL-terminated records a git command in the work tree prints; its failure is the
    /// command's name and the last line of its standard error.
    fn records(&self, args: &[&str]) -> Result<Vec<Vec<u8>>, Unusable> {
        let name = args.first().copied().unwrap_or("git");
        let output = self
            .checkout
            .worktree_output(args, None, b"")
            .map_err(|error| failure(&error))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let last = stderr
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("no message");
            return Err(Unusable::new(format!("git {name} failed: {}", last.trim())));
        }
        let out = output.stdout.strip_suffix(b"\0").unwrap_or(&output.stdout);
        if out.is_empty() {
            return Ok(Vec::new());
        }
        Ok(out.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect())
    }
}

/// The pack root relative to the top of its work tree, `/`-separated.
fn prefix(root: &Path, top: &Path) -> Result<String, Unusable> {
    let real = |path: &Path| -> Result<PathBuf, Unusable> {
        std::fs::canonicalize(path)
            .map_err(|error| Unusable::new(format!("cannot resolve {}: {error}", path.display())))
    };
    let (root, top) = (real(root)?, real(top)?);
    let rel = root
        .strip_prefix(&top)
        .map_err(|_| Unusable::new("the pack root is outside its work tree"))?;
    let parts: Vec<&str> = rel
        .iter()
        .map(|part| {
            std::str::from_utf8(OsStr::as_bytes(part))
                .map_err(|_| Unusable::new("the pack root's path is not UTF-8"))
        })
        .collect::<Result<_, _>>()?;
    Ok(parts.join("/"))
}
