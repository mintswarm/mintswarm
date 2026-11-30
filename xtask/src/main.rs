//! `cargo xtask`: repository tasks.
//!
//! - `schemas` writes the schemas generated from Rust types under `api/schemas/` (the tenet
//!   ones as YAML);
//!   `schemas --check` fails when a committed schema differs from the generated one.
//! - `tenet-imports` validates the tenet packs `.mintswarm/config.yaml` imports from other
//!   repositories, at their pins, with this workspace's validator.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod schemas;
mod tenet_imports;

const USAGE: &str = "usage: cargo xtask schemas [--check]\n       cargo xtask tenet-imports";

/// The workspace root: the directory above this crate.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the xtask crate sits one directory below the workspace root")
        .to_path_buf()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = workspace_root();
    let result = match args.as_slice() {
        ["schemas"] => schemas::write(&root).map_err(|e| e.to_string()),
        ["schemas", "--check"] => schemas::check(&root).map_err(|e| e.to_string()),
        ["tenet-imports"] => tenet_imports::check(&root),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::workspace_root;

    /// The quoted value of `key = "…"` on its own line in a TOML file.
    fn value(file: &str, key: &str) -> String {
        let text =
            std::fs::read_to_string(workspace_root().join(file)).expect("the file is readable");
        text.lines()
            .find_map(|line| {
                let rest = line
                    .trim()
                    .strip_prefix(key)?
                    .trim_start()
                    .strip_prefix('=')?;
                Some(rest.trim().trim_matches('"').to_owned())
            })
            .unwrap_or_else(|| panic!("{file} has no {key}"))
    }

    /// `rust-version` repeats the toolchain's channel for Cargo; the two never differ.
    #[test]
    fn rust_version_is_the_pinned_toolchain() {
        assert_eq!(
            value("Cargo.toml", "rust-version"),
            value("rust-toolchain.toml", "channel")
        );
    }

    /// The paths the `!` lines of a `.dockerignore` let in, without trailing `/`.
    fn inclusions(dockerignore: &str) -> Vec<&str> {
        dockerignore
            .lines()
            .filter_map(|line| line.trim().strip_prefix('!'))
            .map(|path| path.trim_end_matches('/'))
            .collect()
    }

    /// The members no `!` line lets in, by the member's path or one of its parent directories.
    fn uncovered(members: &[String], dockerignore: &str) -> Vec<String> {
        let included = inclusions(dockerignore);
        members
            .iter()
            .filter(|member| {
                !included.iter().any(|path| {
                    member.as_str() == *path
                        || member
                            .strip_prefix(path)
                            .is_some_and(|rest| rest.starts_with('/'))
                })
            })
            .cloned()
            .collect()
    }

    fn read(file: &str) -> String {
        std::fs::read_to_string(workspace_root().join(file)).expect("the file is readable")
    }

    /// Every image builds the whole workspace, so every member must enter the build context.
    #[test]
    fn workspace_members_enter_the_docker_context() {
        let manifest: toml::Table = toml::from_str(&read("Cargo.toml")).expect("Cargo.toml parses");
        let members: Vec<String> = manifest["workspace"]["members"]
            .as_array()
            .expect("workspace.members is an array")
            .iter()
            .map(|member| member.as_str().expect("a member is a string").to_owned())
            .collect();
        let missing = uncovered(&members, &read(".dockerignore"));
        assert!(
            missing.is_empty(),
            "workspace members missing from the .dockerignore allowlist: {missing:?}"
        );
    }

    #[test]
    fn uncovered_reports_a_missing_member() {
        let base = "# allowlist\n*\n!Cargo.toml\n!crates/\n!api/proto/\n**/build\n";
        let members = ["crates/domain".to_owned(), "xtask".to_owned()];
        assert_eq!(uncovered(&members, base), ["xtask"]);
        assert!(uncovered(&members, &format!("{base}!xtask/\n")).is_empty());
        assert_eq!(
            uncovered(&["crates/domain".to_owned()], "*\n!crate\n"),
            ["crates/domain"]
        );
    }

    /// The allowlist denies everything first and never lets in build output or tooling.
    #[test]
    fn dockerignore_keeps_out_build_and_tooling() {
        let text = read(".dockerignore");
        let first = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'));
        assert_eq!(first, Some("*"));
        for path in inclusions(&text) {
            for denied in ["build", ".mintswarm", "web", ".git"] {
                assert!(
                    !path.starts_with(denied),
                    "the .dockerignore allowlist lets in {path}"
                );
            }
        }
    }
}
