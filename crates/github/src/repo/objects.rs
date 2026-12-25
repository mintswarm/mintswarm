//! The object source a changes bundle's walk reads the objects it lacks from: a commit's tree id
//! from `git/commits/{sha}`, and a tree's raw bytes rebuilt from the entries of
//! `git/trees/{sha}`, used only when they hash to the tree's id.

use std::future::Future;
use std::sync::Arc;

use serde_json::Value;

use mintswarm_domain::bundle::{OBJECT_LIMIT, ObjectId, ObjectSource, object_id};
use mintswarm_domain::hosting::RepoReadError;

use super::{GitHubRepoReads, head_error};
use crate::reads::ReadError;

impl ObjectSource for GitHubRepoReads<'_> {
    /// The tree of commit `commit`: `None` when GitHub answers 404 or 422.
    fn commit_tree(
        &self,
        commit: &ObjectId,
    ) -> impl Future<Output = Result<Option<ObjectId>, RepoReadError>> + Send {
        self.commit_tree_id(*commit)
    }

    /// The raw body of tree `tree`: `None` when GitHub answers 404 or 422, as it does for an id
    /// that is not a tree.
    fn tree(
        &self,
        tree: &ObjectId,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        self.raw_tree(*tree)
    }
}

impl GitHubRepoReads<'_> {
    /// The body of the git data object at `path`, under `{repo}/git/`, or `None` for a 404 or a
    /// 422.
    async fn git_object(&self, path: &str) -> Result<Option<Arc<Value>>, RepoReadError> {
        let path = format!("{}/git/{path}", self.reads.repo_path());
        match self.reads.get(self.token, &path).await {
            Ok(body) => Ok(Some(body)),
            Err(ReadError::NotFound { .. } | ReadError::Status { status: 422, .. }) => Ok(None),
            Err(error) => Err(head_error(error)),
        }
    }

    async fn commit_tree_id(&self, commit: ObjectId) -> Result<Option<ObjectId>, RepoReadError> {
        let Some(body) = self.git_object(&format!("commits/{commit}")).await? else {
            return Ok(None);
        };
        body.get("tree")
            .and_then(|tree| tree.get("sha"))
            .and_then(Value::as_str)
            .and_then(ObjectId::from_hex)
            .map(Some)
            .ok_or(RepoReadError::Unexpected)
    }

    async fn raw_tree(&self, tree: ObjectId) -> Result<Option<Vec<u8>>, RepoReadError> {
        let Some(body) = self.git_object(&format!("trees/{tree}")).await? else {
            return Ok(None);
        };
        let raw = rebuild_tree(&body)?;
        if object_id("tree", &raw) != tree {
            return Err(RepoReadError::Unexpected);
        }
        Ok(Some(raw))
    }
}

/// A tree's raw body from a `git/trees` answer without recursion: each entry as
/// `<mode> <name>\0<20 bytes>`, in git's order. A truncated answer, or a body above
/// [`OBJECT_LIMIT`], is [`RepoReadError::TooLarge`]; an entry of another shape is
/// [`RepoReadError::Unexpected`].
fn rebuild_tree(body: &Value) -> Result<Vec<u8>, RepoReadError> {
    let truncated = body.get("truncated").and_then(Value::as_bool);
    match truncated {
        Some(false) => {}
        Some(true) => return Err(RepoReadError::TooLarge),
        None => return Err(RepoReadError::Unexpected),
    }
    let entries = body
        .get("tree")
        .and_then(Value::as_array)
        .ok_or(RepoReadError::Unexpected)?;
    let mut rebuilt = entries
        .iter()
        .map(tree_entry)
        .collect::<Result<Vec<_>, _>>()?;
    rebuilt.sort_by(|a, b| a.sort_key().cmp(b.sort_key()));
    let mut raw = Vec::new();
    for entry in rebuilt {
        raw.extend_from_slice(entry.mode.as_bytes());
        raw.push(b' ');
        raw.extend_from_slice(entry.name.as_bytes());
        raw.push(0);
        raw.extend_from_slice(entry.id.as_bytes());
        if raw.len() as u64 > OBJECT_LIMIT {
            return Err(RepoReadError::TooLarge);
        }
    }
    Ok(raw)
}

/// A tree's entry, as git writes it.
struct TreeEntry<'a> {
    mode: &'a str,
    name: &'a str,
    id: ObjectId,
    /// The name git sorts by: a tree's name with a `/` after it.
    key: Vec<u8>,
}

impl TreeEntry<'_> {
    fn sort_key(&self) -> &[u8] {
        &self.key
    }
}

/// The entry of a `git/trees` answer: its `mode` octal digits, written as git writes a tree's
/// (`40000`, not `040000`), its `path` a name without `/` or NUL, and its `sha` 40 lower-case
/// hexadecimal characters.
fn tree_entry(entry: &Value) -> Result<TreeEntry<'_>, RepoReadError> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let mode = text("mode").ok_or(RepoReadError::Unexpected)?;
    if mode.is_empty() || !mode.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(RepoReadError::Unexpected);
    }
    let mode = if mode == "040000" { "40000" } else { mode };
    let name = text("path")
        .filter(|name| !name.is_empty() && !name.contains(['/', '\0']))
        .ok_or(RepoReadError::Unexpected)?;
    let id = text("sha")
        .and_then(ObjectId::from_hex)
        .ok_or(RepoReadError::Unexpected)?;
    let mut key = name.as_bytes().to_vec();
    if mode == "40000" {
        key.push(b'/');
    }
    Ok(TreeEntry {
        mode,
        name,
        id,
        key,
    })
}
