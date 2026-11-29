//! The `tenet-imports` task: validates every pack `.mintswarm/config.yaml` imports from another
//! repository, at the tag or hash it pins, with this workspace's validator.
//!
//! The pins and the validator move separately: a format change here can refuse a pack the
//! pinned tag still holds. This task fails when it does, before the change lands. It keeps a
//! bare clone of each imported repository under `build/tenet-imports/`, fetching tags on every
//! run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_tenets::render::WorkTree;
use mintswarm_tenets::{import_urls, validate_imports};

/// The URL git fetches from, for an import URL (`git+https://…`, `git+ssh://…` or `https://…`).
fn git_url(url: &str) -> &str {
    url.strip_prefix("git+").unwrap_or(url)
}

/// The clone's directory name: the URL with everything but letters and digits replaced.
fn dir_name(url: &str) -> String {
    git_url(url)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn git(args: &[&str]) -> Result<(), String> {
    let status = Command::new("git")
        .args(args)
        .status()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {} failed", args.join(" ")))
    }
}

/// A bare clone of `url` under `cache`, with every tag fetched.
fn fetched(url: &str, cache: &Path) -> Result<PathBuf, String> {
    let dir = cache.join(dir_name(url));
    let path = dir.to_str().ok_or("the build directory is not UTF-8")?;
    if dir.join("HEAD").is_file() {
        git(&[
            "-C",
            path,
            "fetch",
            "--quiet",
            "--tags",
            "--force",
            git_url(url),
        ])?;
    } else {
        std::fs::create_dir_all(cache)
            .map_err(|e| format!("cannot create {}: {e}", cache.display()))?;
        git(&["clone", "--quiet", "--bare", git_url(url), path])?;
    }
    Ok(dir)
}

/// Fetches the imported repositories and validates their pinned packs.
pub fn check(root: &Path) -> Result<(), String> {
    let repo = WorkTree(root.to_path_buf());
    let cache = root.join("build/tenet-imports");
    let mut clones = BTreeMap::new();
    for url in import_urls(&repo) {
        clones.insert(url.clone(), fetched(&url, &cache)?);
    }
    let problems = validate_imports(&repo, &clones);
    for problem in &problems {
        eprintln!("{problem}");
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} problems in the pinned tenet imports",
            problems.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_map_to_git_urls_and_flat_names() {
        assert_eq!(
            git_url("git+https://github.com/mintswarm/tenets"),
            "https://github.com/mintswarm/tenets"
        );
        assert_eq!(git_url("https://example.com/p"), "https://example.com/p");
        assert_eq!(
            dir_name("git+https://github.com/mintswarm/tenets"),
            "https---github-com-mintswarm-tenets"
        );
    }
}
