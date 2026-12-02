//! `pipeline.gates.run`, `pipeline.gates.run_all`, `pipeline.gates.crate_inputs` and
//! `pipeline.gates.toolchain`: the typed gate entries and the loader's own refusals, one case for
//! each. The variants are built from yq's JSON for the repository config. Per-entry cases change
//! entries 0 to 2 (`whitespace`, `agents-drift` and `packs-check`), which no
//! `pipeline.gates.format` entry names, so the snapshot's formatters keep loading. Entry 0 is the
//! only one without paths, so cases that give entries `crates` leave it alone.

#![cfg(test)]

use mintswarm_config::{Crates, RepoConfig, RunGate, load_repo_config};
use serde_json::{Map, Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
}

fn gates_of(config: &mut Value) -> &mut Map<String, Value> {
    config
        .pointer_mut("/pipeline/gates")
        .and_then(Value::as_object_mut)
        .expect("the config has a gates mapping")
}

/// The real config with `change` applied to its `gates` mapping.
fn with_gates(change: impl FnOnce(&mut Map<String, Value>)) -> Value {
    let mut config = real();
    change(gates_of(&mut config));
    config
}

/// The real config with `change` applied to `pipeline.gates.run[index]`.
fn with_entry(index: usize, change: impl FnOnce(&mut Map<String, Value>)) -> Value {
    with_gates(|gates| {
        let entry = gates
            .get_mut("run")
            .and_then(Value::as_array_mut)
            .and_then(|run| run.get_mut(index))
            .and_then(Value::as_object_mut)
            .expect("the snapshot has the entry");
        change(entry);
    })
}

fn load(config: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

/// Asserts that `config` is refused at `path` with `message`.
fn refused(config: Value, path: &str, message: &str) {
    let error = load(config).expect_err("the config is refused");
    assert_eq!(error.path(), path, "{error}");
    assert_eq!(error.message(), message, "{error}");
}

/// The snapshot's `pipeline.gates.run`, each entry as the loader reads it without changes, its
/// `paths` and `crates` kept as the snapshot gives them.
fn snapshot_gates() -> Vec<RunGate> {
    real()
        .pointer("/pipeline/gates/run")
        .and_then(Value::as_array)
        .expect("the snapshot has pipeline.gates.run")
        .iter()
        .map(|entry| RunGate {
            name: entry["name"].as_str().expect("a name").to_owned(),
            command: entry["command"].as_str().expect("a command").to_owned(),
            timeout: 1800,
            paths: entry.get("paths").and_then(Value::as_array).map(|globs| {
                globs
                    .iter()
                    .map(|glob| glob.as_str().expect("a glob").to_owned())
                    .collect()
            }),
            crates: entry.get("crates").map(|crates| match crates {
                Value::String(word) if word == "workspace" => Crates::Workspace,
                Value::Array(names) => Crates::List(
                    names
                        .iter()
                        .map(|name| name.as_str().expect("a crate name").to_owned())
                        .collect(),
                ),
                other => panic!("crates is workspace or a list, not {other}"),
            }),
            cache: entry.get("cache").and_then(Value::as_bool).unwrap_or(true),
        })
        .collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|&item| item.to_owned()).collect()
}

#[test]
fn gates_load_with_their_fields_in_order() {
    let config = with_gates(|gates| {
        let run = gates
            .get_mut("run")
            .and_then(Value::as_array_mut)
            .expect("the snapshot has pipeline.gates.run");
        run[1]["paths"] = json!(["**/*.rs", "docs/**"]);
        run[1]["timeout"] = json!(60);
        gates.insert(
            "run_all".to_owned(),
            json!(["Cargo.toml", "rust-toolchain.toml"]),
        );
    });
    let loaded = load(config).expect("the config loads");

    let mut expected = snapshot_gates();
    expected[1].paths = Some(strings(&["**/*.rs", "docs/**"]));
    expected[1].timeout = 60;
    assert_eq!(loaded.gates(), expected);
    assert_eq!(loaded.gates()[0].name, "whitespace");
    assert_eq!(
        loaded.gates()[0].command,
        "python3 -I .mintswarm/dogfood/project-setup.py diff-check"
    );
    assert_eq!(loaded.gates()[0].timeout, 1800);
    assert_eq!(loaded.gates()[0].paths, None);
    assert_eq!(
        loaded.run_all(),
        strings(&["Cargo.toml", "rust-toolchain.toml"])
    );
}

#[test]
fn run_all_reads_as_empty_when_absent_null_or_empty() {
    let absent = with_gates(|gates| {
        gates.remove("run_all");
    });
    let loaded = load(absent).expect("the config loads");
    assert!(loaded.run_all().is_empty());
    assert_eq!(loaded.gates(), snapshot_gates());
    for value in [Value::Null, json!([])] {
        let config = with_gates(|gates| {
            gates.insert("run_all".to_owned(), value.clone());
        });
        let loaded = load(config).expect("the config loads");
        assert!(loaded.run_all().is_empty(), "run_all: {value}");
    }
}

#[test]
fn paths_must_be_a_non_empty_list_of_non_empty_strings() {
    for value in [json!([]), json!([""]), json!("x"), Value::Null] {
        refused(
            with_entry(0, |entry| {
                entry.insert("paths".to_owned(), value.clone());
            }),
            "pipeline.gates.run[0].paths",
            "must be a non-empty list of non-empty strings",
        );
    }
}

#[test]
fn a_missing_name_is_refused() {
    refused(
        with_entry(0, |entry| {
            entry.remove("name");
        }),
        "pipeline.gates.run[0].name",
        "is missing",
    );
}

#[test]
fn an_empty_name_is_refused() {
    for value in ["", "  "] {
        refused(
            with_entry(0, |entry| {
                entry.insert("name".to_owned(), json!(value));
            }),
            "pipeline.gates.run[0].name",
            "must be a non-empty string",
        );
    }
}

#[test]
fn the_name_gates_matrix_is_reserved() {
    refused(
        with_entry(0, |entry| {
            entry.insert("name".to_owned(), json!("gates-matrix"));
        }),
        "pipeline.gates.run[0].name",
        "gates-matrix is reserved for the CI job that reads pipeline.gates.run",
    );
}

#[test]
fn a_name_given_twice_is_refused() {
    refused(
        with_entry(1, |entry| {
            entry.insert("name".to_owned(), json!("whitespace"));
        }),
        "pipeline.gates.run[1].name",
        "whitespace is already the name of pipeline.gates.run[0]",
    );
}

#[test]
fn a_missing_command_is_refused() {
    refused(
        with_entry(0, |entry| {
            entry.remove("command");
        }),
        "pipeline.gates.run[0].command",
        "is missing",
    );
}

#[test]
fn an_empty_command_is_refused() {
    for value in ["", "  "] {
        refused(
            with_entry(0, |entry| {
                entry.insert("command".to_owned(), json!(value));
            }),
            "pipeline.gates.run[0].command",
            "must be a non-empty string",
        );
    }
}

#[test]
fn an_empty_run_is_refused() {
    refused(
        with_gates(|gates| {
            gates.insert("run".to_owned(), json!([]));
        }),
        "pipeline.gates.run",
        "must hold at least one gate",
    );
}

#[test]
fn a_run_in_which_every_entry_has_paths_is_refused() {
    let config = with_gates(|gates| {
        for entry in gates
            .get_mut("run")
            .and_then(Value::as_array_mut)
            .expect("the snapshot has pipeline.gates.run")
        {
            entry["paths"] = json!(["**"]);
        }
    });
    refused(
        config,
        "pipeline.gates.run",
        "needs at least one entry without paths or crates, so that a change always selects a gate",
    );
}

#[test]
fn a_run_in_which_every_entry_has_paths_or_crates_is_refused() {
    let config = with_gates(|gates| {
        for (index, entry) in gates
            .get_mut("run")
            .and_then(Value::as_array_mut)
            .expect("the snapshot has pipeline.gates.run")
            .iter_mut()
            .enumerate()
        {
            if index == 0 {
                entry["crates"] = json!(["mintswarm-runner"]);
            } else {
                entry["paths"] = json!(["**"]);
            }
        }
    });
    refused(
        config,
        "pipeline.gates.run",
        "needs at least one entry without paths or crates, so that a change always selects a gate",
    );
}

#[test]
fn the_name_gates_is_reserved() {
    refused(
        with_entry(0, |entry| {
            entry.insert("name".to_owned(), json!("gates"));
        }),
        "pipeline.gates.run[0].name",
        "gates is reserved for the CI job that stands for the whole run",
    );
}

#[test]
fn crates_load_as_workspace_or_a_list() {
    let config = with_gates(|gates| {
        let run = gates
            .get_mut("run")
            .and_then(Value::as_array_mut)
            .expect("the snapshot has pipeline.gates.run");
        run[1]["crates"] = json!("workspace");
        run[1]["command"] = json!("cargo nextest run {packages} && cargo doc {packages}");
        run[2]["crates"] = json!(["a", "b"]);
    });
    let loaded = load(config).expect("the config loads");
    assert_eq!(loaded.gates()[0].crates, None);
    assert_eq!(loaded.gates()[1].crates, Some(Crates::Workspace));
    assert_eq!(
        loaded.gates()[2].crates,
        Some(Crates::List(strings(&["a", "b"])))
    );
    assert_eq!(loaded.gates()[3].crates, None);

    let lib = with_entry(1, |entry| {
        entry.insert("crates".to_owned(), json!("workspace"));
        entry.insert(
            "command".to_owned(),
            json!("cargo test --doc {lib_packages}"),
        );
    });
    let loaded = load(lib).expect("the config loads");
    assert_eq!(loaded.gates()[1].crates, Some(Crates::Workspace));
}

#[test]
fn crates_must_be_workspace_or_a_non_empty_list() {
    for value in [
        json!("all"),
        json!([]),
        json!(3),
        Value::Null,
        json!({"a": 1}),
    ] {
        refused(
            with_entry(1, |entry| {
                entry.insert("crates".to_owned(), value.clone());
            }),
            "pipeline.gates.run[1].crates",
            "must be workspace or a non-empty list of crate names",
        );
    }
}

#[test]
fn crate_names_must_be_non_empty_strings() {
    for value in [json!(["a", ""]), json!(["a", " "]), json!(["a", 1])] {
        refused(
            with_entry(1, |entry| {
                entry.insert("crates".to_owned(), value.clone());
            }),
            "pipeline.gates.run[1].crates[1]",
            "must be a non-empty string",
        );
    }
}

#[test]
fn a_crate_listed_twice_is_refused() {
    refused(
        with_entry(1, |entry| {
            entry.insert("crates".to_owned(), json!(["a", "b", "a"]));
        }),
        "pipeline.gates.run[1].crates[2]",
        "a is already listed at pipeline.gates.run[1].crates[0]",
    );
}

#[test]
fn a_workspace_command_without_a_placeholder_is_refused() {
    refused(
        with_entry(1, |entry| {
            entry.insert("crates".to_owned(), json!("workspace"));
            entry.insert("command".to_owned(), json!("cargo test --workspace"));
        }),
        "pipeline.gates.run[1].command",
        "a crates: workspace command must hold {packages} or {lib_packages}",
    );
}

#[test]
fn a_workspace_command_with_both_placeholders_is_refused() {
    refused(
        with_entry(1, |entry| {
            entry.insert("crates".to_owned(), json!("workspace"));
            entry.insert(
                "command".to_owned(),
                json!("cargo test {packages} && cargo test --doc {lib_packages}"),
            );
        }),
        "pipeline.gates.run[1].command",
        "a crates: workspace command must hold only one of {packages} and {lib_packages}",
    );
}

#[test]
fn a_placeholder_outside_a_workspace_command_is_refused() {
    let on_list = with_entry(1, |entry| {
        entry.insert("crates".to_owned(), json!(["a"]));
        entry.insert("command".to_owned(), json!("cargo test {packages}"));
    });
    let undeclared = with_entry(1, |entry| {
        entry.insert(
            "command".to_owned(),
            json!("cargo test --doc {lib_packages}"),
        );
    });
    for config in [on_list, undeclared] {
        refused(
            config,
            "pipeline.gates.run[1].command",
            "only a crates: workspace command may hold {packages} or {lib_packages}",
        );
    }
}

#[test]
fn crate_inputs_load_by_crate_name() {
    let config = with_gates(|gates| {
        gates.insert(
            "crate_inputs".to_owned(),
            json!({"b": ["api/**"], "a": ["assets/**", "x.txt"]}),
        );
    });
    let loaded = load(config).expect("the config loads");
    let inputs: Vec<(&str, &[String])> = loaded
        .crate_inputs()
        .iter()
        .map(|(name, globs)| (name.as_str(), globs.as_slice()))
        .collect();
    assert_eq!(
        inputs,
        [
            ("a", &strings(&["assets/**", "x.txt"])[..]),
            ("b", &strings(&["api/**"])[..]),
        ]
    );
    let absent = with_gates(|gates| {
        gates.remove("crate_inputs");
    });
    assert!(
        load(absent)
            .expect("the config loads")
            .crate_inputs()
            .is_empty()
    );
    let null = with_gates(|gates| {
        gates.insert("crate_inputs".to_owned(), Value::Null);
    });
    assert!(
        load(null)
            .expect("the config loads")
            .crate_inputs()
            .is_empty()
    );
}

#[test]
fn crate_inputs_must_be_a_mapping() {
    for value in [json!(["a"]), json!("a"), json!(1)] {
        refused(
            with_gates(|gates| {
                gates.insert("crate_inputs".to_owned(), value.clone());
            }),
            "pipeline.gates.crate_inputs",
            "must be a mapping from crate names to lists of globs",
        );
    }
}

#[test]
fn crate_inputs_need_non_empty_glob_lists() {
    for value in [json!([]), json!([""]), json!("api/**"), Value::Null] {
        refused(
            with_gates(|gates| {
                gates.insert("crate_inputs".to_owned(), json!({"a": value.clone()}));
            }),
            "pipeline.gates.crate_inputs.a",
            "must be a non-empty list of non-empty strings",
        );
    }
}

#[test]
fn crate_inputs_need_crate_names() {
    refused(
        with_gates(|gates| {
            gates.insert("crate_inputs".to_owned(), json!({" ": ["api/**"]}));
        }),
        "pipeline.gates.crate_inputs",
        "must not have an empty crate name",
    );
}

#[test]
fn run_all_must_be_a_list_of_non_empty_strings() {
    for value in [json!("x"), json!([""])] {
        refused(
            with_gates(|gates| {
                gates.insert("run_all".to_owned(), value.clone());
            }),
            "pipeline.gates.run_all",
            "must be a list of non-empty strings",
        );
    }
}

#[test]
fn cache_loads_as_a_boolean_true_by_default() {
    let loaded = load(real()).expect("the snapshot loads");
    // a gate without `cache` is cached; one with it takes its value
    let caches = |gates: &[RunGate]| -> Vec<(String, bool)> {
        gates
            .iter()
            .map(|gate| (gate.name.clone(), gate.cache))
            .collect()
    };
    assert_eq!(caches(loaded.gates()), caches(&snapshot_gates()));
    assert!(loaded.gates().iter().any(|gate| gate.cache));
    for value in [true, false] {
        let config = with_entry(1, |entry| {
            entry.insert("cache".to_owned(), json!(value));
        });
        let loaded = load(config).expect("the config loads");
        let mut expected = snapshot_gates();
        expected[1].cache = value;
        assert_eq!(loaded.gates(), expected, "cache: {value}");
    }
}

#[test]
fn cache_must_be_true_or_false() {
    for value in [json!("true"), json!(1), Value::Null] {
        refused(
            with_entry(0, |entry| {
                entry.insert("cache".to_owned(), value.clone());
            }),
            "pipeline.gates.run[0].cache",
            "must be true or false",
        );
    }
}

#[test]
fn toolchain_loads_as_a_list_of_strings() {
    let absent = with_gates(|gates| {
        gates.remove("toolchain");
    });
    assert!(
        load(absent)
            .expect("the config loads")
            .toolchain()
            .is_empty()
    );
    for value in [Value::Null, json!([])] {
        let config = with_gates(|gates| {
            gates.insert("toolchain".to_owned(), value.clone());
        });
        let loaded = load(config).expect("the config loads");
        assert!(loaded.toolchain().is_empty(), "toolchain: {value}");
    }
    let config = with_gates(|gates| {
        gates.insert(
            "toolchain".to_owned(),
            json!(["rustc -vV", "cargo --version"]),
        );
    });
    let loaded = load(config).expect("the config loads");
    assert_eq!(
        loaded.toolchain(),
        strings(&["rustc -vV", "cargo --version"])
    );
    assert_eq!(loaded.gates(), snapshot_gates());
}

#[test]
fn toolchain_must_be_a_list_of_non_empty_strings() {
    for value in [
        json!({"rustc": "-vV"}),
        json!("rustc -vV"),
        json!(["rustc -vV", ""]),
        json!(["rustc -vV", 1]),
    ] {
        refused(
            with_gates(|gates| {
                gates.insert("toolchain".to_owned(), value.clone());
            }),
            "pipeline.gates.toolchain",
            "must be a list of non-empty strings",
        );
    }
}

#[test]
fn formatters_need_their_gates_when_run_is_null() {
    let config = with_gates(|gates| {
        gates.insert("run".to_owned(), Value::Null);
    });
    let error = load(config).expect_err("the config is refused");
    assert_eq!(error.path(), "pipeline.gates.format[0].gate", "{error}");
}

#[test]
fn an_absent_or_null_run_loads_with_no_gates() {
    let absent = with_gates(|gates| {
        gates.remove("run");
        gates.remove("format");
    });
    let null = with_gates(|gates| {
        gates.insert("run".to_owned(), Value::Null);
        gates.remove("format");
    });
    for config in [absent, null] {
        let loaded = load(config).expect("the config loads");
        assert!(loaded.gates().is_empty());
    }
}

#[test]
fn an_absent_or_null_gates_loads_with_no_gates() {
    let mut absent = real();
    absent
        .pointer_mut("/pipeline")
        .and_then(Value::as_object_mut)
        .expect("the config has a pipeline mapping")
        .remove("gates");
    let mut null = real();
    null["pipeline"]["gates"] = Value::Null;
    for config in [absent, null] {
        let loaded = load(config).expect("the config loads");
        assert!(loaded.gates().is_empty());
        assert!(loaded.run_all().is_empty());
    }
}
