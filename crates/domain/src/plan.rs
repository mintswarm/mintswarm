//! The data keys of a plan's frontmatter: its related list, its footprint, its judged size and
//! the glossary changes it commits on approval.
//! The proto `PlanData` is the source of the generated schema; these types read the same keys,
//! and `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! The domain refuses what the schema cannot express, in [`PlanData::problem`], which
//! `read_kind` calls. On a reply that is not `failed`, a missing or `null` `footprint`, `size` or
//! `glossary` is refused; whenever one is present, whatever the status, it is checked:
//!
//! - the footprint's `files` is not empty;
//! - every path in `files`, `new_files` and each new dependency's `manifest` is not empty, has no
//!   control character and none of `\`, `*`, `?`, `[` and `]`, is not absolute, does not start
//!   with `./` or end with `/`, has no empty, `.` or `..` segment, and is not `.mintswarm/job` or
//!   under it, compared in lower case;
//! - no list of the footprint holds a value twice;
//! - every entry of `new_files` is in `files`;
//! - `production_lines` is at most `estimated_lines`;
//! - the size passes [`SizeJudgement::problem`];
//! - no glossary entry has an empty definition.
//!
//! The footprint's lists may be absent or `null`, which reads as empty, as the schema allows.

use serde::{Deserialize, Serialize};

use crate::design::glossary_problem;
use crate::glossary::Changes;
use crate::question::null_as_default;
use crate::related::RelatedItem;
use crate::scale::SizeJudgement;

/// The directory of a job's own files, which no footprint may declare.
const JOB_DIR: &str = ".mintswarm/job";

/// A plan's data keys.
///
/// `related` may be absent or `null`, which reads as an empty list. `footprint`, `size` and
/// `glossary` read as `None` when absent or `null`; [`PlanData::problem`] refuses that on a reply
/// that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanData {
    /// The tracker items the work relates to, in the order the plan lists them.
    #[serde(default, deserialize_with = "null_as_default")]
    pub related: Vec<RelatedItem>,
    /// What the change will touch.
    #[serde(default)]
    pub footprint: Option<Footprint>,
    /// The judged size of the change.
    #[serde(default)]
    pub size: Option<SizeJudgement>,
    /// The glossary changes the plan commits on approval.
    #[serde(default)]
    pub glossary: Option<Changes>,
}

impl PlanData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        if !failed {
            if self.footprint.is_none() {
                return Some("a plan that is not failed needs footprint".to_owned());
            }
            if self.size.is_none() {
                return Some("a plan that is not failed needs size".to_owned());
            }
        }
        if let Some(problem) = self.footprint.as_ref().and_then(Footprint::problem) {
            return Some(problem);
        }
        if let Some(problem) = self.size.as_ref().and_then(SizeJudgement::problem) {
            return Some(problem);
        }
        glossary_problem("a plan", self.glossary.as_ref(), failed)
    }
}

/// A package the plan adds, named with the manifest that declares it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    /// The package's name.
    pub name: String,
    /// The manifest that declares it, a declared path.
    pub manifest: String,
}

/// An assumption of the analysis the plan overrides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assumption {
    /// The assumption.
    pub assumption: String,
    /// Why the plan overrides it.
    pub reason: String,
}

/// A plan's footprint: what its change will touch. Each list may be absent or `null`, which
/// reads as empty; [`Footprint::problem`] holds the rules the schema cannot express.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Footprint {
    /// The paths the change touches, never empty.
    #[serde(default, deserialize_with = "null_as_default")]
    pub files: Vec<String>,
    /// The paths the change adds, each also in `files`.
    #[serde(default, deserialize_with = "null_as_default")]
    pub new_files: Vec<String>,
    /// The lines the change adds and deletes.
    pub estimated_lines: u32,
    /// The production lines among them, at most `estimated_lines`.
    pub production_lines: u32,
    /// The packages the change adds.
    #[serde(default, deserialize_with = "null_as_default")]
    pub new_dependencies: Vec<Dependency>,
    /// The steps outside the repository the change needs.
    #[serde(default, deserialize_with = "null_as_default")]
    pub external_steps: Vec<String>,
    /// The changes to gates the change makes.
    #[serde(default, deserialize_with = "null_as_default")]
    pub gate_changes: Vec<String>,
    /// The assumptions of the analysis the plan overrides.
    #[serde(default, deserialize_with = "null_as_default")]
    pub overridden_assumptions: Vec<Assumption>,
}

impl Footprint {
    /// The declared paths: `files`, then each new dependency's manifest that is not among them.
    pub fn declared(&self) -> Vec<&str> {
        let mut declared: Vec<&str> = self.files.iter().map(String::as_str).collect();
        for dependency in &self.new_dependencies {
            if !declared.contains(&dependency.manifest.as_str()) {
                declared.push(&dependency.manifest);
            }
        }
        declared
    }

    /// Why the footprint is unusable, by the rules the module doc lists; `None` when it is
    /// usable.
    pub fn problem(&self) -> Option<String> {
        self.check().err()
    }

    fn check(&self) -> Result<(), String> {
        if self.files.is_empty() {
            return Err("footprint files is empty: a plan changes at least one file".to_owned());
        }
        once("files", &self.files)?;
        once("new_files", &self.new_files)?;
        once("new_dependencies", &self.new_dependencies)?;
        once("external_steps", &self.external_steps)?;
        once("gate_changes", &self.gate_changes)?;
        once("overridden_assumptions", &self.overridden_assumptions)?;
        if let Some(path) = self
            .new_files
            .iter()
            .find(|path| !self.files.contains(path))
        {
            return Err(format!("footprint new_files: {path:?} is not in files"));
        }
        for path in &self.files {
            check_path(path, "files")?;
        }
        for path in &self.new_files {
            check_path(path, "new_files")?;
        }
        for dependency in &self.new_dependencies {
            check_path(&dependency.manifest, "new_dependencies.manifest")?;
        }
        if self.production_lines > self.estimated_lines {
            return Err(format!(
                "footprint production_lines {} is over estimated_lines {}",
                self.production_lines, self.estimated_lines
            ));
        }
        Ok(())
    }
}

/// Refuses a list `key` that holds a value twice.
fn once<T: PartialEq + std::fmt::Debug>(key: &str, items: &[T]) -> Result<(), String> {
    for (index, item) in items.iter().enumerate() {
        if items[..index].contains(item) {
            return Err(format!("footprint {key} holds {item:?} twice"));
        }
    }
    Ok(())
}

/// Refuses a declared path `path` of the list `place` that is not relative, plain and outside
/// `.mintswarm/job/`.
fn check_path(path: &str, place: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("footprint {place}: {path:?} {why}"));
    if path.is_empty() {
        return bad("is empty");
    }
    if path.chars().any(char::is_control) {
        return bad("has a control character");
    }
    if let Some(found) = path
        .chars()
        .find(|c| ['\\', '*', '?', '[', ']'].contains(c))
    {
        return bad(&format!("has {found:?}"));
    }
    if path.starts_with('/') {
        return bad("is absolute");
    }
    if path.starts_with("./") {
        return bad("starts with './'");
    }
    if path.ends_with('/') {
        return bad("ends with '/'");
    }
    if path
        .split('/')
        .any(|segment| matches!(segment, "" | "." | ".."))
    {
        return bad("has an empty, '.' or '..' segment");
    }
    let lowered = path.to_lowercase();
    let under = lowered
        .strip_prefix(JOB_DIR)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    if under {
        return bad("is under .mintswarm/job/");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Footprint, PlanData};
    use crate::scale::Size;

    fn data(value: Value) -> PlanData {
        serde_json::from_value(value).expect("the data reads")
    }

    fn footprint() -> Value {
        json!({
            "files": ["crates/domain/src/plan.rs", "Cargo.toml"],
            "new_files": ["crates/domain/src/plan.rs"],
            "estimated_lines": 120,
            "production_lines": 80,
            "new_dependencies": [{ "name": "serde", "manifest": "crates/domain/Cargo.toml" }],
            "external_steps": [],
            "gate_changes": [],
            "overridden_assumptions": [{ "assumption": "q1", "reason": "Simpler." }]
        })
    }

    fn full() -> Value {
        json!({
            "footprint": footprint(),
            "size": { "value": "M", "reasons": ["One reader moves."] },
            "glossary": { "terms": [], "remove": [] }
        })
    }

    #[test]
    fn a_full_plan_reads_and_is_usable() {
        let read = data(full());
        assert_eq!(read.problem(false), None);
        assert_eq!(read.size.as_ref().map(|size| size.value), Some(Size::M));
        let footprint = read.footprint.expect("a footprint");
        assert_eq!(footprint.estimated_lines, 120);
        assert_eq!(footprint.production_lines, 80);
        assert_eq!(
            footprint.declared(),
            [
                "crates/domain/src/plan.rs",
                "Cargo.toml",
                "crates/domain/Cargo.toml"
            ]
        );
        assert!(read.related.is_empty());
    }

    #[test]
    fn each_key_is_needed_unless_failed() {
        for key in ["footprint", "size", "glossary"] {
            for null in [false, true] {
                let mut value = full();
                if null {
                    value[key] = Value::Null;
                } else {
                    value.as_object_mut().expect("an object").remove(key);
                }
                let read = data(value);
                assert!(read.problem(false).is_some(), "{key} null={null}");
                assert_eq!(read.problem(true), None, "{key} null={null}");
            }
        }
    }

    #[test]
    fn a_failed_plan_without_either_key_is_usable() {
        assert_eq!(data(json!({})).problem(true), None);
    }

    #[test]
    fn a_plan_with_an_empty_definition_is_refused_whatever_the_status() {
        let mut value = full();
        value["glossary"]["terms"] = json!([{ "term": "bee", "definition": "", "kind": "domain" }]);
        let read = data(value);
        assert!(read.problem(false).is_some());
        assert!(read.problem(true).is_some());
    }

    #[test]
    fn a_failed_plan_with_a_bad_footprint_is_refused() {
        let mut value = full();
        value["footprint"]["files"] = json!(["/etc/passwd"]);
        value["footprint"]["new_files"] = json!([]);
        assert!(data(value).problem(true).is_some());
    }

    #[test]
    fn absent_or_null_lists_read_as_empty() {
        for null in [false, true] {
            let mut value = json!({
                "files": ["a.rs"],
                "estimated_lines": 1,
                "production_lines": 1
            });
            if null {
                for key in [
                    "new_files",
                    "new_dependencies",
                    "external_steps",
                    "gate_changes",
                    "overridden_assumptions",
                ] {
                    value[key] = Value::Null;
                }
            }
            let read: Footprint = serde_json::from_value(value).expect("the footprint reads");
            assert!(read.new_files.is_empty() && read.new_dependencies.is_empty());
            assert!(read.external_steps.is_empty() && read.gate_changes.is_empty());
            assert!(read.overridden_assumptions.is_empty());
            assert_eq!(read.problem(), None);
        }
    }

    /// A change to a footprint.
    type Mutation = fn(&mut Value);

    #[test]
    fn each_footprint_rule_refuses() {
        let cases: [(&str, Mutation); 20] = [
            ("empty files", |f| f["files"] = json!([])),
            ("absent files", |f| {
                f.as_object_mut().expect("an object").remove("files");
            }),
            ("an empty path", |f| f["files"][1] = json!("")),
            ("a control character", |f| f["files"][1] = json!("a\tb")),
            ("a backslash", |f| f["files"][1] = json!("a\\b")),
            ("a glob", |f| f["files"][1] = json!("src/*.rs")),
            ("a bracket", |f| f["files"][1] = json!("src/[a].rs")),
            ("an absolute path", |f| f["files"][1] = json!("/src/a.rs")),
            ("a ./ path", |f| f["files"][1] = json!("./src/a.rs")),
            ("a directory", |f| f["files"][1] = json!("src/")),
            ("a .. segment", |f| f["files"][1] = json!("src/../a.rs")),
            ("an empty segment", |f| f["files"][1] = json!("src//a.rs")),
            ("the job directory", |f| {
                f["files"][1] = json!(".mintswarm/job");
            }),
            ("under the job directory in any case", |f| {
                f["files"][1] = json!(".MintSwarm/Job/outputs/plan.md");
            }),
            ("a duplicate file", |f| {
                f["files"][1] = json!("crates/domain/src/plan.rs");
            }),
            ("a duplicate dependency", |f| {
                let first = f["new_dependencies"][0].clone();
                f["new_dependencies"] = json!([first.clone(), first]);
            }),
            ("a new file outside files", |f| {
                f["new_files"] = json!(["README.md"]);
            }),
            ("a bad manifest", |f| {
                f["new_dependencies"][0]["manifest"] = json!(".mintswarm/job/Cargo.toml");
            }),
            ("production over estimated", |f| {
                f["production_lines"] = json!(121);
            }),
            ("a duplicate gate change", |f| {
                f["gate_changes"] = json!(["one", "one"]);
            }),
        ];
        for (name, mutate) in cases {
            let mut value = footprint();
            mutate(&mut value);
            let read: Footprint = serde_json::from_value(value).expect("the footprint reads");
            assert!(read.problem().is_some(), "{name}");
        }
        assert_eq!(
            serde_json::from_value::<Footprint>(footprint())
                .expect("the footprint reads")
                .problem(),
            None
        );
    }

    #[test]
    fn a_path_that_only_starts_like_the_job_directory_is_usable() {
        let mut value = footprint();
        value["files"][1] = json!(".mintswarm/jobs.md");
        let read: Footprint = serde_json::from_value(value).expect("the footprint reads");
        assert_eq!(read.problem(), None);
    }

    #[test]
    fn a_malformed_footprint_does_not_read() {
        let cases: [(&str, Mutation); 6] = [
            ("an unknown key", |f| f["extra"] = json!(1)),
            ("a string count", |f| f["estimated_lines"] = json!("120")),
            ("a negative count", |f| f["production_lines"] = json!(-1)),
            ("a missing count", |f| {
                f.as_object_mut()
                    .expect("an object")
                    .remove("production_lines");
            }),
            ("an unknown dependency key", |f| {
                f["new_dependencies"][0]["version"] = json!("1");
            }),
            ("an assumption without a reason", |f| {
                f["overridden_assumptions"][0]
                    .as_object_mut()
                    .expect("an object")
                    .remove("reason");
            }),
        ];
        for (name, mutate) in cases {
            let mut value = footprint();
            mutate(&mut value);
            assert!(
                serde_json::from_value::<Footprint>(value).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_bad_size_is_refused() {
        let mut value = full();
        value["size"]["reasons"] = json!(["a", "b", "c", "d"]);
        assert!(data(value).problem(false).is_some());
    }
}
