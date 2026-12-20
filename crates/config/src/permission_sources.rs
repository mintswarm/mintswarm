//! The sources of the permission policy, for the pin and the `check` tool: the permission tree at
//! the settings location, which the pin reads with [`read_grants`] and the tool with
//! [`read_disk_grants`], and the policy both build from it, the stage files and the ceiling
//! ([`project_policy`]). The pin finds what stands in a stage file's place with
//! [`refused_stage_files`]; the tool looks each stage file up on disk itself.
//!
//! Neither source loses a limit in silence. An entry in the permission tree that is neither a
//! regular file nor a directory is refused, since it may stand for a deny, and so is anything but a
//! regular file in a stage file's place, since an agent left out makes its grants tolerated errors.

use std::collections::BTreeMap;
use std::path::Path;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::permissions::{
    CeilingFile, DeclaredCapabilities, GrantFile, PolicyBuild, UnreadableFile, build_policy,
};
use mintswarm_domain::project::Location;
use mintswarm_domain::vcs::{Entry, Listing, RepoPath};

use crate::homes::{STAGE_DIR, STAGE_FILES};
use crate::{DiskError, LocationReader, StageFileError, list_disk, parse_yaml, stage_capabilities};

/// The directory of the permission tree, under the settings location.
pub const PERMISSION_TREE: &str = "permissions";

/// Why the permission tree could not be read. None of these is a project without grants.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GrantsError {
    /// The tree could not be listed, or a grant read.
    #[error("reading {path} failed: {error}")]
    Read {
        /// The path listed or read, from the repository's root.
        path: String,
        /// Why.
        error: RepoReadError,
    },
    /// Something that is neither a regular file nor a directory is in the tree, at it, or on the
    /// way to it.
    #[error("{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Refused(Vec<Entry>),
}

/// `name` under the directory `dir`, the repository's root when empty.
fn under(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// `path`, a path from the repository's root, as one from `location`'s directory; as it is when it
/// is not in that directory.
fn under_location<'a>(location: &Location, path: &'a str) -> &'a str {
    if location.path.is_empty() {
        return path;
    }
    path.strip_prefix(location.path.as_str())
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

/// The files of the permission tree of the settings location `location` at `commit`, through
/// `reads`: the bytes of each, by its path under the location, such as
/// `permissions/plan/shell/git-log--….yaml`. It is empty only when nothing is at the tree's path,
/// or directories alone.
///
/// A listed path that is not under the location is kept as it is, so that the policy build reports
/// it as no path of the tree.
///
/// # Errors
///
/// Every entry that is neither a regular file nor a directory, at or under the tree or on the way
/// to it, all named at once; a failed listing or read; a path that is not UTF-8; and a listed file
/// that is absent when read.
pub async fn read_grants<R: LocationReader>(
    reads: &R,
    location: &Location,
    commit: &RevId,
) -> Result<BTreeMap<String, Vec<u8>>, GrantsError> {
    let tree = under(&location.path, PERMISSION_TREE);
    let listing = reads
        .list(location, commit, &RepoPath(tree.clone().into_bytes()))
        .await
        .map_err(|error| GrantsError::Read { path: tree, error })?;
    let refused = listing.refused();
    if !refused.is_empty() {
        return Err(GrantsError::Refused(refused));
    }
    let mut grants = BTreeMap::new();
    for file in &listing.files {
        let failed = |error| GrantsError::Read {
            path: String::from_utf8_lossy(&file.0).into_owned(),
            error,
        };
        let path = std::str::from_utf8(&file.0).map_err(|_| failed(RepoReadError::InvalidPath))?;
        let read = reads.read(location, commit, file).await.map_err(failed)?;
        let bytes = read.ok_or_else(|| failed(RepoReadError::Unexpected))?;
        grants.insert(under_location(location, path).to_owned(), bytes);
    }
    Ok(grants)
}

/// Why the permission tree on disk could not be read. None of these is a project without grants.
#[derive(Debug, thiserror::Error)]
pub enum DiskGrantsError {
    /// The tree could not be listed, or a grant read.
    #[error(transparent)]
    Disk(#[from] DiskError),
    /// A file's path is not UTF-8.
    #[error("{0} is not UTF-8")]
    NotUtf8(String),
    /// Something that is neither a regular file nor a directory is in the tree, or at it.
    #[error("{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Refused(Vec<Entry>),
}

/// [`read_grants`] for a settings directory on disk, `dir`, as [`list_disk`] lists it: the files
/// are as they are in the working tree, a nested repository, an empty directory and a special file
/// are refused too, and `dir` itself is not judged.
///
/// # Errors
///
/// As for [`read_grants`], and a `dir` that is not there.
pub fn read_disk_grants(dir: &Path) -> Result<BTreeMap<String, Vec<u8>>, DiskGrantsError> {
    let listing = list_disk(dir, &RepoPath(PERMISSION_TREE.as_bytes().to_vec()))?;
    let refused = listing.refused();
    if !refused.is_empty() {
        return Err(DiskGrantsError::Refused(refused));
    }
    let mut grants = BTreeMap::new();
    for file in &listing.files {
        let name = std::str::from_utf8(&file.0)
            .map_err(|_| DiskGrantsError::NotUtf8(String::from_utf8_lossy(&file.0).into_owned()))?;
        let path = dir.join(name);
        let bytes = std::fs::read(&path).map_err(|source| DiskError::Io { path, source })?;
        grants.insert(name.to_owned(), bytes);
    }
    Ok(grants)
}

/// What is in the place of a stage file, or on the way to one, and is no regular file, each once,
/// in `listing`, the pin's listing of the definitions directory `dir`, with paths that start where
/// `dir` does. An absent stage file is none of them.
pub fn refused_stage_files(listing: &Listing, dir: &str) -> Vec<Entry> {
    let mut refused: Vec<Entry> = Vec::new();
    for name in STAGE_FILES {
        let path = RepoPath(under(dir, name).into_bytes());
        if let Err(entry) = listing.has_plain_file(&path)
            && !refused.contains(&entry)
        {
            refused.push(entry);
        }
    }
    refused
}

/// The policy of a project's agents with the errors in its sources: each agent's capabilities from
/// the stage files, as [`stage_capabilities`] reads them through `stage_file`, the ceiling, and
/// `grants`, the bytes of each file of the permission tree by its path under the settings location.
///
/// A grant that is not UTF-8, or not YAML, is an [`UnreadableFile`] without an effect; one that is
/// YAML but no rule keeps its effect when that can be read.
///
/// # Errors
///
/// The first stage file that does not parse: without its capabilities there is no policy.
pub fn project_policy<'a>(
    stage_file: impl Fn(&str) -> Option<(String, &'a [u8])>,
    ceiling: Option<&CeilingFile>,
    grants: &BTreeMap<String, Vec<u8>>,
) -> Result<PolicyBuild, StageFileError> {
    let declared = stage_capabilities(&stage_file)?;
    let mut capabilities = BTreeMap::new();
    for (stage, declares) in declared {
        let name = format!("{STAGE_DIR}{stage}.md");
        let file = stage_file(&name).map_or(name, |(path, _)| path);
        let declares = DeclaredCapabilities {
            file,
            capabilities: declares.into_iter().collect(),
        };
        capabilities.insert(stage, declares);
    }
    let grants = grants
        .iter()
        .map(|(path, bytes)| (path.clone(), grant_file(bytes)))
        .collect();
    Ok(build_policy(&capabilities, ceiling, &grants))
}

/// The grant whose file holds `bytes`.
fn grant_file(bytes: &[u8]) -> GrantFile {
    let blob = sha256_hex(bytes);
    let document = std::str::from_utf8(bytes)
        .map_err(|_| "the file is not UTF-8 text".to_owned())
        .and_then(|text| parse_yaml(text).map_err(|error| error.to_string()));
    match document {
        Ok(document) => GrantFile::from_value(blob, document),
        Err(reason) => GrantFile {
            blob,
            rule: Err(UnreadableFile {
                effect: None,
                reason,
            }),
        },
    }
}
