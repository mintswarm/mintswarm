//! The crate-graph half of the gate selection rule, on a curated `cargo metadata --no-deps`
//! capture: members, library flags and edges, the affected set with its order and reasons, and
//! the selection with its units, placeholders, N9, N11 and refusals. The capture's workspace:
//!
//! - `base`, a library with a dev dependency on `mid`, which closes a cycle;
//! - `mid`, a library with a normal dependency on `base`;
//! - `quiet`, a test-less library with a dev dependency on `base`;
//! - `tool`, a library with a build dependency on `base`;
//! - `xtask`, binary only, with a dependency on `mid`.
//!
//! Its `run_all` holds no `Cargo.toml`, so a root manifest change reaches the rule's own step.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use mintswarm_config::{CONFIG_FILE, Crates, DEFINITIONS_DIR, LIB_PACKAGES, PACKAGES, RunGate};
use mintswarm_rules::gate_select::{
    Base, Declarations, Error, Gate, Gates, Graph, Mode, Pass, Selection, Unit, load_at_merge_base,
    needs_graph, select_from,
};

/// The paths of the config's source documents: the one transitional `config.yaml`.
static SOURCES: LazyLock<Vec<String>> =
    LazyLock::new(|| vec![format!("{DEFINITIONS_DIR}/{CONFIG_FILE}")]);

const METADATA: &[u8] = include_bytes!("fixtures/gate_select/metadata.json");

const NOT_AFFECTED: &str = "not affected: no changed path or crate selects it";
const NO_LIBRARY: &str = "not affected: no affected crate has a library target";

fn graph() -> Graph {
    Graph::from_metadata(METADATA).expect("the capture is a member graph")
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// Each affected crate's name and reason.
fn affected(graph: &Graph, changed: &[&str], inputs: &[(&str, &[&str])]) -> Vec<(String, String)> {
    let mut changed = changed.to_vec();
    changed.sort_unstable();
    let inputs: BTreeMap<String, Vec<String>> = inputs
        .iter()
        .map(|(name, globs)| ((*name).to_owned(), strings(globs)))
        .collect();
    graph
        .affected(&changed, &inputs)
        .into_iter()
        .map(|crate_| (crate_.name, crate_.reason))
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(name, reason)| ((*name).to_owned(), (*reason).to_owned()))
        .collect()
}

// --- the graph --------------------------------------------------------------------------------

#[test]
fn members_library_flags_and_edges() {
    let graph = graph();
    let members: Vec<(&str, &str, bool, Vec<&str>)> = graph
        .members()
        .iter()
        .map(|member| {
            (
                member.name.as_str(),
                member.dir.as_str(),
                member.lib,
                member.dependencies.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        members,
        [
            ("base", "crates/base", true, vec!["mid"]),
            ("mid", "crates/mid", true, vec!["base"]),
            ("quiet", "crates/quiet", true, vec!["base"]),
            ("tool", "crates/tool", true, vec!["base"]),
            ("xtask", "xtask", false, vec!["mid"]),
        ]
    );
}

#[test]
fn a_base_change_reaches_every_dependent_by_distance() {
    assert_eq!(
        affected(&graph(), &["crates/base/src/lib.rs"], &[]),
        pairs(&[
            ("base", "changed: crates/base/src/lib.rs"),
            ("mid", "depends on base"),
            ("quiet", "depends on base"),
            ("tool", "depends on base"),
            ("xtask", "depends on mid"),
        ])
    );
}

#[test]
fn a_mid_change_crosses_the_cycle_once() {
    assert_eq!(
        affected(&graph(), &["crates/mid/src/lib.rs"], &[]),
        pairs(&[
            ("mid", "changed: crates/mid/src/lib.rs"),
            ("base", "depends on mid"),
            ("xtask", "depends on mid"),
            ("quiet", "depends on base"),
            ("tool", "depends on base"),
        ])
    );
}

#[test]
fn changed_names_the_first_path_in_byte_order() {
    let found = affected(
        &graph(),
        &["crates/base/src/z.rs", "crates/base/Cargo.toml"],
        &[],
    );
    assert_eq!(
        found[0],
        pairs(&[("base", "changed: crates/base/Cargo.toml")])[0]
    );
}

#[test]
fn paths_outside_every_member_affect_nothing() {
    assert!(
        affected(
            &graph(),
            &["web/app.ts", "Cargo.lock", "crates/README.md"],
            &[]
        )
        .is_empty()
    );
}

#[test]
fn a_directory_change_wins_over_inputs() {
    let found = affected(
        &graph(),
        &["assets/a.png", "crates/mid/src/lib.rs"],
        &[("mid", &["assets/**"])],
    );
    assert_eq!(
        found[0],
        pairs(&[("mid", "changed: crates/mid/src/lib.rs")])[0]
    );
}

#[test]
fn inputs_name_the_first_glob_in_config_order() {
    assert_eq!(
        affected(
            &graph(),
            &["assets/logo.svg"],
            &[("mid", &["assets/**", "**/*.svg"])]
        )[0],
        pairs(&[("mid", "inputs: assets/logo.svg matches assets/**")])[0]
    );
    assert_eq!(
        affected(
            &graph(),
            &["assets/logo.svg"],
            &[("mid", &["**/*.svg", "assets/**"])]
        )[0],
        pairs(&[("mid", "inputs: assets/logo.svg matches **/*.svg")])[0]
    );
}

/// A workspace with a root package `root` and a nested member `x`, with no edge between them.
const ROOT_PACKAGE: &str = r#"{
  "packages": [
    {"name": "root", "id": "path+file:///r#0.1.0", "manifest_path": "/r/Cargo.toml",
     "targets": [{"kind": ["lib"]}], "dependencies": []},
    {"name": "x", "id": "path+file:///r/crates/x#0.1.0", "manifest_path": "/r/crates/x/Cargo.toml",
     "targets": [{"kind": ["bin"]}], "dependencies": []}
  ],
  "workspace_members": ["path+file:///r#0.1.0", "path+file:///r/crates/x#0.1.0"],
  "workspace_root": "/r"
}"#;

#[test]
fn a_root_package_matches_last() {
    let graph = Graph::from_metadata(ROOT_PACKAGE.as_bytes()).expect("a member graph");
    assert_eq!(graph.member("root").expect("root").dir, "");
    assert_eq!(
        affected(&graph, &["src/lib.rs"], &[]),
        pairs(&[("root", "changed: src/lib.rs")])
    );
    assert_eq!(
        affected(&graph, &["crates/x/src/lib.rs"], &[]),
        pairs(&[("x", "changed: crates/x/src/lib.rs")])
    );
}

#[test]
fn malformed_metadata_is_an_error() {
    for bytes in [
        &b"not json"[..],
        br#"{"packages": []}"#,
        ROOT_PACKAGE.replace("\"/r\"", "\"/elsewhere\"").as_bytes(),
        ROOT_PACKAGE
            .replace("\"name\": \"x\"", "\"name\": \"root\"")
            .as_bytes(),
    ] {
        assert!(
            matches!(Graph::from_metadata(bytes), Err(Error::Metadata(_))),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
}

// --- the selection ----------------------------------------------------------------------------

/// A gate named `name` running `command`, over `paths`, declaring `crates` at the tree.
fn gate(name: &str, command: &str, paths: Option<&[&str]>, crates: Option<Crates>) -> RunGate {
    RunGate {
        name: name.to_owned(),
        command: command.to_owned(),
        timeout: 1800,
        paths: paths.map(strings),
        crates,
        cache: true,
    }
}

const RUST_TEST: &str = "cargo nextest run --no-tests=pass {packages}";
const RUST_DOC: &str = "cargo test --doc {lib_packages}";

/// `whitespace` (no declaration), `rust-test` (`{packages}`), `rust-doc` (`{lib_packages}`),
/// `xtask-check` (`crates: [xtask]`) and `web` (`web/**`).
fn tree() -> Vec<RunGate> {
    vec![
        gate("whitespace", "check whitespace", None, None),
        gate("rust-test", RUST_TEST, None, Some(Crates::Workspace)),
        gate("rust-doc", RUST_DOC, None, Some(Crates::Workspace)),
        gate(
            "xtask-check",
            "cargo xtask check",
            None,
            Some(Crates::List(strings(&["xtask"]))),
        ),
        gate("web", "check web", Some(&["web/**"]), None),
    ]
}

/// The declarations of [`tree`] at the merge base, with `assets/**` as `mid`'s inputs.
fn declared() -> Declarations {
    declarations(&tree(), &[("mid", &["assets/**"])])
}

/// The merge-base declarations of `gates`' `crates`, with `inputs` as `crate_inputs`.
fn declarations(gates: &[RunGate], inputs: &[(&str, &[&str])]) -> Declarations {
    Declarations {
        crates: gates
            .iter()
            .filter_map(|gate| Some((gate.name.clone(), gate.crates.clone()?)))
            .collect(),
        crate_inputs: inputs
            .iter()
            .map(|(name, globs)| ((*name).to_owned(), strings(globs)))
            .collect(),
        ..Default::default()
    }
}

/// The selection of `run` with `run_all` and the merge base's `declarations` and graph, checked
/// against the invariants every selection holds.
fn try_select(
    run: &[RunGate],
    run_all: &[&str],
    declarations: &Declarations,
    graph: Option<&Graph>,
    changed: &[&str],
    mode: Mode,
) -> Result<Selection, Error> {
    let run_all = strings(run_all);
    let selection = select_from(
        Gates {
            run,
            run_all: &run_all,
            sources: &SOURCES,
        },
        Base {
            declarations,
            graph,
        },
        &strings(changed),
        mode,
    )?;
    for (gate, entry) in selection.gates.iter().zip(run) {
        invariants(gate, entry);
    }
    Ok(selection)
}

/// N11 and the units: a gate runs exactly when it has a unit; no entry with no unit to run
/// carries a placeholder command; `select_from` computes no keys, so every unit has no key and
/// is not cached.
fn invariants(gate: &Gate, entry: &RunGate) {
    assert_eq!(
        gate.run,
        !gate.units.is_empty(),
        "{}: run and units",
        gate.name
    );
    let placeholder = entry.command.contains(PACKAGES) || entry.command.contains(LIB_PACKAGES);
    if let Some(command) = &gate.command {
        assert!(
            !command.contains(PACKAGES) && !command.contains(LIB_PACKAGES),
            "{}: {command}",
            gate.name
        );
    }
    assert_eq!(
        gate.command.is_none(),
        placeholder && gate.units.is_empty(),
        "{}: command",
        gate.name
    );
    for unit in &gate.units {
        assert_eq!(unit.key, None, "{}: key", gate.name);
        assert!(!unit.cached, "{}: cached", gate.name);
        assert_eq!(unit.pass, None, "{}: pass", gate.name);
    }
}

fn select(changed: &[&str]) -> Selection {
    try_select(
        &tree(),
        &[],
        &declared(),
        Some(&graph()),
        changed,
        Mode::Diff,
    )
    .expect("a selection")
}

fn by_name<'a>(selection: &'a Selection, name: &str) -> &'a Gate {
    selection
        .gates
        .iter()
        .find(|gate| gate.name == name)
        .expect("the gate is selected on")
}

/// Each unit's crate and reason.
fn units(gate: &Gate) -> Vec<(Option<&str>, &str)> {
    gate.units
        .iter()
        .map(|unit| (unit.krate.as_deref(), unit.reason.as_str()))
        .collect()
}

#[test]
fn a_web_change_runs_no_crate_gate() {
    let selection = select(&["web/app.ts"]);
    for name in ["rust-test", "rust-doc", "xtask-check"] {
        let gate = by_name(&selection, name);
        assert!(!gate.run, "{name} runs");
        assert!(gate.units.is_empty());
        assert_eq!(gate.reason, NOT_AFFECTED);
    }
    assert_eq!(by_name(&selection, "rust-test").command, None);
    assert_eq!(by_name(&selection, "rust-doc").command, None);
    assert_eq!(
        by_name(&selection, "xtask-check").command.as_deref(),
        Some("cargo xtask check")
    );
    assert!(by_name(&selection, "web").run);
}

#[test]
fn a_base_change_gives_a_unit_per_affected_crate() {
    let selection = select(&["crates/base/src/lib.rs"]);
    let test = by_name(&selection, "rust-test");
    assert!(test.run);
    assert_eq!(
        test.reason,
        "affected crates: base, mid, quiet, tool, xtask"
    );
    assert_eq!(
        units(test),
        [
            (Some("base"), "changed: crates/base/src/lib.rs"),
            (Some("mid"), "depends on base"),
            (Some("quiet"), "depends on base"),
            (Some("tool"), "depends on base"),
            (Some("xtask"), "depends on mid"),
        ]
    );
    assert_eq!(
        test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass -p base -p mid -p quiet -p tool -p xtask")
    );
    let doc = by_name(&selection, "rust-doc");
    assert_eq!(doc.reason, "affected crates: base, mid, quiet, tool");
    assert_eq!(
        doc.command.as_deref(),
        Some("cargo test --doc -p base -p mid -p quiet -p tool")
    );
    let list = by_name(&selection, "xtask-check");
    assert!(list.run);
    assert_eq!(list.reason, "affected crates: xtask");
    assert_eq!(units(list), [(None, "affected crates: xtask")]);
    assert_eq!(list.command.as_deref(), Some("cargo xtask check"));
}

#[test]
fn a_member_manifest_attributes_its_member() {
    let selection = select(&["crates/mid/Cargo.toml"]);
    assert_eq!(
        units(by_name(&selection, "rust-test"))[0],
        (Some("mid"), "changed: crates/mid/Cargo.toml")
    );
}

#[test]
fn a_root_manifest_runs_the_workspace() {
    let selection = select(&["Cargo.toml"]);
    let test = by_name(&selection, "rust-test");
    assert_eq!(
        test.reason,
        "affected crates: base, mid, quiet, tool, xtask"
    );
    assert_eq!(units(test), [(None, "changed: Cargo.toml")]);
    assert_eq!(
        test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass --workspace")
    );
    let doc = by_name(&selection, "rust-doc");
    assert_eq!(doc.reason, "affected crates: base, mid, quiet, tool");
    assert_eq!(doc.command.as_deref(), Some("cargo test --doc --workspace"));
    let list = by_name(&selection, "xtask-check");
    assert_eq!(units(list), [(None, "changed: Cargo.toml")]);
    assert_eq!(list.reason, "affected crates: xtask");
}

#[test]
fn crate_inputs_attribute_their_member() {
    let selection = select(&["assets/logo.svg"]);
    let test = by_name(&selection, "rust-test");
    assert_eq!(
        units(test)[0],
        (Some("mid"), "inputs: assets/logo.svg matches assets/**")
    );
    assert_eq!(
        test.reason,
        "affected crates: mid, base, xtask, quiet, tool"
    );
}

#[test]
fn an_xtask_only_change() {
    let selection = select(&["xtask/src/main.rs"]);
    let test = by_name(&selection, "rust-test");
    assert_eq!(units(test), [(Some("xtask"), "changed: xtask/src/main.rs")]);
    assert_eq!(
        test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass -p xtask")
    );
    let doc = by_name(&selection, "rust-doc");
    assert!(!doc.run);
    assert_eq!(doc.reason, NO_LIBRARY);
    assert_eq!(doc.command, None);
    assert!(by_name(&selection, "xtask-check").run);
}

#[test]
fn a_test_less_crate_runs_alone() {
    let selection = select(&["crates/quiet/src/lib.rs"]);
    let test = by_name(&selection, "rust-test");
    assert_eq!(
        units(test),
        [(Some("quiet"), "changed: crates/quiet/src/lib.rs")]
    );
    assert_eq!(
        test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass -p quiet")
    );
    let list = by_name(&selection, "xtask-check");
    assert!(!list.run);
    assert_eq!(list.reason, NOT_AFFECTED);
}

#[test]
fn a_placeholder_without_a_merge_base_declaration_runs_the_workspace() {
    // N9: the tree declares rust-test, the merge base does not.
    let base = declarations(&tree()[2..], &[]);
    let selection = try_select(
        &tree(),
        &[],
        &base,
        Some(&graph()),
        &["crates/quiet/src/lib.rs"],
        Mode::Diff,
    )
    .expect("a selection");
    let test = by_name(&selection, "rust-test");
    assert_eq!(test.reason, "no paths declared");
    assert_eq!(units(test), [(None, "no paths declared")]);
    assert_eq!(
        test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass --workspace")
    );

    // With paths at the tree, a match runs the workspace and no match runs nothing.
    let mut run = tree();
    run[1].paths = Some(strings(&["crates/**"]));
    let selection = try_select(
        &run,
        &[],
        &Declarations::default(),
        None,
        &["crates/quiet/src/lib.rs"],
        Mode::Diff,
    )
    .expect("a selection");
    let test = by_name(&selection, "rust-test");
    assert_eq!(
        test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass --workspace")
    );
    let selection = try_select(
        &run,
        &[],
        &Declarations::default(),
        None,
        &["web/app.ts"],
        Mode::Diff,
    )
    .expect("a selection");
    assert_eq!(by_name(&selection, "rust-test").command, None);
}

#[test]
fn a_shared_input_runs_every_member() {
    let selection = try_select(
        &tree(),
        &["Cargo.lock"],
        &declared(),
        Some(&graph()),
        &["Cargo.lock"],
        Mode::Diff,
    )
    .expect("a selection");
    let reason = "shared input changed: Cargo.lock";
    let test = by_name(&selection, "rust-test");
    assert_eq!(test.reason, reason);
    let names: Vec<Option<&str>> = units(test).into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        names,
        [
            Some("base"),
            Some("mid"),
            Some("quiet"),
            Some("tool"),
            Some("xtask")
        ]
    );
    assert!(test.units.iter().all(|unit| unit.reason == reason));
    assert_eq!(by_name(&selection, "rust-doc").units.len(), 4);
    assert_eq!(units(by_name(&selection, "xtask-check")), [(None, reason)]);
}

#[test]
fn a_paths_match_on_a_workspace_gate_runs_every_member() {
    let mut run = tree();
    run[2].paths = Some(strings(&["docs/**"]));
    let selection = try_select(
        &run,
        &[],
        &declared(),
        Some(&graph()),
        &["docs/guide.md"],
        Mode::Diff,
    )
    .expect("a selection");
    let doc = by_name(&selection, "rust-doc");
    assert_eq!(doc.reason, "affected: docs/guide.md matches docs/**");
    assert_eq!(
        doc.command.as_deref(),
        Some("cargo test --doc -p base -p mid -p quiet -p tool")
    );
    assert!(!by_name(&selection, "rust-test").run);
}

#[test]
fn a_workspace_gate_without_a_placeholder_runs_once() {
    // The merge base declares `crates: workspace`; the tree's command holds no placeholder.
    let mut run = tree();
    run[1].command = "cargo nextest run --no-tests=pass".to_owned();
    let selection = try_select(
        &run,
        &["Cargo.lock"],
        &declared(),
        Some(&graph()),
        &["crates/base/src/lib.rs"],
        Mode::Diff,
    )
    .expect("a selection");
    let test = by_name(&selection, "rust-test");
    let reason = "affected crates: base, mid, quiet, tool, xtask";
    assert_eq!(test.reason, reason);
    assert_eq!(units(test), [(None, reason)]);
    assert_eq!(
        test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass")
    );

    let shared = "shared input changed: Cargo.lock";
    let selection = try_select(
        &run,
        &["Cargo.lock"],
        &declared(),
        Some(&graph()),
        &["Cargo.lock"],
        Mode::Diff,
    )
    .expect("a selection");
    assert_eq!(units(by_name(&selection, "rust-test")), [(None, shared)]);

    run[1].paths = Some(strings(&["docs/**"]));
    let selection = try_select(
        &run,
        &[],
        &declared(),
        Some(&graph()),
        &["docs/guide.md"],
        Mode::Diff,
    )
    .expect("a selection");
    assert_eq!(
        units(by_name(&selection, "rust-test")),
        [(None, "affected: docs/guide.md matches docs/**")]
    );
}

/// A workspace whose only member `x` has no library target.
const NO_LIBRARY_MEMBER: &str = r#"{
  "packages": [
    {"name": "x", "id": "path+file:///r/crates/x#0.1.0", "manifest_path": "/r/crates/x/Cargo.toml",
     "targets": [{"kind": ["bin"]}], "dependencies": []}
  ],
  "workspace_members": ["path+file:///r/crates/x#0.1.0"],
  "workspace_root": "/r"
}"#;

#[test]
fn a_lib_packages_gate_without_a_library_never_runs() {
    let graph = Graph::from_metadata(NO_LIBRARY_MEMBER.as_bytes()).expect("a member graph");
    let mut run = vec![
        gate("whitespace", "check whitespace", None, None),
        gate("rust-doc", RUST_DOC, None, Some(Crates::Workspace)),
    ];
    let base = declarations(&run, &[]);
    // Step 2, with and without a root `Cargo.toml` change, and step 5 after one.
    for changed in [
        &["Cargo.lock"][..],
        &["Cargo.lock", "Cargo.toml"],
        &["Cargo.toml"],
    ] {
        let selection = try_select(
            &run,
            &["Cargo.lock"],
            &base,
            Some(&graph),
            changed,
            Mode::Diff,
        )
        .expect("a selection");
        let doc = by_name(&selection, "rust-doc");
        assert!(!doc.run, "{changed:?}");
        assert_eq!(doc.reason, NO_LIBRARY, "{changed:?}");
        assert_eq!(doc.command, None, "{changed:?}");
    }
    // Step 4 after a root `Cargo.toml` change.
    run[1].paths = Some(strings(&["docs/**"]));
    let selection = try_select(
        &run,
        &[],
        &base,
        Some(&graph),
        &["Cargo.toml", "docs/guide.md"],
        Mode::Diff,
    )
    .expect("a selection");
    let doc = by_name(&selection, "rust-doc");
    assert!(!doc.run);
    assert_eq!(doc.reason, NO_LIBRARY);
}

#[test]
fn a_full_run_needs_no_graph() {
    let selection =
        try_select(&tree(), &[], &declared(), None, &[], Mode::All).expect("a selection");
    for gate in &selection.gates {
        assert_eq!(units(gate), [(None, "full run requested")]);
    }
    assert_eq!(
        by_name(&selection, "rust-test").command.as_deref(),
        Some("cargo nextest run --no-tests=pass --workspace")
    );
}

#[test]
fn unknown_crate_names_are_refused() {
    let mut run = tree();
    run[3].crates = Some(Crates::List(strings(&["xtask", "nope"])));
    let listed = declarations(&run, &[]);
    let inputs = declarations(&tree(), &[("nope", &["assets/**"])]);
    for (declarations, place) in [
        (listed, "pipeline.gates.run xtask-check crates"),
        (inputs, "pipeline.gates.crate_inputs"),
    ] {
        let error = try_select(
            &tree(),
            &[],
            &declarations,
            Some(&graph()),
            &["web/app.ts"],
            Mode::Diff,
        )
        .expect_err("an unknown name is refused");
        assert_eq!(
            error,
            Error::UnknownCrate {
                name: "nope".to_owned(),
                place: place.to_owned(),
            }
        );
    }
}

#[test]
fn declarations_in_diff_mode_need_the_graph() {
    let error = try_select(&tree(), &[], &declared(), None, &["web/app.ts"], Mode::Diff)
        .expect_err("no graph is refused");
    assert_eq!(error, Error::CheckoutNeeded);
    assert!(needs_graph(&declared(), Mode::Diff));
    assert!(!needs_graph(&declared(), Mode::All));
    assert!(!needs_graph(&Declarations::default(), Mode::Diff));
    let inputs_only = declarations(&[], &[("mid", &["assets/**"])]);
    assert!(needs_graph(&inputs_only, Mode::Diff));
}

#[test]
fn merge_base_declarations_load_from_the_config() {
    let config = "components: {}
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
  gates:
    crate_inputs:
      mid: [\"assets/**\"]
    run:
      - name: whitespace
        command: \"true\"
      - name: rust-test
        command: \"cargo test {packages}\"
        crates: workspace
";
    let declarations =
        load_at_merge_base(&SOURCES[0], Some(config.as_bytes())).expect("the config loads");
    assert_eq!(
        declarations.crates.get("rust-test"),
        Some(&Crates::Workspace)
    );
    assert!(!declarations.crates.contains_key("whitespace"));
    assert_eq!(declarations.crate_inputs["mid"], strings(&["assets/**"]));
    assert!(
        load_at_merge_base(&SOURCES[0], None)
            .expect("no config")
            .is_empty()
    );
    match load_at_merge_base(&SOURCES[0], Some(b"gates: [unclosed")) {
        Err(Error::Config(unusable)) => assert_eq!(
            unusable.message(),
            "config: .mintswarm/config.yaml at the merge base is not valid YAML"
        ),
        other => panic!("a config error, not {other:?}"),
    }
    let invalid = format!("{config}bogus: 1\n");
    match load_at_merge_base(&SOURCES[0], Some(invalid.as_bytes())) {
        // Only our own prefix: the rest is the loader's wording.
        Err(Error::Config(unusable)) => assert!(
            unusable
                .message()
                .starts_with("config: .mintswarm/config.yaml at the merge base: "),
            "{}",
            unusable.message()
        ),
        other => panic!("a config error, not {other:?}"),
    }
}

#[test]
fn units_serialise_with_crate_key_and_cached() {
    let unit = Unit {
        krate: Some("base".to_owned()),
        reason: "changed: crates/base/src/lib.rs".to_owned(),
        key: None,
        cached: false,
        pass: None,
    };
    assert_eq!(
        serde_json::to_value(&unit).expect("a unit serialises"),
        serde_json::json!({
            "crate": "base",
            "reason": "changed: crates/base/src/lib.rs",
            "key": null,
            "cached": false,
        })
    );
    let cached = Unit {
        key: Some(format!("sha256:{}", "a".repeat(64))),
        cached: true,
        pass: Some(Pass {
            head: "c".repeat(40),
            recorded_at: "2026-12-01T10:00:00Z".to_owned(),
        }),
        ..unit
    };
    let value = serde_json::to_value(&cached).expect("a unit serialises");
    assert_eq!(
        value,
        serde_json::json!({
            "crate": "base",
            "reason": "changed: crates/base/src/lib.rs",
            "key": format!("sha256:{}", "a".repeat(64)),
            "cached": true,
            "pass": {"head": "c".repeat(40), "recorded_at": "2026-12-01T10:00:00Z"},
        })
    );
    assert_eq!(
        serde_json::from_value::<Unit>(value).expect("a unit reads back"),
        cached
    );
}
