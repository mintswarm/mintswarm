//! Only `src/config.rs` names the keeper App's configuration file, through
//! `AppConfig::keeper_path` and its unit test. Every other caller passes the path or the token of
//! the App it acts as, so no code path here reads the keeper's configuration by itself.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::{Path, PathBuf};

use mintswarm_github::AppConfig;

/// Built from two halves so that this file does not contain it.
const NEEDLE: &str = concat!("keeper", "-app.json");

/// The lines of `src/config.rs` that may name it: `keeper_path`'s literal and its unit test's.
const ALLOWED: [&str; 2] = [
    concat!(".join(\"keeper", "-app.json\")"),
    concat!(
        "Path::new(\"/home/u/.config/mintswarm/keeper",
        "-app.json\")"
    ),
];

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn no_source_names_the_keeper_config() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = root.join("src").join("config.rs");
    let mut paths = vec![root.join("Cargo.toml")];
    files(&root.join("src"), &mut paths);
    files(&root.join("tests"), &mut paths);
    assert!(
        paths.iter().any(|p| p.ends_with("src/token.rs")),
        "{paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.ends_with("tests/no_keeper.rs")),
        "{paths:?}"
    );
    assert!(paths.contains(&config), "{paths:?}");
    let needle = NEEDLE.as_bytes();
    for path in paths.iter().filter(|path| **path != config) {
        let text = std::fs::read(path).unwrap();
        assert!(
            !text.windows(needle.len()).any(|window| window == needle),
            "{} names {NEEDLE}",
            path.display()
        );
    }
    let text = std::fs::read_to_string(&config).unwrap();
    let naming: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.contains(NEEDLE) && !line.starts_with("//"))
        .collect();
    assert_eq!(naming, ALLOWED, "{} names {NEEDLE}", config.display());
}

#[test]
fn the_default_config_is_the_runner_apps() {
    let path = AppConfig::default_path(Path::new("/home/runner"));
    assert!(
        path.ends_with(".config/mintswarm/bee-app.json"),
        "{}",
        path.display()
    );
}

#[test]
fn the_keeper_config_is_not_the_default() {
    let home = Path::new("/home/runner");
    assert_ne!(AppConfig::keeper_path(home), AppConfig::default_path(home));
}
