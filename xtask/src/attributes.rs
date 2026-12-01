//! The whitespace attribute check: under the `--api` directory, the files whose `whitespace`
//! attribute is unset are exactly the vendored OTLP protos in the vendored tree.
//!
//! The attribute comes from the root attributes file named by `--attributes` (absent means no
//! rules) and every `.gitattributes` file under `--api`, read with git's precedence: a deeper
//! file wins over a shallower one, and a later line over an earlier one. As in git, the root
//! file's patterns are relative to its own directory, which must hold `--api`; paths are
//! compared lexically, without `.` components, after relative ones are joined to the working
//! directory. The matcher follows
//! git for the syntax it accepts and refuses the rest, so it cannot silently disagree with git:
//! `[attr]` macros, negated patterns, character classes, backslash escapes and quoted patterns
//! are reported as problems.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The name of the per-directory attributes files.
const GITATTRIBUTES: &str = ".gitattributes";

/// The attribute the check reads.
const WHITESPACE: &str = "whitespace";

/// What a line does to the attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Set,
    Unset,
    Unspecified,
    Value,
}

/// One line that names the attribute.
struct Rule {
    /// The pattern's path segments; one segment for a basename pattern.
    segments: Vec<String>,
    /// Whether the pattern matches the basename at any depth.
    basename: bool,
    /// Whether the pattern ends with `/`, which matches directories only and so no file.
    directory: bool,
    state: State,
}

/// The rules of one attributes file, and the directory its patterns are relative to, as
/// segments of the path each file is matched by.
struct Source {
    base: Vec<String>,
    rules: Vec<Rule>,
}

/// Whether `name` matches the one-segment glob `pattern`, with `*` for any run and `?` for any
/// one character.
fn glob(pattern: &[char], name: &[char]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some(('*', rest)) => (0..=name.len()).any(|skip| glob(rest, &name[skip..])),
        Some(('?', rest)) => !name.is_empty() && glob(rest, &name[1..]),
        Some((c, rest)) => name.first() == Some(c) && glob(rest, &name[1..]),
    }
}

fn segment(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    glob(&pattern, &name)
}

/// Whether the pattern's segments match the path's: `**` matches any number of whole segments,
/// one or more when it ends the pattern.
fn segments(pattern: &[String], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => {
            let least = usize::from(rest.is_empty());
            (least..=path.len()).any(|skip| segments(rest, &path[skip..]))
        }
        Some((first, rest)) => path
            .split_first()
            .is_some_and(|(name, tail)| segment(first, name) && segments(rest, tail)),
    }
}

impl Rule {
    /// Whether the rule reaches the file at `path`, relative to the rule's directory.
    fn matches(&self, path: &[&str]) -> bool {
        if self.directory {
            return false;
        }
        if self.basename {
            path.last()
                .is_some_and(|name| segment(&self.segments[0], name))
        } else {
            segments(&self.segments, path)
        }
    }
}

/// The rules of the attributes `text`, shown as `shown`, for the attribute; refused syntax goes
/// to `problems`.
fn parse(text: &str, shown: &str, problems: &mut Vec<String>) -> Vec<Rule> {
    let mut rules = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let at = format!("{shown}:{}", index + 1);
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('"') {
            problems.push(format!("{at}: quoted patterns are not supported"));
            continue;
        }
        if line.starts_with("[attr]") {
            problems.push(format!("{at}: [attr] macros are not supported"));
            continue;
        }
        let mut words = line.split_whitespace();
        let Some(pattern) = words.next() else {
            continue;
        };
        if pattern.starts_with('!') {
            problems.push(format!("{at}: negated patterns are not supported"));
            continue;
        }
        if pattern.contains('[') {
            problems.push(format!("{at}: character classes are not supported"));
            continue;
        }
        if pattern.contains('\\') {
            problems.push(format!("{at}: backslash escapes are not supported"));
            continue;
        }
        let mut state = None;
        for word in words {
            let (name, found) = if let Some(name) = word.strip_prefix('-') {
                (name, State::Unset)
            } else if let Some(name) = word.strip_prefix('!') {
                (name, State::Unspecified)
            } else if let Some((name, _)) = word.split_once('=') {
                (name, State::Value)
            } else {
                (word, State::Set)
            };
            if name == WHITESPACE {
                state = Some(found);
            }
        }
        let Some(state) = state else {
            continue;
        };
        let directory = pattern.ends_with('/');
        let trimmed = pattern.trim_end_matches('/');
        let basename = !trimmed.contains('/');
        let anchored = trimmed.strip_prefix('/').unwrap_or(trimmed);
        rules.push(Rule {
            segments: anchored.split('/').map(str::to_owned).collect(),
            basename,
            directory,
            state,
        });
    }
    rules
}

/// Every regular file under `dir`, as paths relative to `api`, in path order.
fn walk(dir: &Path, api: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let mut entries = fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if kind.is_dir() {
            walk(&path, api, out)?;
        } else if kind.is_file() {
            let relative = path
                .strip_prefix(api)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(|| format!("{}: the name is not UTF-8", path.display()))?;
            out.push(relative.replace(std::path::MAIN_SEPARATOR, "/"));
        }
    }
    Ok(())
}

/// The attributes sources, shallowest first: the root `attributes` file, then each
/// `.gitattributes` under `api` by depth; and where `api` lies under the root file's directory,
/// the prefix of every path the sources match. Without a root file the prefix is empty.
fn sources(
    api: &Path,
    attributes: &Path,
    files: &[String],
    problems: &mut Vec<String>,
) -> Result<(Vec<Source>, Vec<String>), String> {
    let mut sources = Vec::new();
    let mut prefix = Vec::new();
    match fs::read_to_string(attributes) {
        Ok(text) => {
            let parent = match attributes.parent() {
                Some(dir) if !dir.as_os_str().is_empty() => dir,
                _ => Path::new("."),
            };
            prefix = under(parent, api).ok_or_else(|| {
                format!(
                    "{}: the --api directory is not under {}, the directory of {}",
                    api.display(),
                    parent.display(),
                    attributes.display()
                )
            })?;
            sources.push(Source {
                base: Vec::new(),
                rules: parse(&text, &attributes.display().to_string(), problems),
            });
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {}: {e}", attributes.display())),
    }
    let mut nested: Vec<&String> = files
        .iter()
        .filter(|f| f.rsplit('/').next() == Some(GITATTRIBUTES))
        .collect();
    nested.sort_by_key(|f| f.matches('/').count());
    for file in nested {
        let path = api.join(file);
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut base = prefix.clone();
        base.extend(file.split('/').map(str::to_owned));
        base.pop();
        sources.push(Source {
            base,
            rules: parse(&text, &path.display().to_string(), problems),
        });
    }
    Ok((sources, prefix))
}

/// The attribute's state for the file at `path`, as segments relative to the root attributes
/// file's directory.
fn state(sources: &[Source], path: &[&str]) -> State {
    let mut found = State::Unspecified;
    for source in sources {
        let Some(rest) = path.strip_prefix(
            source
                .base
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
        ) else {
            continue;
        };
        for rule in &source.rules {
            if rule.matches(rest) {
                found = rule.state;
            }
        }
    }
    found
}

/// `path` joined to the working directory when relative, without `.` components.
fn lexical(path: &Path) -> PathBuf {
    let full = if path.is_relative() {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    } else {
        path.to_path_buf()
    };
    full.components()
        .filter(|c| *c != Component::CurDir)
        .collect()
}

/// Where `inner` lies under `outer`, compared lexically, as UTF-8 segments; `None` when it does
/// not, or when the rest holds anything but plain names.
fn under(outer: &Path, inner: &Path) -> Option<Vec<String>> {
    let inner = lexical(inner);
    let rest = inner.strip_prefix(lexical(outer)).ok()?;
    rest.components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str().map(str::to_owned),
            _ => None,
        })
        .collect()
}

/// Checks that the files under `api` whose `whitespace` attribute is unset are exactly
/// `<tree>/<name>` for each name in `files`, where `tree` is the vendored tree and lies under
/// `api`. Returns the problems.
pub fn check(api: &Path, attributes: &Path, tree: &Path, files: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(tree) = under(api, tree)
        .filter(|segments| !segments.is_empty())
        .map(|segments| segments.join("/"))
    else {
        problems.push(format!(
            "{}: the vendored tree is not under {}",
            tree.display(),
            api.display()
        ));
        return problems;
    };
    let mut found = Vec::new();
    if let Err(problem) = walk(api, api, &mut found) {
        problems.push(problem);
        return problems;
    }
    let (sources, prefix) = match sources(api, attributes, &found, &mut problems) {
        Ok(read) => read,
        Err(problem) => {
            problems.push(problem);
            return problems;
        }
    };
    let unset: BTreeSet<&String> = found
        .iter()
        .filter(|file| {
            let mut path: Vec<&str> = prefix.iter().map(String::as_str).collect();
            path.extend(file.split('/'));
            state(&sources, &path) == State::Unset
        })
        .collect();
    let expected: BTreeSet<String> = files
        .iter()
        .map(|(name, _)| format!("{tree}/{name}"))
        .collect();
    for file in &expected {
        if !unset.contains(file) {
            problems.push(format!(
                "{}: a vendored file must have -whitespace",
                api.join(file).display()
            ));
        }
    }
    for file in unset {
        if !expected.contains(file) {
            problems.push(format!(
                "{}: has -whitespace but is not vendored",
                api.join(file).display()
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [(&str, &str); 2] = [("LICENSE", ""), ("proto/v1/a.proto", "")];

    /// The vendored tree under the temporary `api` directory.
    const TREE: &str = "proto/vendored";

    /// The current layout in a temporary `api` directory: two vendored files, their rules, and
    /// a file of the repository's own beside them.
    fn tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let api = root.path().join("api");
        let vendored = api.join(TREE);
        fs::create_dir_all(vendored.join("proto/v1")).unwrap();
        fs::write(vendored.join("LICENSE"), "").unwrap();
        fs::write(vendored.join("proto/v1/a.proto"), "").unwrap();
        fs::write(vendored.join("VENDOR"), "").unwrap();
        fs::write(api.join("proto/buf.yaml"), "").unwrap();
        fs::write(
            vendored.join(GITATTRIBUTES),
            "# vendored\nproto/** -text -whitespace\nLICENSE -text -whitespace\n",
        )
        .unwrap();
        root
    }

    fn run(root: &tempfile::TempDir) -> Vec<String> {
        let api = root.path().join("api");
        check(
            &api,
            &root.path().join(GITATTRIBUTES),
            &api.join(TREE),
            &FILES,
        )
    }

    fn set(root: &tempfile::TempDir, relative: &str, text: &str) {
        fs::write(root.path().join(relative), text).unwrap();
    }

    #[test]
    fn the_current_layout_passes() {
        let root = tree();
        assert_eq!(run(&root), Vec::<String>::new());
    }

    #[test]
    fn an_api_given_with_dots_and_slashes_passes() {
        let root = tree();
        set(&root, GITATTRIBUTES, "api/proto/buf.yaml whitespace\n");
        let api = format!("{}/./api/", root.path().display());
        assert_eq!(
            check(
                Path::new(&api),
                &root.path().join(GITATTRIBUTES),
                &root.path().join("api").join(TREE),
                &FILES
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_missing_rule_on_a_vendored_file_fails() {
        let root = tree();
        set(
            &root,
            "api/proto/vendored/.gitattributes",
            "proto/** -whitespace\n",
        );
        let problems = run(&root);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("LICENSE") && problems[0].contains("must have"));
    }

    #[test]
    fn an_unset_attribute_on_another_file_fails() {
        let root = tree();
        set(&root, "api/proto/.gitattributes", "buf.yaml -whitespace\n");
        let problems = run(&root);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("buf.yaml") && problems[0].contains("not vendored"));
    }

    #[test]
    fn a_deeper_file_overrides_a_root_rule() {
        let root = tree();
        set(
            &root,
            GITATTRIBUTES,
            "LICENSE whitespace\nbuf.yaml -whitespace\n",
        );
        set(&root, "api/proto/.gitattributes", "buf.yaml whitespace\n");
        assert_eq!(run(&root), Vec::<String>::new());
    }

    #[test]
    fn a_root_rule_reaches_files_under_api() {
        let root = tree();
        set(&root, GITATTRIBUTES, "api/proto/*.yaml -whitespace\n");
        let problems = run(&root);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("buf.yaml"));
    }

    #[test]
    fn root_rules_are_relative_to_the_attributes_file_with_absolute_dotted_arguments() {
        let root = tree();
        set(&root, GITATTRIBUTES, "/api/proto/buf.yaml -whitespace\n");
        let base = root.path().display();
        let problems = check(
            Path::new(&format!("{base}/./api/")),
            Path::new(&format!("{base}/./{GITATTRIBUTES}")),
            &root.path().join("api").join(TREE),
            &FILES,
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("buf.yaml") && problems[0].contains("not vendored"));
    }

    #[test]
    fn an_api_outside_the_attributes_directory_fails() {
        let root = tree();
        fs::create_dir_all(root.path().join("other")).unwrap();
        set(&root, "other/.gitattributes", "");
        let api = root.path().join("api");
        let problems = check(
            &api,
            &root.path().join("other").join(GITATTRIBUTES),
            &api.join(TREE),
            &FILES,
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("is not under"), "{problems:?}");
    }

    #[test]
    fn a_later_line_overrides_an_earlier_one() {
        let root = tree();
        set(
            &root,
            "api/proto/vendored/.gitattributes",
            "proto/** -whitespace\nLICENSE -whitespace\nLICENSE !whitespace\n",
        );
        assert_eq!(run(&root).len(), 1);
        set(
            &root,
            "api/proto/vendored/.gitattributes",
            "proto/** -whitespace\nLICENSE whitespace=x\nLICENSE -whitespace\n",
        );
        assert_eq!(run(&root), Vec::<String>::new());
    }

    #[test]
    fn an_absent_attributes_file_has_no_rules() {
        let root = tree();
        assert!(!root.path().join(GITATTRIBUTES).exists());
        assert_eq!(run(&root), Vec::<String>::new());
    }

    #[test]
    fn a_pattern_never_reaches_into_a_directory() {
        let root = tree();
        set(
            &root,
            "api/proto/.gitattributes",
            "proto -whitespace\nvendored/ -whitespace\n",
        );
        assert_eq!(run(&root), Vec::<String>::new());
    }

    #[test]
    fn a_vendored_tree_outside_api_fails() {
        let root = tree();
        let api = root.path().join("api");
        for tree in [root.path().join("elsewhere"), api.clone(), api.join("../x")] {
            let problems = check(&api, &root.path().join(GITATTRIBUTES), &tree, &FILES);
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].contains("not under"), "{problems:?}");
        }
    }

    #[test]
    fn globs_follow_git() {
        let rule = |text: &str| parse(&format!("{text} -whitespace"), "f", &mut Vec::new());
        let path = |p: &'static str| p.split('/').collect::<Vec<_>>();
        assert!(rule("*.proto")[0].matches(&path("a/b/c.proto")));
        assert!(rule("?.proto")[0].matches(&path("c.proto")));
        assert!(!rule("?.proto")[0].matches(&path("cc.proto")));
        assert!(rule("/c.proto")[0].matches(&path("c.proto")));
        assert!(!rule("/c.proto")[0].matches(&path("a/c.proto")));
        assert!(rule("a/*.proto")[0].matches(&path("a/c.proto")));
        assert!(!rule("a/*.proto")[0].matches(&path("a/b/c.proto")));
        assert!(!rule("a/*.proto")[0].matches(&path("x/a/c.proto")));
        assert!(rule("**/c.proto")[0].matches(&path("a/b/c.proto")));
        assert!(rule("**/c.proto")[0].matches(&path("c.proto")));
        assert!(rule("a/**/c.proto")[0].matches(&path("a/c.proto")));
        assert!(rule("a/**/c.proto")[0].matches(&path("a/b/d/c.proto")));
        assert!(rule("a/**")[0].matches(&path("a/b/c.proto")));
        assert!(!rule("a/**")[0].matches(&path("a")));
    }

    #[test]
    fn unsupported_syntax_is_refused() {
        for line in [
            "[attr]vendored -whitespace",
            "!LICENSE -whitespace",
            "LICENS[E] -whitespace",
            "LICENSE\\  -whitespace",
            "\"LICENSE\" -whitespace",
        ] {
            let root = tree();
            set(&root, "api/proto/.gitattributes", &format!("{line}\n"));
            let problems = run(&root);
            assert_eq!(problems.len(), 1, "{line}: {problems:?}");
            assert!(
                problems[0].contains("api/proto/.gitattributes:1: ")
                    && problems[0].contains("not supported"),
                "{line}: {problems:?}"
            );
        }
    }
}
