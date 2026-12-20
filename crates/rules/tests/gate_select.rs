//! The gate selection rule: each of the five steps with its reason, the fallback, config order,
//! the config's own change, case-insensitive matching, the order-independent reasons and the empty
//! selection. Load errors are checked by class and by our own wording only, never by the YAML
//! parser's. The declaration cases read a curated copy of design #725 section 4's `pipeline.gates`
//! declarations and a curated member graph of the workspace, both under `fixtures/gate_select/`.

use std::sync::LazyLock;

use mintswarm_config::{CONFIG_FILE, Crates, DEFINITIONS_DIR, RepoConfig, RunGate};
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::gate_select::{
    Base, Declarations, Error, FALLBACK, Gate, Gates, Graph, Mode, Selection, Unit, load, select,
    select_from,
};

/// The paths of the config's source documents: the one transitional `config.yaml`.
static SOURCES: LazyLock<Vec<String>> =
    LazyLock::new(|| vec![format!("{DEFINITIONS_DIR}/{CONFIG_FILE}")]);

/// The sections every config needs besides `pipeline.gates`.
const PIPELINE: &str = "components: {}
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
";

/// A gate named `name` over `paths`, or with no paths.
fn gate(name: &str, paths: Option<&[&str]>) -> RunGate {
    RunGate {
        name: name.to_owned(),
        command: format!("run {name}"),
        timeout: 1800,
        paths: paths.map(|globs| globs.iter().map(|glob| (*glob).to_owned()).collect()),
        crates: None,
        cache: true,
    }
}

/// The three gates most tests use: `whitespace` with no paths, `alpha` over `a/**` and `beta`
/// over `b/**` and `docs/*.md`.
fn three() -> Vec<RunGate> {
    vec![
        gate("whitespace", None),
        gate("alpha", Some(&["a/**"])),
        gate("beta", Some(&["b/**", "docs/*.md"])),
    ]
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// The selection of `run` with `run_all` for `changed` in `mode`.
fn selection(run: &[RunGate], run_all: &[&str], changed: &[&str], mode: Mode) -> Selection {
    let run_all = strings(run_all);
    select(
        Gates {
            run,
            run_all: &run_all,
            sources: &SOURCES,
        },
        &strings(changed),
        mode,
    )
    .expect("a selection")
}

/// Each gate's name, whether it runs and its reason.
fn decisions(selection: &Selection) -> Vec<(&str, bool, &str)> {
    selection
        .gates
        .iter()
        .map(|gate| (gate.name.as_str(), gate.run, gate.reason.as_str()))
        .collect()
}

#[test]
fn full_run_requested() {
    let selection = selection(&three(), &["Cargo.toml"], &["Cargo.toml"], Mode::All);
    assert_eq!(
        decisions(&selection),
        [
            ("whitespace", true, "full run requested"),
            ("alpha", true, "full run requested"),
            ("beta", true, "full run requested"),
        ]
    );
}

#[test]
fn fallback_runs_every_gate_over_the_workspace() {
    let run = vec![
        RunGate {
            command: "cargo test {packages}".to_owned(),
            ..gate("rust-test", None)
        },
        RunGate {
            command: "cargo doc {lib_packages} --no-deps".to_owned(),
            ..gate("rust-doc", None)
        },
        gate("alpha", Some(&["a/**"])),
    ];
    let selection = selection(&run, &[], &[], Mode::Fallback);
    assert_eq!(
        decisions(&selection),
        [
            ("rust-test", true, FALLBACK),
            ("rust-doc", true, FALLBACK),
            ("alpha", true, FALLBACK),
        ]
    );
    let commands: Vec<Option<&str>> = selection
        .gates
        .iter()
        .map(|gate| gate.command.as_deref())
        .collect();
    assert_eq!(
        commands,
        [
            Some("cargo test --workspace"),
            Some("cargo doc --workspace --no-deps"),
            Some("run alpha"),
        ]
    );
    for gate in &selection.gates {
        assert_eq!(
            gate.units,
            [Unit {
                krate: None,
                reason: FALLBACK.to_owned(),
                key: None,
                cached: false,
                pass: None,
            }],
            "{}",
            gate.name
        );
    }
}

#[test]
fn shared_input_changed_by_run_all() {
    let selection = selection(
        &three(),
        &["Cargo.toml", "Cargo.lock"],
        &["z/other", "Cargo.lock", "a/x"],
        Mode::Diff,
    );
    assert_eq!(
        decisions(&selection),
        [
            ("whitespace", true, "shared input changed: Cargo.lock"),
            ("alpha", true, "shared input changed: Cargo.lock"),
            ("beta", true, "shared input changed: Cargo.lock"),
        ]
    );
}

#[test]
fn no_paths_declared() {
    let selection = selection(&three(), &["Cargo.toml"], &["a/x"], Mode::Diff);
    assert_eq!(selection.gates[0].name, "whitespace");
    assert!(selection.gates[0].run);
    assert_eq!(selection.gates[0].reason, "no paths declared");
}

#[test]
fn affected_names_path_and_glob() {
    // Only the last sorted path matches, and only beta's second glob matches it.
    let selection = selection(
        &three(),
        &[],
        &["z/other", "docs/guide.md", "c/x", "aa/y"],
        Mode::Diff,
    );
    assert_eq!(
        decisions(&selection),
        [
            ("whitespace", true, "no paths declared"),
            (
                "alpha",
                false,
                "not affected: no changed path or crate selects it"
            ),
            ("beta", true, "affected: docs/guide.md matches docs/*.md"),
        ]
    );
}

#[test]
fn affected_names_first_glob_in_config_order() {
    let run = vec![
        gate("whitespace", None),
        gate("both", Some(&["b/**", "**/x"])),
    ];
    // `b/a` sorts first and matches only `b/**`
    let selection = selection(&run, &[], &["c/x", "b/x", "b/a"], Mode::Diff);
    assert_eq!(selection.gates[1].reason, "affected: b/a matches b/**");
    // `b/x` sorts first and matches both globs; `b/**` comes first in config order
    let selection_x = select(
        Gates {
            run: &run,
            run_all: &[],
            sources: &SOURCES,
        },
        &strings(&["c/x", "b/x"]),
        Mode::Diff,
    )
    .expect("a selection");
    assert_eq!(selection_x.gates[1].reason, "affected: b/x matches b/**");
}

#[test]
fn not_affected() {
    let selection = selection(&three(), &[], &["c/x"], Mode::Diff);
    assert_eq!(
        selection.gates[1],
        Gate {
            name: "alpha".to_owned(),
            command: Some("run alpha".to_owned()),
            timeout: 1800,
            run: false,
            reason: "not affected: no changed path or crate selects it".to_owned(),
            units: vec![],
        }
    );
    assert!(!selection.gates[2].run);
}

#[test]
fn gates_keep_config_order() {
    let run = vec![
        gate("zeta", Some(&["z/**"])),
        gate("alpha", Some(&["a/**"])),
        gate("mid", None),
    ];
    let selection = selection(&run, &[], &["a/x"], Mode::Diff);
    let names: Vec<&str> = selection
        .gates
        .iter()
        .map(|gate| gate.name.as_str())
        .collect();
    assert_eq!(names, ["zeta", "alpha", "mid"]);
}

#[test]
fn config_yaml_runs_every_gate_without_run_all() {
    let selection = selection(
        &three(),
        &[],
        &["c/x", ".mintswarm/config.yaml"],
        Mode::Diff,
    );
    for gate in &selection.gates {
        assert!(gate.run, "{} runs", gate.name);
        assert_eq!(gate.reason, "shared input changed: .mintswarm/config.yaml");
    }
}

#[test]
fn the_config_runs_every_gate_at_its_source_path_only() {
    let run = three();
    let sources = strings(&["factory/config.yaml"]);
    let select_for = |changed: &[&str]| {
        select(
            Gates {
                run: &run,
                run_all: &[],
                sources: &sources,
            },
            &strings(changed),
            Mode::Diff,
        )
        .expect("a selection")
    };
    let moved = select_for(&["c/x", "factory/config.yaml"]);
    for gate in &moved.gates {
        assert!(gate.run, "{} runs", gate.name);
        assert_eq!(gate.reason, "shared input changed: factory/config.yaml");
    }
    let old = select_for(&[".mintswarm/config.yaml"]);
    assert_eq!(
        decisions(&old),
        [
            ("whitespace", true, "no paths declared"),
            (
                "alpha",
                false,
                "not affected: no changed path or crate selects it"
            ),
            (
                "beta",
                false,
                "not affected: no changed path or crate selects it"
            ),
        ]
    );
}

#[test]
fn case_differing_path_matches() {
    let run = vec![gate("whitespace", None), gate("web", Some(&["web/**"]))];
    let by_paths = selection(&run, &[], &["Web/app.ts"], Mode::Diff);
    assert!(by_paths.gates[1].run);
    assert_eq!(
        by_paths.gates[1].reason,
        "affected: Web/app.ts matches web/**"
    );

    let by_run_all = selection(&run, &["web/**"], &["Web/app.ts"], Mode::Diff);
    for gate in &by_run_all.gates {
        assert_eq!(gate.reason, "shared input changed: Web/app.ts");
    }
}

#[test]
fn reasons_do_not_depend_on_changed_order() {
    let forward = selection(
        &three(),
        &[],
        &["a/one", "a/two", "b/one", "b/one"],
        Mode::Diff,
    );
    let backward = selection(
        &three(),
        &[],
        &["b/one", "b/one", "a/two", "a/one"],
        Mode::Diff,
    );
    assert_eq!(forward, backward);
    assert_eq!(forward.gates[1].reason, "affected: a/one matches a/**");

    let shared = selection(&three(), &["z/**"], &["z/b", "z/a"], Mode::Diff);
    assert_eq!(shared.gates[0].reason, "shared input changed: z/a");
}

#[test]
fn no_gate_selected_is_an_error() {
    let run = vec![
        gate("alpha", Some(&["a/**"])),
        gate("beta", Some(&["b/**"])),
    ];
    let result = select(
        Gates {
            run: &run,
            run_all: &[],
            sources: &SOURCES,
        },
        &strings(&["c/x"]),
        Mode::Diff,
    );
    assert_eq!(result, Err(Error::NoGateSelected));
    assert_eq!(Error::NoGateSelected.to_string(), "no gate selected");
    assert_eq!(
        Unusable::from(Error::NoGateSelected).message(),
        "no gate selected"
    );
}

#[test]
fn gates_view_reads_the_loaded_config() {
    let config = load(
        &SOURCES[0],
        format!(
            "{PIPELINE}  gates:\n    run_all: [\"Cargo.toml\"]\n    run:\n      \
             - name: whitespace\n        command: \"true\"\n      \
             - name: alpha\n        command: \"true\"\n        paths: [\"a/**\"]\n"
        )
        .as_bytes(),
    )
    .expect("the config loads");
    let view = Gates::new(&config, &SOURCES);
    assert_eq!(view.run_all, ["Cargo.toml"]);
    assert_eq!(view.run.len(), 2);
    assert_eq!(view.run[1].paths.as_deref(), Some(&["a/**".to_owned()][..]));
}

#[test]
fn load_reports_the_tree() {
    let message = |bytes: &[u8]| match load(&SOURCES[0], bytes) {
        Err(Error::Config(unusable)) => unusable.message().to_owned(),
        other => panic!("a config error, not {other:?}"),
    };
    assert_eq!(
        message(b"\xff\xfe"),
        "config: .mintswarm/config.yaml at the tree is not UTF-8"
    );
    assert_eq!(
        message(b"gates: [unclosed"),
        "config: .mintswarm/config.yaml at the tree is not valid YAML"
    );
    assert!(
        message(format!("{PIPELINE}bogus: 1\n").as_bytes())
            .starts_with("config: .mintswarm/config.yaml at the tree: ")
    );
}

// --- the curated declarations of design #725 section 4 -------------------------------------------
//
// The cases select as CI does: the fixture's block is both the config at the tree and the merge
// base's declarations, and the merge base's graph is the curated member graph.

/// A curated copy of design #725 section 4's `pipeline.gates` declarations, so that the selection
/// cases read no live repository file; it is never refreshed from `.mintswarm/config.yaml`.
const GATES: &str = include_str!("fixtures/gate_select/gates.yaml");

/// A curated `cargo metadata --no-deps` excerpt of the repository's workspace: its 12 members,
/// their path dependencies and their non-test targets, rooted at `/checkout`.
const WORKSPACE_METADATA: &[u8] = include_bytes!("fixtures/gate_select/coarse-metadata.json");

/// The gates whose command builds Rust.
const RUST_GATES: [&str; 19] = [
    "rust-format",
    "rust-lint",
    "rust-test",
    "rust-doctest",
    "rust-test-postgres",
    "schemas-drift",
    "tenet-imports",
    "tenets-check",
    "save-output-selftest-rust",
    "msw-vcs-selftest-rust",
    "plan-approval-selftest-rust",
    "gate-match-selftest",
    "glossary-check",
    "config-check",
    "otlp-boundary",
    "sync-check",
    "plane-check",
    "gate-paths",
    "packs-check",
];

/// The TypeScript gates.
const TYPESCRIPT_GATES: [&str; 4] = [
    "typescript-typecheck",
    "typescript-lint",
    "typescript-format",
    "typescript-test",
];

/// The workspace's members, by name.
const MEMBERS: [&str; 12] = [
    "mintswarm-board",
    "mintswarm-config",
    "mintswarm-core",
    "mintswarm-domain",
    "mintswarm-github",
    "mintswarm-glossary",
    "mintswarm-proto",
    "mintswarm-rules",
    "mintswarm-runner",
    "mintswarm-server",
    "mintswarm-tenets",
    "mintswarm-xtask",
];

/// Design #725 section 4's `run_all`.
const RUN_ALL: [&str; 5] = [
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    ".github/workflows/gates.yml",
];

/// The curated fixture's config.
fn fixture_config() -> RepoConfig {
    load(&SOURCES[0], GATES.as_bytes()).expect("the curated fixture loads")
}

/// The curated member graph.
fn fixture_graph() -> Graph {
    Graph::from_metadata(WORKSPACE_METADATA).expect("the curated metadata is a member graph")
}

/// The gate named `name` of `config`.
fn fixture_gate<'a>(config: &'a RepoConfig, name: &str) -> &'a RunGate {
    config
        .gates()
        .iter()
        .find(|gate| gate.name == name)
        .unwrap_or_else(|| panic!("{name} is a gate"))
}

/// The selection the curated fixture gives for `changed`, with its own declarations as the merge
/// base's and the curated member graph.
fn fixture(changed: &[&str]) -> Selection {
    let config = fixture_config();
    let declarations = Declarations::from(&config);
    let graph = fixture_graph();
    select_from(
        Gates::new(&config, &SOURCES),
        Base {
            declarations: &declarations,
            graph: Some(&graph),
        },
        &strings(changed),
        Mode::Diff,
    )
    .expect("a selection")
}

/// The selected gate named `name`.
fn selected<'a>(selection: &'a Selection, name: &str) -> &'a Gate {
    selection
        .gates
        .iter()
        .find(|gate| gate.name == name)
        .unwrap_or_else(|| panic!("{name} is a gate"))
}

/// The crates of a gate's units.
fn unit_crates(gate: &Gate) -> Vec<&str> {
    gate.units
        .iter()
        .map(|unit| unit.krate.as_deref().expect("a crate unit"))
        .collect()
}

/// The names of the gates that run.
fn running(selection: &Selection) -> Vec<&str> {
    selection
        .gates
        .iter()
        .filter(|gate| gate.run)
        .map(|gate| gate.name.as_str())
        .collect()
}

/// The paths gate `name` of `config` declares.
fn fixture_paths<'a>(config: &'a RepoConfig, name: &str) -> &'a [String] {
    fixture_gate(config, name)
        .paths
        .as_deref()
        .unwrap_or_else(|| panic!("{name} declares paths"))
}

#[test]
fn the_curated_graph_holds_the_workspace() {
    let graph = fixture_graph();
    let names: Vec<&str> = graph
        .members()
        .iter()
        .map(|member| member.name.as_str())
        .collect();
    assert_eq!(names, MEMBERS);
    let mut dependents: Vec<&str> = graph
        .members()
        .iter()
        .filter(|member| member.dependencies.iter().any(|d| d == "mintswarm-github"))
        .map(|member| member.name.as_str())
        .collect();
    dependents.sort_unstable();
    assert_eq!(
        dependents,
        [
            "mintswarm-board",
            "mintswarm-core",
            "mintswarm-runner",
            "mintswarm-server"
        ]
    );
}

#[test]
fn the_curated_fixture_loads_with_every_key() {
    let config = mintswarm_config::load_repo_config(GATES).expect("the curated fixture loads");
    assert_eq!(config.run_all(), RUN_ALL);
    assert_eq!(
        config.toolchain(),
        ["rustc -vV", "python3 -V", "node --version"]
    );
    assert!(!config.crate_inputs().is_empty());
    assert!(config.gates().iter().any(|gate| gate.crates.is_some()));
    assert!(config.gates().iter().any(|gate| gate.paths.is_some()));
    let uncached: Vec<&str> = config
        .gates()
        .iter()
        .filter(|gate| !gate.cache)
        .map(|gate| gate.name.as_str())
        .collect();
    assert_eq!(uncached, ["rust-test-postgres", "tenet-imports"]);
}

#[test]
fn the_rust_gates_declare_their_crates() {
    let config = fixture_config();
    let runner = Crates::List(vec!["mintswarm-runner".to_owned()]);
    let xtask = Crates::List(vec!["mintswarm-xtask".to_owned()]);
    let tenets = Crates::List(vec!["mintswarm-tenets".to_owned()]);
    let server = Crates::List(vec!["mintswarm-server".to_owned()]);
    let expected = [
        ("rust-lint", Crates::Workspace),
        ("rust-test", Crates::Workspace),
        ("rust-doctest", Crates::Workspace),
        (
            "rust-test-postgres",
            Crates::List(vec![
                "mintswarm-core".to_owned(),
                "mintswarm-server".to_owned(),
            ]),
        ),
        ("save-output-selftest-rust", runner.clone()),
        ("msw-vcs-selftest-rust", runner.clone()),
        ("plan-approval-selftest-rust", runner.clone()),
        ("gate-match-selftest", runner.clone()),
        ("schemas-drift", xtask.clone()),
        ("tenet-imports", xtask),
        ("tenets-check", tenets),
        ("config-check", runner.clone()),
        ("otlp-boundary", runner.clone()),
        ("sync-check", runner.clone()),
        ("plane-check", server),
        ("gate-paths", runner.clone()),
        ("packs-check", runner),
    ];
    for (name, crates) in &expected {
        assert_eq!(
            fixture_gate(&config, name).crates.as_ref(),
            Some(crates),
            "{name}'s crates"
        );
    }
    let declaring: Vec<&str> = config
        .gates()
        .iter()
        .filter(|gate| gate.crates.is_some())
        .map(|gate| gate.name.as_str())
        .collect();
    assert_eq!(declaring.len(), expected.len(), "{declaring:?}");

    let test = &fixture_gate(&config, "rust-test").command;
    assert!(
        test.contains("{packages}") && !test.contains("--doc"),
        "{test}"
    );
    let doctest = &fixture_gate(&config, "rust-doctest").command;
    assert!(doctest.contains("{lib_packages}"), "{doctest}");
    let lint = &fixture_gate(&config, "rust-lint").command;
    assert!(lint.contains("{packages}"), "{lint}");
}

#[test]
fn the_crate_gates_declare_no_coarse_paths() {
    let config = fixture_config();
    for name in ["rust-test", "rust-doctest", "rust-test-postgres"] {
        assert_eq!(fixture_gate(&config, name).paths, None, "{name}'s paths");
    }
    assert_eq!(fixture_paths(&config, "rust-lint"), ["clippy.toml"]);
}

#[test]
fn the_live_checks_declare_their_arguments() {
    let config = fixture_config();
    let expected: [(&str, &[&str]); 8] = [
        (
            "config-check",
            &[
                ".mintswarm/config.yaml",
                ".mintswarm/dogfood/project-setup.yaml",
            ],
        ),
        ("otlp-boundary", &["crates/**", "xtask/**", "tests/**"]),
        (
            "sync-check",
            &[
                ".mintswarm/stages.md",
                ".mintswarm/pipelines/agents/**",
                ".mintswarm/pipelines/fragments/**",
                ".claude/agents/**",
                "crates/runner/**",
                ".dockerignore",
            ],
        ),
        (
            "plane-check",
            &[
                ".mintswarm/config.yaml",
                ".mintswarm/dogfood/github/manifests/mintswarm-dev-keeper.json",
                "docs/architecture/authentication.md",
                "docs/architecture/metrics.md",
                "api/schemas/runner/v1/stage_result.schema.json",
                "api/schemas/runner/v1/frontmatter/**",
            ],
        ),
        (
            "tenets-check",
            &[
                ".mintswarm/config.yaml",
                ".mintswarm/tenets.yaml",
                ".mintswarm/tenets/**",
            ],
        ),
        ("schemas-drift", &["api/**", ".gitattributes"]),
        ("tenet-imports", &[".mintswarm/config.yaml"]),
        (
            "gate-paths",
            &[
                "**/*.py",
                "**/*.sh",
                "crates/**",
                "xtask/**",
                ".mintswarm/dogfood/**",
                ".mintswarm/config.yaml",
            ],
        ),
    ];
    for (name, paths) in expected {
        assert_eq!(fixture_paths(&config, name), paths, "{name}'s paths");
    }
}

#[test]
fn the_other_declarations_follow_section_4() {
    let config = fixture_config();
    assert_eq!(
        fixture_paths(&config, "rust-format"),
        ["**/*.rs", "rustfmt.toml"]
    );
    let selftests: [(&str, &[&str]); 3] = [
        (
            "save-output-selftest-rust",
            &[
                ".mintswarm/dogfood/save-output-selftest.py",
                ".mintswarm/dogfood/save-output.py",
                ".mintswarm/dogfood/errors.py",
                ".mintswarm/stages.md",
                ".mintswarm/pipelines/agents/**",
                ".mintswarm/pipelines/fragments/**",
                "crates/domain/tests/fixtures/result-blocks/**",
                "api/proto/mintswarm/runner/v1/artefact.proto",
            ],
        ),
        (
            "msw-vcs-selftest-rust",
            &[
                ".mintswarm/dogfood/msw-vcs-selftest.py",
                ".mintswarm/dogfood/msw-vcs",
                ".mintswarm/dogfood/landing/floor.py",
                ".mintswarm/dogfood/plan-approval/floor.py",
                ".mintswarm/dogfood/errors.py",
            ],
        ),
        (
            "plan-approval-selftest-rust",
            &[
                ".mintswarm/dogfood/plan-approval/**",
                ".mintswarm/dogfood/errors.py",
                ".mintswarm/config.yaml",
                "crates/domain/tests/fixtures/result-blocks/needs-input/result.json",
            ],
        ),
    ];
    for (name, paths) in selftests {
        assert_eq!(fixture_paths(&config, name), paths, "{name}'s paths");
    }
    assert!(
        fixture_paths(&config, "python-format")
            .iter()
            .any(|path| path == ".gitignore"),
        "python-format's paths lack .gitignore"
    );
    assert_eq!(
        fixture_gate(&config, "gate-paths").command,
        "cargo build --locked -p mintswarm-runner && build/target/debug/mintswarm-runner tool \
         gate-paths --config .mintswarm/config.yaml"
    );
}

#[test]
fn gate_match_selftest_paths_hold_its_reads() {
    let config = fixture_config();
    assert_eq!(
        fixture_paths(&config, "gate-match-selftest"),
        [
            ".mintswarm/dogfood/gate-match-selftest.py",
            ".mintswarm/dogfood/gate-match.py",
            ".mintswarm/dogfood/gate-match/**",
        ]
    );
}

#[test]
fn a_rules_source_change_selects_gate_match_selftest() {
    let selection = fixture(&["crates/rules/src/gate_select.rs"]);
    let gate = selected(&selection, "gate-match-selftest");
    assert!(gate.run, "gate-match-selftest does not run");
    assert_eq!(gate.reason, "affected crates: mintswarm-runner");
}

#[test]
fn a_github_source_change_tests_github_and_its_dependents() {
    let selection = fixture(&["crates/github/src/lib.rs"]);
    let expected = [
        "mintswarm-board",
        "mintswarm-core",
        "mintswarm-github",
        "mintswarm-runner",
        "mintswarm-server",
    ];
    for name in ["rust-test", "rust-lint", "rust-doctest"] {
        let gate = selected(&selection, name);
        assert!(gate.run, "{name} does not run");
        let mut crates = unit_crates(gate);
        crates.sort_unstable();
        assert_eq!(crates, expected, "{name}'s units");
    }
    let running = running(&selection);
    for name in TYPESCRIPT_GATES {
        assert!(
            !running.contains(&name),
            "{name} runs for a crates/github/ change"
        );
    }
}

#[test]
fn a_clippy_config_change_lints_every_member() {
    let selection = fixture(&["clippy.toml"]);
    let gate = selected(&selection, "rust-lint");
    assert!(gate.run, "rust-lint does not run for clippy.toml");
    assert_eq!(unit_crates(gate), MEMBERS);
}

#[test]
fn crate_inputs_hold_the_build_inputs() {
    let config = fixture_config();
    let inputs: Vec<(&str, &[String])> = config
        .crate_inputs()
        .iter()
        .map(|(name, globs)| (name.as_str(), globs.as_slice()))
        .collect();
    assert_eq!(
        inputs,
        [
            ("mintswarm-domain", &strings(&["api/proto/**"])[..]),
            ("mintswarm-proto", &strings(&["api/proto/**"])[..]),
            (
                "mintswarm-runner",
                &strings(&[
                    "defaults/activity/rules.yaml",
                    "defaults/packs/**",
                    "packaging/systemd/mintswarm-runner.service",
                    "packaging/launchd/mintswarm-runner.plist",
                ])[..]
            ),
        ]
    );
}

#[test]
fn every_gate_but_whitespace_declares_paths_or_crates() {
    let config = fixture_config();
    let view = Gates::new(&config, &SOURCES);
    for name in RUST_GATES.iter().chain(&TYPESCRIPT_GATES) {
        assert!(
            view.run.iter().any(|gate| gate.name == *name),
            "{name} is a gate"
        );
    }
    let undeclared: Vec<&str> = config
        .gates()
        .iter()
        .filter(|gate| gate.paths.is_none() && gate.crates.is_none())
        .map(|gate| gate.name.as_str())
        .collect();
    assert_eq!(undeclared, ["whitespace"]);
}

#[test]
fn a_web_only_change_selects_no_rust_gate() {
    let selection = fixture(&["web/apps/ui/src/a.tsx"]);
    let running = running(&selection);
    for name in RUST_GATES {
        assert!(!running.contains(&name), "{name} runs for a web/ change");
    }
    for name in TYPESCRIPT_GATES {
        assert!(
            running.contains(&name),
            "{name} does not run for a web/ change"
        );
    }
}

#[test]
fn a_docs_only_change_selects_no_rust_or_typescript_gate() {
    let selection = fixture(&["docs/guide.md"]);
    let running = running(&selection);
    for name in RUST_GATES.iter().chain(&TYPESCRIPT_GATES) {
        assert!(!running.contains(name), "{name} runs for a docs/ change");
    }
    assert!(running.contains(&"whitespace"));
}

#[test]
fn a_glossary_change_selects_glossary_check() {
    for path in [
        ".mintswarm/glossary.yaml",
        ".mintswarm/glossary/a.yaml",
        "crates/glossary/src/lib.rs",
        "docs/architecture/tenets.md",
    ] {
        let selection = fixture(&[path]);
        assert!(
            running(&selection).contains(&"glossary-check"),
            "glossary-check does not run for {path}"
        );
    }
}

#[test]
fn every_run_all_entry_selects_every_gate() {
    let config = fixture_config();
    assert_eq!(config.run_all(), RUN_ALL);
    for path in RUN_ALL.iter().chain(&[".mintswarm/config.yaml"]) {
        let selection = fixture(&[path]);
        for gate in &selection.gates {
            assert!(gate.run, "{} does not run for {path}", gate.name);
            assert_eq!(gate.reason, format!("shared input changed: {path}"));
        }
    }
}

/// The Python gates whose paths come from the audit of their scripts' load closures; none of them
/// lists a path under `crates/github/`.
const AUDITED_PYTHON_GATES: [&str; 18] = [
    "agents-drift",
    "packs-selftest",
    "save-output-selftest",
    "msw-vcs-selftest",
    "plan-approval-selftest",
    "decomposition-approval-selftest",
    "landing-floor-selftest",
    "landing-facts-selftest",
    "landing-judgement-selftest",
    "landing-decision-selftest",
    "github-selftest",
    "ancestor-decisions-selftest",
    "readiness-selftest",
    "dependencies-selftest",
    "dependencies-prefetch-selftest",
    "commit-selftest",
    "gate-select-selftest",
    "run-gates-selftest",
];

#[test]
fn a_github_crate_change_selects_no_audited_python_gate() {
    let config = fixture_config();
    let view = Gates::new(&config, &SOURCES);
    for name in AUDITED_PYTHON_GATES {
        assert!(
            view.run.iter().any(|gate| gate.name == name),
            "{name} is a gate"
        );
    }
    let selection = fixture(&["crates/github/src/lib.rs"]);
    let running = running(&selection);
    for name in AUDITED_PYTHON_GATES {
        assert!(
            !running.contains(&name),
            "{name} runs for a crates/github/ change"
        );
    }
    assert!(running.contains(&"rust-test"));
}
