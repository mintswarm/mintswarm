//! The gate selection rule: each of the five steps with its reason, the fallback, config order,
//! the config's own change, case-insensitive matching, the order-independent reasons and the empty
//! selection. Load errors are checked by class and by our own wording only, never by the YAML
//! parser's.

use mintswarm_config::RunGate;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::gate_select::{
    Error, FALLBACK, Gate, Gates, Mode, Selection, Unit, load, select,
};

/// The sections every config needs besides `pipeline.gates`.
const PIPELINE: &str = "components: {}
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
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
        format!(
            "{PIPELINE}  gates:\n    run_all: [\"Cargo.toml\"]\n    run:\n      \
             - name: whitespace\n        command: \"true\"\n      \
             - name: alpha\n        command: \"true\"\n        paths: [\"a/**\"]\n"
        )
        .as_bytes(),
    )
    .expect("the config loads");
    let view = Gates::from(&config);
    assert_eq!(view.run_all, ["Cargo.toml"]);
    assert_eq!(view.run.len(), 2);
    assert_eq!(view.run[1].paths.as_deref(), Some(&["a/**".to_owned()][..]));
}

#[test]
fn load_reports_the_tree() {
    let message = |bytes: &[u8]| match load(bytes) {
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

// --- the coarse gate paths of the repository's config -------------------------------------------

/// A copy of `.mintswarm/config.yaml`'s `pipeline.gates` block, so that the selection cases read
/// no live repository file.
const COARSE: &str = include_str!("fixtures/gate_select/coarse-gates.yaml");

/// The gates whose command builds Rust.
const RUST_GATES: [&str; 15] = [
    "rust-format",
    "rust-lint",
    "rust-test",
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
];

/// The TypeScript gates.
const TYPESCRIPT_GATES: [&str; 4] = [
    "typescript-typecheck",
    "typescript-lint",
    "typescript-format",
    "typescript-test",
];

/// The selection the coarse fixture gives for `changed`.
fn coarse(changed: &[&str]) -> Selection {
    let config = load(COARSE.as_bytes()).expect("the coarse fixture loads");
    select(Gates::from(&config), &strings(changed), Mode::Diff).expect("a selection")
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

#[test]
fn every_coarse_gate_but_whitespace_declares_paths() {
    let config = load(COARSE.as_bytes()).expect("the coarse fixture loads");
    let view = Gates::from(&config);
    for name in RUST_GATES.iter().chain(&TYPESCRIPT_GATES) {
        assert!(
            view.run.iter().any(|gate| gate.name == *name),
            "{name} is a gate"
        );
    }
    let undeclared: Vec<&str> = view
        .run
        .iter()
        .filter(|gate| gate.paths.is_none())
        .map(|gate| gate.name.as_str())
        .collect();
    assert_eq!(undeclared, ["whitespace"]);
}

#[test]
fn a_web_only_change_selects_no_rust_gate() {
    let selection = coarse(&["web/apps/ui/src/a.tsx"]);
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
    let selection = coarse(&["docs/guide.md"]);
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
        let selection = coarse(&[path]);
        assert!(
            running(&selection).contains(&"glossary-check"),
            "glossary-check does not run for {path}"
        );
    }
}

#[test]
fn every_run_all_entry_selects_every_gate() {
    let config = load(COARSE.as_bytes()).expect("the coarse fixture loads");
    let mut shared = config.run_all().to_vec();
    assert!(shared.iter().any(|path| path == ".mintswarm/config.yaml"));
    shared.push(".mintswarm/config.yaml".to_owned());
    for path in &shared {
        let selection = coarse(&[path.as_str()]);
        for gate in &selection.gates {
            assert!(gate.run, "{} does not run for {path}", gate.name);
            assert_eq!(gate.reason, format!("shared input changed: {path}"));
        }
    }
}

#[test]
fn every_file_a_rust_test_reads_outside_crates_selects_the_rust_gates() {
    for path in [
        "api/proto/mintswarm/watch/v1/watch.proto",
        "packaging/systemd/mintswarm-runner.service",
        "packaging/launchd/mintswarm-runner.plist",
        "defaults/activity/rules.yaml",
        "docs/architecture/metrics.md",
        "docs/architecture/authentication.md",
        ".mintswarm/stages.md",
        ".mintswarm/tenets.yaml",
        ".mintswarm/tenets/rust.yaml",
        ".claude/agents/msw-gates.md",
        ".mintswarm/dogfood/plan-approval/floor.py",
        ".dockerignore",
        "rustfmt.toml",
    ] {
        let selection = coarse(&[path]);
        let running = running(&selection);
        for name in ["rust-test", "rust-lint", "rust-test-postgres"] {
            assert!(running.contains(&name), "{name} does not run for {path}");
        }
    }
}

/// The Python gates whose paths come from the audit of their scripts' load closures; none of them
/// lists a path under `crates/github/`.
const AUDITED_PYTHON_GATES: [&str; 19] = [
    "agents-drift",
    "packs-check",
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
    let config = load(COARSE.as_bytes()).expect("the coarse fixture loads");
    let view = Gates::from(&config);
    for name in AUDITED_PYTHON_GATES {
        assert!(
            view.run.iter().any(|gate| gate.name == name),
            "{name} is a gate"
        );
    }
    let selection = coarse(&["crates/github/src/lib.rs"]);
    let running = running(&selection);
    for name in AUDITED_PYTHON_GATES {
        assert!(
            !running.contains(&name),
            "{name} runs for a crates/github/ change"
        );
    }
    assert!(running.contains(&"rust-test"));
}
