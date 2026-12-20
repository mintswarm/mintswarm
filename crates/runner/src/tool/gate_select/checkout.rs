//! The merge-base checkout `--checkout` names, and the `cargo metadata` read in it.
//!
//! [`check`] canonicalises the directory and requires that it is the top of a worktree, that its
//! `HEAD` is the merge base, and that `git status --porcelain --untracked-files=normal` prints
//! nothing ([`is_clean`]): no modified tracked file and no untracked file that is not ignored,
//! since an untracked manifest would change the member graph unseen. [`metadata`] runs
//! `cargo metadata --format-version 1 --no-deps --offline` there, with the checkout as its
//! working directory so that rustup and Cargo take the merge base's toolchain file and Cargo
//! config, offline and with stdin closed. Neither needs the network.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mintswarm_domain::ids::RevId;
use mintswarm_rules::exit::Unusable;

use super::super::changed::failure;
use crate::exec::git::{GitError, GitStore, remove_dropped_env, stderr_start};

/// `dir` canonicalised, when it is a clean checkout of `merge_base` at the top of its worktree.
pub fn check(dir: &Path, merge_base: &RevId) -> Result<PathBuf, Unusable> {
    let dir = std::fs::canonicalize(dir)
        .ok()
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| Unusable::new("--checkout is not a directory"))?;
    let checkout = match GitStore::open_checkout(&dir) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => {
            return Err(Unusable::new("--checkout is not in a repository"));
        }
        Err(error) => return Err(failure(&error)),
    };
    if std::fs::canonicalize(&checkout.top).ok().as_deref() != Some(dir.as_path()) {
        return Err(Unusable::new("--checkout is not the top of its worktree"));
    }
    if checkout.head.as_ref() != Some(merge_base) {
        return Err(Unusable::new("--checkout is not at the merge base"));
    }
    if !is_clean(&dir)? {
        return Err(Unusable::new("--checkout is not clean"));
    }
    Ok(dir)
}

/// Whether `git status --porcelain --untracked-files=normal` prints nothing in `dir`: no
/// modified tracked file and no untracked file that is not ignored.
pub fn is_clean(dir: &Path) -> Result<bool, Unusable> {
    // The runner's neutral environment drops the variables that would point git at another
    // repository, index, configuration or attribute source; the user's own configuration is kept.
    let mut status = Command::new("git");
    remove_dropped_env(&mut status);
    let output = status
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(["status", "--porcelain", "--untracked-files=normal", "-z"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            tracing::warn!(error = %error, "cannot run git status");
            Unusable::new("the VCS failed")
        })?;
    if !output.status.success() {
        tracing::warn!(stderr = %stderr_start(&output), "git status failed");
        return Err(Unusable::new("the VCS failed"));
    }
    Ok(output.stdout.is_empty())
}

/// What `cargo metadata --format-version 1 --no-deps --offline` prints for the workspace whose
/// root manifest is `dir/Cargo.toml`. Its errors end in `context`, such as ` in --checkout`.
pub fn metadata(dir: &Path, context: &str) -> Result<Vec<u8>, Unusable> {
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .current_dir(dir)
        .env("CARGO_NET_OFFLINE", "true")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            tracing::warn!(error = %error, "cannot run cargo metadata");
            Unusable::new(format!("cannot run cargo metadata{context}"))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::warn!(
            manifest = %dir.join("Cargo.toml").display(),
            stderr = %known_wording(&stderr, dir),
            "cargo metadata failed"
        );
        return Err(Unusable::new(format!("cargo metadata failed{context}")));
    }
    Ok(output.stdout)
}

/// The starts of Cargo's message lines that [`known_wording`] keeps. Each is Cargo's own text and
/// holds no value.
const CARGO_WORDING: [&str; 27] = [
    "Caused by:",
    "TOML parse error",
    "could not load Cargo configuration",
    "could not parse TOML configuration in",
    "duplicate key",
    "failed to load manifest for dependency",
    "failed to load manifest for workspace member",
    "failed to parse manifest at",
    "failed to parse the `edition` key",
    "failed to parse the version requirement",
    "failed to read",
    "invalid basic string",
    "invalid character",
    "invalid type",
    "invalid url",
    "key with no value",
    "manifest path",
    "missing field",
    "no targets specified in the manifest",
    "No such file or directory",
    "Permission denied",
    "referenced by workspace at",
    "string values must be quoted",
    "supported edition values are",
    "unclosed table",
    "unexpected character",
    "unknown variant",
];

/// What stands for the text [`known_wording`] leaves out.
const LEFT_OUT: &str = "…";

/// The most lines [`known_wording`] gives.
const WORDING_LINES: usize = 20;

/// What Cargo wrote to standard error, rebuilt from known parts alone, since any other text may
/// repeat a value, and so a token, of a manifest or a Cargo config.
///
/// The parts are the wording of [`CARGO_WORDING`] at the start of a line, a line and a column
/// number, and the path of a file that [`cargo_file`] accepts, read against `dir`. [`LEFT_OUT`]
/// stands for the rest of a line, and for each run of lines that hold no known part. At most
/// [`WORDING_LINES`] lines are given.
fn known_wording(stderr: &str, dir: &Path) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let line = known_line(line, dir).unwrap_or_else(|| LEFT_OUT.to_owned());
        if line == LEFT_OUT && lines.last().is_some_and(|last| last == LEFT_OUT) {
            continue;
        }
        if lines.len() == WORDING_LINES {
            break;
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// The known parts of one trimmed line of Cargo's; `None` when it has none.
fn known_line(line: &str, dir: &Path) -> Option<String> {
    if let Some(place) = line.strip_prefix("--> ") {
        let mut parts = place.rsplitn(3, ':');
        let column: u32 = parts.next()?.parse().ok()?;
        let row: u32 = parts.next()?.parse().ok()?;
        let path = cargo_file(parts.next()?, dir);
        let path = path.as_deref().unwrap_or(LEFT_OUT);
        return Some(format!("--> {path}:{row}:{column}"));
    }
    let line = line.strip_prefix("error: ").unwrap_or(line);
    let wording = CARGO_WORDING
        .iter()
        .find(|known| line.starts_with(**known))?;
    let rest = line[wording.len()..].trim();
    if rest.is_empty() {
        return Some((*wording).to_owned());
    }
    let known = position(rest).or_else(|| {
        let path = rest.strip_prefix('`')?.strip_suffix('`')?;
        cargo_file(path, dir)
    });
    Some(format!(
        "{wording} {}",
        known.as_deref().unwrap_or(LEFT_OUT)
    ))
}

/// `at line N, column M`, when `text` is exactly that.
fn position(text: &str) -> Option<String> {
    let (row, column) = text.strip_prefix("at line ")?.split_once(", column ")?;
    let (row, column): (u32, u32) = (row.parse().ok()?, column.parse().ok()?);
    Some(format!("at line {row}, column {column}"))
}

/// The canonical path of `path`, read against `dir`, when it names an existing manifest or Cargo
/// config file. A path that names no such file may be a value Cargo repeats.
fn cargo_file(path: &str, dir: &Path) -> Option<String> {
    let path = std::fs::canonicalize(dir.join(path)).ok()?;
    let name = path.file_name()?.to_str()?;
    (path.is_file() && matches!(name, "Cargo.toml" | "config.toml" | "config"))
        .then(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::known_wording;

    /// A directory with a manifest, and the manifest's canonical path.
    fn checkout() -> (tempfile::TempDir, String) {
        let dir = tempfile::TempDir::new().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        std::fs::write(&manifest, "").unwrap();
        let manifest = manifest.canonicalize().unwrap().display().to_string();
        (dir, manifest)
    }

    #[test]
    fn known_wording_keeps_the_file_the_position_and_the_cause() {
        let (dir, manifest) = checkout();
        let stderr = format!(
            "error: failed to parse manifest at `{manifest}`\n\nCaused by:\n  \
             TOML parse error at line 2, column 23\n    |\n  2 | token = \"made-up-token\n    \
             |   ^\n  invalid basic string, expected `\"`\n"
        );
        assert_eq!(
            known_wording(&stderr, dir.path()),
            format!(
                "failed to parse manifest at {manifest}\nCaused by:\n\
                 TOML parse error at line 2, column 23\n…\ninvalid basic string …"
            )
        );
        assert_eq!(
            known_wording(
                "error: unclosed table, expected `]`\n --> Cargo.toml:1:11\n",
                dir.path()
            ),
            format!("unclosed table …\n--> {manifest}:1:11")
        );
    }

    #[test]
    fn known_wording_leaves_out_every_text_it_does_not_know() {
        let (dir, _) = checkout();
        for (line, want) in [
            ("a new message about made-up-token", "…"),
            ("made-up-token\nCargo.toml\nmade-up-token", "…"),
            ("failed to read `made-up-token`", "failed to read …"),
            (
                "failed to read `made-up-token/Cargo.toml`",
                "failed to read …",
            ),
            (
                "TOML parse error at line made-up-token, column 1",
                "TOML parse error …",
            ),
            (
                "TOML parse error at line 1, column 2 made-up-token",
                "TOML parse error …",
            ),
            ("--> made-up-token:1:2", "--> …:1:2"),
            ("--> Cargo.toml:made-up-token:2", "…"),
            (
                "invalid url `x\nfailed to read `made-up-token``",
                "invalid url …\nfailed to read …",
            ),
        ] {
            assert_eq!(known_wording(line, dir.path()), want, "{line}");
        }
    }

    #[test]
    fn known_wording_is_bounded() {
        let (dir, _) = checkout();
        let stderr = "Caused by:\n".repeat(100);
        assert_eq!(known_wording(&stderr, dir.path()).lines().count(), 20);
    }
}
