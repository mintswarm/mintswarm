//! The landing floor over a bound input bundle: the pure part of
//! `.mintswarm/dogfood/landing/floor.py`.
//!
//! [`floor`] takes a [`Bundle`], what `floor.py` reads from git and from files, each file held to
//! its sha256, and gives the `landing-floor.json` record with the verdict, each rule's outcome,
//! the rules not evaluated and the line-limit evidence that `floor.py` gives, or [`Unusable`]
//! where `floor.py` exits 2. It reads nothing itself: extracting the bundle from git, reading the
//! facts file and writing the verdict belong to the caller, which learns from [`probe_blobs`],
//! [`content_blobs`] and [`github_trees`] which blob probes, blob contents and tree listings the
//! bundle must carry.
//!
//! - [`comments`]: which lines of a file hold only a comment, by the comment rule of its
//!   language, which the production line count leaves out;
//! - [`facts`]: the landing facts, checked from the strict JSON tree;
//! - [`rules`]: the diff rules, the line-limit evidence and the facts rules;
//! - [`policy`]: the plan approval, the coverage of an approved footprint and the require-human
//!   and protected rules.
//!
//! The footprint parser, the glob matching and the config checks are the plan floor's
//! ([`crate::plan_floor`]), never copied.

pub mod comments;
pub mod facts;
pub mod policy;
pub mod rules;

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{
    BaseRef, Bound, CheckSource, FactsBound, Json, LandingFloorRecord, Mode, RuleResult,
    Verdict as RuleVerdict,
};

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::facts::ids::hex;
use sha1::{Digest as _, Sha1};

use crate::binding::digest;
use crate::exit::{Outcome, Unusable, Verdict};
use crate::glob::matching;
use crate::json::{self, Style};
use crate::plan_floor::footprint;
use crate::plan_floor::rules::any_hit;
use crate::plan_floor::{config, rule, verdict_name};
use crate::py::lower;

pub use crate::plan_floor::{CONFIG, Item};

/// The rules, in the order they are evaluated and reported.
pub const RULES: [&str; 11] = [
    "footprint",
    "undeclared-files",
    "undeclared-new-files",
    "size",
    "require-human-paths",
    "require-human-components",
    "protected",
    "checks",
    "review",
    "steers",
    "review-requests",
];

/// The rules that read the diff against the footprint, not evaluated after a `footprint` hit.
pub const DIFF_RULES: [&str; 3] = ["undeclared-files", "undeclared-new-files", "size"];

/// Why the landing floor refuses a config whose landing mode is `human`: under it no landing
/// floor runs, and a person decides from the ready-for-review comment.
pub const HUMAN_REFUSED: &str = "mode human: the landing floor does not run";

/// How many leading bytes of a blob git looks at for a NUL when it decides the blob is binary.
pub const BINARY_PROBE: usize = 8000;

/// The mode of a submodule (gitlink), whose change is not measured in lines.
pub const GITLINK: &str = "160000";

/// The modes of the blobs whose content decides whether an entry is binary.
pub const BLOB_MODES: [&str; 3] = ["100644", "100755", "120000"];

/// The modes of the regular files whose contents the production line count reads.
pub const FILE_MODES: [&str; 2] = ["100644", "100755"];

/// One hunk of an entry's patch, its `@@ -a,b +c,d @@` header.
///
/// An omitted count is 1. With a count of 0 the start is the line before the change (0 at the
/// start of the file); with a count above 0 the deleted lines are the old blob's lines `a` to
/// `a+b-1` and the added lines the new blob's lines `c` to `c+d-1`, numbered from 1, by the line
/// model of [`comments`]. The hunks are those of `git diff` with the landing floor's diff options
/// (`--no-renames --ignore-submodules=none --diff-algorithm=myers --no-ext-diff --no-textconv
/// --no-relative --no-color`), the pinned options (`--full-index --no-abbrev -O/dev/null`), and
/// `--patch --unified=0 --inter-hunk-context=0 --indent-heuristic`, so that the user's git
/// config cannot move a hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// `a`, the first deleted line, or the line before the change when `old_lines` is 0.
    pub old_start: u64,
    /// `b`, the number of deleted lines.
    pub old_lines: u64,
    /// `c`, the first added line, or the line before the change when `new_lines` is 0.
    pub new_start: u64,
    /// `d`, the number of added lines.
    pub new_lines: u64,
}

impl Hunk {
    /// The deleted lines, numbered from 1.
    pub fn deleted(&self) -> std::ops::Range<u64> {
        span(self.old_start, self.old_lines)
    }

    /// The added lines, numbered from 1.
    pub fn added(&self) -> std::ops::Range<u64> {
        span(self.new_start, self.new_lines)
    }
}

fn span(start: u64, lines: u64) -> std::ops::Range<u64> {
    if lines == 0 {
        start..start
    } else {
        start..start.saturating_add(lines)
    }
}

/// One changed path of the diff from the merge base to the head: what
/// `git diff --numstat` and `git diff --raw` say about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffEntry {
    /// The path; a rename counts as its old and its new path.
    pub path: String,
    /// The added and deleted lines, `None` where numstat writes `-` (binary to git, for example
    /// through attributes).
    pub counts: Option<(u64, u64)>,
    /// The mode on the merge base's side, six octal digits.
    pub old_mode: String,
    /// The mode on the head's side.
    pub new_mode: String,
    /// The blob (or commit, for a gitlink) on the merge base's side; all zeros when absent.
    pub old_blob: String,
    /// The blob on the head's side; all zeros when absent.
    pub new_blob: String,
    /// The hunks of the entry's patch ([`Hunk`]); `None` counts the entry's lines in full.
    pub hunks: Option<Vec<Hunk>>,
}

/// One entry of a tree, as `git ls-tree` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    /// The object type: `blob`, `tree` or `commit`.
    pub kind: String,
    /// The entry's name.
    pub name: String,
}

/// What the landing floor reads, each file bound by its sha256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    /// `.mintswarm/config.yaml` at the base commit.
    pub config: Item,
    /// The approved plan.
    pub plan: Item,
    /// The landing facts.
    pub facts: Item,
    /// The issue's components, in the issue's order.
    pub components: Vec<String>,
    /// The base ref as given and the commit it resolves to.
    pub base: BaseRef,
    /// The head ref as given and the commit it resolves to.
    pub head: BaseRef,
    /// The merge base of the two commits.
    pub merge_base: RevId,
    /// The diff from the merge base to the head, one entry per changed path.
    pub diff: Vec<DiffEntry>,
    /// The added paths, in the order `git diff --diff-filter=A` gives them.
    pub added: Vec<String>,
    /// For each blob [`probe_blobs`] names, its first [`BINARY_PROBE`] bytes (all of a shorter
    /// blob).
    pub probes: BTreeMap<String, Vec<u8>>,
    /// The whole bytes of blobs, keyed by their git object id: those [`content_blobs`] names
    /// for the entries that carry hunks.
    pub contents: BTreeMap<String, Vec<u8>>,
    /// The entries of the base commit's root tree.
    pub base_root: Vec<TreeEntry>,
    /// For each name [`github_trees`] gives from [`Bundle::base_root`], the entry names of that
    /// tree.
    pub base_github: BTreeMap<String, Vec<String>>,
}

/// The blobs whose leading bytes the bundle must carry: the non-zero ids on each side of `diff`
/// whose mode is one of [`BLOB_MODES`].
pub fn probe_blobs(diff: &[DiffEntry]) -> BTreeSet<String> {
    diff.iter()
        .flat_map(|entry| {
            [
                (&entry.old_mode, &entry.old_blob),
                (&entry.new_mode, &entry.new_blob),
            ]
        })
        .filter(|(mode, blob)| BLOB_MODES.contains(&mode.as_str()) && !is_zero(blob))
        .map(|(_, blob)| blob.clone())
        .collect()
}

/// The blobs whose whole contents the bundle carries for the production line count: the
/// non-zero ids on each side of the entries whose path matches no `non_production` glob, where
/// that side's mode is one of [`FILE_MODES`].
pub fn content_blobs<S: AsRef<str>>(diff: &[DiffEntry], non_production: &[S]) -> BTreeSet<String> {
    diff.iter()
        .filter(|entry| matching(non_production, &entry.path, false).is_empty())
        .flat_map(entry_blobs)
        .collect()
}

/// The non-zero regular file blobs of `entry`'s two sides.
pub(crate) fn entry_blobs(entry: &DiffEntry) -> Vec<String> {
    [
        (&entry.old_mode, &entry.old_blob),
        (&entry.new_mode, &entry.new_blob),
    ]
    .into_iter()
    .filter(|(mode, blob)| FILE_MODES.contains(&mode.as_str()) && !is_zero(blob))
    .map(|(_, blob)| blob.clone())
    .collect()
}

fn is_zero(blob: &str) -> bool {
    blob.trim_matches('0').is_empty()
}

/// The git object id of a blob holding `bytes`, in the hash `id`'s length names: SHA-1 for 40
/// hex digits, SHA-256 for 64.
fn blob_id(id: &str, bytes: &[u8]) -> String {
    let mut object = format!("blob {}\0", bytes.len()).into_bytes();
    object.extend_from_slice(bytes);
    if id.len() == 64 {
        sha256_hex(&object)
    } else {
        hex(&Sha1::digest(&object))
    }
}

/// The root trees whose entries the bundle must list: each `tree` entry of the base's root
/// whose name, lowercased, is `.github`.
pub fn github_trees(root: &[TreeEntry]) -> Vec<&str> {
    root.iter()
        .filter(|entry| entry.kind == "tree" && lower(&entry.name) == ".github")
        .map(|entry| entry.name.as_str())
        .collect()
}

/// The verdict the landing floor reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Floor {
    record: LandingFloorRecord,
    warnings: Vec<String>,
}

impl Floor {
    /// The verdict record, as `landing-floor.json` holds it.
    pub fn record(&self) -> &LandingFloorRecord {
        &self.record
    }

    /// The config's warnings, `RepoConfig::warnings`: one for each mode set to
    /// `dangerously-auto`.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The outcome: [`Verdict::Hit`] when any rule is hit, else [`Verdict::Clean`]; evidence
    /// never makes a hit.
    pub fn outcome(&self) -> Outcome {
        Ok(match self.record.verdict {
            RuleVerdict::Hit => Verdict::Hit,
            RuleVerdict::Clean => Verdict::Clean,
        })
    }

    /// The text of `landing-floor.json`, as
    /// `json.dumps(verdict, indent=2, ensure_ascii=False) + "\n"` writes it.
    pub fn text(&self) -> String {
        json::to_file_text(&record_json(&self.record), Style::DISK)
    }
}

fn string(s: &str) -> Json {
    Json::String(s.to_owned())
}

fn strings(items: &[String]) -> Json {
    Json::Array(items.iter().map(|s| string(s)).collect())
}

fn optional(s: Option<&String>) -> Json {
    s.map_or(Json::Null, |s| string(s))
}

/// A check source as the record writes it.
pub(crate) fn source_name(source: CheckSource) -> &'static str {
    match source {
        CheckSource::CheckRun => "check-run",
        CheckSource::Status => "status",
    }
}

fn base_json(base: &BaseRef) -> Json {
    Json::Object(vec![
        ("ref".into(), string(&base.reference)),
        ("commit".into(), string(&base.commit.0)),
    ])
}

/// The record as a JSON tree in `floor.py`'s key order.
fn record_json(record: &LandingFloorRecord) -> Json {
    let rules = record
        .rules
        .iter()
        .map(|r| {
            Json::Object(vec![
                ("rule".into(), string(&r.rule)),
                ("result".into(), string(verdict_name(r.result))),
                ("reasons".into(), strings(&r.reasons)),
            ])
        })
        .collect();
    let checks = record
        .facts
        .checks
        .iter()
        .map(|c| {
            Json::Object(vec![
                ("name".into(), string(&c.name)),
                ("conclusion".into(), optional(c.conclusion.as_ref())),
                ("source".into(), string(source_name(c.source))),
                ("app".into(), optional(c.app.as_ref())),
            ])
        })
        .collect();
    Json::Object(vec![
        ("tool".into(), string(&record.tool)),
        ("version".into(), Json::Int(i64::from(record.version))),
        (
            "plan".into(),
            Json::Object(vec![
                ("path".into(), string(&record.plan.path)),
                ("sha256".into(), string(&record.plan.sha256)),
            ]),
        ),
        (
            "facts".into(),
            Json::Object(vec![
                ("path".into(), string(&record.facts.path)),
                ("sha256".into(), string(&record.facts.sha256)),
                ("checks".into(), Json::Array(checks)),
            ]),
        ),
        ("components".into(), strings(&record.components)),
        ("base".into(), base_json(&record.base)),
        ("head".into(), base_json(&record.head)),
        ("merge_base".into(), string(&record.merge_base.0)),
        ("config".into(), string(&record.config)),
        ("mode".into(), string(record.mode.name())),
        ("verdict".into(), string(verdict_name(record.verdict))),
        ("rules".into(), Json::Array(rules)),
        ("not_evaluated".into(), strings(&record.not_evaluated)),
        ("evidence".into(), strings(&record.evidence)),
    ])
}

/// Each bound file with what it is, in a fixed order.
fn items(bundle: &Bundle) -> [(&'static str, &Item); 3] {
    [
        ("config", &bundle.config),
        ("plan", &bundle.plan),
        ("facts", &bundle.facts),
    ]
}

/// Whether `mode` is a git file mode as `git diff --raw` writes it: six octal digits.
fn is_mode(mode: &str) -> bool {
    mode.len() == 6 && mode.bytes().all(|b| matches!(b, b'0'..=b'7'))
}

/// The diff's own consistency: no path twice, every mode six octal digits and every blob a full
/// lowercase hex id, every added path changed, a probe for every blob
/// [`probe_blobs`] names, a listing for every tree [`github_trees`] names, every content
/// hashing to its id, and every entry's hunks consistent ([`check_hunks`]).
fn check_diff<S: AsRef<str>>(bundle: &Bundle, non_production: &[S]) -> Result<(), Unusable> {
    let mut changed = BTreeSet::new();
    for entry in &bundle.diff {
        if entry.path.is_empty() {
            return Err(Unusable::new("the diff has an entry with an empty path"));
        }
        if !changed.insert(entry.path.as_str()) {
            return Err(Unusable::new("the diff names a path twice"));
        }
        if !is_mode(&entry.old_mode) || !is_mode(&entry.new_mode) {
            return Err(Unusable::new(
                "the diff has an entry whose mode is not six octal digits",
            ));
        }
        if !facts::is_hash(&entry.old_blob) || !facts::is_hash(&entry.new_blob) {
            return Err(Unusable::new(
                "the diff has an entry whose blob is not a full lowercase hex id",
            ));
        }
    }
    if bundle
        .added
        .iter()
        .any(|path| !changed.contains(path.as_str()))
    {
        return Err(Unusable::new(
            "the diff's added paths are not all among its changed paths",
        ));
    }
    if let Some(blob) = probe_blobs(&bundle.diff)
        .into_iter()
        .find(|blob| !bundle.probes.contains_key(blob))
    {
        return Err(Unusable::new(format!(
            "the bundle holds no probe for blob {blob}"
        )));
    }
    if github_trees(&bundle.base_root)
        .into_iter()
        .any(|name| !bundle.base_github.contains_key(name))
    {
        return Err(Unusable::new(
            "the bundle does not list the base's .github tree",
        ));
    }
    if let Some(id) = bundle
        .contents
        .iter()
        .find_map(|(id, bytes)| (!facts::is_hash(id) || blob_id(id, bytes) != *id).then_some(id))
    {
        return Err(Unusable::new(format!(
            "the bundle's content for blob {id} does not hash to its id"
        )));
    }
    let needed = content_blobs(&bundle.diff, non_production);
    for entry in &bundle.diff {
        check_hunks(bundle, entry, &needed)?;
    }
    Ok(())
}

/// An entry's hunks are consistent when the entry has numstat counts, the hunks' deleted and
/// added totals are those counts, the bundle holds the contents of each of its blobs `needed`
/// names, no hunk runs past its blob's lines, and the hunks are an edit script between its
/// blobs ([`check_edit`]).
fn check_hunks(
    bundle: &Bundle,
    entry: &DiffEntry,
    needed: &BTreeSet<String>,
) -> Result<(), Unusable> {
    let Some(hunks) = &entry.hunks else {
        return Ok(());
    };
    let path = &entry.path;
    let Some((added, deleted)) = entry.counts else {
        return Err(Unusable::new(format!(
            "the diff gives hunks for {path}, which numstat does not measure"
        )));
    };
    let total = |lines: fn(&Hunk) -> u64| {
        hunks
            .iter()
            .fold(0u64, |sum, hunk| sum.saturating_add(lines(hunk)))
    };
    if total(|h| h.old_lines) != deleted || total(|h| h.new_lines) != added {
        return Err(Unusable::new(format!(
            "the hunks of {path} do not add up to its numstat counts"
        )));
    }
    if let Some(blob) = entry_blobs(entry)
        .into_iter()
        .find(|blob| needed.contains(blob) && !bundle.contents.contains_key(blob))
    {
        return Err(Unusable::new(format!(
            "the bundle holds no content for blob {blob} of {path}"
        )));
    }
    for (blob, start, count) in hunks.iter().flat_map(|hunk| {
        [
            (&entry.old_blob, hunk.old_start, hunk.old_lines),
            (&entry.new_blob, hunk.new_start, hunk.new_lines),
        ]
    }) {
        let fits = bundle.contents.get(blob).is_none_or(|bytes| {
            let lines = comments::line_count(bytes);
            if count == 0 {
                start <= lines
            } else {
                start >= 1 && start.saturating_add(count - 1) <= lines
            }
        });
        if !fits {
            return Err(Unusable::new(format!(
                "a hunk of {path} runs past the end of blob {blob}"
            )));
        }
    }
    check_edit(bundle, entry, hunks)
}

/// The lines of one side's blob, each with its `\n`: none for an absent side, `None` when the
/// bundle does not carry the blob.
fn side_lines<'b>(bundle: &'b Bundle, blob: &str) -> Option<Vec<&'b [u8]>> {
    if is_zero(blob) {
        return Some(Vec::new());
    }
    bundle
        .contents
        .get(blob)
        .map(|bytes| bytes.split_inclusive(|b| *b == b'\n').collect())
}

/// The hunks are an edit script from the old blob to the new one: in strictly ascending order
/// without overlap or empty hunks, the same number of unchanged lines before each hunk on both
/// sides, and, where the bundle carries both blobs, those unchanged lines (and the ones after the
/// last hunk) equal and in the same order.
fn check_edit(bundle: &Bundle, entry: &DiffEntry, hunks: &[Hunk]) -> Result<(), Unusable> {
    let path = &entry.path;
    let disorder = || {
        Unusable::new(format!(
            "the hunks of {path} are not in ascending order without overlap"
        ))
    };
    let mismatch = || {
        Unusable::new(format!(
            "the hunks of {path} do not turn its old blob into its new blob"
        ))
    };
    let old = side_lines(bundle, &entry.old_blob);
    let new = side_lines(bundle, &entry.new_blob);
    let line = |lines: &[&[u8]], number: u64| -> Option<Vec<u8>> {
        let index = usize::try_from(number.checked_sub(1)?).ok()?;
        lines.get(index).map(|line| line.to_vec())
    };
    let same = |from_old: u64, from_new: u64, count: u64| match (&old, &new) {
        (Some(old), Some(new)) => (0..count).all(|k| {
            let left = line(old, from_old.saturating_add(k));
            left.is_some() && left == line(new, from_new.saturating_add(k))
        }),
        _ => true,
    };
    let first = |start: u64, lines: u64| {
        if lines == 0 {
            start.saturating_add(1)
        } else {
            start
        }
    };
    let (mut at_old, mut at_new) = (1u64, 1u64);
    for hunk in hunks {
        let old_first = first(hunk.old_start, hunk.old_lines);
        let new_first = first(hunk.new_start, hunk.new_lines);
        let empty = hunk.old_lines == 0 && hunk.new_lines == 0;
        if empty || old_first < at_old || new_first < at_new {
            return Err(disorder());
        }
        at_old = old_first.saturating_add(hunk.old_lines);
        at_new = new_first.saturating_add(hunk.new_lines);
    }
    let (mut at_old, mut at_new) = (1u64, 1u64);
    for hunk in hunks {
        let old_first = first(hunk.old_start, hunk.old_lines);
        let new_first = first(hunk.new_start, hunk.new_lines);
        let gap = old_first - at_old;
        if new_first - at_new != gap || !same(at_old, at_new, gap) {
            return Err(mismatch());
        }
        at_old = old_first.saturating_add(hunk.old_lines);
        at_new = new_first.saturating_add(hunk.new_lines);
    }
    if let (Some(old_lines), Some(new_lines)) = (&old, &new) {
        let rest = |lines: &[&[u8]], at: u64| {
            u64::try_from(lines.len())
                .unwrap_or(u64::MAX)
                .saturating_add(1)
                .checked_sub(at)
        };
        match (rest(old_lines, at_old), rest(new_lines, at_new)) {
            (Some(left), Some(right)) if left == right && same(at_old, at_new, left) => {}
            _ => return Err(mismatch()),
        }
    }
    Ok(())
}

/// The verdict `floor.py` reaches on the inputs `bundle` holds, or why they cannot be used.
///
/// The input is checked in this order, each failure unusable input: every file's sha256 binding;
/// the config, which must load, pass the plan floor's checks for the bundle's components and
/// have a landing mode other than `human` ([`HUMAN_REFUSED`]); a merge base other than the head,
/// or there is no change to judge; the facts ([`facts`]); the plan, which must be UTF-8; and the
/// diff's own consistency. The rules then run in [`RULES`] order; after a `footprint` hit the
/// [`DIFF_RULES`] are not evaluated and there is no evidence.
pub fn floor(bundle: &Bundle) -> Result<Floor, Unusable> {
    for (what, item) in items(bundle) {
        if digest(&item.bytes) != item.sha256 {
            return Err(Unusable::new(format!(
                "the {what} {} does not match its sha256 binding {}",
                item.path, item.sha256
            )));
        }
    }
    let config = config::load(&bundle.config.bytes)?;
    let view = config::view_of(&config, &bundle.components)?;
    let landing = config.landing();
    if landing.mode == Mode::Human {
        return Err(Unusable::new(HUMAN_REFUSED));
    }
    if bundle.merge_base == bundle.head.commit {
        return Err(Unusable::new(format!(
            "head {} is already in the history of base {}: there is no change to judge",
            bundle.head.commit.0, bundle.base.commit.0
        )));
    }
    let facts = facts::read(
        &bundle.facts.bytes,
        &bundle.base.commit,
        &bundle.head.commit,
    )?;
    let plan = std::str::from_utf8(&bundle.plan.bytes).map_err(|error| {
        Unusable::new(format!(
            "cannot read the plan {}: it is not UTF-8 at byte {}",
            bundle.plan.path,
            error.valid_up_to()
        ))
    })?;
    check_diff(bundle, &view.non_production)?;

    let factor = rules::Factor::of(&config);
    let (mut results, parsed, evidence) = match footprint::parse(plan) {
        Err(error) => (
            vec![rule("footprint", vec![error.message().to_owned()])],
            None,
            Vec::new(),
        ),
        Ok(parsed) => {
            let mut results = vec![rule("footprint", Vec::new())];
            let (diff_rules, evidence) = rules::diff(&parsed, bundle, &factor, &view);
            results.extend(diff_rules);
            (results, Some(parsed), evidence)
        }
    };
    let cause = policy::plan_approval(facts.approval.as_ref(), &bundle.plan.sha256);
    let settings = policy::Settings {
        rh_components: &landing.require_human.components,
        rh_paths: &landing.require_human.paths,
        view: &view,
    };
    results.extend(policy::evaluate(
        bundle,
        &settings,
        parsed.as_ref(),
        cause.as_deref(),
    ));
    results.extend(rules::facts(&facts, bundle));

    let not_evaluated = not_evaluated(&results);
    let verdict = if any_hit(&results) {
        RuleVerdict::Hit
    } else {
        RuleVerdict::Clean
    };
    Ok(Floor {
        record: LandingFloorRecord {
            tool: LandingFloorRecord::TOOL.to_owned(),
            version: LandingFloorRecord::VERSION,
            plan: bound(&bundle.plan),
            facts: FactsBound {
                path: bundle.facts.path.clone(),
                sha256: bundle.facts.sha256.clone(),
                checks: facts.checks.clone(),
            },
            components: bundle.components.clone(),
            base: bundle.base.clone(),
            head: bundle.head.clone(),
            merge_base: bundle.merge_base.clone(),
            config: CONFIG.to_owned(),
            mode: landing.mode,
            verdict,
            rules: results,
            not_evaluated,
            evidence,
        },
        warnings: view.warnings,
    })
}

fn bound(item: &Item) -> Bound {
    Bound {
        path: item.path.clone(),
        sha256: item.sha256.clone(),
    }
}

/// The [`RULES`] not among `results`, in order.
fn not_evaluated(results: &[RuleResult]) -> Vec<String> {
    RULES
        .iter()
        .filter(|name| !results.iter().any(|r| r.rule == **name))
        .map(|name| (*name).to_owned())
        .collect()
}
