//! The `tenet-imports` task: validates every pack the `--config` file imports from another
//! repository, at the tag or hash it pins, with this workspace's validator.
//!
//! The pins and the validator move separately: a format change here can refuse a pack the
//! pinned tag still holds. This task fails when it does, before the change lands. It keeps a
//! bare clone of each imported repository under the `--clones` directory, fetching tags on
//! every run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_tenets::render::Tree;
use mintswarm_tenets::{CONFIG, Problem, import_urls, validate_imports};

/// A tree that holds only the config, at the path the validator reads it from.
struct ConfigFile(String);

impl Tree for ConfigFile {
    fn read(&self, path: &str) -> Result<Option<String>, String> {
        Ok((path == CONFIG).then(|| self.0.clone()))
    }

    fn list(&self, _dir: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn files(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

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
    let path = dir.to_str().ok_or("the clones directory is not UTF-8")?;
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

/// The problem as printed: the validator names the config by its repository path, so a leading
/// one is replaced with the `--config` file as given.
fn shown(problem: &Problem, config: &Path) -> String {
    let text = problem.to_string();
    match text.strip_prefix(CONFIG) {
        Some(rest) => format!("{}{rest}", config.display()),
        None => text,
    }
}

/// Fetches the repositories the config file `config` imports from into `clones`, and validates
/// their pinned packs.
pub fn check(config: &Path, clones: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(config)
        .map_err(|e| format!("cannot read {}: {e}", config.display()))?;
    let repo = ConfigFile(text);
    let mut fetched_clones = BTreeMap::new();
    for url in import_urls(&repo) {
        fetched_clones.insert(url.clone(), fetched(&url, clones)?);
    }
    let clones = fetched_clones;
    let problems = validate_imports(&repo, &clones);
    for problem in &problems {
        eprintln!("{}", shown(problem, config));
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

    #[test]
    fn clones_the_imports_the_given_config_names_under_the_given_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("elsewhere.yaml");
        let url = "git+https://127.0.0.1:9/x";
        std::fs::write(
            &config,
            format!("tenets:\n  sources:\n    - pack: \"@x/y:z\"\n      from: \"{url}\"\n      tag: \"z/v1\"\n"),
        )
        .unwrap();
        let clones = dir.path().join("clones");
        let expected = format!(
            "git clone --quiet --bare https://127.0.0.1:9/x {} failed",
            clones.join(dir_name(url)).display()
        );
        assert_eq!(check(&config, &clones), Err(expected));
    }

    #[test]
    fn a_config_without_imports_passes_without_cloning() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, "version: 1\n").unwrap();
        let clones = dir.path().join("clones");
        assert_eq!(check(&config, &clones), Ok(()));
        assert!(!clones.exists());
    }

    #[test]
    fn problems_name_the_given_config() {
        let config = Path::new("elsewhere/config.yaml");
        let at_config = Problem {
            path: format!("{CONFIG}: tenets.sources[0]"),
            message: "broken".to_owned(),
        };
        assert_eq!(
            shown(&at_config, config),
            "elsewhere/config.yaml: tenets.sources[0]: broken"
        );
        let in_clone = Problem {
            path: "https://x@v1: manifest.yaml".to_owned(),
            message: "no such file".to_owned(),
        };
        assert_eq!(
            shown(&in_clone, config),
            "https://x@v1: manifest.yaml: no such file"
        );
    }

    #[test]
    fn a_missing_config_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check(&dir.path().join("absent.yaml"), dir.path()).is_err());
    }
}
