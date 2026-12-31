//! A scripted [`OwnershipReads`], [`BranchRulesReads`] and [`FileReads`] of one repository for
//! tests: a commit graph, branch heads, merged changes, CODEOWNERS texts, other files, roles and
//! branch rules set by the test, with comparisons computed from the graph as GitHub's compare
//! answers them, one read the test names failing, and every read logged.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};

use mintswarm_domain::auth::MergedChange;
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{BranchRule, CommitRange, CompareStatus, RangeCommit};

use crate::accepted_states::{
    BranchRulesReads, CommitFacts, FileList, FileReads, FileText, OwnershipRead, OwnershipReads,
    Unavailable,
};

/// The path the CODEOWNERS texts of [`FakeOwnership::codeowners`] are read at.
const CODEOWNERS: &str = ".github/CODEOWNERS";

/// One commit of the graph.
#[derive(Clone, Debug)]
struct Node {
    parents: Vec<RevId>,
    empty_tree: bool,
    codeowners_change: bool,
}

/// What the fake holds, behind its lock.
#[derive(Debug, Default)]
struct State {
    default_name: String,
    heads: HashMap<String, RevId>,
    nodes: HashMap<RevId, Node>,
    changes: HashMap<RevId, MergedChange>,
    codeowners: HashMap<RevId, String>,
    roles: HashMap<String, RepoRole>,
    rules: HashMap<String, Vec<BranchRule>>,
    /// Each file set at a commit: its content, or `None` where the commit removes it.
    files: HashMap<(RevId, String), Option<FileText>>,
    /// The directories whose listing is too large, at every commit.
    too_large_dirs: BTreeSet<String>,
    fail: Option<&'static str>,
    calls: Vec<String>,
}

/// The scripted reads of one repository. A commit's CODEOWNERS file is the text set at the
/// nearest commit of its first-parent line, and so is any other file set with
/// [`FakeOwnership::file`]; a login without a role set has no access, and a branch without rules
/// set has none.
#[derive(Debug, Default)]
pub struct FakeOwnership {
    state: Mutex<State>,
}

impl FakeOwnership {
    /// A repository whose default branch is named `default_name`.
    pub fn new(default_name: &str) -> Self {
        let fake = Self::default();
        fake.state().default_name = default_name.to_owned();
        fake
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds `commit` with `parents`, first parent first, holding files.
    pub fn commit(&self, commit: &RevId, parents: &[&RevId]) -> &Self {
        self.state().nodes.insert(
            commit.clone(),
            Node {
                parents: parents.iter().map(|parent| (*parent).clone()).collect(),
                empty_tree: false,
                codeowners_change: false,
            },
        );
        self
    }

    /// Adds `commits` as a line, each the child of the one before it, the first a child of
    /// `parent`, or a root holding files without one.
    pub fn line(&self, parent: Option<&RevId>, commits: &[RevId]) -> &Self {
        let mut previous = parent.cloned();
        for commit in commits {
            let parents: Vec<&RevId> = previous.iter().collect();
            self.commit(commit, &parents);
            previous = Some(commit.clone());
        }
        self
    }

    /// Adds the root `commit` on the empty tree.
    pub fn empty_root(&self, commit: &RevId) -> &Self {
        self.state().nodes.insert(
            commit.clone(),
            Node {
                parents: Vec::new(),
                empty_tree: true,
                codeowners_change: false,
            },
        );
        self
    }

    /// Sets `commit`'s CODEOWNERS text to `text`, which makes it a CODEOWNERS change unless it
    /// is a root.
    pub fn codeowners(&self, commit: &RevId, text: &str) -> &Self {
        let mut state = self.state();
        state.codeowners.insert(commit.clone(), text.to_owned());
        if let Some(node) = state.nodes.get_mut(commit)
            && !node.parents.is_empty()
        {
            node.codeowners_change = true;
        }
        drop(state);
        self
    }

    /// Makes `commit` a CODEOWNERS change without setting a text.
    pub fn codeowners_change(&self, commit: &RevId) -> &Self {
        if let Some(node) = self.state().nodes.get_mut(commit) {
            node.codeowners_change = true;
        }
        self
    }

    /// Sets the file at `path` to `text` from `commit` on.
    pub fn file(&self, commit: &RevId, path: &str, text: &str) -> &Self {
        self.set_file(commit, path, Some(FileText::Text(text.to_owned())))
    }

    /// Sets the file at `path` to bytes that are not UTF-8 text from `commit` on.
    pub fn binary_file(&self, commit: &RevId, path: &str) -> &Self {
        self.set_file(commit, path, Some(FileText::NotText))
    }

    /// Sets the file at `path` to one too large to read inline from `commit` on.
    pub fn too_large_file(&self, commit: &RevId, path: &str) -> &Self {
        self.set_file(commit, path, Some(FileText::TooLarge))
    }

    /// Makes the listing of `dir` too large at every commit.
    pub fn too_large_dir(&self, dir: &str) -> &Self {
        self.state().too_large_dirs.insert(dir.to_owned());
        self
    }

    /// Removes the file at `path` from `commit` on.
    pub fn remove_file(&self, commit: &RevId, path: &str) -> &Self {
        self.set_file(commit, path, None)
    }

    fn set_file(&self, commit: &RevId, path: &str, content: Option<FileText>) -> &Self {
        self.state()
            .files
            .insert((commit.clone(), path.to_owned()), content);
        self
    }

    /// The content of `path` at `commit`: the nearest one set on its first-parent line, a
    /// CODEOWNERS text standing for `.github/CODEOWNERS`.
    fn file_at(state: &State, commit: &RevId, path: &str) -> Option<FileText> {
        let mut at = Some(commit.clone());
        while let Some(commit) = at {
            if let Some(content) = state.files.get(&(commit.clone(), path.to_owned())) {
                return content.clone();
            }
            if path == CODEOWNERS
                && let Some(text) = state.codeowners.get(&commit)
            {
                return Some(FileText::Text(text.clone()));
            }
            at = state
                .nodes
                .get(&commit)
                .and_then(|node| node.parents.first().cloned());
        }
        None
    }

    /// Sets the merged change whose merge commit `commit` is.
    pub fn merged(&self, commit: &RevId, change: MergedChange) -> &Self {
        self.state().changes.insert(commit.clone(), change);
        self
    }

    /// Sets `login`'s role.
    pub fn role(&self, login: &str, role: RepoRole) -> &Self {
        self.state().roles.insert(login.to_ascii_lowercase(), role);
        self
    }

    /// Sets the rules that apply to `branch`.
    pub fn rules(&self, branch: &str, rules: Vec<BranchRule>) -> &Self {
        self.state().rules.insert(branch.to_owned(), rules);
        self
    }

    /// Points `branch` at `commit`.
    pub fn head(&self, branch: &str, commit: &RevId) -> &Self {
        self.state().heads.insert(branch.to_owned(), commit.clone());
        self
    }

    /// Removes `branch`.
    pub fn remove_branch(&self, branch: &str) -> &Self {
        self.state().heads.remove(branch);
        self
    }

    /// Fails every later read named `read`, or none.
    pub fn fail(&self, read: Option<&'static str>) -> &Self {
        self.state().fail = read;
        self
    }

    /// Every read made, in order, as `<read>` or `<read> <commit>`.
    pub fn calls(&self) -> Vec<String> {
        self.state().calls.clone()
    }

    /// Forgets the reads made.
    pub fn clear_calls(&self) {
        self.state().calls.clear();
    }

    /// Logs `call` of `read`, and fails it when the test said so.
    fn read(&self, read: &'static str, call: String) -> Result<(), Unavailable> {
        let mut state = self.state();
        state.calls.push(call);
        if state.fail == Some(read) {
            return Err(Unavailable {
                read,
                error: "scripted failure".to_owned(),
            });
        }
        Ok(())
    }

    /// `commit` and every commit it descends from.
    fn ancestors(state: &State, commit: &RevId) -> BTreeSet<RevId> {
        let mut seen = BTreeSet::new();
        let mut pending = vec![commit.clone()];
        while let Some(at) = pending.pop() {
            let Some(node) = state.nodes.get(&at) else {
                continue;
            };
            if seen.insert(at) {
                pending.extend(node.parents.iter().cloned());
            }
        }
        seen
    }
}

impl OwnershipReads for FakeOwnership {
    fn default_name(&self) -> OwnershipRead<'_, BranchName> {
        let result = self
            .read("default_name", "default_name".to_owned())
            .map(|()| BranchName(self.state().default_name.clone()));
        Box::pin(async move { result })
    }

    fn branch_head<'a>(&'a self, branch: &'a BranchName) -> OwnershipRead<'a, Option<RevId>> {
        let result = self
            .read("branch_head", format!("branch_head {}", branch.0))
            .map(|()| self.state().heads.get(&branch.0).cloned());
        Box::pin(async move { result })
    }

    fn commit<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, CommitFacts> {
        let result = self
            .read("commit", format!("commit {}", commit.0))
            .and_then(|()| {
                let state = self.state();
                let node = state.nodes.get(commit).ok_or_else(|| Unavailable {
                    read: "commit",
                    error: "no such commit".to_owned(),
                })?;
                Ok(CommitFacts {
                    first_parent: node.parents.first().cloned(),
                    empty_tree: node.empty_tree,
                    codeowners_change: node.codeowners_change,
                })
            });
        Box::pin(async move { result })
    }

    fn compare<'a>(
        &'a self,
        base: &'a RevId,
        head: &'a RevId,
    ) -> OwnershipRead<'a, Option<CommitRange>> {
        let result = self
            .read("compare", format!("compare {}...{}", base.0, head.0))
            .map(|()| {
                let state = self.state();
                if !state.nodes.contains_key(base) || !state.nodes.contains_key(head) {
                    return None;
                }
                let of_head = Self::ancestors(&state, head);
                let of_base = Self::ancestors(&state, base);
                let common: Vec<&RevId> = of_head.intersection(&of_base).collect();
                let merge_base = common
                    .iter()
                    .max_by_key(|commit| Self::ancestors(&state, commit).len())
                    .map(|commit| (*commit).clone())?;
                let total = u64::try_from(of_head.difference(&of_base).count()).ok()?;
                let status = if base == head {
                    CompareStatus::Identical
                } else if of_head.contains(base) {
                    CompareStatus::Ahead
                } else if of_base.contains(head) {
                    CompareStatus::Behind
                } else {
                    CompareStatus::Diverged
                };
                Some(CommitRange {
                    status,
                    total_commits: total,
                    merge_base,
                })
            });
        Box::pin(async move { result })
    }

    fn range_commits<'a>(
        &'a self,
        base: &'a RevId,
        head: &'a RevId,
    ) -> OwnershipRead<'a, Vec<RangeCommit>> {
        let result = self
            .read(
                "range_commits",
                format!("range_commits {}...{}", base.0, head.0),
            )
            .map(|()| {
                let state = self.state();
                let of_base = Self::ancestors(&state, base);
                Self::ancestors(&state, head)
                    .difference(&of_base)
                    .map(|commit| RangeCommit {
                        commit: commit.clone(),
                        parents: state.nodes[commit].parents.clone(),
                    })
                    .collect()
            });
        Box::pin(async move { result })
    }

    fn merged_change<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, Option<MergedChange>> {
        let result = self
            .read("merged_change", format!("merged_change {}", commit.0))
            .map(|()| self.state().changes.get(commit).cloned());
        Box::pin(async move { result })
    }

    fn codeowners_at<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, Option<CodeOwnersFile>> {
        let result = self
            .read("codeowners", format!("codeowners {}", commit.0))
            .map(|()| {
                let state = self.state();
                let mut at = Some(commit.clone());
                while let Some(commit) = at {
                    if let Some(text) = state.codeowners.get(&commit) {
                        return Some(CodeOwnersFile {
                            path: RepoPath(b".github/CODEOWNERS".to_vec()),
                            text: text.clone(),
                        });
                    }
                    at = state
                        .nodes
                        .get(&commit)
                        .and_then(|node| node.parents.first().cloned());
                }
                None
            });
        Box::pin(async move { result })
    }

    fn role<'a>(&'a self, login: &'a Login) -> OwnershipRead<'a, RepoRole> {
        let result = self.read("role", format!("role {}", login.0)).map(|()| {
            self.state()
                .roles
                .get(&login.0.to_ascii_lowercase())
                .copied()
                .unwrap_or(RepoRole::NoAccess)
        });
        Box::pin(async move { result })
    }
}

impl BranchRulesReads for FakeOwnership {
    fn branch_rules<'a>(&'a self, branch: &'a BranchName) -> OwnershipRead<'a, Vec<BranchRule>> {
        let result = self
            .read("branch_rules", format!("branch_rules {}", branch.0))
            .map(|()| {
                self.state()
                    .rules
                    .get(&branch.0)
                    .cloned()
                    .unwrap_or_default()
            });
        Box::pin(async move { result })
    }
}

impl FileReads for FakeOwnership {
    fn text_at<'a>(
        &'a self,
        commit: &'a RevId,
        path: &'a str,
    ) -> OwnershipRead<'a, Option<FileText>> {
        let result = self
            .read("file_text", format!("file_text {} {path}", commit.0))
            .map(|()| Self::file_at(&self.state(), commit, path));
        Box::pin(async move { result })
    }

    fn files_under<'a>(&'a self, commit: &'a RevId, dir: &'a str) -> OwnershipRead<'a, FileList> {
        let result = self
            .read("file_list", format!("file_list {} {dir}", commit.0))
            .map(|()| {
                let state = self.state();
                if state.too_large_dirs.contains(dir) {
                    return FileList::TooLarge;
                }
                let mut paths: BTreeSet<String> =
                    state.files.keys().map(|(_, path)| path.clone()).collect();
                if Self::file_at(&state, commit, CODEOWNERS).is_some() {
                    paths.insert(CODEOWNERS.to_owned());
                }
                let paths = paths
                    .into_iter()
                    .filter(|path| {
                        dir.is_empty()
                            || path
                                .strip_prefix(dir)
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
                    .filter(|path| Self::file_at(&state, commit, path).is_some())
                    .collect();
                FileList::Files(paths)
            });
        Box::pin(async move { result })
    }
}
