//! The landing floor on in-memory bundles: a hit and a clean case for each rule, the rules not
//! evaluated after a `footprint` hit, the line-limit evidence, the coverage of an approved
//! footprint, and the unusable inputs with their fixed problem strings.
//!
//! Each test starts from a clean case, a human-approved plan whose footprint declares the one
//! changed path, green checks and a passing review round at the head, and changes one thing.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{BaseRef, LandingFloorRecord, RuleResult, Verdict};
use mintswarm_rules::binding::digest;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::landing_floor::rules::Factor;
use mintswarm_rules::landing_floor::{
    self, Bundle, DIFF_RULES, DiffEntry, Floor, HUMAN_REFUSED, Hunk, Item, RULES, TreeEntry,
    content_blobs,
};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HEAD: &str = "cccccccccccccccccccccccccccccccccccccccc";
const MERGE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OLD: &str = "dddddddddddddddddddddddddddddddddddddddd";
const ZERO: &str = "0000000000000000000000000000000000000000";
const BLOB_A: &str = "1111111111111111111111111111111111111111";
const BLOB_B: &str = "2222222222222222222222222222222222222222";
const LIB: &str = "crates/core/src/lib.rs";
/// A value planted in the facts, which no problem string may quote.
const MARKER: &str = "MARKER-7f3a";

/// The plan's sha256, written into the facts' approval for the bundle's plan.
const PLAN_SHA: &str = "PLAN";

fn config(factor: &str, mode: &str) -> String {
    format!(
        "components:
  core:
    paths: [\"crates/core/**\"]
  web:
    paths: [\"web/**\"]
shared: [\"docs/**\"]
pipeline:
  plan:
    approval:
      mode: shadow
      limits: {{ files: 10, lines: 500, new_files: 3 }}
  non_production: [\"**/tests/**\", \"docs/**\"]
  gates:
    run:
      - name: lint
        command: \"bash scripts/lint.sh\"
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  review: {{ max_rounds: 5 }}
  landing:
    mode: {mode}
    require_human:
      paths: [\"secrets/**\"]
      components: [\"web\"]
    footprint: {{ lines_factor: {factor} }}
"
    )
}

/// A plan whose frontmatter footprint is `changes`' fields over the defaults, written in the
/// footprint's key order as one JSON line, which YAML reads as written.
fn plan(changes: Value) -> String {
    let mut fields = [
        ("files", json!([LIB])),
        ("new_files", json!([])),
        ("estimated_lines", json!(100)),
        ("production_lines", json!(80)),
        ("new_dependencies", json!([])),
        ("external_steps", json!([])),
        ("gate_changes", json!([])),
        ("overridden_assumptions", json!([])),
    ];
    if let Value::Object(changes) = changes {
        for (key, value) in changes {
            let slot = fields
                .iter_mut()
                .find(|(name, _)| *name == key)
                .expect("a footprint key");
            slot.1 = value;
        }
    }
    let body: Vec<String> = fields
        .iter()
        .map(|(key, value)| format!("\"{key}\": {value}"))
        .collect();
    format!(
        "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n\
         footprint: {{{}}}\nsize: {{value: M, reasons: [One file.]}}\nglossary: {{terms: [], remove: []}}\n---\n\
         # Plan\n\n## Steps\n1. Change it.\n",
        body.join(", ")
    )
}

fn approval() -> Value {
    json!({
        "approver": "zmij",
        "approved_at": "2026-12-01T00:00:00Z",
        "approval_ref": null,
        "decision": {
            "path": "decision.json",
            "sha256": "e".repeat(64),
            "record": {
                "tool": "mintswarm-approval-decision",
                "approval": "plan",
                "decision": "human",
                "subject": { "plan": { "sha256": PLAN_SHA } }
            }
        }
    })
}

fn facts() -> Value {
    json!({
        "tool": "mintswarm-landing-facts",
        "version": 3,
        "pr": 1,
        "issue": 2,
        "head": HEAD,
        "base": BASE,
        "fetched_at": "2026-12-01T00:00:00Z",
        "checks": [
            { "name": "rust-test", "conclusion": "success", "source": "check-run", "app": "github-actions" }
        ],
        "gate_rounds": [],
        "review_rounds": [
            { "round": 1, "commit": HEAD, "current": true, "verdict": "pass" }
        ],
        "steers": [],
        "review_requests": [],
        "approval": approval()
    })
}

fn entry(path: &str, counts: Option<(u64, u64)>) -> DiffEntry {
    DiffEntry {
        path: path.to_owned(),
        counts,
        old_mode: "100644".into(),
        new_mode: "100644".into(),
        old_blob: BLOB_A.into(),
        new_blob: BLOB_B.into(),
        hunks: None,
    }
}

fn added(path: &str, counts: (u64, u64)) -> DiffEntry {
    DiffEntry {
        old_mode: "000000".into(),
        old_blob: ZERO.into(),
        ..entry(path, Some(counts))
    }
}

/// The git object id of a blob holding `bytes`, computed here independently of the floor:
/// SHA-1, or SHA-256 when `wide`.
fn git_id(bytes: &[u8], wide: bool) -> String {
    let mut object = format!("blob {}\0", bytes.len()).into_bytes();
    object.extend_from_slice(bytes);
    let digest = if wide {
        Sha256::digest(&object).to_vec()
    } else {
        Sha1::digest(&object).to_vec()
    };
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn hunk(old_start: u64, old_lines: u64, new_start: u64, new_lines: u64) -> Hunk {
    Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
    }
}

/// The config's default source path, the in-tree definitions directory's `config.yaml`.
fn config_path() -> String {
    format!(
        "{}/{}",
        mintswarm_config::DEFINITIONS_DIR,
        mintswarm_config::CONFIG_FILE
    )
}

/// The parts of a bundle, each test changing one.
struct Case {
    config_path: String,
    config: String,
    plan: String,
    facts: Value,
    facts_text: Option<String>,
    components: Vec<String>,
    head: String,
    merge_base: String,
    diff: Vec<DiffEntry>,
    added: Vec<String>,
    probes: BTreeMap<String, Vec<u8>>,
    contents: BTreeMap<String, Vec<u8>>,
    base_root: Vec<TreeEntry>,
    base_github: BTreeMap<String, Vec<String>>,
}

impl Case {
    fn new() -> Self {
        Case {
            config_path: config_path(),
            config: config("1.15", "judged"),
            plan: plan(json!({})),
            facts: facts(),
            facts_text: None,
            components: vec!["core".into()],
            head: HEAD.into(),
            merge_base: MERGE.into(),
            diff: vec![entry(LIB, Some((10, 5)))],
            added: Vec::new(),
            probes: BTreeMap::from([
                (BLOB_A.to_owned(), b"fn a() {}\n".to_vec()),
                (BLOB_B.to_owned(), b"fn b() {}\n".to_vec()),
            ]),
            contents: BTreeMap::new(),
            base_root: vec![tree("crates")],
            base_github: BTreeMap::new(),
        }
    }

    /// The diff becomes one entry for `path`, from `old` (`None` for an added file) to `new`,
    /// with `hunks`, its numstat counts their totals, and its blobs probed and carried whole.
    fn edit(mut self, path: &str, old: Option<&str>, new: &str, hunks: Vec<Hunk>) -> Self {
        let added = hunks.iter().map(|h| h.new_lines).sum();
        let deleted = hunks.iter().map(|h| h.old_lines).sum();
        let new_blob = git_id(new.as_bytes(), false);
        let mut entry = DiffEntry {
            new_blob: new_blob.clone(),
            hunks: Some(hunks),
            ..entry(path, Some((added, deleted)))
        };
        self.probes = BTreeMap::from([(new_blob.clone(), new.as_bytes().to_vec())]);
        self.contents = BTreeMap::from([(new_blob, new.as_bytes().to_vec())]);
        match old {
            Some(old) => {
                let old_blob = git_id(old.as_bytes(), false);
                entry.old_blob = old_blob.clone();
                self.probes
                    .insert(old_blob.clone(), old.as_bytes().to_vec());
                self.contents.insert(old_blob, old.as_bytes().to_vec());
            }
            None => {
                entry.old_mode = "000000".into();
                entry.old_blob = ZERO.into();
                self.added = vec![path.to_owned()];
            }
        }
        self.diff = vec![entry];
        self
    }

    fn footprint(mut self, changes: Value) -> Self {
        self.plan = plan(changes);
        self
    }

    fn facts_text(&self) -> String {
        if let Some(text) = &self.facts_text {
            return text.clone();
        }
        let sha = digest(self.plan.as_bytes());
        serde_json::to_string_pretty(&self.facts)
            .expect("json")
            .replace(&format!("\"{PLAN_SHA}\""), &format!("\"{sha}\""))
    }

    fn bundle(&self) -> Bundle {
        Bundle {
            config: Item::new(&self.config_path, self.config.clone().into_bytes()),
            plan: Item::new("plan.md", self.plan.clone().into_bytes()),
            facts: Item::new("facts.json", self.facts_text().into_bytes()),
            components: self.components.clone(),
            base: BaseRef {
                reference: "master".into(),
                commit: RevId(BASE.into()),
            },
            head: BaseRef {
                reference: "HEAD".into(),
                commit: RevId(self.head.clone()),
            },
            merge_base: RevId(self.merge_base.clone()),
            diff: self.diff.clone(),
            added: self.added.clone(),
            probes: self.probes.clone(),
            contents: self.contents.clone(),
            base_root: self.base_root.clone(),
            base_github: self.base_github.clone(),
        }
    }

    fn run(&self) -> Floor {
        landing_floor::floor(&self.bundle()).expect("a usable bundle")
    }

    fn unusable(&self) -> String {
        match landing_floor::floor(&self.bundle()) {
            Ok(_) => panic!("the bundle should be unusable"),
            Err(error) => error.message().to_owned(),
        }
    }
}

fn tree(name: &str) -> TreeEntry {
    TreeEntry {
        kind: "tree".into(),
        name: name.into(),
    }
}

fn result<'f>(floor: &'f Floor, name: &str) -> &'f RuleResult {
    floor
        .record()
        .rules
        .iter()
        .find(|r| r.rule == name)
        .unwrap_or_else(|| panic!("rule {name} was evaluated"))
}

fn reasons(floor: &Floor, name: &str) -> Vec<String> {
    result(floor, name).reasons.clone()
}

fn assert_clean(floor: &Floor, name: &str) {
    assert_eq!(result(floor, name).result, Verdict::Clean, "{name}");
    assert!(result(floor, name).reasons.is_empty(), "{name}");
}

fn assert_hit(floor: &Floor, name: &str) {
    assert_eq!(result(floor, name).result, Verdict::Hit, "{name}");
    assert_eq!(floor.record().verdict, Verdict::Hit);
}

fn set(case: &mut Case, pointer: &str, value: Value) {
    *case.facts.pointer_mut(pointer).expect("the pointer exists") = value;
}

// --- the clean case and the record ---------------------------------------

#[test]
fn the_clean_case_evaluates_every_rule_clean() {
    let floor = Case::new().run();
    let record = floor.record();
    assert_eq!(record.verdict, Verdict::Clean);
    let names: Vec<&str> = record.rules.iter().map(|r| r.rule.as_str()).collect();
    assert_eq!(names, RULES);
    for name in RULES {
        assert_clean(&floor, name);
    }
    assert!(record.not_evaluated.is_empty());
    assert!(record.evidence.is_empty());
    assert_eq!(record.mode.name(), "judged");
    assert_eq!(record.merge_base.0, MERGE);
    assert_eq!(record.facts.checks.len(), 1);
    assert_eq!(floor.outcome(), Ok(mintswarm_rules::exit::Verdict::Clean));
    assert!(floor.warnings().is_empty());
}

#[test]
fn the_text_round_trips_into_the_record() {
    let mut case = Case::new();
    set(&mut case, "/checks/0/conclusion", Value::Null);
    let floor = case.run();
    let text = floor.text();
    assert!(text.ends_with("}\n"));
    let parsed: LandingFloorRecord = serde_json::from_str(&text).expect("the text is the record");
    assert_eq!(&parsed, floor.record());
    let keys: Vec<String> = serde_json::from_str::<serde_json::Map<String, Value>>(&text)
        .expect("an object")
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        keys.len(),
        14,
        "tool, version, plan, facts, components, base, head, merge_base, config, mode, verdict, \
         rules, not_evaluated and evidence"
    );
    assert!(text.starts_with("{\n  \"tool\": \"mintswarm-landing-floor\",\n  \"version\": 3,\n"));
}

// --- footprint ------------------------------------------------------------

#[test]
fn a_footprint_hit_skips_exactly_the_diff_rules() {
    let mut case = Case::new();
    case.plan = "# Plan\n\n## Steps\n1. Change it.\n".into();
    case.diff.push(entry("undeclared.txt", None));
    let floor = case.run();
    assert_hit(&floor, "footprint");
    assert_eq!(
        reasons(&floor, "footprint"),
        ["the plan's frontmatter is not usable"]
    );
    assert_eq!(floor.record().not_evaluated, DIFF_RULES);
    assert!(floor.record().evidence.is_empty());
    let names: Vec<&str> = floor
        .record()
        .rules
        .iter()
        .map(|r| r.rule.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "footprint",
            "require-human-paths",
            "require-human-components",
            "protected",
            "checks",
            "review",
            "steers",
            "review-requests"
        ]
    );
}

#[test]
fn a_usable_footprint_is_clean() {
    let floor = Case::new().run();
    assert_clean(&floor, "footprint");
}

// --- undeclared files -----------------------------------------------------

#[test]
fn a_changed_path_outside_the_footprint_is_a_hit() {
    let mut case = Case::new();
    case.diff
        .push(entry("crates/core/src/extra.rs", Some((1, 0))));
    let floor = case.run();
    assert_hit(&floor, "undeclared-files");
    assert_eq!(
        reasons(&floor, "undeclared-files"),
        [
            "crates/core/src/extra.rs is changed but is neither in files nor a new dependency's manifest"
        ]
    );
}

#[test]
fn a_new_dependency_manifest_is_declared() {
    let mut case = Case::new().footprint(json!({
        "new_dependencies": [{ "name": "x", "manifest": "crates/core/Cargo.toml" }]
    }));
    case.diff
        .push(entry("crates/core/Cargo.toml", Some((1, 0))));
    let floor = case.run();
    assert_clean(&floor, "undeclared-files");
}

#[test]
fn an_added_path_outside_new_files_is_a_hit() {
    let new = "crates/core/src/new.rs";
    let mut case = Case::new().footprint(json!({ "files": [LIB, new] }));
    case.diff.push(added(new, (3, 0)));
    case.added.push(new.into());
    let floor = case.run();
    assert_clean(&floor, "undeclared-files");
    assert_hit(&floor, "undeclared-new-files");
    assert_eq!(
        reasons(&floor, "undeclared-new-files"),
        ["crates/core/src/new.rs is added but is not in new_files"]
    );
}

#[test]
fn an_added_path_in_new_files_is_clean() {
    let new = "crates/core/src/new.rs";
    let mut case = Case::new().footprint(json!({ "files": [LIB, new], "new_files": [new] }));
    case.diff.push(added(new, (3, 0)));
    case.added.push(new.into());
    let floor = case.run();
    assert_clean(&floor, "undeclared-new-files");
    assert_eq!(floor.record().verdict, Verdict::Clean);
}

// --- size -------------------------------------------------------------------

fn size_reasons(case: &Case) -> Vec<String> {
    let floor = case.run();
    assert_hit(&floor, "size");
    reasons(&floor, "size")
}

#[test]
fn a_binary_old_side_is_unmeasurable() {
    let mut case = Case::new();
    case.probes.insert(BLOB_A.into(), b"GIF89a\0\0".to_vec());
    assert_eq!(
        size_reasons(&case),
        [format!("{LIB} is binary or otherwise unmeasurable")]
    );
}

#[test]
fn a_binary_new_side_is_unmeasurable() {
    let mut case = Case::new();
    case.probes.insert(BLOB_B.into(), b"\x89PNG\0".to_vec());
    assert_eq!(
        size_reasons(&case),
        [format!("{LIB} is binary or otherwise unmeasurable")]
    );
}

#[test]
fn a_gitlink_is_unmeasurable() {
    let mut case = Case::new();
    case.diff[0].new_mode = "160000".into();
    case.diff[0].new_blob = OLD.into();
    assert_eq!(
        size_reasons(&case),
        [format!(
            "{LIB} is a submodule (gitlink), whose change is not measured in lines"
        )]
    );
}

#[test]
fn counts_without_numbers_are_unmeasurable_even_for_text() {
    let mut case = Case::new();
    case.diff[0].counts = None;
    assert_eq!(
        size_reasons(&case),
        [format!("{LIB} is binary or otherwise unmeasurable")]
    );
}

#[test]
fn text_entries_are_measurable() {
    let floor = Case::new().run();
    assert_clean(&floor, "size");
}

// --- evidence -----------------------------------------------------------------

#[test]
fn overruns_are_evidence_never_a_hit() {
    let tests = "crates/core/tests/t.rs";
    let mut case = Case::new().footprint(json!({ "files": [LIB, tests] }));
    case.diff = vec![entry(LIB, Some((60, 33))), entry(tests, Some((23, 0)))];
    let floor = case.run();
    assert_eq!(floor.record().verdict, Verdict::Clean);
    assert_eq!(
        floor.record().evidence,
        [
            "the diff counts 116 lines, over the limit of 115 (estimated_lines 100 × lines_factor 1.15)",
            "the diff counts 93 production lines, over the limit of 92 (production_lines 80 × lines_factor 1.15)",
        ]
    );
}

#[test]
fn the_limit_is_exact_at_the_boundary() {
    let mut case = Case::new().footprint(json!({ "production_lines": 100 }));
    case.diff = vec![entry(LIB, Some((100, 15)))];
    assert!(case.run().record().evidence.is_empty());
    case.diff = vec![entry(LIB, Some((100, 16)))];
    assert_eq!(
        case.run().record().evidence,
        [
            "the diff counts 116 lines, over the limit of 115 (estimated_lines 100 × lines_factor 1.15)"
        ]
    );
}

#[test]
fn an_unmeasurable_entry_is_left_out_of_the_sums() {
    let mut case = Case::new();
    case.diff = vec![entry(LIB, Some((500, 0)))];
    case.probes.insert(BLOB_B.into(), b"\0binary".to_vec());
    let floor = case.run();
    assert_hit(&floor, "size");
    assert!(floor.record().evidence.is_empty());
}

/// The production lines the floor counted, read from its evidence under a footprint whose
/// `production_lines` is 0 (so any production line is an overrun); 0 when there is none.
fn production(case: Case) -> u64 {
    let floor = case
        .footprint(json!({ "estimated_lines": 1000, "production_lines": 0 }))
        .run();
    floor
        .record()
        .evidence
        .iter()
        .find_map(|line| {
            line.strip_prefix("the diff counts ")?
                .strip_suffix(" production lines, over the limit of 0 (production_lines 0 × lines_factor 1.15)")?
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

#[test]
fn comment_only_lines_are_not_production_lines() {
    let old = "fn a() {}\n// old comment\nlet x = 1; // trailing\n\nfn z() {}\n";
    let new = "fn a() {}\n// new comment\n    /// doc\nlet y = 2; // trailing\n\n\nfn z() {}\n";
    // Deleted: a comment, a code line with a trailing comment and a blank line; added: two
    // comments, a code line with a trailing comment and two blank lines.
    let case = Case::new().edit(LIB, Some(old), new, vec![hunk(2, 3, 2, 5)]);
    assert_eq!(production(case), 5);
}

#[test]
fn block_comment_lines_are_not_production_lines() {
    let old = "/**\n * one\n * two\n * three\n * four\n */\nfn a() {}\n";
    let new = "/**\n * one\n * two\n * changed\n * more\n * four\n */\nfn b() {}\n";
    // The first hunk lies inside the block, whose opener is outside it.
    let case = Case::new().edit(
        LIB,
        Some(old),
        new,
        vec![hunk(4, 1, 4, 2), hunk(7, 1, 8, 1)],
    );
    assert_eq!(production(case), 2);
}

#[test]
fn hunk_edges_map_to_the_right_lines() {
    let start = Case::new().edit(
        LIB,
        Some("fn a() {}\n"),
        "// c\nfn x() {}\nfn a() {}\n",
        vec![hunk(0, 0, 1, 2)],
    );
    assert_eq!(production(start), 1);
    let deletion = Case::new().edit(
        LIB,
        Some("fn a() {}\n// c\nfn b() {}\n"),
        "fn a() {}\n",
        vec![hunk(2, 2, 1, 0)],
    );
    assert_eq!(production(deletion), 1);
    let last = Case::new().edit(
        LIB,
        Some("fn a() {}\n// old"),
        "fn a() {}\nfn b() {}",
        vec![hunk(2, 1, 2, 1)],
    );
    assert_eq!(production(last), 1);
    let added = Case::new()
        .edit(LIB, None, "// c\nfn a() {}\n", vec![hunk(0, 0, 1, 2)])
        .footprint(json!({ "new_files": [LIB] }));
    assert_eq!(production(added), 1);
}

#[test]
fn the_total_still_counts_comment_lines() {
    let old = "fn a() {}\n// old comment\nlet x = 1; // trailing\n\nfn z() {}\n";
    let new = "fn a() {}\n// new comment\n    /// doc\nlet y = 2; // trailing\n\n\nfn z() {}\n";
    let case = Case::new()
        .edit(LIB, Some(old), new, vec![hunk(2, 3, 2, 5)])
        .footprint(json!({ "estimated_lines": 1, "production_lines": 1 }));
    assert_eq!(
        case.run().record().evidence,
        ["the diff counts 8 lines, over the limit of 1 (estimated_lines 1 × lines_factor 1.15)"]
    );
}

#[test]
fn declared_production_lines_bound_the_comment_free_count() {
    let old = "fn a() {}\n";
    let at_limit = "fn a() {}\n// one\nfn b() {}\n// two\nfn c() {}\n// three\n";
    let case = |new: &str, added: u64| {
        let mut case = Case::new()
            .edit(LIB, Some(old), new, vec![hunk(1, 0, 2, added)])
            .footprint(json!({ "production_lines": 2 }));
        case.config = config("1", "judged");
        case
    };
    assert!(case(at_limit, 5).run().record().evidence.is_empty());
    let one_more_code = format!("{at_limit}fn d() {{}}\n");
    assert_eq!(
        case(&one_more_code, 6).run().record().evidence,
        [
            "the diff counts 3 production lines, over the limit of 2 (production_lines 2 × lines_factor 1)"
        ]
    );
    let one_more_comment = format!("{at_limit}// four\n");
    assert!(
        case(&one_more_comment, 6)
            .run()
            .record()
            .evidence
            .is_empty()
    );
}

#[test]
fn only_regular_file_sides_are_read_for_comments() {
    let mut case = Case::new().edit(LIB, Some("fn a() {}\n"), "// c\n", vec![hunk(1, 1, 1, 1)]);
    case.diff[0].new_mode = "120000".into();
    assert_eq!(production(case), 2);
}

#[test]
fn no_hunks_count_in_full() {
    let mut case = Case::new().edit(
        LIB,
        Some("fn a() {}\n"),
        "fn a() {}\n// c\n// d\n",
        vec![hunk(1, 0, 2, 2)],
    );
    case.diff[0].hunks = None;
    assert_eq!(production(case), 2);
}

#[test]
fn a_whole_float_factor_reads_as_an_integer() {
    // yq writes a whole float below 1e21 as an integer, and the config loader reads it so.
    let mut case = Case::new().footprint(json!({ "estimated_lines": 3, "production_lines": 3 }));
    case.config = config("1e16", "judged");
    case.diff = vec![entry(LIB, Some((30_000_000_000_000_001, 0)))];
    assert_eq!(
        case.run().record().evidence,
        [
            "the diff counts 30000000000000001 lines, over the limit of 30000000000000000 \
          (estimated_lines 3 × lines_factor 10000000000000000)"
        ]
    );
}

#[test]
fn a_factor_in_exponent_form_saturates_instead_of_wrapping() {
    let mut case = Case::new().footprint(json!({ "estimated_lines": 1, "production_lines": 1 }));
    case.config = config("1.5e21", "judged");
    case.diff = vec![entry(LIB, Some((u64::MAX / 2, u64::MAX / 2)))];
    assert!(case.run().record().evidence.is_empty());
}

#[test]
fn line_limits_are_exact_decimals() {
    assert_eq!(Factor::Float(1.15).limit(100), 115);
    assert_eq!(Factor::Float(2.3).limit(100), 230);
    assert_eq!(Factor::Float(1.5).limit(81), 121);
    assert_eq!(Factor::Float(1e16).limit(3), 30_000_000_000_000_000);
    assert_eq!(Factor::Float(1.5e21).limit(1), u64::MAX);
    assert_eq!(Factor::Integer(2).limit(u64::MAX), u64::MAX);
    assert_eq!(Factor::Float(1e16).text(), "1e+16");
    assert_eq!(Factor::Float(2.0).text(), "2.0");
    assert_eq!(Factor::Integer(2).text(), "2");
}

#[test]
fn an_integer_factor_prints_as_written() {
    let mut case = Case::new().footprint(json!({ "estimated_lines": 10, "production_lines": 10 }));
    case.config = config("2", "judged");
    case.diff = vec![entry(LIB, Some((21, 0)))];
    assert_eq!(
        case.run().record().evidence,
        ["the diff counts 21 lines, over the limit of 20 (estimated_lines 10 × lines_factor 2)"]
    );
    case.config = config("1.5", "judged");
    case.diff = vec![entry(LIB, Some((16, 0)))];
    assert_eq!(
        case.run().record().evidence,
        ["the diff counts 16 lines, over the limit of 15 (estimated_lines 10 × lines_factor 1.5)"]
    );
}

// --- require-human-paths --------------------------------------------------------

#[test]
fn an_uncovered_require_human_path_is_a_hit() {
    let secret = "secrets/key.txt";
    let mut case = Case::new().footprint(json!({ "files": [LIB, secret] }));
    case.diff.push(entry(secret, Some((1, 0))));
    case.facts
        .as_object_mut()
        .expect("object")
        .remove("approval");
    let floor = case.run();
    assert_hit(&floor, "require-human-paths");
    assert_eq!(
        reasons(&floor, "require-human-paths"),
        [
            "secrets/key.txt matches require_human.paths secrets/**",
            "the plan was not approved by a human (no approval is recorded), so the footprint \
             covers none of these paths",
        ]
    );
}

#[test]
fn a_require_human_path_an_approved_footprint_declares_is_covered() {
    let secret = "Secrets/key.txt";
    let mut case = Case::new().footprint(json!({ "files": [LIB, secret] }));
    case.diff.push(entry(secret, Some((1, 0))));
    let floor = case.run();
    assert_clean(&floor, "require-human-paths");
    assert_eq!(floor.record().verdict, Verdict::Clean);
}

// --- require-human-components ---------------------------------------------------

#[test]
fn an_issue_component_that_requires_a_human_is_a_hit_without_approval() {
    let mut case = Case::new();
    case.components = vec!["core".into(), "web".into()];
    set(&mut case, "/approval/approver", json!("bee[bot]"));
    let floor = case.run();
    assert_hit(&floor, "require-human-components");
    assert_eq!(
        reasons(&floor, "require-human-components"),
        [
            "the issue's component web is in require_human.components",
            "the plan was not approved by a human (the approver bee[bot] is a bot), so the \
             footprint covers none of these paths",
        ]
    );
}

#[test]
fn an_uncovered_path_in_a_component_that_requires_a_human_is_a_hit() {
    let mut case = Case::new();
    case.diff.push(entry("web/app.ts", Some((1, 0))));
    let floor = case.run();
    assert_eq!(
        reasons(&floor, "require-human-components"),
        ["web/app.ts is in component web (web/**), which requires a human"]
    );
}

#[test]
fn a_component_whose_paths_are_all_covered_is_clean() {
    let web = "web/app.ts";
    let mut case = Case::new().footprint(json!({ "files": [LIB, web] }));
    case.components = vec!["core".into(), "web".into()];
    case.diff.push(entry(web, Some((1, 0))));
    let floor = case.run();
    assert_clean(&floor, "require-human-components");
}

// --- protected ------------------------------------------------------------------

fn protected(path: &str) -> Vec<String> {
    let mut case = Case::new();
    case.diff.push(entry(path, Some((1, 0))));
    let floor = case.run();
    assert_hit(&floor, "protected");
    reasons(&floor, "protected")
}

#[test]
fn the_config_is_protected() {
    assert_eq!(
        protected(".mintswarm/config.yaml"),
        [".mintswarm/config.yaml holds the gates and the landing policy"]
    );
}

#[test]
fn the_config_source_path_is_the_protected_config() {
    let elsewhere = "factory/config.yaml";
    let moved = |path: &str| {
        let mut case = Case::new();
        case.config_path = elsewhere.to_owned();
        case.diff.push(entry(path, Some((1, 0))));
        case
    };

    let floor = moved(elsewhere).run();
    assert_eq!(floor.record().config, elsewhere);
    assert_hit(&floor, "protected");
    assert_eq!(
        reasons(&floor, "protected"),
        ["factory/config.yaml holds the gates and the landing policy"]
    );
    assert_clean(&moved(&config_path()).run(), "protected");

    let declared = moved(elsewhere).footprint(json!({ "files": [LIB, elsewhere] }));
    assert_eq!(
        reasons(&declared.run(), "protected"),
        [
            "factory/config.yaml holds the gates and the landing policy",
            "factory/config.yaml is declared, but no gate_changes entry starts with \
             'factory/config.yaml:'",
        ]
    );
}

#[test]
fn a_codeowners_location_is_protected() {
    assert_eq!(
        protected("docs/CODEOWNERS"),
        ["docs/CODEOWNERS is a CODEOWNERS location"]
    );
}

#[test]
fn a_gate_word_is_protected() {
    assert_eq!(
        protected("scripts/lint.sh"),
        ["scripts/lint.sh is named by gate lint"]
    );
}

#[test]
fn the_workflows_tree_is_protected() {
    assert_eq!(
        protected(".GitHub/workflows/ci.yml"),
        [".GitHub/workflows/ci.yml is under .github/workflows/ (.github/workflows/**)"]
    );
    assert_eq!(
        protected(".github/workflows"),
        [".github/workflows is the protected directory itself, changed as a single entry"]
    );
}

#[test]
fn a_directory_above_a_target_is_protected() {
    assert_eq!(
        protected("scripts"),
        [
            "scripts is a single entry standing in for a directory above the protected scripts/lint.sh"
        ]
    );
    assert_eq!(
        protected(".mintswarm"),
        [
            ".mintswarm is a single entry standing in for a directory above the protected .mintswarm/config.yaml"
        ]
    );
}

#[test]
fn an_ordinary_path_is_not_protected() {
    let floor = Case::new().run();
    assert_clean(&floor, "protected");
}

// --- coverage ---------------------------------------------------------------------

#[test]
fn a_declared_gate_path_needs_its_gate_changes_entry() {
    let path = ".mintswarm/config.yaml";
    let mut case = Case::new().footprint(json!({ "files": [LIB, path] }));
    case.diff.push(entry(path, Some((1, 0))));
    let floor = case.run();
    assert_eq!(
        reasons(&floor, "protected"),
        [
            ".mintswarm/config.yaml holds the gates and the landing policy",
            ".mintswarm/config.yaml is declared, but no gate_changes entry starts with \
             '.mintswarm/config.yaml:'",
        ]
    );

    let mut case = Case::new().footprint(json!({
        "files": [LIB, path],
        "gate_changes": ["  .MINTSWARM/config.yaml: tighten the landing floor"]
    }));
    case.diff.push(entry(path, Some((1, 0))));
    let floor = case.run();
    assert_clean(&floor, "protected");
    assert_eq!(floor.record().verdict, Verdict::Clean);
}

#[test]
fn a_decision_for_another_plan_covers_nothing() {
    let path = "secrets/a";
    let mut case = Case::new().footprint(json!({ "files": [LIB, path] }));
    case.diff.push(entry(path, Some((1, 0))));
    set(
        &mut case,
        "/approval/decision/record/subject/plan/sha256",
        json!("f".repeat(64)),
    );
    let floor = case.run();
    let reasons = reasons(&floor, "require-human-paths");
    assert_eq!(
        reasons.last().map(String::as_str),
        Some(
            format!(
                "the plan was not approved by a human (the decision record is for plan sha256 {}, \
                 not this plan's {}), so the footprint covers none of these paths",
                "f".repeat(64),
                digest(case.plan.as_bytes())
            )
            .as_str()
        )
    );
}

#[test]
fn an_auto_decision_is_no_human_approval() {
    let path = "secrets/a";
    let mut case = Case::new().footprint(json!({ "files": [LIB, path] }));
    case.diff.push(entry(path, Some((1, 0))));
    set(
        &mut case,
        "/approval/decision/record/decision",
        json!("auto"),
    );
    let floor = case.run();
    assert!(
        reasons(&floor, "require-human-paths")
            .last()
            .is_some_and(|r| r.contains("(the plan's decision was auto)"))
    );
    set(&mut case, "/approval/decision/record/tool", json!(null));
    let floor = case.run();
    assert!(
        reasons(&floor, "require-human-paths")
            .last()
            .is_some_and(|r| r.contains(
                "(the decision record's tool is null, not 'mintswarm-approval-decision')"
            ))
    );
}

// --- checks -----------------------------------------------------------------------

#[test]
fn a_failed_check_is_a_hit() {
    let mut case = Case::new();
    set(&mut case, "/checks/0/conclusion", json!("failure"));
    let floor = case.run();
    assert_hit(&floor, "checks");
    assert_eq!(
        reasons(&floor, "checks"),
        ["check rust-test (check-run, app github-actions) has conclusion 'failure', not 'success'"]
    );
}

#[test]
fn a_check_not_completed_is_a_hit() {
    let mut case = Case::new();
    set(&mut case, "/checks/0/conclusion", Value::Null);
    set(&mut case, "/checks/0/app", Value::Null);
    set(&mut case, "/checks/0/source", json!("status"));
    let floor = case.run();
    assert_eq!(
        reasons(&floor, "checks"),
        ["check rust-test (status, app none) is not completed"]
    );
}

#[test]
fn an_unknown_conclusion_is_a_hit_not_unusable() {
    let mut case = Case::new();
    set(&mut case, "/checks/0/conclusion", json!("neutral"));
    let floor = case.run();
    assert_hit(&floor, "checks");
    assert_eq!(
        reasons(&floor, "checks"),
        ["check rust-test (check-run, app github-actions) has conclusion 'neutral', not 'success'"]
    );
}

#[test]
fn no_checks_with_workflows_at_the_base_is_a_hit() {
    let mut case = Case::new();
    set(&mut case, "/checks", json!([]));
    case.base_root.push(tree(".GitHub"));
    case.base_github.insert(
        ".GitHub".into(),
        vec!["CODEOWNERS".into(), "Workflows".into()],
    );
    let floor = case.run();
    assert_hit(&floor, "checks");
    assert_eq!(
        reasons(&floor, "checks"),
        ["no check is reported on the head, but the base has .github/workflows"]
    );
}

#[test]
fn no_checks_without_workflows_is_clean() {
    let mut case = Case::new();
    set(&mut case, "/checks", json!([]));
    case.base_root.push(tree(".github"));
    case.base_github
        .insert(".github".into(), vec!["CODEOWNERS".into()]);
    let floor = case.run();
    assert_clean(&floor, "checks");
}

// --- review -----------------------------------------------------------------------

#[test]
fn no_review_round_is_a_hit() {
    let mut case = Case::new();
    set(&mut case, "/review_rounds", json!([]));
    let floor = case.run();
    assert_hit(&floor, "review");
    assert_eq!(reasons(&floor, "review"), ["there is no review round"]);
}

#[test]
fn an_unknown_review_verdict_is_a_hit_not_unusable() {
    let mut case = Case::new();
    set(&mut case, "/review_rounds/0/verdict", json!("approved"));
    let floor = case.run();
    assert_hit(&floor, "review");
    assert_eq!(
        reasons(&floor, "review"),
        ["the last review round, 1, has verdict 'approved', not 'pass'"]
    );
}

#[test]
fn a_last_round_at_another_commit_is_a_hit() {
    let mut case = Case::new();
    set(
        &mut case,
        "/review_rounds",
        json!([{ "round": 3, "commit": OLD, "current": false, "verdict": "pass" }]),
    );
    let floor = case.run();
    assert_eq!(
        reasons(&floor, "review"),
        [format!(
            "the last review round, 3, judged commit {OLD}, not the head {HEAD}"
        )]
    );
}

#[test]
fn a_passing_round_at_the_head_is_clean() {
    let mut case = Case::new();
    set(
        &mut case,
        "/review_rounds",
        json!([
            { "round": 1, "commit": OLD, "current": false, "verdict": "changes_required" },
            { "round": 2, "commit": HEAD, "current": true, "verdict": "pass" }
        ]),
    );
    assert_clean(&case.run(), "review");
}

// --- steers and review requests ------------------------------------------------------

#[test]
fn a_steer_is_a_hit() {
    let mut case = Case::new();
    set(
        &mut case,
        "/steers",
        json!([{ "kind": "pr-comment", "author": "zmij", "time": "2026-12-01T10:00:00Z", "url": "https://example.test/c/1", "edited_at": null, "via": "account" }]),
    );
    let floor = case.run();
    assert_hit(&floor, "steers");
    assert_eq!(
        reasons(&floor, "steers"),
        ["pr-comment by zmij at 2026-12-01T10:00:00Z is a steer: https://example.test/c/1"]
    );
}

#[test]
fn no_steer_is_clean() {
    assert_clean(&Case::new().run(), "steers");
}

#[test]
fn a_pending_re_requested_review_is_a_hit() {
    let mut case = Case::new();
    set(&mut case, "/review_requests", json!(["octo"]));
    let floor = case.run();
    assert_hit(&floor, "review-requests");
    assert_eq!(
        reasons(&floor, "review-requests"),
        ["review re-requested from octo is pending; their earlier review is not current"]
    );
}

#[test]
fn no_review_request_is_clean() {
    assert_clean(&Case::new().run(), "review-requests");
}

// --- unusable facts -------------------------------------------------------------------

/// The problem a case gives, checked to quote nothing planted in the facts.
fn facts_problem(mut case: Case) -> String {
    set(
        &mut case,
        "/steers",
        json!([{ "kind": MARKER, "author": MARKER, "time": MARKER, "url": MARKER }]),
    );
    let message = case.unusable();
    assert!(!message.contains(MARKER), "{message}");
    message
}

#[test]
fn a_wrong_tool_is_unusable() {
    let mut case = Case::new();
    set(&mut case, "/tool", json!(MARKER));
    assert_eq!(
        facts_problem(case),
        "facts: tool must be 'mintswarm-landing-facts'"
    );
}

#[test]
fn a_wrong_version_is_unusable() {
    for version in [json!(2), json!(true), json!(3.0), json!(MARKER)] {
        let mut case = Case::new();
        set(&mut case, "/version", version);
        assert_eq!(facts_problem(case), "facts: version must be the integer 3");
    }
}

#[test]
fn a_mismatched_head_or_base_is_unusable() {
    let mut case = Case::new();
    set(&mut case, "/head", json!(OLD));
    let message = facts_problem(case);
    assert_eq!(
        message,
        format!("facts: head is not the floor's head {HEAD}")
    );
    assert!(!message.contains(OLD));

    let mut case = Case::new();
    set(&mut case, "/base", json!(OLD));
    let message = facts_problem(case);
    assert_eq!(
        message,
        format!("facts: base is not the floor's base {BASE}")
    );
    assert!(!message.contains(OLD));

    let mut case = Case::new();
    set(&mut case, "/head", json!(MARKER));
    assert_eq!(
        facts_problem(case),
        "facts: head must be a full commit hash"
    );
}

#[test]
fn rounds_that_do_not_increase_are_unusable() {
    let mut case = Case::new();
    set(
        &mut case,
        "/review_rounds",
        json!([
            { "round": 2, "commit": OLD, "current": false, "verdict": MARKER },
            { "round": 2, "commit": HEAD, "current": true, "verdict": "pass" }
        ]),
    );
    assert_eq!(
        facts_problem(case),
        "facts: review_rounds round numbers must be positive and strictly increasing"
    );
}

#[test]
fn a_round_numbered_zero_is_unusable() {
    let mut case = Case::new();
    set(&mut case, "/review_rounds/0/round", json!(0));
    assert_eq!(
        facts_problem(case),
        "facts: review_rounds round numbers must be positive and strictly increasing"
    );
}

#[test]
fn a_current_that_disagrees_with_the_commit_is_unusable() {
    let mut case = Case::new();
    set(
        &mut case,
        "/review_rounds",
        json!([{ "round": 1, "commit": OLD, "current": true, "verdict": MARKER }]),
    );
    let message = facts_problem(case);
    assert_eq!(
        message,
        format!(
            "facts: review_rounds[0].current disagrees with its commit, which is not the head {HEAD}"
        )
    );
    assert!(!message.contains(OLD));
}

#[test]
fn an_earlier_list_problem_wins_over_a_later_one() {
    let round = |n: u64| json!({ "round": n, "commit": OLD, "current": false, "verdict": "passed", "failed_tests": [], "reason": null });
    let mut case = Case::new();
    set(&mut case, "/gate_rounds", json!([round(2), round(2)]));
    set(&mut case, "/review_rounds/0/round", json!(MARKER));
    assert_eq!(
        facts_problem(case),
        "facts: gate_rounds round numbers must be positive and strictly increasing"
    );
}

#[test]
fn a_field_of_the_wrong_type_is_named_by_its_path() {
    let mut case = Case::new();
    set(&mut case, "/review_rounds/0/round", json!(true));
    assert_eq!(
        facts_problem(case),
        "facts: review_rounds[0].round must be an integer"
    );
    let mut case = Case::new();
    set(&mut case, "/review_requests", json!(["octo", 7]));
    assert_eq!(
        facts_problem(case),
        "facts: review_requests[1] must be a string"
    );
    let mut case = Case::new();
    case.facts
        .as_object_mut()
        .expect("object")
        .remove("gate_rounds");
    assert_eq!(facts_problem(case), "facts: gate_rounds is missing");
}

#[test]
fn an_unknown_check_source_is_unusable() {
    let mut case = Case::new();
    set(&mut case, "/checks/0/source", json!(MARKER));
    assert_eq!(
        facts_problem(case),
        "facts: checks[0].source must be 'check-run' or 'status'"
    );
}

#[test]
fn facts_that_are_not_strict_json_are_unusable_without_the_key() {
    let mut case = Case::new();
    case.facts_text = Some(format!("{{\"{MARKER}\": 1, \"{MARKER}\": 2}}"));
    let message = case.unusable();
    assert!(
        message
            .starts_with("facts: the file is not strict JSON: a duplicate key at line 1 column "),
        "{message}"
    );
    assert!(!message.contains(MARKER));

    case.facts_text = Some("[1, NaN]".into());
    let message = case.unusable();
    assert!(message.starts_with("facts: the file is not strict JSON: a constant that is not JSON"));
    assert!(!message.contains("NaN"));

    case.facts_text = Some("[]".into());
    assert_eq!(case.unusable(), "facts: the file is not a JSON object");
}

// --- other unusable input -----------------------------------------------------------

#[test]
fn a_broken_binding_is_unusable() {
    let case = Case::new();
    let mut bundle = case.bundle();
    bundle.facts.bytes.push(b' ');
    let error: Unusable = landing_floor::floor(&bundle).map(|_| ()).unwrap_err();
    assert_eq!(
        error.message(),
        format!(
            "the facts facts.json does not match its sha256 binding {}",
            bundle.facts.sha256
        )
    );
}

#[test]
fn landing_mode_human_is_unusable() {
    let mut case = Case::new();
    case.config = config("1.15", "human");
    assert_eq!(case.unusable(), HUMAN_REFUSED);
}

#[test]
fn a_head_the_base_contains_is_unusable() {
    let mut case = Case::new();
    case.merge_base = HEAD.into();
    assert_eq!(
        case.unusable(),
        format!(
            "head {HEAD} is already in the history of base {BASE}: there is no change to judge"
        )
    );
}

#[test]
fn a_missing_probe_is_unusable() {
    let mut case = Case::new();
    case.probes.remove(BLOB_B);
    assert_eq!(
        case.unusable(),
        format!("the bundle holds no probe for blob {BLOB_B}")
    );
}

#[test]
fn a_missing_github_listing_is_unusable() {
    let mut case = Case::new();
    case.base_root.push(tree(".github"));
    assert_eq!(
        case.unusable(),
        "the bundle does not list the base's .github tree"
    );
}

#[test]
fn an_inconsistent_diff_is_unusable() {
    let mut case = Case::new();
    case.diff.push(entry(LIB, Some((1, 1))));
    assert_eq!(case.unusable(), "the diff names a path twice");
    let mut case = Case::new();
    case.added.push("elsewhere.rs".into());
    assert_eq!(
        case.unusable(),
        "the diff's added paths are not all among its changed paths"
    );
}

#[test]
fn content_blobs_are_the_regular_files_of_production_entries() {
    let tests = "crates/core/tests/t.rs";
    let diff = vec![
        entry(LIB, Some((1, 1))),
        added("crates/core/src/new.rs", (3, 0)),
        DiffEntry {
            old_blob: OLD.into(),
            new_blob: "3333333333333333333333333333333333333333".into(),
            ..entry(tests, Some((1, 1)))
        },
        DiffEntry {
            old_mode: "120000".into(),
            old_blob: "4444444444444444444444444444444444444444".into(),
            new_mode: "100755".into(),
            new_blob: "5555555555555555555555555555555555555555".into(),
            ..entry("crates/core/run.sh", Some((1, 1)))
        },
        DiffEntry {
            new_mode: "160000".into(),
            new_blob: "6666666666666666666666666666666666666666".into(),
            old_blob: "7777777777777777777777777777777777777777".into(),
            ..entry("vendor/sub", None)
        },
    ];
    let expected: BTreeSet<String> = [
        BLOB_A,
        BLOB_B,
        "5555555555555555555555555555555555555555",
        "7777777777777777777777777777777777777777",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(content_blobs(&diff, &["**/tests/**"]), expected);
}

#[test]
fn bound_contents_and_consistent_hunks_are_usable() {
    let case = Case::new().edit(LIB, Some("a\nb\n"), "a\nc\n", vec![hunk(2, 1, 2, 1)]);
    case.run();
    let mut case = Case::new();
    case.contents.insert(git_id(b"x", true), b"x".to_vec());
    case.run();
}

#[test]
fn content_that_does_not_hash_to_its_id_is_unusable() {
    let mut case = Case::new();
    case.contents.insert(BLOB_A.into(), b"fn a() {}\n".to_vec());
    assert_eq!(
        case.unusable(),
        format!("the bundle's content for blob {BLOB_A} does not hash to its id")
    );
    let wide = git_id(b"x", true);
    let mut case = Case::new();
    case.contents.insert(wide.clone(), b"y".to_vec());
    assert_eq!(
        case.unusable(),
        format!("the bundle's content for blob {wide} does not hash to its id")
    );
}

#[test]
fn hunks_on_an_entry_numstat_does_not_measure_are_unusable() {
    let mut case = Case::new();
    case.diff[0].counts = None;
    case.diff[0].hunks = Some(vec![hunk(1, 1, 1, 1)]);
    assert_eq!(
        case.unusable(),
        format!("the diff gives hunks for {LIB}, which numstat does not measure")
    );
}

#[test]
fn hunks_that_disagree_with_numstat_are_measured_by_hunks() {
    // Git's numstat and its zero-context hunks can disagree either way for the same path.
    for counts in [(82, 74), (0, 1)] {
        let case = |estimated: u64| {
            let mut case = Case::new()
                .edit(LIB, Some("a\nb\n"), "a\nc\n", vec![hunk(2, 1, 2, 1)])
                .footprint(json!({ "estimated_lines": estimated, "production_lines": estimated }));
            case.diff[0].counts = Some(counts);
            case
        };
        assert_eq!(
            case(1).run().record().evidence,
            [
                "the diff counts 2 lines, over the limit of 1 (estimated_lines 1 × lines_factor 1.15)"
            ]
        );
        assert!(case(2).run().record().evidence.is_empty());
    }
}

#[test]
fn hunks_without_their_contents_are_unusable() {
    let mut case = Case::new().edit(LIB, Some("a\nb\n"), "a\nc\n", vec![hunk(2, 1, 2, 1)]);
    let old = case.diff[0].old_blob.clone();
    case.contents.remove(&old);
    assert_eq!(
        case.unusable(),
        format!("the bundle holds no content for blob {old} of {LIB}")
    );
}

#[test]
fn a_hunk_past_the_end_of_its_blob_is_unusable() {
    let case = Case::new().edit(LIB, Some("a\nb\n"), "a\nc\n", vec![hunk(2, 1, 3, 1)]);
    let new = case.diff[0].new_blob.clone();
    assert_eq!(
        case.unusable(),
        format!("a hunk of {LIB} runs past the end of blob {new}")
    );
    let case = Case::new().edit(LIB, Some("a\nb\n"), "a\nb\nc\n", vec![hunk(3, 0, 3, 1)]);
    let old = case.diff[0].old_blob.clone();
    assert_eq!(
        case.unusable(),
        format!("a hunk of {LIB} runs past the end of blob {old}")
    );
    Case::new()
        .edit(LIB, Some("a\nb\n"), "a\nb\nc\n", vec![hunk(2, 0, 3, 1)])
        .run();
}

#[test]
fn duplicated_or_overlapping_hunks_are_unusable() {
    let disorder = format!("the hunks of {LIB} are not in ascending order without overlap");
    // Twice the same added comment line: each hunk fits its blob, the order does not.
    let duplicated = Case::new().edit(
        LIB,
        Some("fn a() {}\n"),
        "// c\nfn x() {}\nfn a() {}\n",
        vec![hunk(0, 0, 1, 1), hunk(0, 0, 1, 1)],
    );
    assert_eq!(duplicated.unusable(), disorder);
    let overlapping = Case::new().edit(
        LIB,
        Some("a\nb\nc\n"),
        "x\ny\nz\n",
        vec![hunk(1, 2, 1, 2), hunk(2, 1, 3, 1)],
    );
    assert_eq!(overlapping.unusable(), disorder);
    let descending = Case::new().edit(
        LIB,
        Some("a\nb\nc\n"),
        "x\nb\nz\n",
        vec![hunk(3, 1, 3, 1), hunk(1, 1, 1, 1)],
    );
    assert_eq!(descending.unusable(), disorder);
    let empty = Case::new().edit(
        LIB,
        Some("a\nb\n"),
        "a\nc\n",
        vec![hunk(1, 0, 1, 0), hunk(2, 1, 2, 1)],
    );
    assert_eq!(empty.unusable(), disorder);
}

#[test]
fn misplaced_hunks_are_unusable() {
    let mismatch = format!("the hunks of {LIB} do not turn its old blob into its new blob");
    // The change is to line 3, but the hunk points at the unchanged comment on line 2.
    let misplaced = Case::new().edit(
        LIB,
        Some("fn a() {}\n// c\nfn b() {}\n"),
        "fn a() {}\n// c\nfn x() {}\n",
        vec![hunk(2, 1, 2, 1)],
    );
    assert_eq!(misplaced.unusable(), mismatch);
    // Unequal numbers of unchanged lines before the hunk.
    let shifted = Case::new().edit(LIB, Some("a\nb\nc\n"), "a\nb\nx\n", vec![hunk(3, 1, 2, 1)]);
    assert_eq!(shifted.unusable(), mismatch);
    // A missing final newline is a change git puts in a hunk.
    let newline = Case::new().edit(LIB, Some("a\nb"), "a\nb\nc\n", vec![hunk(2, 0, 3, 1)]);
    assert_eq!(newline.unusable(), mismatch);
    Case::new()
        .edit(LIB, Some("a\nb"), "a\nb\nc\n", vec![hunk(2, 1, 2, 2)])
        .run();
}

#[test]
fn a_malformed_mode_or_blob_is_unusable() {
    let mut case = Case::new();
    case.diff[0].new_mode = MARKER.into();
    let message = case.unusable();
    assert_eq!(
        message,
        "the diff has an entry whose mode is not six octal digits"
    );
    assert!(!message.contains(MARKER));
    let mut case = Case::new();
    case.diff[0].old_mode = "100648".into();
    assert_eq!(
        case.unusable(),
        "the diff has an entry whose mode is not six octal digits"
    );
    for blob in [MARKER.to_owned(), "A".repeat(40), BLOB_A[..39].to_owned()] {
        let mut case = Case::new();
        case.diff[0].old_blob = blob.clone();
        let message = case.unusable();
        assert_eq!(
            message,
            "the diff has an entry whose blob is not a full lowercase hex id"
        );
        assert!(!message.contains(&blob));
    }
}

#[test]
fn a_plan_that_is_not_utf8_is_unusable() {
    let case = Case::new();
    let mut bundle = case.bundle();
    bundle.plan = Item::new("plan.md", vec![b'#', 0xff]);
    assert_eq!(
        landing_floor::floor(&bundle)
            .map(|_| ())
            .unwrap_err()
            .message(),
        "cannot read the plan plan.md: it is not UTF-8 at byte 1"
    );
}

#[test]
fn an_undefined_component_is_unusable() {
    let mut case = Case::new();
    case.components = vec!["nope".into()];
    assert_eq!(
        case.unusable(),
        "--components 'nope' is not a component in the config"
    );
}
