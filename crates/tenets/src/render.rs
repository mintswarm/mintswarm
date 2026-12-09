//! Rendering: the tenets a stage follows, selected for its [`Selection`] and written as the
//! index the stage is given, with a [`Record`] of how each was chosen.
//!
//! [`render`] reads the repository's config from a [`Tree`] (its working directory, or a commit
//! of it), resolves every imported pack, and then for each pack, in import order:
//!
//! 1. skips the pack when `enabled: false`;
//! 2. keeps the tenets that apply to the selection (see [`applies`]), less those the import's
//!    overrides `skip`;
//! 3. when any are left, gives each parameter its value: from the first `derive` source that has the key, looked
//!    up in the roots of the selected components the pack's system matches and then at the
//!    repository root, else the import's `parameters`, else the pack's default;
//! 4. keeps the tenets whose `when` conditions all hold for those values;
//! 5. applies the import's strength overrides.
//!
//! The library reads no network. A pack from another repository is read from a local clone of
//! it, at the commit its tag or hash names; fetching that clone is the caller's job.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_config::{RepoConfig, load_repo_config, parse_yaml};
use mintswarm_domain::tenets::names::{Ident, PackName, Slug, TenetId};
use mintswarm_domain::tenets::{
    Applies, FileFormat, FrontMatter, Manifest, Origin, Override, Pack, Parameter, ParameterType,
    Pin, Precedence, Profile, Scalar, Selection, Settings, Source, Strength,
};
use mintswarm_rules::glob::Glob;
use serde::Serialize;
use serde_json::Value;

use crate::{CONFIG, MANIFEST, Problem, at, decode, of_type, split_front_matter, type_name};

/// A repository's files at one state: read by path, relative to the repository root.
pub trait Tree {
    /// The file's text, or `None` when there is no such file.
    fn read(&self, path: &str) -> Result<Option<String>, String>;
    /// The names of the files directly in `dir`, sorted.
    fn list(&self, dir: &str) -> Result<Vec<String>, String>;
    /// Every file, as a path relative to the root.
    fn files(&self) -> Result<Vec<String>, String>;
}

/// A checkout's working directory, as it is on disk.
pub struct WorkTree(pub PathBuf);

impl Tree for WorkTree {
    fn read(&self, path: &str) -> Result<Option<String>, String> {
        let path = self.0.join(path);
        if !path.is_file() {
            return Ok(None);
        }
        std::fs::read_to_string(&path)
            .map(Some)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
    }

    fn list(&self, dir: &str) -> Result<Vec<String>, String> {
        let Ok(entries) = std::fs::read_dir(self.0.join(dir)) else {
            return Ok(Vec::new());
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        Ok(names)
    }

    fn files(&self) -> Result<Vec<String>, String> {
        let out = git(
            &self.0,
            &["ls-files", "--cached", "--others", "--exclude-standard"],
        )?;
        Ok(out.lines().map(str::to_owned).collect())
    }
}

/// A repository's files at a commit, read through git.
pub struct GitTree {
    /// The repository, or any directory inside it.
    pub repo: PathBuf,
    /// The full commit hash.
    pub commit: String,
}

impl GitTree {
    /// The tree of `revision` (a tag, branch or hash) in `repo`, resolved to its commit.
    pub fn at(repo: &Path, revision: &str) -> Result<GitTree, String> {
        let commit = git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{revision}^{{commit}}"),
            ],
        )
        .map_err(|_| format!("{} has no commit {revision}", repo.display()))?;
        Ok(GitTree {
            repo: repo.to_path_buf(),
            commit: commit.trim().to_owned(),
        })
    }
}

impl Tree for GitTree {
    fn read(&self, path: &str) -> Result<Option<String>, String> {
        let listed = git(
            &self.repo,
            &["ls-tree", "--name-only", &self.commit, "--", path],
        )?;
        if listed.trim().is_empty() {
            return Ok(None);
        }
        git(&self.repo, &["show", &format!("{}:{path}", self.commit)]).map(Some)
    }

    fn list(&self, dir: &str) -> Result<Vec<String>, String> {
        let prefix = format!("{}/", dir.trim_end_matches('/'));
        let out = git(
            &self.repo,
            &["ls-tree", "--name-only", &self.commit, &prefix],
        )?;
        let mut names: Vec<String> = out
            .lines()
            .filter_map(|line| line.strip_prefix(&prefix))
            .map(str::to_owned)
            .collect();
        names.sort();
        Ok(names)
    }

    fn files(&self) -> Result<Vec<String>, String> {
        let out = git(&self.repo, &["ls-tree", "-r", "--name-only", &self.commit])?;
        Ok(out.lines().map(str::to_owned).collect())
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed in {}",
            args.first().copied().unwrap_or_default(),
            dir.display()
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| "git printed something that isn't UTF-8".to_owned())
}

/// What [`render`] gives a stage: the index, and how it was chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    /// The Markdown the stage is given.
    pub index: String,
    /// How each pack and tenet was resolved; kept with the stage's output.
    pub record: Record,
}

/// How a render chose its tenets: the selection, the packs at their resolved commits with
/// their parameter values, the tenets kept at their strengths, and the tenets skipped.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Record {
    /// The selection rendered for.
    pub selection: Selection,
    /// The components: the selection's, and those whose paths it touches.
    pub components: Vec<String>,
    /// The union of those components' profiles.
    pub profile: Profile,
    /// Every imported pack, in import order.
    pub packs: Vec<PackRecord>,
    /// The tenets the stage is given, in pack order.
    pub tenets: Vec<TenetRecord>,
    /// The tenets that apply to the selection but are skipped by an override.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkipRecord>,
}

/// One imported pack, as resolved.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PackRecord {
    /// The pack.
    pub pack: PackName,
    /// `self`, or the repository URL.
    pub from: String,
    /// The tag it was imported at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// The commit it was read at; none for `self` read from a working directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// `false` when the import disables it.
    pub enabled: bool,
    /// Its parameters' values.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<ParameterRecord>,
}

/// One parameter's value and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ParameterRecord {
    /// The parameter.
    pub name: Ident,
    /// Its value.
    pub value: Scalar,
    /// `<file>:<key>` when derived, `config` when set by the import, or `default`.
    pub from: String,
}

/// One tenet the stage is given.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TenetRecord {
    /// The tenet.
    pub id: TenetId,
    /// The strength it applies at.
    pub strength: Strength,
    /// The strength it declares, when an override changed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<Strength>,
    /// The override's reason, if it gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One tenet an override skips.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SkipRecord {
    /// The tenet.
    pub id: TenetId,
    /// Why.
    pub reason: String,
}

impl Record {
    /// The record as YAML.
    pub fn yaml(&self) -> String {
        let value = serde_json::to_value(self).expect("a record always serialises");
        crate::schemas::yaml(&value)
    }
}

/// A pack read from its source.
struct Loaded {
    source_index: usize,
    record: PackRecord,
    pack: Pack,
    tenets: Vec<(Slug, FrontMatter)>,
}

/// Renders the tenets for `selection` in the repository `repo`. External packs are read from
/// `clones`, a local clone for each repository URL the imports name.
///
/// Every problem found is returned, and nothing is rendered when there is one: a stage is never
/// given a partial or empty index. A repository that imports packs but gets no tenet for the
/// selection is a problem too, since that is a misconfiguration; one that imports none renders
/// an index that says so. The caller reports the problems for the owner to troubleshoot (the
/// runner, to the control plane) rather than starting the stage. Parameters are resolved only
/// for packs with tenets for the selection, so a pack that doesn't reach the stage can't block
/// it; problems in the imports themselves (a missing clone, an override naming no tenet) block
/// every stage.
pub fn render(
    repo: &dyn Tree,
    selection: &Selection,
    clones: &BTreeMap<String, PathBuf>,
) -> Result<Rendered, Vec<Problem>> {
    let mut problems = Vec::new();
    let config = match repo.read(CONFIG) {
        Ok(Some(text)) => match load_repo_config(&text) {
            Ok(config) => config,
            Err(error) => {
                at(CONFIG, &mut problems).report(error.to_string());
                return Err(problems);
            }
        },
        Ok(None) => {
            at(CONFIG, &mut problems).report("no such file");
            return Err(problems);
        }
        Err(error) => {
            at(CONFIG, &mut problems).report(error);
            return Err(problems);
        }
    };
    if selection.kinds.is_empty() {
        problems.push(Problem {
            path: ".".to_owned(),
            message: "the selection names no kind".to_owned(),
        });
    }
    let (components, profile) = selected_components(&config, selection, repo, &mut problems);
    let paths = expand_paths(&selection.paths, repo, &mut problems);
    let settings = config.tenets();
    let mut loaded = Vec::new();
    for (index, source) in settings.sources.iter().enumerate() {
        if let Some(pack) = load(index, source, repo, clones, &mut problems) {
            loaded.push(pack);
        }
    }
    let mut record = Record {
        selection: selection.clone(),
        components,
        profile,
        packs: Vec::new(),
        tenets: Vec::new(),
        skipped: Vec::new(),
    };
    let mut sections = Vec::new();
    for mut pack in loaded {
        let source = &settings.sources[pack.source_index];
        let at_source = format!("{CONFIG}: tenets.sources[{}]", pack.source_index);
        if !source.enabled {
            pack.record.enabled = false;
            record.packs.push(pack.record);
            continue;
        }
        let slugs: BTreeSet<&Slug> = pack.tenets.iter().map(|(slug, _)| slug).collect();
        for slug in source.overrides.keys() {
            if !slugs.contains(slug) {
                problems.push(Problem {
                    path: at_source.clone(),
                    message: format!("overrides tenet {slug}, which {} has not", source.pack),
                });
            }
        }
        let mut candidates = Vec::new();
        for (slug, tenet) in &pack.tenets {
            if !applies(&effective(&pack.pack, tenet), &record, &paths) {
                continue;
            }
            if let Some(Override::Skip { reason }) = source.overrides.get(slug) {
                record.skipped.push(SkipRecord {
                    id: tenet.id.clone(),
                    reason: reason.clone(),
                });
                continue;
            }
            candidates.push((slug, tenet));
        }
        // A pack with no tenet left for this stage can't block it. Its parameters are resolved
        // otherwise, since they decide `when`: their problems count even when `when` then drops
        // every tenet.
        if candidates.is_empty() {
            record.packs.push(pack.record);
            continue;
        }
        let dirs = derive_dirs(&pack.pack, &config, &record.components);
        let values = parameters(&pack.pack, source, repo, &dirs, &at_source, &mut problems);
        pack.record.parameters = values
            .iter()
            .map(|(name, (value, from))| ParameterRecord {
                name: name.clone(),
                value: value.clone(),
                from: from.clone(),
            })
            .collect();
        let mut kept = Vec::new();
        for (slug, tenet) in candidates {
            if !conditions_hold(tenet, &values) {
                continue;
            }
            let (strength, declared, reason) = match source.overrides.get(slug) {
                Some(Override::Strength { strength, reason }) if *strength != tenet.strength => {
                    (*strength, Some(tenet.strength), reason.clone())
                }
                Some(Override::Strength { reason, .. }) => (tenet.strength, None, reason.clone()),
                // A skipped tenet is never a candidate.
                Some(Override::Skip { .. }) | None => (tenet.strength, None, None),
            };
            kept.push(TenetRecord {
                id: tenet.id.clone(),
                strength,
                declared,
                reason,
            });
        }
        if !kept.is_empty() {
            let statements: BTreeMap<&TenetId, &FrontMatter> =
                pack.tenets.iter().map(|(_, t)| (&t.id, t)).collect();
            let lines = kept
                .iter()
                .map(|t| {
                    format!(
                        "- **{}** `{}`: {}",
                        strength_name(t.strength),
                        t.id,
                        substitute(statements[&t.id].statement.as_str(), &values)
                    )
                })
                .collect();
            let context = pack
                .pack
                .context
                .iter()
                .map(|line| substitute(line.as_str(), &values))
                .collect();
            sections.push((pack.pack.name.clone(), source.pack.clone(), context, lines));
            record.tenets.extend(kept);
        }
        record.packs.push(pack.record);
    }
    if !settings.sources.is_empty() && record.tenets.is_empty() && problems.is_empty() {
        problems.push(Problem {
            path: CONFIG.to_owned(),
            message: format!(
                "no tenet applies to {} work in {}: the imports, the components' profiles or the packs' applies leave this stage without tenets",
                kind_names(&record),
                if record.components.is_empty() {
                    "no component".to_owned()
                } else {
                    record.components.join(", ")
                }
            ),
        });
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let index = index_text(settings, &record, &sections);
    Ok(Rendered { index, record })
}

/// Where a pack's parameters are derived from, in order: the root directories of the selected
/// components whose profile the pack's `applies.system` matches (`web` for `web/**`), then the
/// repository root, `""`. A package outside the root keeps its own `package.json` and
/// formatter config, and those, not the root's, describe the code the tenets govern.
fn derive_dirs(pack: &Pack, config: &RepoConfig, components: &[String]) -> Vec<String> {
    let system = pack.applies.as_ref().and_then(|a| a.system.as_ref());
    let mut dirs = Vec::new();
    for name in components {
        let Some(component) = config.components().get(name) else {
            continue;
        };
        let matches = system
            .iter()
            .flat_map(|s| s.iter())
            .all(|(dimension, values)| {
                component
                    .profile
                    .system
                    .get(dimension)
                    .is_some_and(|have| values.iter().any(|v| have.contains(v)))
            });
        if !matches {
            continue;
        }
        for glob in &component.paths {
            let literal = glob.split(['*', '?']).next().unwrap_or_default();
            let dir = match literal.rfind('/') {
                Some(end) => &literal[..end],
                None => "",
            };
            if !dir.is_empty() && !dirs.iter().any(|d| d == dir) {
                dirs.push(dir.to_owned());
            }
        }
    }
    dirs.push(String::new());
    dirs
}

/// The selection's components, with those its paths touch, and the union of their profiles.
fn selected_components(
    config: &RepoConfig,
    selection: &Selection,
    repo: &dyn Tree,
    problems: &mut Vec<Problem>,
) -> (Vec<String>, Profile) {
    let all = config.components();
    let mut names = BTreeSet::new();
    for name in &selection.components {
        if all.contains_key(name) {
            names.insert(name.clone());
        } else {
            at(CONFIG, problems).report(format!(
                "the selection names component {name}, which components does not define"
            ));
        }
    }
    let paths = expand_paths(&selection.paths, repo, &mut Vec::new());
    for (name, component) in all {
        let globs: Vec<Glob> = component.paths.iter().map(|g| Glob::new(g)).collect();
        if paths.iter().any(|p| globs.iter().any(|g| g.matches(p))) {
            names.insert(name.clone());
        }
    }
    let mut profile = Profile::default();
    for name in &names {
        profile.extend(&all[name].profile);
    }
    (names.into_iter().collect(), profile)
}

/// The selection's paths, with each glob replaced by the repository's files it matches: a
/// plan's footprint may name a directory as `crates/runner/**`, and a tenet's own globs are
/// matched against files.
fn expand_paths(paths: &[String], repo: &dyn Tree, problems: &mut Vec<Problem>) -> Vec<String> {
    let is_glob = |p: &str| p.contains('*') || p.contains('?');
    let mut out: Vec<String> = paths.iter().filter(|p| !is_glob(p)).cloned().collect();
    let globs: Vec<Glob> = paths
        .iter()
        .filter(|p| is_glob(p))
        .map(|p| Glob::new(p))
        .collect();
    if !globs.is_empty() {
        match repo.files() {
            Ok(files) => out.extend(
                files
                    .into_iter()
                    .filter(|f| globs.iter().any(|g| g.matches(f))),
            ),
            Err(error) => problems.push(Problem {
                path: ".".to_owned(),
                message: format!("cannot list the repository's files to expand the paths: {error}"),
            }),
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Reads one imported pack: from `repo` for `self`, else from the clone of its repository at
/// its pin.
fn load(
    index: usize,
    source: &Source,
    repo: &dyn Tree,
    clones: &BTreeMap<String, PathBuf>,
    problems: &mut Vec<Problem>,
) -> Option<Loaded> {
    let at_source = format!("{CONFIG}: tenets.sources[{index}]");
    let external;
    let (tree, record): (&dyn Tree, PackRecord) = match &source.origin {
        Origin::SelfRepo => (
            repo,
            PackRecord {
                pack: source.pack.clone(),
                from: "self".to_owned(),
                tag: None,
                commit: None,
                enabled: true,
                parameters: Vec::new(),
            },
        ),
        Origin::External { url, pin } => {
            let Some(clone) = clones.get(url) else {
                problems.push(Problem {
                    path: at_source,
                    message: format!(
                        "{} is imported from {url}, which has no local clone",
                        source.pack
                    ),
                });
                return None;
            };
            let (revision, tag) = match pin {
                Pin::Tag(tag) => (tag.clone(), Some(tag.clone())),
                Pin::Hash(hash) if hash.starts_with("sha256:") => {
                    problems.push(Problem {
                        path: at_source,
                        message: format!(
                            "{} is pinned to an archive digest, which render can't read yet",
                            source.pack
                        ),
                    });
                    return None;
                }
                Pin::Hash(hash) => (hash.clone(), None),
            };
            external = match GitTree::at(clone, &revision) {
                Ok(tree) => tree,
                Err(error) => {
                    problems.push(Problem {
                        path: at_source,
                        message: format!("{}: {error}", source.pack),
                    });
                    return None;
                }
            };
            let commit = Some(external.commit.clone());
            (
                &external as &dyn Tree,
                PackRecord {
                    pack: source.pack.clone(),
                    from: url.clone(),
                    tag,
                    commit,
                    enabled: true,
                    parameters: Vec::new(),
                },
            )
        }
    };
    let origin = match &record.tag {
        Some(tag) => format!("{}@{tag}", record.from),
        None => record.from.clone(),
    };
    let where_ = |path: &str| format!("{origin}: {path}");
    let manifest: Manifest = read_doc(tree, MANIFEST, &where_(MANIFEST), problems)?;
    let (namespace, name) = source
        .pack
        .as_str()
        .rsplit_once(':')
        .expect("a pack name has a colon");
    if manifest.namespace.as_str() != namespace {
        problems.push(Problem {
            path: where_(MANIFEST),
            message: format!("exports namespace {}, not {namespace}", manifest.namespace),
        });
        return None;
    }
    let Some(entry) = manifest
        .packs
        .iter()
        .find(|(key, _)| key.as_str() == name)
        .map(|(_, e)| e)
    else {
        problems.push(Problem {
            path: where_(MANIFEST),
            message: format!("does not export {name}"),
        });
        return None;
    };
    let dir = entry.path.trim_end_matches('/').to_owned();
    let pack_file = format!("{dir}/pack.yaml");
    let pack: Pack = read_doc(tree, &pack_file, &where_(&pack_file), problems)?;
    let tenets_dir = format!("{dir}/tenets");
    let names = match tree.list(&tenets_dir) {
        Ok(names) => names,
        Err(error) => {
            problems.push(Problem {
                path: where_(&tenets_dir),
                message: error,
            });
            return None;
        }
    };
    let mut tenets = Vec::new();
    for file in names.iter().filter(|n| n.ends_with(".md")) {
        let path = format!("{tenets_dir}/{file}");
        let shown = where_(&path);
        let text = match tree.read(&path) {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(error) => {
                problems.push(Problem {
                    path: shown,
                    message: error,
                });
                continue;
            }
        };
        let Some((front, _)) = split_front_matter(&text) else {
            at(shown, problems).report("no YAML front matter between --- lines");
            continue;
        };
        let Some(tenet) = parse_doc::<FrontMatter>(front, &shown, problems) else {
            continue;
        };
        let stem = file.trim_end_matches(".md");
        match Slug::try_from(stem) {
            Ok(slug) => tenets.push((slug, tenet)),
            Err(error) => at(shown, problems).report(error.to_string()),
        }
    }
    Some(Loaded {
        source_index: index,
        record,
        pack,
        tenets,
    })
}

fn read_doc<T: serde::de::DeserializeOwned>(
    tree: &dyn Tree,
    path: &str,
    shown: &str,
    problems: &mut Vec<Problem>,
) -> Option<T> {
    match tree.read(path) {
        Ok(Some(text)) => parse_doc(&text, shown, problems),
        Ok(None) => {
            at(shown, problems).report("no such file");
            None
        }
        Err(error) => {
            at(shown, problems).report(error);
            None
        }
    }
}

fn parse_doc<T: serde::de::DeserializeOwned>(
    text: &str,
    shown: &str,
    problems: &mut Vec<Problem>,
) -> Option<T> {
    match parse_yaml(text) {
        Ok(value) => decode(value, shown, problems),
        Err(error) => {
            at(shown, problems).report(format!("not YAML: {error}"));
            None
        }
    }
}

/// Each parameter's value and where it came from: derived from the repository first, then set
/// by the import, then the pack's default.
fn parameters(
    pack: &Pack,
    source: &Source,
    repo: &dyn Tree,
    dirs: &[String],
    at_source: &str,
    problems: &mut Vec<Problem>,
) -> BTreeMap<Ident, (Scalar, String)> {
    let declared: BTreeSet<&Ident> = pack.parameters.iter().map(|p| &p.name).collect();
    for name in source.parameters.keys() {
        if !declared.contains(name) {
            problems.push(Problem {
                path: at_source.to_owned(),
                message: format!(
                    "sets parameter {name}, which {} does not declare",
                    source.pack
                ),
            });
        }
    }
    let mut values = BTreeMap::new();
    for parameter in &pack.parameters {
        let found = derived(parameter, repo, dirs, at_source, &source.pack, problems)
            .or_else(|| {
                source
                    .parameters
                    .get(&parameter.name)
                    .map(|v| (v.clone(), "config".to_owned()))
            })
            .or_else(|| parameter.default.clone().map(|v| (v, "default".to_owned())));
        let Some((value, from)) = found else {
            problems.push(Problem {
                path: at_source.to_owned(),
                message: format!(
                    "parameter {} of {} has no value: nothing derives it, the import doesn't set it, and it has no default",
                    parameter.name, source.pack
                ),
            });
            continue;
        };
        if !of_type(&value, parameter.kind) {
            problems.push(Problem {
                path: at_source.to_owned(),
                message: format!(
                    "parameter {} of {} is {value:?} from {from}, which is not of type {}",
                    parameter.name,
                    source.pack,
                    type_name(parameter.kind)
                ),
            });
            continue;
        }
        if let Some(choices) = &parameter.choices
            && !choices.contains(&value)
        {
            problems.push(Problem {
                path: at_source.to_owned(),
                message: format!(
                    "parameter {} of {} is {value:?} from {from}, which is not one of its choices",
                    parameter.name, source.pack
                ),
            });
            continue;
        }
        values.insert(parameter.name.clone(), (value, from));
    }
    values
}

/// The derived value: in each component directory of `dirs`, the first `derive` source that
/// exists there and has the key. Component directories that give different values are a
/// problem; when none gives one, the repository root (the last of `dirs`) is tried.
fn derived(
    parameter: &Parameter,
    repo: &dyn Tree,
    dirs: &[String],
    at_source: &str,
    pack: &PackName,
    problems: &mut Vec<Problem>,
) -> Option<(Scalar, String)> {
    let (root, components) = dirs.split_last().expect("dirs always ends with the root");
    let found: Vec<(Scalar, String)> = components
        .iter()
        .filter_map(|dir| derived_in(parameter, repo, dir, problems))
        .collect();
    match found.as_slice() {
        [] => derived_in(parameter, repo, root, problems),
        [first, rest @ ..] => {
            if let Some(other) = rest.iter().find(|(value, _)| *value != first.0) {
                problems.push(Problem {
                    path: at_source.to_owned(),
                    message: format!(
                        "parameter {} of {pack} is {:?} from {} but {:?} from {}; the selected components disagree",
                        parameter.name, first.0, first.1, other.0, other.1
                    ),
                });
            }
            Some(first.clone())
        }
    }
}

/// The value of the first `derive` source that exists in `dir` and has the key.
fn derived_in(
    parameter: &Parameter,
    repo: &dyn Tree,
    dir: &str,
    problems: &mut Vec<Problem>,
) -> Option<(Scalar, String)> {
    for derive in parameter.derive.iter().flatten() {
        let file = if dir.is_empty() {
            derive.file.clone()
        } else {
            format!("{dir}/{}", derive.file)
        };
        let text = match repo.read(&file) {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(error) => {
                at(file.clone(), problems).report(error);
                continue;
            }
        };
        let document = match derive.format {
            FileFormat::Json => serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()),
            FileFormat::Yaml => parse_yaml(&text).map_err(|e| e.to_string()),
            FileFormat::Toml => toml::from_str::<toml::Value>(&text)
                .map_err(|e| e.to_string())
                .and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string())),
            FileFormat::Ini => Ok(ini(&text)),
        };
        let document = match document {
            Ok(document) => document,
            Err(error) => {
                at(file.clone(), problems).report(format!(
                    "cannot read parameter {} from it: {error}",
                    parameter.name
                ));
                continue;
            }
        };
        let found = derive
            .key
            .split('.')
            .try_fold(&document, |value, key| value.get(key));
        if let Some(value) = found.and_then(|v| scalar(v, parameter.kind)) {
            return Some((value, format!("{file}:{}", derive.key)));
        }
    }
    None
}

/// An INI file as nested mappings: top-level keys, and `section.key`.
fn ini(text: &str) -> Value {
    let mut root = serde_json::Map::new();
    let mut section: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(name.trim().to_owned());
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = Value::from(value.trim());
        let target = match &section {
            None => &mut root,
            Some(name) => match root
                .entry(name.clone())
                .or_insert_with(|| Value::Object(serde_json::Map::new()))
            {
                Value::Object(map) => map,
                _ => continue,
            },
        };
        target.insert(key.trim().to_owned(), value);
    }
    Value::Object(root)
}

/// A derived value as a parameter of `kind`: a string that spells the type is read as it, since
/// INI files and some configs hold numbers and booleans as text.
fn scalar(value: &Value, kind: ParameterType) -> Option<Scalar> {
    match (kind, value) {
        (ParameterType::String, Value::String(s)) => Some(Scalar::String(s.clone())),
        (ParameterType::Integer, Value::Number(n)) => n.as_i64().map(Scalar::Integer),
        (ParameterType::Integer, Value::String(s)) => s.parse().ok().map(Scalar::Integer),
        (ParameterType::Boolean, Value::Bool(b)) => Some(Scalar::Bool(*b)),
        (ParameterType::Boolean, Value::String(s)) => s.parse().ok().map(Scalar::Bool),
        _ => None,
    }
}

/// A tenet's `applies`: each field it gives, else its pack's.
fn effective(pack: &Pack, tenet: &FrontMatter) -> Applies {
    let base = pack.applies.clone().unwrap_or_default();
    let Some(own) = &tenet.applies else {
        return base;
    };
    Applies {
        kind: own.kind.clone().or(base.kind),
        system: own.system.clone().or(base.system),
        domain: own.domain.clone().or(base.domain),
        paths: own.paths.clone().or(base.paths),
    }
}

/// Whether a tenet whose effective `applies` is `applies` reaches the selection: its kinds share
/// one with the selection's; every system dimension it names shares a value with the profile's; its
/// domains, if any, share one with the profile's; and, when the selection has paths and the
/// tenet has globs, some path matches some glob. An axis the tenet leaves out matches anything;
/// a dimension the profile lacks matches nothing the tenet names.
pub fn applies(applies: &Applies, record: &Record, paths: &[String]) -> bool {
    let kind = applies
        .kind
        .as_ref()
        .is_none_or(|kinds| kinds.iter().any(|k| record.selection.kinds.contains(k)));
    let system = applies.system.iter().flatten().all(|(dimension, values)| {
        record
            .profile
            .system
            .get(dimension)
            .is_some_and(|have| values.iter().any(|v| have.contains(v)))
    });
    let domain = applies
        .domain
        .as_ref()
        .is_none_or(|domains| domains.iter().any(|d| record.profile.domain.contains(d)));
    let in_paths = match &applies.paths {
        Some(globs) if !paths.is_empty() => {
            let globs: Vec<Glob> = globs.iter().map(|g| Glob::new(g)).collect();
            paths.iter().any(|p| globs.iter().any(|g| g.matches(p)))
        }
        _ => true,
    };
    kind && system && domain && in_paths
}

/// Whether every condition of `tenet`'s `when` holds for the resolved `values`. A parameter
/// without a value (its resolution was a problem, already reported) meets no condition.
fn conditions_hold(tenet: &FrontMatter, values: &BTreeMap<Ident, (Scalar, String)>) -> bool {
    tenet.when.iter().flatten().all(|(name, condition)| {
        values
            .get(name)
            .is_some_and(|(value, _)| condition.holds(value))
    })
}

/// `text` with each `{{ name }}` replaced by its value.
fn substitute(text: &str, values: &BTreeMap<Ident, (Scalar, String)>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = after[..end].trim();
        match values.iter().find(|(key, _)| key.as_str() == name) {
            Some((_, (value, _))) => out.push_str(&scalar_text(value)),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn scalar_text(value: &Scalar) -> String {
    match value {
        Scalar::Bool(b) => b.to_string(),
        Scalar::Integer(i) => i.to_string(),
        Scalar::String(s) => s.clone(),
    }
}

fn strength_name(strength: Strength) -> &'static str {
    match strength {
        Strength::Must => "must",
        Strength::Should => "should",
        Strength::May => "may",
    }
}

/// The selection's kinds as their config names, `code, test`.
fn kind_names(record: &Record) -> String {
    let names: Vec<String> = record
        .selection
        .kinds
        .iter()
        .filter_map(|kind| match serde_json::to_value(kind) {
            Ok(Value::String(name)) => Some(name),
            _ => None,
        })
        .collect();
    names.join(", ")
}

/// The index: an introduction, the conventions' precedence, then each pack with its context
/// and its tenets.
fn index_text(
    settings: &Settings,
    record: &Record,
    sections: &[(String, PackName, Vec<String>, Vec<String>)],
) -> String {
    let mut out = String::from("# Tenets\n\n");
    let scope = if record.components.is_empty() {
        String::new()
    } else {
        format!(" in {}", record.components.join(", "))
    };
    let _ = writeln!(
        out,
        "The tenets for this work ({}){scope}. A **must** is a blocker. A **should** may be departed from only with the reason stated in the work. A **may** is a preference.",
        kind_names(record)
    );
    if let Some(conventions) = &settings.conventions {
        let (winner, other) = match conventions.precedence {
            Precedence::Tenets => ("the tenet", "the convention"),
            Precedence::Conventions => ("the convention", "the tenet"),
        };
        let _ = writeln!(
            out,
            "\nThe repository's conventions are in {}. Where a convention and a tenet disagree, follow {winner} over {other}, and report the conflict.",
            conventions.paths.join(", ")
        );
    }
    if sections.is_empty() {
        out.push_str("\nThis repository imports no tenets.\n");
    }
    for (name, pack, context, lines) in sections {
        let _ = writeln!(out, "\n## {name} (`{pack}`)\n");
        for line in context {
            let _ = writeln!(out, "{line}");
        }
        if !context.is_empty() {
            out.push('\n');
        }
        for line in lines {
            let _ = writeln!(out, "{line}");
        }
    }
    out
}
