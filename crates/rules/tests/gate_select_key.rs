//! The gate keys of the gate selection rule and `mark`, on the curated `cargo metadata --no-deps`
//! capture and literal tree entries: the pinned canonical JSON, what changes a key and what does
//! not, the config entering only through `paths`, each case of a unit with no key with its
//! positive control, and a round where only `xtask` is uncached.
//!
//! Every test that is not about changed declarations gives the tree exactly the merge base's
//! declarations, so that a difference between the two never nulls a key unseen.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use mintswarm_config::{CONFIG_FILE, Crates, DEFINITIONS_DIR, LIB_PACKAGES, PACKAGES, RunGate};
use mintswarm_rules::gate_select::key::{canonical, probe_hash};
use mintswarm_rules::gate_select::{
    Base, Declarations, Gates, Graph, Input, Keying, Mode, Pass, ProbeStatus, Selection, Toolchain,
    mark, select_keyed,
};
use sha2::{Digest, Sha256};

/// The paths of the config's source documents: the one transitional `config.yaml`.
static SOURCES: LazyLock<Vec<String>> =
    LazyLock::new(|| vec![format!("{DEFINITIONS_DIR}/{CONFIG_FILE}")]);

const METADATA: &[u8] = include_bytes!("fixtures/gate_select/metadata.json");

const RUST_TEST: &str = "cargo nextest run --no-tests=pass {packages}";
const RUST_DOC: &str = "cargo test --doc {lib_packages}";

fn graph() -> Graph {
    Graph::from_metadata(METADATA).expect("the capture is a member graph")
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// A gate named `name` running `command`, over `paths`, declaring `crates`.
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

/// `whitespace` (no declaration), `rust-test` (`{packages}`), `rust-doc` (`{lib_packages}`),
/// `xtask-check` (`crates: [xtask]`) and `alpha` (`a/**`).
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
        gate("alpha", "check alpha", Some(&["a/**"]), None),
    ]
}

/// The merge-base declarations of `gates`, with `run_all`, `assets/**` as `mid`'s inputs and
/// one `rustc -vV` probe.
fn declare(gates: &[RunGate], run_all: &[&str]) -> Declarations {
    Declarations {
        crates: gates
            .iter()
            .filter_map(|gate| Some((gate.name.clone(), gate.crates.clone()?)))
            .collect(),
        crate_inputs: BTreeMap::from([("mid".to_owned(), strings(&["assets/**"]))]),
        paths: gates
            .iter()
            .filter_map(|gate| Some((gate.name.clone(), gate.paths.clone()?)))
            .collect(),
        names: gates.iter().map(|gate| gate.name.clone()).collect(),
        uncached: gates
            .iter()
            .filter(|gate| !gate.cache)
            .map(|gate| gate.name.clone())
            .collect(),
        run_all: strings(run_all),
        toolchain: strings(&["rustc -vV"]),
    }
}

/// A 40-digit blob id from `seed`.
fn blob(seed: u32) -> String {
    format!("{seed:040x}")
}

/// The head's tree.
fn entries() -> Vec<Input> {
    [
        ".mintswarm/config.yaml",
        ".mintswarm/glossary.yaml",
        "Cargo.lock",
        "Cargo.toml",
        "a/x.txt",
        "assets/logo.svg",
        "conf/c.txt",
        "crates/base/Cargo.toml",
        "crates/base/src/lib.rs",
        "crates/mid/Cargo.toml",
        "crates/mid/src/lib.rs",
        "crates/quiet/Cargo.toml",
        "crates/quiet/src/lib.rs",
        "crates/tool/Cargo.toml",
        "crates/tool/build.rs",
        "crates/tool/src/lib.rs",
        "web/app.ts",
        "xtask/Cargo.toml",
        "xtask/src/main.rs",
    ]
    .iter()
    .zip(1..)
    .map(|(path, seed)| Input {
        path: (*path).to_owned(),
        mode: 0o100_644,
        blob: blob(seed),
    })
    .collect()
}

/// The entries with the blob of `path` replaced by `seed`'s.
fn with_blob(mut inputs: Vec<Input>, path: &str, seed: u32) -> Vec<Input> {
    let entry = inputs
        .iter_mut()
        .find(|input| input.path == path)
        .expect("the tree has the path");
    entry.blob = blob(seed);
    inputs
}

/// The entries with a symbolic link at `path`.
fn with_link(mut inputs: Vec<Input>, path: &str) -> Vec<Input> {
    inputs.push(Input {
        path: path.to_owned(),
        mode: 0o120_000,
        blob: blob(999),
    });
    inputs
}

fn toolchain(stdout: &[u8]) -> Toolchain {
    Toolchain {
        host: "linux-x86_64".to_owned(),
        probes: vec![(
            "rustc -vV".to_owned(),
            probe_hash(ProbeStatus::Exited(0), stdout, b""),
        )],
    }
}

/// One keyed selection: the tree's gates and `run_all`, the merge base's declarations, the
/// changed paths, the mode, the head's entries, the toolchain, and the tree's `crate_inputs` and
/// `toolchain`, which default to the merge base's.
struct Case {
    run: Vec<RunGate>,
    run_all: Vec<String>,
    declarations: Declarations,
    changed: Vec<String>,
    mode: Mode,
    inputs: Vec<Input>,
    toolchain: Toolchain,
    tree_crate_inputs: Option<BTreeMap<String, Vec<String>>>,
    tree_toolchain: Option<Vec<String>>,
}

impl Case {
    /// [`tree`] with `run_all` `Cargo.lock`, declared alike at the merge base, for `changed`.
    fn new(changed: &[&str]) -> Case {
        Case::of(tree(), changed)
    }

    /// `run` with `run_all` `Cargo.lock`, declared alike at the merge base, for `changed`.
    fn of(run: Vec<RunGate>, changed: &[&str]) -> Case {
        let declarations = declare(&run, &["Cargo.lock"]);
        Case {
            run,
            run_all: strings(&["Cargo.lock"]),
            declarations,
            changed: strings(changed),
            mode: Mode::Diff,
            inputs: entries(),
            toolchain: toolchain(b"rustc 1.90.0\n"),
            tree_crate_inputs: None,
            tree_toolchain: None,
        }
    }

    fn select(&self) -> Selection {
        let graph = graph();
        let tree_crate_inputs = self
            .tree_crate_inputs
            .as_ref()
            .unwrap_or(&self.declarations.crate_inputs);
        let tree_toolchain = self
            .tree_toolchain
            .as_ref()
            .unwrap_or(&self.declarations.toolchain);
        select_keyed(
            Gates {
                run: &self.run,
                run_all: &self.run_all,
                sources: &SOURCES,
            },
            Base {
                declarations: &self.declarations,
                graph: Some(&graph),
            },
            &self.changed,
            self.mode,
            &Keying {
                inputs: &self.inputs,
                object_format: "sha1",
                toolchain: &self.toolchain,
                tree_crate_inputs,
                tree_toolchain,
            },
        )
        .expect("a selection")
    }
}

/// The key of `gate`'s unit for `krate`, or of its one unit with no crate.
fn key_of(selection: &Selection, gate: &str, krate: Option<&str>) -> Option<String> {
    let gate = selection
        .gates
        .iter()
        .find(|entry| entry.name == gate)
        .expect("the gate is in the selection");
    gate.units
        .iter()
        .find(|unit| unit.krate.as_deref() == krate)
        .unwrap_or_else(|| panic!("{} has a unit for {krate:?}", gate.name))
        .key
        .clone()
}

/// Asserts that `key` is `sha256:` and 64 lowercase hex digits.
fn keyed(key: Option<String>) -> String {
    let key = key.expect("a key");
    let hex = key.strip_prefix("sha256:").expect("a sha256: key");
    assert_eq!(hex.len(), 64, "{key}");
    assert!(
        hex.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "{key}"
    );
    key
}

/// Every key of `selection`, by gate and crate.
fn keys(selection: &Selection) -> Vec<(String, Option<String>, Option<String>)> {
    selection
        .gates
        .iter()
        .flat_map(|gate| {
            gate.units
                .iter()
                .map(|unit| (gate.name.clone(), unit.krate.clone(), unit.key.clone()))
        })
        .collect()
}

/// After `mark`: `cached` exactly when there is a `pass`, and only with a key; `command` is
/// `None` exactly when the gate runs and every unit is cached, or when it holds a placeholder and
/// has no unit; no command keeps a placeholder or names a cached crate.
fn marked_invariants(selection: &Selection, run: &[RunGate]) {
    for (gate, entry) in selection.gates.iter().zip(run) {
        for unit in &gate.units {
            assert_eq!(unit.cached, unit.pass.is_some(), "{}: pass", gate.name);
            if unit.cached {
                assert!(unit.key.is_some(), "{}: a cached unit has a key", gate.name);
            }
        }
        let placeholder = entry.command.contains(PACKAGES) || entry.command.contains(LIB_PACKAGES);
        let all_cached = !gate.units.is_empty() && gate.units.iter().all(|unit| unit.cached);
        assert_eq!(
            gate.command.is_none(),
            (gate.run && all_cached) || (placeholder && gate.units.is_empty()),
            "{}: command",
            gate.name
        );
        if let Some(command) = &gate.command {
            assert!(
                !command.contains(PACKAGES) && !command.contains(LIB_PACKAGES),
                "{}: {command}",
                gate.name
            );
            let words: Vec<&str> = command.split_whitespace().collect();
            for unit in gate.units.iter().filter(|unit| unit.cached) {
                if let Some(krate) = &unit.krate {
                    assert!(
                        !words.windows(2).any(|pair| pair == ["-p", krate.as_str()]),
                        "{}: {command} names cached {krate}",
                        gate.name
                    );
                }
            }
        }
    }
}

// --- the key ----------------------------------------------------------------------------------

#[test]
fn the_canonical_json_of_a_fixture_unit_is_pinned() {
    let mut case = Case::new(&["crates/base/src/lib.rs"]);
    case.toolchain = Toolchain {
        host: "linux-x86_64".to_owned(),
        probes: vec![("rustc -vV".to_owned(), format!("sha256:{}", "1".repeat(64)))],
    };
    let expected = concat!(
        r#"{"command":"cargo nextest run --no-tests=pass -p mid","#,
        r#""inputs":["#,
        r#"["Cargo.lock","100644","0000000000000000000000000000000000000003"],"#,
        r#"["assets/logo.svg","100644","0000000000000000000000000000000000000006"],"#,
        r#"["crates/base/Cargo.toml","100644","0000000000000000000000000000000000000008"],"#,
        r#"["crates/base/src/lib.rs","100644","0000000000000000000000000000000000000009"],"#,
        r#"["crates/mid/Cargo.toml","100644","000000000000000000000000000000000000000a"],"#,
        r#"["crates/mid/src/lib.rs","100644","000000000000000000000000000000000000000b"]],"#,
        r#""key_rule":1,"object_format":"sha1","#,
        r#""toolchain":{"host":"linux-x86_64","probes":[["rustc -vV","sha256:"#,
        "1111111111111111111111111111111111111111111111111111111111111111",
        r#""]]},"unit":"mid"}"#,
    );
    let inputs = entries();
    let set: Vec<&Input> = inputs
        .iter()
        .filter(|input| {
            input.path == "Cargo.lock"
                || input.path.starts_with("assets/")
                || input.path.starts_with("crates/base/")
                || input.path.starts_with("crates/mid/")
        })
        .rev()
        .collect();
    assert_eq!(
        canonical(
            "cargo nextest run --no-tests=pass -p mid",
            Some("mid"),
            &set,
            "sha1",
            &case.toolchain
        ),
        expected
    );
    let hex: String = Sha256::digest(expected.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        key_of(&case.select(), "rust-test", Some("mid")),
        Some(format!("sha256:{hex}"))
    );
}

#[test]
fn the_probe_hash_encoding_is_pinned() {
    let digest = |bytes: &[u8]| -> String {
        let hex: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("sha256:{hex}")
    };
    assert_eq!(
        probe_hash(ProbeStatus::Exited(0), b"rustc 1.90.0\n", b"warn\n"),
        digest(b"status exit 0\nstdout 13\nrustc 1.90.0\nstderr 5\nwarn\n")
    );
    assert_eq!(
        probe_hash(ProbeStatus::Signalled, b"x", b""),
        digest(b"status signal\nstdout 1\nxstderr 0\n")
    );
    for (status, word) in [
        (ProbeStatus::NotStarted, "not started"),
        (ProbeStatus::TimedOut, "timed out"),
        (ProbeStatus::OutputOverLimit, "output over limit"),
        (ProbeStatus::ReadFailed, "read failed"),
    ] {
        assert_eq!(
            probe_hash(status, b"ignored", b"ignored"),
            digest(format!("status {word}\nstdout 0\nstderr 0\n").as_bytes())
        );
    }
}

#[test]
fn a_changed_input_blob_command_or_probe_changes_the_key() {
    let changed = ["crates/base/src/lib.rs"];
    let before = keyed(key_of(
        &Case::new(&changed).select(),
        "rust-test",
        Some("mid"),
    ));

    let mut case = Case::new(&changed);
    case.inputs = with_blob(entries(), "crates/mid/src/lib.rs", 500);
    assert_ne!(
        key_of(&case.select(), "rust-test", Some("mid")),
        Some(before.clone())
    );

    let mut case = Case::new(&changed);
    case.inputs = with_blob(entries(), "web/app.ts", 500);
    assert_eq!(
        key_of(&case.select(), "rust-test", Some("mid")),
        Some(before.clone())
    );

    let mut case = Case::new(&changed);
    case.run[1].command = "cargo nextest run --no-tests=fail {packages}".to_owned();
    assert_ne!(
        key_of(&case.select(), "rust-test", Some("mid")),
        Some(before.clone())
    );

    let mut case = Case::new(&changed);
    case.toolchain = toolchain(b"rustc 1.91.0\n");
    assert_ne!(
        key_of(&case.select(), "rust-test", Some("mid")),
        Some(before)
    );
}

#[test]
fn the_config_enters_a_key_only_through_paths() {
    let run = vec![
        gate("whitespace", "check whitespace", None, None),
        gate("rust-test", RUST_TEST, None, Some(Crates::Workspace)),
        gate(
            "conf",
            "check conf",
            Some(&[".mintswarm/config.yaml", "conf/**"]),
            None,
        ),
        gate("alpha", "check alpha", Some(&["a/**"]), None),
    ];
    let run_all = [".mintswarm/config.yaml", ".mintswarm/**", "Cargo.lock"];
    let case = |inputs: Vec<Input>| {
        let mut case = Case::of(
            run.clone(),
            &["a/x.txt", "conf/c.txt", "crates/base/src/lib.rs"],
        );
        case.run_all = strings(&run_all);
        case.declarations = declare(&run, &run_all);
        case.inputs = inputs;
        case.select()
    };
    let before = case(entries());
    let after = case(with_blob(entries(), ".mintswarm/config.yaml", 500));
    keyed(key_of(&before, "conf", None));
    assert_ne!(key_of(&before, "conf", None), key_of(&after, "conf", None));
    keyed(key_of(&before, "alpha", None));
    assert_eq!(
        key_of(&before, "alpha", None),
        key_of(&after, "alpha", None)
    );
    for krate in ["base", "mid", "quiet", "tool", "xtask"] {
        keyed(key_of(&before, "rust-test", Some(krate)));
        assert_eq!(
            key_of(&before, "rust-test", Some(krate)),
            key_of(&after, "rust-test", Some(krate)),
            "{krate}"
        );
    }
    // The rest of `.mintswarm/**` still enters every key through `run_all`.
    let glossary = case(with_blob(entries(), ".mintswarm/glossary.yaml", 500));
    assert_ne!(
        key_of(&before, "alpha", None),
        key_of(&glossary, "alpha", None)
    );
}

// --- units with no key ------------------------------------------------------------------------

#[test]
fn undeclared_gate() {
    let changed = ["a/x.txt"];
    assert_eq!(
        key_of(&Case::new(&changed).select(), "whitespace", None),
        None
    );
    let mut run = tree();
    run[0].paths = Some(strings(&["**"]));
    keyed(key_of(
        &Case::of(run, &changed).select(),
        "whitespace",
        None,
    ));
}

#[test]
fn cache_false_gate() {
    let changed = ["a/x.txt"];
    let mut run = tree();
    run[4].cache = false;
    assert_eq!(
        key_of(&Case::of(run, &changed).select(), "alpha", None),
        None
    );
    keyed(key_of(&Case::new(&changed).select(), "alpha", None));
}

#[test]
fn gate_not_at_the_merge_base() {
    let changed = ["a/x.txt"];
    let mut case = Case::new(&changed);
    case.declarations = declare(&tree()[..4], &["Cargo.lock"]);
    assert_eq!(key_of(&case.select(), "alpha", None), None);
    keyed(key_of(&Case::new(&changed).select(), "alpha", None));
}

#[test]
fn n9_expansion() {
    let changed = ["crates/base/src/lib.rs"];
    let without = vec![
        gate("whitespace", "check whitespace", None, None),
        gate("rust-test", RUST_TEST, Some(&["crates/**"]), None),
    ];
    let selection = Case::of(without, &changed).select();
    assert_eq!(
        selection.gates[1].command.as_deref(),
        Some("cargo nextest run --no-tests=pass --workspace")
    );
    assert_eq!(key_of(&selection, "rust-test", None), None);
    let with = vec![
        gate("whitespace", "check whitespace", None, None),
        gate(
            "rust-test",
            RUST_TEST,
            Some(&["crates/**"]),
            Some(Crates::Workspace),
        ),
    ];
    keyed(key_of(
        &Case::of(with, &changed).select(),
        "rust-test",
        Some("base"),
    ));
}

#[test]
fn changed_manifest_in_the_closure() {
    let selection = Case::new(&["crates/base/src/lib.rs", "xtask/Cargo.toml"]).select();
    assert_eq!(key_of(&selection, "rust-test", Some("xtask")), None);
    assert_eq!(key_of(&selection, "xtask-check", None), None);
    for krate in ["base", "mid", "quiet", "tool"] {
        keyed(key_of(&selection, "rust-test", Some(krate)));
    }
    let control = Case::new(&["crates/base/src/lib.rs", "xtask/src/main.rs"]).select();
    keyed(key_of(&control, "rust-test", Some("xtask")));
    keyed(key_of(&control, "xtask-check", None));
    // A dependency's manifest is in the closure too.
    let deep = Case::new(&["crates/base/Cargo.toml"]).select();
    for krate in ["base", "mid", "quiet", "tool", "xtask"] {
        assert_eq!(key_of(&deep, "rust-test", Some(krate)), None, "{krate}");
    }
}

#[test]
fn root_manifest_changed() {
    let selection = Case::new(&["Cargo.toml", "a/x.txt"]).select();
    assert_eq!(key_of(&selection, "rust-test", None), None);
    assert_eq!(key_of(&selection, "xtask-check", None), None);
    keyed(key_of(&selection, "alpha", None));
    let control = Case::new(&["xtask/src/main.rs", "a/x.txt"]).select();
    keyed(key_of(&control, "xtask-check", None));
}

#[test]
fn mode_all_and_fallback() {
    let changed = ["crates/base/src/lib.rs", "a/x.txt"];
    for mode in [Mode::All, Mode::Fallback] {
        let mut case = Case::new(&changed);
        case.mode = mode;
        assert!(
            keys(&case.select()).iter().all(|(_, _, key)| key.is_none()),
            "{mode:?}"
        );
    }
    let control = Case::new(&changed).select();
    keyed(key_of(&control, "alpha", None));
    keyed(key_of(&control, "rust-test", Some("base")));
}

#[test]
fn workspace_gate_without_a_placeholder() {
    let changed = ["crates/base/src/lib.rs"];
    let run = vec![
        gate("whitespace", "check whitespace", None, None),
        gate(
            "clippy",
            "cargo clippy --workspace",
            None,
            Some(Crates::Workspace),
        ),
    ];
    assert_eq!(
        key_of(&Case::of(run, &changed).select(), "clippy", None),
        None
    );
    let run = vec![
        gate("whitespace", "check whitespace", None, None),
        gate(
            "clippy",
            "cargo clippy {packages}",
            None,
            Some(Crates::Workspace),
        ),
    ];
    keyed(key_of(
        &Case::of(run, &changed).select(),
        "clippy",
        Some("base"),
    ));
}

#[test]
fn changed_tree_declarations_null_the_keys() {
    let changed = ["crates/base/src/lib.rs", "a/x.txt"];
    let control = Case::new(&changed).select();
    keyed(key_of(&control, "alpha", None));
    keyed(key_of(&control, "rust-test", Some("base")));

    // A gate's own declarations differ: only that gate loses its keys.
    let mut case = Case::new(&changed);
    case.run[4].paths = Some(strings(&["a/**", "b/**"]));
    let selection = case.select();
    assert_eq!(key_of(&selection, "alpha", None), None);
    keyed(key_of(&selection, "rust-test", Some("base")));

    let mut case = Case::new(&changed);
    case.run[3].crates = Some(Crates::List(strings(&["xtask", "tool"])));
    assert_eq!(key_of(&case.select(), "xtask-check", None), None);

    let mut case = Case::new(&changed);
    case.declarations.uncached.insert("alpha".to_owned());
    assert_eq!(key_of(&case.select(), "alpha", None), None);

    // The run-wide declarations differ: every key is null.
    let mut case = Case::new(&changed);
    case.run_all = strings(&["Cargo.lock", "rust-toolchain.toml"]);
    let all_null = |selection: &Selection| keys(selection).iter().all(|(_, _, key)| key.is_none());
    assert!(all_null(&case.select()), "run_all");
    let mut case = Case::new(&changed);
    case.tree_crate_inputs = Some(BTreeMap::new());
    assert!(all_null(&case.select()), "crate_inputs");
    let mut case = Case::new(&changed);
    case.tree_toolchain = Some(strings(&["rustc -vV", "cargo -V"]));
    assert!(all_null(&case.select()), "toolchain");
}

#[test]
fn a_symlink_input_nulls_the_key() {
    let changed = ["a/x.txt"];
    let mut case = Case::new(&changed);
    case.inputs = with_link(entries(), "a/link");
    assert_eq!(key_of(&case.select(), "alpha", None), None);
    let mut control = Case::new(&changed);
    control.inputs = with_link(entries(), "z/link");
    keyed(key_of(&control.select(), "alpha", None));
}

#[test]
fn a_directory_symlink_reached_through_a_glob_nulls_the_key() {
    let changed = ["a/x.txt"];
    let mut run = tree();
    run[4].paths = Some(strings(&["a/**", "shared/**"]));
    let mut case = Case::of(run.clone(), &changed);
    case.inputs = with_link(entries(), "shared");
    assert_eq!(key_of(&case.select(), "alpha", None), None);
    let mut control = Case::of(run, &changed);
    control.inputs = with_link(entries(), "sharedness");
    keyed(key_of(&control.select(), "alpha", None));
}

// --- mark -------------------------------------------------------------------------------------

#[test]
fn a_round_where_only_xtask_is_uncached() {
    let case = Case::new(&["crates/base/src/lib.rs"]);
    let mut selection = case.select();
    let xtask = keyed(key_of(&selection, "rust-test", Some("xtask")));
    let pass = Pass {
        head: "c".repeat(40),
        recorded_at: "2026-12-01T10:00:00Z".to_owned(),
    };
    let passes: BTreeMap<String, Pass> = keys(&selection)
        .into_iter()
        .filter_map(|(_, _, key)| key)
        .filter(|key| *key != xtask)
        .map(|key| (key, pass.clone()))
        .collect();
    let gates = Gates {
        run: &case.run,
        run_all: &case.run_all,
        sources: &SOURCES,
    };
    mark(&mut selection, gates, &passes);
    marked_invariants(&selection, &case.run);

    let rust_test = &selection.gates[1];
    assert_eq!(
        rust_test.command.as_deref(),
        Some("cargo nextest run --no-tests=pass -p xtask")
    );
    for unit in &rust_test.units {
        let is_xtask = unit.krate.as_deref() == Some("xtask");
        assert_eq!(unit.cached, !is_xtask, "{:?}", unit.krate);
        assert_eq!(unit.pass.is_some(), !is_xtask, "{:?}", unit.krate);
    }
    let rust_doc = &selection.gates[2];
    assert!(rust_doc.run);
    assert_eq!(rust_doc.command, None);
    assert!(
        rust_doc
            .units
            .iter()
            .all(|unit| unit.pass == Some(pass.clone()))
    );

    // With no pass at all, every command stays as the selection expanded it.
    let mut fresh = case.select();
    let unmarked = fresh.clone();
    mark(&mut fresh, gates, &BTreeMap::new());
    marked_invariants(&fresh, &case.run);
    assert_eq!(fresh, unmarked);
}

#[test]
fn a_whole_gate_with_a_pass_has_no_command() {
    let case = Case::new(&["a/x.txt"]);
    let mut selection = case.select();
    let alpha = keyed(key_of(&selection, "alpha", None));
    let passes = BTreeMap::from([(
        alpha,
        Pass {
            head: "c".repeat(40),
            recorded_at: "2026-12-01T10:00:00Z".to_owned(),
        },
    )]);
    let gates = Gates {
        run: &case.run,
        run_all: &case.run_all,
        sources: &SOURCES,
    };
    mark(&mut selection, gates, &passes);
    marked_invariants(&selection, &case.run);
    let alpha = &selection.gates[4];
    assert!(alpha.run);
    assert_eq!(alpha.command, None);
    assert_eq!(
        selection.gates[0].command.as_deref(),
        Some("check whitespace")
    );
}
