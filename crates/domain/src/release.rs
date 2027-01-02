//! A release tag's name and the workspace version it must match.
//!
//! [`ReleaseTag::parse`] accepts `v` and a SemVer version with no build metadata:
//! `MAJOR.MINOR.PATCH`, numeric with no leading zeros, optionally followed by `-` and a
//! pre-release of dot-separated, non-empty identifiers of `[0-9A-Za-z-]`, a numeric one with no
//! leading zeros. [`TaggedCommit`] is what a tag ref names, and [`workspace_version`] reads the
//! `[workspace.package] version` of a root `Cargo.toml`, the version a release tag must name.

use std::fmt;

use crate::ids::RevId;

/// A release tag's name, `vX.Y.Z` or `vX.Y.Z-pre`, as [`ReleaseTag::parse`] accepts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseTag {
    name: String,
}

impl ReleaseTag {
    /// `text` as a release tag, or `None` when it is not `v` followed by a SemVer version with
    /// an optional pre-release and no build metadata, as the module doc says.
    pub fn parse(text: &str) -> Option<Self> {
        let version = text.strip_prefix('v')?;
        let (core, pre) = match version.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (version, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3 || !parts.iter().all(|part| is_number(part)) {
            return None;
        }
        if let Some(pre) = pre
            && !pre.split('.').all(is_pre_release_identifier)
        {
            return None;
        }
        Some(Self {
            name: text.to_owned(),
        })
    }

    /// The tag's name, such as `v0.1.0-rc.3`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The version the tag names, its name without the `v`, such as `0.1.0-rc.3`.
    pub fn version(&self) -> &str {
        &self.name[1..]
    }
}

impl fmt::Display for ReleaseTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

/// A numeric identifier: ASCII digits, with no leading zero unless it is `0`.
fn is_number(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|c| c.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

/// A pre-release identifier: non-empty, of `[0-9A-Za-z-]`, and a numeric one with no leading
/// zero.
fn is_pre_release_identifier(text: &str) -> bool {
    if text.is_empty() || !text.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return false;
    }
    !text.bytes().all(|c| c.is_ascii_digit()) || is_number(text)
}

/// What a tag ref names: the commit it marks, and the annotated tag object it points at, or
/// `None` for a lightweight tag that points at the commit itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaggedCommit {
    /// The commit the tag marks.
    pub commit: RevId,
    /// The annotated tag object the ref points at; `None` for a lightweight tag.
    pub tag_object: Option<RevId>,
}

/// Why [`workspace_version`] gave no version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceVersionError {
    /// The text is not TOML.
    NotToml,
    /// The text has no `[workspace.package]` table, or no `version` string in it.
    NoVersion,
}

impl fmt::Display for WorkspaceVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotToml => f.write_str("the manifest is not TOML"),
            Self::NoVersion => {
                f.write_str("the manifest has no [workspace.package] version string")
            }
        }
    }
}

impl std::error::Error for WorkspaceVersionError {}

/// The `[workspace.package] version` of the root `Cargo.toml` text `manifest`.
///
/// # Errors
///
/// [`WorkspaceVersionError::NotToml`] for a text that does not parse, and
/// [`WorkspaceVersionError::NoVersion`] for one with no such table or whose `version` is missing
/// or not a string.
pub fn workspace_version(manifest: &str) -> Result<String, WorkspaceVersionError> {
    let table: toml::Table = manifest
        .parse()
        .map_err(|_| WorkspaceVersionError::NotToml)?;
    table
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or(WorkspaceVersionError::NoVersion)
}
