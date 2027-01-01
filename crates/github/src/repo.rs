//! Repository reads without a clone, design §9.4: a branch's head, the repository's default
//! branch, whether a commit exists, a file's bytes at a commit and what a directory holds
//! at a commit, through the contents, repository, branch, commit and git trees endpoints, and on
//! top of them a file's text and the CODEOWNERS file in force at a commit.
//!
//! Every request goes through [`GitHubReads`]' GET path, so it shares its ETag cache, its retry
//! layer and policy, and its rate-limit pause. A file is read inline from the contents API; a
//! file above its 1 MB inline limit is refused as [`RepoReadError::TooLarge`].
//!
//! A file is read only at a full commit id; any other revision is refused as
//! [`RepoReadError::InvalidRev`] before a request, since the contents API would read a branch or
//! tag name, or the default branch for an empty one, as a moving ref.
//!
//! A directory is listed through `git/trees`, reading only its own subtree recursively, so the
//! size of the repository around it plays no part: the walk reads `git/trees/{sha}` without
//! recursion once per segment of the directory's path, from the commit down, to find the
//! directory's tree, and then that tree with `recursive=1`. When GitHub truncates that recursive
//! answer, the directory's tree is read again without recursion, and its subtrees after it, three
//! levels deep; a directory that goes deeper, or a truncated answer in this walk, is refused as
//! [`RepoReadError::TooLarge`], so a listing is never cut short.
//!
//! The history reads of [`history`] list what the accepted-state recompute walks: a branch head
//! that tells a missing branch apart, one commit's parents, tree and changed paths, whether a
//! commit changes the CODEOWNERS file, and a comparison's status, merge base and commits.
//!
//! The same reads are a changes bundle's
//! [`ObjectSource`](mintswarm_domain::bundle::ObjectSource): a commit's tree id from
//! `git/commits`, and a tree's raw bytes rebuilt from the entries of `git/trees`, refused unless
//! they hash to the tree's id.

mod history;
mod objects;

pub use history::{CommitChange, CommitRange, RangeCommit};

use std::future::Future;

use serde_json::Value;

use mintswarm_domain::hosting::{CODEOWNERS_PATHS, CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::retry::{Exhausted, Failure};
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};

use crate::key_store::decode_base64;
use crate::reads::{GitHubReads, ReadError};
use crate::rest::path_segment;
use crate::secret::Token;
use crate::token::Permissions;

/// Reads of one repository's branch heads and files at a commit, over a borrowed
/// [`GitHubReads`] and a token its caller minted with [`GitHubRepoReads::permissions`].
///
/// GitHub answers 404 for a file that is missing, but also for a commit it does not know and a
/// repository the token cannot see, so [`RepoReads::read_file`] reads all of these as `None`.
/// Pin the revision with [`RepoReads::branch_head`] through the same reader first: it
/// reports lost access as [`RepoReadError::Inaccessible`], and the commit it returns is known.
/// For a commit given from elsewhere, [`GitHubRepoReads::has_commit`] tells a missing file at a
/// known commit from a commit GitHub does not show.
#[derive(Clone, Copy, Debug)]
pub struct GitHubRepoReads<'a> {
    reads: &'a GitHubReads,
    token: &'a Token,
}

impl GitHubReads {
    /// Repository reads through this client with `token`.
    pub fn repo_reads<'a>(&'a self, token: &'a Token) -> GitHubRepoReads<'a> {
        GitHubRepoReads { reads: self, token }
    }
}

impl GitHubRepoReads<'_> {
    /// The permissions a token for these reads asks for, from its
    /// [`TokenClient`](crate::TokenClient).
    pub fn permissions() -> Permissions {
        Permissions::read(["contents", "metadata"])
    }

    /// The text of the file at `path` in commit `rev`, read as
    /// [`read_file`](RepoReads::read_file) reads its bytes: `None` when there is no file, and
    /// [`RepoReadError::NotText`] when its bytes are not UTF-8.
    pub async fn read_text(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<String>, RepoReadError> {
        match self.file(rev, path).await? {
            Some(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| RepoReadError::NotText),
            None => Ok(None),
        }
    }

    /// Whether GitHub shows the commit `rev` in this repository, through the commits endpoint: a
    /// 404 or a 422 is `false`, so a repository the token cannot see reads as an unknown commit
    /// too. `rev` must be a full commit id, or the read fails with [`RepoReadError::InvalidRev`]
    /// before a request; any other failure is classed as a branch head read's.
    pub async fn has_commit(&self, rev: &RevId) -> Result<bool, RepoReadError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev);
        }
        let commit_path = format!("{}/commits/{}", self.reads.repo_path(), rev.0);
        match self.reads.get(self.token, &commit_path).await {
            Ok(_) => Ok(true),
            Err(ReadError::NotFound { .. } | ReadError::Status { status: 422, .. }) => Ok(false),
            Err(error) => Err(head_error(error)),
        }
    }

    /// The CODEOWNERS file in force at commit `rev`: the first of [`CODEOWNERS_PATHS`] that
    /// holds a file, read in that order and no further, or `None` when none does. `rev` must be
    /// a full commit id, or the read fails with [`RepoReadError::InvalidRev`] before a request.
    pub async fn codeowners(&self, rev: &RevId) -> Result<Option<CodeOwnersFile>, RepoReadError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev);
        }
        for candidate in CODEOWNERS_PATHS {
            let path = RepoPath(candidate.as_bytes().to_vec());
            if let Some(text) = self.read_text(rev, &path).await? {
                return Ok(Some(CodeOwnersFile { path, text }));
            }
        }
        Ok(None)
    }

    /// What is at `dir` in commit `rev`, and every file and other entry below it, as
    /// [`Listing`] describes it, with paths from the repository's root: the whole commit for an
    /// empty `dir`. A symbolic link or a submodule at `dir`, or on the way to it, is found, and
    /// one below it is among the others, by its git mode; nothing behind it is read. A `dir` that
    /// is not there finds nothing.
    ///
    /// `rev` must be a full commit id, or the read fails with [`RepoReadError::InvalidRev`], and
    /// a `dir` that is neither empty nor a readable path ([`is_readable_path`]) fails with
    /// [`RepoReadError::InvalidPath`], both before a request. The walk to `dir`'s tree reads one
    /// tree per segment without recursion; a truncated answer that lacks the next segment is
    /// [`RepoReadError::TooLarge`]. When the recursive answer for `dir`'s own tree is truncated,
    /// the entries are read by walking that tree without recursion, depth first, three levels
    /// deep: entries at any of the three levels are listed, and a directory at the third level, or
    /// a truncated answer in the walk, is [`RepoReadError::TooLarge`] at once. A 404 is
    /// [`RepoReadError::Inaccessible`] and an answer of another shape
    /// [`RepoReadError::Unexpected`].
    pub async fn list_files(&self, rev: &RevId, dir: &str) -> Result<Listing, RepoReadError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev);
        }
        if !dir.is_empty() {
            checked_path(&RepoPath(dir.as_bytes().to_vec()))?;
        }
        let mut tree_sha = rev.0.clone();
        let mut at = String::new();
        for segment in dir.split('/').filter(|_| !dir.is_empty()) {
            let (entries, truncated) = self.tree(&tree_sha, false).await?;
            let entry = entries
                .iter()
                .find(|entry| entry.get("path").and_then(Value::as_str) == Some(segment));
            let Some(entry) = entry else {
                return if truncated {
                    Err(RepoReadError::TooLarge)
                } else {
                    Ok(Listing::default())
                };
            };
            at.push_str(segment);
            let kind = entry_kind(entry)?;
            if kind != EntryKind::Directory {
                return Ok(Listing {
                    found: Some(listed(&at, kind)),
                    ..Listing::default()
                });
            }
            tree_sha = entry_sha(entry)?.to_owned();
            at.push('/');
        }
        let (entries, truncated) = self.tree(&tree_sha, true).await?;
        let mut listing = Listing {
            found: Some(listed(dir, EntryKind::Directory)),
            ..Listing::default()
        };
        if truncated {
            self.walk_files(tree_sha, at, &mut listing).await?;
        } else {
            for entry in &entries {
                let path = format!("{at}{}", entry_path(entry)?);
                listing.add(listed(&path, entry_kind(entry)?));
            }
        }
        listing.sort();
        Ok(listing)
    }

    /// Adds to `listing` the entries under tree `sha`, whose path with its `/` is `prefix`, in no
    /// order, read without recursion and depth first, [`WALK_LEVELS`] levels deep. A directory at
    /// the last level, or a truncated answer, is [`RepoReadError::TooLarge`] with no further
    /// request.
    async fn walk_files(
        &self,
        sha: String,
        prefix: String,
        listing: &mut Listing,
    ) -> Result<(), RepoReadError> {
        // The trees left to read, the next one last: each tree, the prefix of its entries' paths
        // and the level they are at.
        let mut pending = vec![(sha, prefix, 1)];
        while let Some((sha, prefix, level)) = pending.pop() {
            let (entries, truncated) = self.tree(&sha, false).await?;
            if truncated {
                return Err(RepoReadError::TooLarge);
            }
            for entry in entries.iter().rev() {
                let path = format!("{prefix}{}", entry_path(entry)?);
                let kind = entry_kind(entry)?;
                if kind != EntryKind::Directory {
                    listing.add(listed(&path, kind));
                } else if level == WALK_LEVELS {
                    return Err(RepoReadError::TooLarge);
                } else {
                    pending.push((entry_sha(entry)?.to_owned(), format!("{path}/"), level + 1));
                }
            }
        }
        Ok(())
    }

    /// The entries of tree `sha`, recursive or not, and whether GitHub truncated them.
    async fn tree(&self, sha: &str, recursive: bool) -> Result<(Vec<Value>, bool), RepoReadError> {
        let mut tree_path = format!("{}/git/trees/{}", self.reads.repo_path(), sha);
        if recursive {
            tree_path.push_str("?recursive=1");
        }
        let body = self
            .reads
            .get(self.token, &tree_path)
            .await
            .map_err(head_error)?;
        let truncated = body
            .get("truncated")
            .and_then(Value::as_bool)
            .ok_or(RepoReadError::Unexpected)?;
        let entries = body
            .get("tree")
            .and_then(Value::as_array)
            .ok_or(RepoReadError::Unexpected)?;
        Ok((entries.clone(), truncated))
    }

    async fn head(&self, branch: &BranchName) -> Result<RevId, RepoReadError> {
        let body = self
            .reads
            .get(self.token, &self.branch_path(branch)?)
            .await
            .map_err(head_error)?;
        head_sha(&body)
    }

    /// The path of `branch`'s branch read, or [`RepoReadError::InvalidBranch`] for a name that
    /// is not valid.
    fn branch_path(&self, branch: &BranchName) -> Result<String, RepoReadError> {
        if !BranchName::is_valid(&branch.0) {
            return Err(RepoReadError::InvalidBranch);
        }
        Ok(format!(
            "{}/branches/{}",
            self.reads.repo_path(),
            encode_segments(&branch.0)
        ))
    }

    async fn default_name(&self) -> Result<BranchName, RepoReadError> {
        let repo = self
            .reads
            .get(self.token, &self.reads.repo_path())
            .await
            .map_err(head_error)?;
        repo.get("default_branch")
            .and_then(Value::as_str)
            .filter(|name| BranchName::is_valid(name))
            .map(|name| BranchName(name.to_owned()))
            .ok_or(RepoReadError::Unexpected)
    }

    async fn file(&self, rev: &RevId, path: &RepoPath) -> Result<Option<Vec<u8>>, RepoReadError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev);
        }
        let segments = checked_path(path)?;
        let contents_path = format!(
            "{}/contents/{}?ref={}",
            self.reads.repo_path(),
            segments,
            path_segment(&rev.0)
        );
        let body = match self.reads.get(self.token, &contents_path).await {
            Ok(body) => body,
            Err(ReadError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(read_error(error)),
        };
        file_bytes(&body)
    }
}

impl RepoReads for GitHubRepoReads<'_> {
    fn branch_head(
        &self,
        branch: &BranchName,
    ) -> impl Future<Output = Result<RevId, RepoReadError>> + Send {
        self.head(branch)
    }

    fn default_branch(&self) -> impl Future<Output = Result<BranchName, RepoReadError>> + Send {
        self.default_name()
    }

    fn read_file(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        self.file(rev, path)
    }
}

/// The head commit a branch read's answer `body` names.
fn head_sha(body: &Value) -> Result<RevId, RepoReadError> {
    body.get("commit")
        .and_then(|commit| commit.get("sha"))
        .and_then(Value::as_str)
        .filter(|sha| is_commit_id(sha))
        .map(|sha| RevId(sha.to_owned()))
        .ok_or(RepoReadError::Unexpected)
}

/// How many levels of a directory are walked when its recursive listing is truncated.
const WALK_LEVELS: usize = 3;

/// The path of a tree's entry, relative to the tree.
fn entry_path(entry: &Value) -> Result<&str, RepoReadError> {
    entry
        .get("path")
        .and_then(Value::as_str)
        .ok_or(RepoReadError::Unexpected)
}

/// The object id of a tree's entry.
fn entry_sha(entry: &Value) -> Result<&str, RepoReadError> {
    entry
        .get("sha")
        .and_then(Value::as_str)
        .filter(|sha| is_commit_id(sha))
        .ok_or(RepoReadError::Unexpected)
}

/// What a tree's entry is. Its `type` settles a directory and a submodule, and its git mode tells a
/// regular file from a symbolic link, which is a blob too, so a blob must have a mode.
fn entry_kind(entry: &Value) -> Result<EntryKind, RepoReadError> {
    let text = |key: &str| {
        let value = entry.get(key).and_then(Value::as_str);
        value.ok_or(RepoReadError::Unexpected)
    };
    match text("type")? {
        "tree" => Ok(EntryKind::Directory),
        "commit" => Ok(EntryKind::Submodule),
        "blob" => u32::from_str_radix(text("mode")?, 8)
            .map(EntryKind::from_git_mode)
            .map_err(|_| RepoReadError::Unexpected),
        _ => Ok(EntryKind::Other),
    }
}

/// The entry of `kind` at `path`.
fn listed(path: &str, kind: EntryKind) -> Entry {
    Entry {
        path: RepoPath(path.as_bytes().to_vec()),
        kind,
    }
}

/// `path` as percent-encoded segments joined by `/`, or [`RepoReadError::InvalidPath`] when it
/// is not UTF-8, is empty, or has an empty, `.` or `..` segment (a leading or trailing `/` makes
/// an empty one).
fn checked_path(path: &RepoPath) -> Result<String, RepoReadError> {
    let text = std::str::from_utf8(&path.0).map_err(|_| RepoReadError::InvalidPath)?;
    if text
        .split('/')
        .any(|segment| matches!(segment, "" | "." | ".."))
    {
        return Err(RepoReadError::InvalidPath);
    }
    Ok(encode_segments(text))
}

/// `text` with each `/`-separated segment percent-encoded and the `/` kept.
pub(crate) fn encode_segments(text: &str) -> String {
    text.split('/')
        .map(path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether `path` can be read: UTF-8, not empty, and with no empty, `.` or `..` segment, the
/// check every file read makes before its request.
pub fn is_readable_path(path: &RepoPath) -> bool {
    checked_path(path).is_ok()
}

/// Whether `sha` is a full commit id: 40 or 64 lowercase hexadecimal characters.
pub fn is_commit_id(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64)
        && sha
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The bytes of a contents answer: `None` for a directory (a JSON array) or an entry that is
/// not a file (a symlink or a submodule).
fn file_bytes(body: &Value) -> Result<Option<Vec<u8>>, RepoReadError> {
    if body.is_array() {
        return Ok(None);
    }
    let kind = body
        .get("type")
        .and_then(Value::as_str)
        .ok_or(RepoReadError::Unexpected)?;
    if kind != "file" {
        return Ok(None);
    }
    match body.get("encoding").and_then(Value::as_str) {
        Some("base64") => {}
        Some("none") => return Err(RepoReadError::TooLarge),
        _ => return Err(RepoReadError::Unexpected),
    }
    let size = body
        .get("size")
        .and_then(Value::as_u64)
        .ok_or(RepoReadError::Unexpected)?;
    let content: Vec<u8> = body
        .get("content")
        .and_then(Value::as_str)
        .ok_or(RepoReadError::Unexpected)?
        .bytes()
        .filter(|byte| !matches!(byte, b'\n' | b'\r'))
        .collect();
    let bytes = decode_base64(&content).ok_or(RepoReadError::Unexpected)?;
    if u64::try_from(bytes.len()).ok() != Some(size) {
        return Err(RepoReadError::Unexpected);
    }
    Ok(Some(bytes))
}

/// A head or repository read's error: a missing repository or branch is
/// [`RepoReadError::Inaccessible`].
fn head_error(error: ReadError) -> RepoReadError {
    match error {
        ReadError::NotFound { .. } => RepoReadError::Inaccessible,
        other => read_error(other),
    }
}

/// A read error as its repository-read class; GitHub's text never passes through. A read whose
/// retries ran out on a rate limit is [`RepoReadError::RateLimited`] with the wait GitHub named,
/// and one that ran out on another transient failure is [`RepoReadError::Transport`]. A 401 or a
/// 403 that is not a rate limit is a credential or permission fault, so it is
/// [`RepoReadError::Inaccessible`].
pub(crate) fn read_error(error: ReadError) -> RepoReadError {
    match error {
        ReadError::Exhausted(Exhausted {
            last: Failure::RateLimited { wait },
            ..
        }) => RepoReadError::RateLimited { retry_after: wait },
        // Our own text, with the attempt count and the last failure's class.
        ReadError::Exhausted(exhausted) => RepoReadError::Transport(exhausted.to_string()),
        ReadError::Transport(detail) => RepoReadError::Transport(detail),
        ReadError::NotFound { .. }
        | ReadError::Status {
            status: 401 | 403, ..
        } => RepoReadError::Inaccessible,
        ReadError::Status { .. }
        | ReadError::Unexpected { .. }
        | ReadError::TooManyPages { .. }
        | ReadError::GraphQl { .. }
        | ReadError::CommaInLabel { .. } => RepoReadError::Unexpected,
    }
}

#[cfg(test)]
mod tests {
    use super::{checked_path, is_commit_id};
    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_domain::vcs::RepoPath;

    #[test]
    fn a_path_is_encoded_per_segment() {
        let path = RepoPath(b".mintswarm/stage defs/a+b.md".to_vec());
        assert_eq!(
            checked_path(&path).unwrap(),
            ".mintswarm/stage%20defs/a%2Bb.md"
        );
    }

    #[test]
    fn commit_ids_are_full_lowercase_hex() {
        assert!(is_commit_id(&"a".repeat(40)));
        assert!(is_commit_id(&"0".repeat(64)));
        assert!(!is_commit_id(&"A".repeat(40)));
        assert!(!is_commit_id(&"a".repeat(39)));
        assert!(!is_commit_id(&"g".repeat(40)));
    }

    #[test]
    fn unnameable_paths_are_refused() {
        for path in [&b""[..], b"/a", b"a/", b"a//b", b"./a", b"a/../b", b"\xff"] {
            assert_eq!(
                checked_path(&RepoPath(path.to_vec())),
                Err(RepoReadError::InvalidPath),
                "{path:?}"
            );
        }
    }
}
