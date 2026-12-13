//! The floors' input bundles, extracted from the trusted store at the pinned base commit and from
//! the job's documents, each item bound to its sha256: the plan floor's, what
//! `plan-approval/floor.py` reads from git and from files, the decomposition floor's, what
//! `decomposition-approval/floor.py` reads, and the landing floor's, what `landing/floor.py` reads
//! from a fresh store holding the base and the head.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::BaseRef;
use mintswarm_domain::vcs::{ChangeKind, DiffOpts, RepoPath, Vcs};
use mintswarm_rules::decomposition_floor;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::io_phrase;
use mintswarm_rules::landing_floor::{self, BINARY_PROBE, DiffEntry, TreeEntry};
use mintswarm_rules::plan_floor::{Bundle, Item, Subjects, config};
use mintswarm_rules::py::repr_str;
use mintswarm_rules::render::glossary::is_glossary_path;
use rustix::fs::{FileType, Mode, OFlags};
use rustix::io::Errno;

use super::snapshot::Batch;
use super::{GitError, GitStore, diff, read};

/// The job's documents, each a path relative to the documents root, bound under that path as
/// given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Documents {
    /// The plan.
    pub plan: String,
    /// The issue document, when given.
    pub issue_document: Option<String>,
    /// The analysis, when given.
    pub analysis: Option<String>,
    /// The screen record, when given.
    pub screen: Option<String>,
}

/// The landing floor's inputs from files, each a path relative to the documents root, bound under
/// that path as given, and the issue's components.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LandingInputs<'a> {
    /// The approved plan.
    pub plan: &'a str,
    /// The landing facts.
    pub facts: &'a str,
    /// The issue's components, in the issue's order.
    pub components: &'a [String],
}

/// Why a bundle cannot be extracted: the inputs on which `floor.py` exits 2. The text is ours
/// alone; a git or file error is only the `source()`.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// The base commit is not a commit in the store.
    #[error("the base {reference} ({commit}) is not a commit in the store")]
    Base {
        /// The base ref as given.
        reference: String,
        /// The commit it was pinned to.
        commit: String,
        /// Why it did not resolve.
        #[source]
        source: GitError,
    },
    /// The base commit has no config at the path given.
    #[error("no {path} at {commit}")]
    NoConfig {
        /// The config's path.
        path: String,
        /// The base commit.
        commit: String,
    },
    /// The store could not be read at the base commit.
    #[error("cannot read the {what} at {commit}")]
    Store {
        /// What was being read.
        what: &'static str,
        /// The base commit.
        commit: String,
        /// The adapter's error.
        #[source]
        source: GitError,
    },
    /// A document or result record that is missing, not a regular file, or unreadable; the
    /// phrase is [`io_phrase::read_phrase`]'s for the file error, "read failed" without one.
    #[error("cannot read the {what} {path}: {}", read_phrase(source.as_ref()))]
    Document {
        /// What the file is.
        what: &'static str,
        /// The path, as given or as named beside its document.
        path: String,
        /// The file error, when there was one.
        #[source]
        source: Option<std::io::Error>,
    },
    /// The base and the head share no history.
    #[error("base {base} and head {head} have no merge base")]
    NoMergeBase {
        /// The base commit.
        base: String,
        /// The head commit.
        head: String,
    },
    /// A path in the diff, or a name in a listing of the base, that is not UTF-8.
    #[error("the {what} holds a name that is not UTF-8: {}", repr_str(.name))]
    Path {
        /// Where the name is.
        what: &'static str,
        /// The name, with each byte that is not UTF-8 replaced.
        name: String,
    },
    /// The facts path is a symbolic link as its final component, or not a regular file.
    #[error("the facts {} is a symbolic link or not a regular file", repr_str(.0))]
    Facts(String),
}

/// Why a document could not be read: the file error's phrase, or "read failed" when there is no
/// file error, for a file that is not regular or a name without a file.
fn read_phrase(source: Option<&std::io::Error>) -> &'static str {
    source.map_or("read failed", |error| io_phrase::read_phrase(error.kind()))
}

impl BundleError {
    /// The floor's unusable input for this error: exit class 2.
    pub fn unusable(&self) -> Unusable {
        Unusable::new(self.to_string())
    }
}

/// The plan floor's bundle for the plan at `base` and the issue's `components`: the config at the
/// path `config` and the raw subjects from `store` at `base.commit`, and the documents and the
/// result records beside the analysis and the plan read under `root`.
pub fn plan_floor_bundle(
    store: &GitStore,
    config: &str,
    base: BaseRef,
    components: &[String],
    root: &Path,
    documents: &Documents,
) -> Result<Bundle, BundleError> {
    let commit = store
        .resolve(&base.commit.0)
        .map_err(|source| BundleError::Base {
            reference: base.reference.clone(),
            commit: base.commit.0.clone(),
            source,
        })?;
    let at = |what: &'static str| {
        let commit = commit.0.clone();
        move |source| BundleError::Store {
            what,
            commit,
            source,
        }
    };
    let bytes = config_at(store, config, &commit)?;
    let plan = document(root, &documents.plan, "plan")?;
    let optional = |path: &Option<String>, what| {
        path.as_deref()
            .map(|path| document(root, path, what))
            .transpose()
    };
    let issue_document = optional(&documents.issue_document, "issue document")?;
    let analysis = optional(&documents.analysis, "analysis")?;
    let screen = optional(&documents.screen, "screen record")?;
    let analysis_record = match &documents.analysis {
        Some(path) => record(root, path)?,
        None => None,
    };
    let plan_record = record(root, &documents.plan)?;
    let subjects = read::subjects(store, &commit).map_err(at("history"))?;
    Ok(Bundle {
        config: Item::new(config, bytes),
        subjects: Subjects::new(subjects),
        base: BaseRef {
            reference: base.reference,
            commit,
        },
        components: components.to_vec(),
        plan,
        issue_document,
        analysis,
        screen,
        analysis_record,
        plan_record,
    })
}

/// The decomposition floor's bundle for the decomposition and the issue document at `base`: the
/// config at the path `config` from `store` at `base.commit`, and both documents read under
/// `root`.
pub fn decomposition_floor_bundle(
    store: &GitStore,
    config: &str,
    base: BaseRef,
    root: &Path,
    decomposition: &str,
    issue_document: &str,
) -> Result<decomposition_floor::Bundle, BundleError> {
    let commit = store
        .resolve(&base.commit.0)
        .map_err(|source| BundleError::Base {
            reference: base.reference.clone(),
            commit: base.commit.0.clone(),
            source,
        })?;
    let bytes = config_at(store, config, &commit)?;
    let decomposition = document(root, decomposition, "decomposition")?;
    let issue_document = document(root, issue_document, "issue document")?;
    Ok(decomposition_floor::Bundle {
        decomposition,
        issue_document,
        base: BaseRef {
            reference: base.reference,
            commit,
        },
        config: Item::new(config, bytes),
    })
}

/// The bytes of the config at the path `config` at `commit` in `store`.
fn config_at(store: &GitStore, config: &str, commit: &RevId) -> Result<Vec<u8>, BundleError> {
    store
        .read_blob(commit, &RepoPath(config.as_bytes().to_vec()))
        .map_err(|source| BundleError::Store {
            what: "config",
            commit: commit.0.clone(),
            source,
        })?
        .ok_or_else(|| BundleError::NoConfig {
            path: config.to_owned(),
            commit: commit.0.clone(),
        })
}

/// The landing floor's bundle for the change from `base` to `head`, both commits in `store`, a
/// fresh store holding both: the config at the path `config` at the base, the merge base, the diff
/// from it to the head with its modes, blob ids, hunks, probes and contents, the base's root and
/// `.github` listings, and the plan and the facts read under `root`.
///
/// In order: both commits are resolved; the config is read at the base; the merge base is
/// git's single answer; the diff runs from it to the head with numstat, raw and added; when the
/// base config loads for `inputs.components`, the measured entries carry their `--unified=0`
/// hunks and the contents hold the blobs [`landing_floor::content_blobs`] names, and otherwise
/// there are neither, and [`landing_floor::floor`] refuses the config; one `cat-file --batch`
/// reads every blob [`landing_floor::probe_blobs`] names; the base's root tree and each tree
/// [`landing_floor::github_trees`] names are listed; then the facts ([`read_facts`]) and the
/// plan are read. A path or name that is not UTF-8 is [`BundleError::Path`].
pub fn landing_floor_bundle(
    store: &GitStore,
    config: &str,
    base: BaseRef,
    head: BaseRef,
    root: &Path,
    inputs: &LandingInputs<'_>,
) -> Result<landing_floor::Bundle, BundleError> {
    let base_commit = store
        .resolve(&base.commit.0)
        .map_err(|source| BundleError::Base {
            reference: base.reference.clone(),
            commit: base.commit.0.clone(),
            source,
        })?;
    let at = |what: &'static str, commit: &RevId| {
        let commit = commit.0.clone();
        move |source| BundleError::Store {
            what,
            commit,
            source,
        }
    };
    let head_commit = store
        .resolve(&head.commit.0)
        .map_err(at("head", &head.commit))?;
    let bytes = config_at(store, config, &base_commit)?;
    let merge_base = read::merge_base(store, &base_commit, &head_commit)
        .map_err(at("merge base", &head_commit))?
        .ok_or_else(|| BundleError::NoMergeBase {
            base: base_commit.0.clone(),
            head: head_commit.0.clone(),
        })?;
    let opts = DiffOpts {
        numstat: true,
        added: true,
        raw: true,
        patch: false,
    };
    let changes = store
        .diff(&merge_base, &head_commit, opts, &[])
        .map_err(at("diff", &head_commit))?;
    let zero = "0".repeat(store.id_len);
    let mut entries = Vec::with_capacity(changes.files.len());
    let mut added = Vec::new();
    for change in &changes.files {
        let path = utf8(&change.path.0, "diff")?;
        if change.kind == ChangeKind::Added {
            added.push(path.clone());
        }
        let blob = |id: &Option<RevId>| id.as_ref().map_or_else(|| zero.clone(), |id| id.0.clone());
        entries.push(DiffEntry {
            path,
            counts: change.lines,
            old_mode: format!("{:06o}", change.old_mode.unwrap_or(0)),
            new_mode: format!("{:06o}", change.new_mode.unwrap_or(0)),
            old_blob: blob(&change.old_blob),
            new_blob: blob(&change.new_blob),
            hunks: None,
        });
    }
    let needed = match config::view(config, &bytes, inputs.components) {
        Ok(view) => {
            let hunks = diff::hunks(store, &merge_base, &head_commit, &changes.files)
                .map_err(at("hunks", &head_commit))?;
            for (entry, hunks) in entries.iter_mut().zip(hunks) {
                entry.hunks = hunks;
            }
            landing_floor::content_blobs(&entries, &view.non_production)
        }
        Err(_) => BTreeSet::new(),
    };
    let (probes, contents) = blobs(store, &landing_floor::probe_blobs(&entries), &needed)
        .map_err(at("blobs", &head_commit))?;
    let listing =
        read::tree_entries(store, &base_commit.0).map_err(at("root tree", &base_commit))?;
    let mut base_root = Vec::with_capacity(listing.len());
    for item in &listing {
        base_root.push(TreeEntry {
            kind: item.kind.clone(),
            name: utf8(&item.name, "base's root tree")?,
        });
    }
    let mut base_github = BTreeMap::new();
    for name in landing_floor::github_trees(&base_root) {
        let Some(item) = listing.iter().find(|item| item.name == name.as_bytes()) else {
            continue;
        };
        let names = read::tree_entries(store, &item.id)
            .map_err(at(".github tree", &base_commit))?
            .iter()
            .map(|entry| utf8(&entry.name, "base's .github tree"))
            .collect::<Result<Vec<_>, _>>()?;
        base_github.insert(name.to_owned(), names);
    }
    let facts = read_facts(root, inputs.facts)?;
    let plan = document(root, inputs.plan, "plan")?;
    Ok(landing_floor::Bundle {
        config: Item::new(config, bytes),
        plan,
        facts,
        components: inputs.components.to_vec(),
        base: BaseRef {
            reference: base.reference,
            commit: base_commit,
        },
        head: BaseRef {
            reference: head.reference,
            commit: head_commit,
        },
        merge_base,
        diff: entries,
        added,
        probes,
        contents,
        base_root,
        base_github,
    })
}

/// What the landing decision binds to, read from a fresh store holding the base and the head: the
/// config at the base, both resolved commits and their merge base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandingBinding {
    /// The config's source document at the base commit, at its own path.
    pub config: Item,
    /// The base ref as given and the commit it resolves to.
    pub base: BaseRef,
    /// The head ref as given and the commit it resolves to.
    pub head: BaseRef,
    /// Git's single merge base of the two, `None` when they share no history.
    pub merge_base: Option<RevId>,
}

/// The landing decision's binding for the change from `base` to `head`, both commits in `store`:
/// both commits resolved, the config at the path `config` at the base ([`BundleError::NoConfig`]
/// when there is none), and the merge base, `None` for unrelated histories, which
/// `landing/decision.py` records as a floor layer that cannot match rather than refusing.
pub fn landing_decision_binding(
    store: &GitStore,
    config: &str,
    base: BaseRef,
    head: BaseRef,
) -> Result<LandingBinding, BundleError> {
    let base_commit = store
        .resolve(&base.commit.0)
        .map_err(|source| BundleError::Base {
            reference: base.reference.clone(),
            commit: base.commit.0.clone(),
            source,
        })?;
    let at = |what: &'static str, commit: &RevId| {
        let commit = commit.0.clone();
        move |source| BundleError::Store {
            what,
            commit,
            source,
        }
    };
    let head_commit = store
        .resolve(&head.commit.0)
        .map_err(at("head", &head.commit))?;
    let bytes = config_at(store, config, &base_commit)?;
    let merge_base = read::merge_base(store, &base_commit, &head_commit)
        .map_err(at("merge base", &head_commit))?;
    Ok(LandingBinding {
        config: Item::new(config, bytes),
        base: BaseRef {
            reference: base.reference,
            commit: base_commit,
        },
        head: BaseRef {
            reference: head.reference,
            commit: head_commit,
        },
        merge_base,
    })
}

/// Bytes of blobs by their id.
type BlobBytes = BTreeMap<String, Vec<u8>>;

/// `name` as text, or [`BundleError::Path`] naming `what` it is in.
fn utf8(name: &[u8], what: &'static str) -> Result<String, BundleError> {
    String::from_utf8(name.to_vec()).map_err(|_| BundleError::Path {
        what,
        name: String::from_utf8_lossy(name).into_owned(),
    })
}

/// The probe of each blob of `probes`, its first [`BINARY_PROBE`] bytes, and the whole bytes of
/// each of `contents`, read in one `cat-file --batch`.
fn blobs(
    store: &GitStore,
    probes: &BTreeSet<String>,
    contents: &BTreeSet<String>,
) -> Result<(BlobBytes, BlobBytes), GitError> {
    let mut probed = BTreeMap::new();
    let mut whole = BTreeMap::new();
    if probes.is_empty() && contents.is_empty() {
        return Ok((probed, whole));
    }
    let mut batch = Batch::start(store)?;
    for id in probes.union(contents) {
        let bytes = batch.object(id, "blob")?;
        if probes.contains(id) {
            probed.insert(id.clone(), bytes[..bytes.len().min(BINARY_PROBE)].to_vec());
        }
        if contents.contains(id) {
            whole.insert(id.clone(), bytes);
        }
    }
    batch.finish()?;
    Ok((probed, whole))
}

/// The landing facts at `path` under `root`, bound under `path` as given. The file is opened
/// without following a symbolic link as its final component (links among the directories above
/// it are followed), without blocking, and read from the same descriptor once `fstat` shows a
/// regular file; a link or anything but a regular file is [`BundleError::Facts`], and any other
/// failure [`BundleError::Document`].
pub fn read_facts(root: &Path, path: &str) -> Result<Item, BundleError> {
    let what = "facts";
    let refuse = |source: std::io::Error| BundleError::Document {
        what,
        path: path.to_owned(),
        source: Some(source),
    };
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(root.join(path), flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => return Err(BundleError::Facts(path.to_owned())),
        Err(errno) => return Err(refuse(errno.into())),
    };
    let stat = rustix::fs::fstat(&fd).map_err(|errno| refuse(errno.into()))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(BundleError::Facts(path.to_owned()));
    }
    let mut bytes = Vec::new();
    std::fs::File::from(fd)
        .read_to_end(&mut bytes)
        .map_err(refuse)?;
    Ok(Item::new(path, bytes))
}

/// The glossary files at `commit` in `store`, each with its path: the regular files whose path
/// [`is_glossary_path`] takes, in the tree's order; none when the commit has no glossary.
pub fn glossary_files(store: &GitStore, commit: &RevId) -> Result<Vec<Item>, GitError> {
    let mut files = Vec::new();
    for entry in store.list_tree(commit)? {
        let Ok(path) = std::str::from_utf8(&entry.path.0) else {
            continue;
        };
        if !matches!(entry.mode, 0o100644 | 0o100755) || !is_glossary_path(path) {
            continue;
        }
        if let Some(bytes) = store.read_blob(commit, &entry.path)? {
            files.push(Item::new(path, bytes));
        }
    }
    Ok(files)
}

/// A document at `path` under `root`, which must be a regular file after following links.
fn document(root: &Path, path: &str, what: &'static str) -> Result<Item, BundleError> {
    let refuse = |source| BundleError::Document {
        what,
        path: path.to_owned(),
        source,
    };
    let file = root.join(path);
    let meta = std::fs::metadata(&file).map_err(|error| refuse(Some(error)))?;
    if !meta.is_file() {
        return Err(refuse(None));
    }
    let bytes = std::fs::read(&file).map_err(|error| refuse(Some(error)))?;
    Ok(Item::new(path, bytes))
}

/// The result record beside the document at `path`, named as `floor.py`'s `record_path` names it:
/// `<name>.md` becomes `<name>.result.json`, any other name gets `.result.json` appended. `None`
/// when there is none; one that exists must be a regular file after following links.
fn record(root: &Path, path: &str) -> Result<Option<Item>, BundleError> {
    let what = "result record";
    let named = record_path(path).ok_or_else(|| BundleError::Document {
        what,
        path: path.to_owned(),
        source: None,
    })?;
    let shown = named.to_string_lossy().into_owned();
    let refuse = |source| BundleError::Document {
        what,
        path: shown.clone(),
        source,
    };
    let file = root.join(&named);
    let meta = match std::fs::metadata(&file) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(refuse(Some(error))),
    };
    if !meta.is_file() {
        return Err(refuse(None));
    }
    let bytes = std::fs::read(&file).map_err(|error| refuse(Some(error)))?;
    Ok(Some(Item::new(shown.clone(), bytes)))
}

/// The path of the result record beside `path`, or `None` when it names no file.
fn record_path(path: &str) -> Option<PathBuf> {
    let document = Path::new(path);
    let name = document.file_name()?.to_str()?;
    let stem = name.strip_suffix(".md").unwrap_or(name);
    Some(document.with_file_name(format!("{stem}.result.json")))
}
