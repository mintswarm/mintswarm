//! `pipeline.gates.format`: the formatters, each with its paths and the `pipeline.gates.run` entry
//! that checks it. The variants are built from yq's JSON for the repository config, whose
//! `pipeline.gates.run` holds `rust-format` and `rust-test`.

#![cfg(test)]

use mintswarm_config::{
    Formatter, ProjectConfigError, RepoConfig, document_formatters, load_repo_config,
};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
}

/// The real config with `pipeline.gates.format` set to `format`.
fn with_format(format: Value) -> Value {
    let mut config = real();
    config
        .pointer_mut("/pipeline/gates")
        .and_then(Value::as_object_mut)
        .expect("the config has a gates mapping")
        .insert("format".to_owned(), format);
    config
}

fn load(config: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

/// The formatters of `config` read alone through `document_formatters`, as the document
/// `config.yaml`.
fn alone(config: &Value) -> Result<Vec<Formatter>, ProjectConfigError> {
    let text = serde_json::to_string_pretty(config).expect("a JSON value serialises");
    document_formatters("config.yaml", text.as_bytes())
}

/// The key path of the check error in `error`, which must be a `Document` error naming
/// `config.yaml`.
fn alone_path(error: &ProjectConfigError) -> String {
    match error {
        ProjectConfigError::Document { document, error } => {
            assert_eq!(document, "config.yaml");
            error.path().to_owned()
        }
        other => panic!("not a document error: {other:?}"),
    }
}

fn rustfmt() -> Value {
    json!({
        "name": "rustfmt",
        "command": "cargo fmt --all",
        "paths": ["**/*.rs"],
        "gate": "rust-format",
    })
}

/// `rustfmt()` with `change` applied to its mapping.
fn entry(change: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Value {
    let mut entry = rustfmt();
    change(entry.as_object_mut().expect("the entry is a mapping"));
    entry
}

#[test]
fn formatters_load_with_their_fields() {
    let config = with_format(json!([
        rustfmt(),
        // The gate only has to be a `pipeline.gates.run` name; the snapshot's are rust-format and
        // rust-test.
        {
            "name": "taplo",
            "command": "taplo fmt",
            "paths": ["**/Cargo.toml", "rustfmt.toml"],
            "gate": "rust-test",
        },
    ]));
    let loaded = load(config).expect("the config loads");
    assert_eq!(
        loaded.formatters(),
        [
            Formatter {
                name: "rustfmt".to_owned(),
                command: "cargo fmt --all".to_owned(),
                paths: vec!["**/*.rs".to_owned()],
                gate: "rust-format".to_owned(),
            },
            Formatter {
                name: "taplo".to_owned(),
                command: "taplo fmt".to_owned(),
                paths: vec!["**/Cargo.toml".to_owned(), "rustfmt.toml".to_owned()],
                gate: "rust-test".to_owned(),
            },
        ]
    );
}

#[test]
fn missing_gate_names_entry_and_gate() {
    let config = with_format(json!([entry(|e| {
        e.insert("gate".to_owned(), json!("no-such-gate"));
    })]));
    let error = load(config).expect_err("an unknown gate is rejected");
    assert_eq!(error.path(), "pipeline.gates.format[0].gate");
    assert!(error.message().contains("rustfmt"), "{error}");
    assert!(error.message().contains("no-such-gate"), "{error}");
}

#[test]
fn invalid_entries_are_rejected() {
    type Case = (&'static str, Value, &'static str);
    let set = |key: &'static str, value: Value| {
        entry(move |e| {
            e.insert(key.to_owned(), value);
        })
    };
    let without = |key: &'static str| {
        entry(move |e| {
            e.remove(key);
        })
    };
    let cases: Vec<Case> = vec![
        (
            "unknown key",
            json!([set("extra", json!(true))]),
            "pipeline.gates.format[0].extra",
        ),
        (
            "missing command",
            json!([without("command")]),
            "pipeline.gates.format[0].command",
        ),
        (
            "empty command",
            json!([set("command", json!(""))]),
            "pipeline.gates.format[0].command",
        ),
        (
            "whitespace-only command",
            json!([set("command", json!("  \t"))]),
            "pipeline.gates.format[0].command",
        ),
        (
            "unsplittable command",
            json!([set("command", json!("echo 'a"))]),
            "pipeline.gates.format[0].command",
        ),
        (
            "missing paths",
            json!([without("paths")]),
            "pipeline.gates.format[0].paths",
        ),
        (
            "empty paths",
            json!([set("paths", json!([]))]),
            "pipeline.gates.format[0].paths",
        ),
        (
            "non-string path",
            json!([set("paths", json!(["**/*.rs", 3]))]),
            "pipeline.gates.format[0].paths",
        ),
        (
            "empty path",
            json!([set("paths", json!([""]))]),
            "pipeline.gates.format[0].paths",
        ),
        (
            "missing name",
            json!([without("name")]),
            "pipeline.gates.format[0].name",
        ),
        (
            "empty name",
            json!([set("name", json!(""))]),
            "pipeline.gates.format[0].name",
        ),
        (
            "whitespace-only name",
            json!([set("name", json!("  \t"))]),
            "pipeline.gates.format[0].name",
        ),
        (
            "non-string name",
            json!([set("name", json!(1))]),
            "pipeline.gates.format[0].name",
        ),
        (
            "missing gate",
            json!([without("gate")]),
            "pipeline.gates.format[0].gate",
        ),
        (
            "non-string gate",
            json!([set("gate", json!(1))]),
            "pipeline.gates.format[0].gate",
        ),
        (
            "entry not a mapping",
            json!(["rustfmt"]),
            "pipeline.gates.format[0]",
        ),
        (
            "duplicate name",
            json!([rustfmt(), set("command", json!("rustfmt"))]),
            "pipeline.gates.format[1].name",
        ),
    ];
    for (label, format, path) in cases {
        let config = with_format(format);
        let error = load(config.clone()).expect_err(label);
        assert_eq!(error.path(), path, "{label}: {error}");
        let error = alone(&config).expect_err(label);
        assert_eq!(alone_path(&error), path, "{label} alone: {error}");
    }
}

#[test]
fn alone_an_unknown_gate_is_accepted() {
    let config = with_format(json!([entry(|e| {
        e.insert("gate".to_owned(), json!("no-such-gate"));
    })]));
    let formatters = alone(&config).expect("the gate is not matched alone");
    assert_eq!(formatters.len(), 1);
    assert_eq!(formatters[0].gate, "no-such-gate");
    let error = load(config).expect_err("the full load matches the gate");
    assert_eq!(error.path(), "pipeline.gates.format[0].gate");
}

#[test]
fn alone_a_non_mapping_parent_is_refused_at_its_path() {
    let cases = [
        (json!({"pipeline": []}), "pipeline"),
        (json!({"pipeline": "x"}), "pipeline"),
        (json!({"pipeline": {"gates": 3}}), "pipeline.gates"),
        (json!({"pipeline": {"gates": ["a"]}}), "pipeline.gates"),
        (
            json!({"pipeline": {"gates": {"format": {"name": "rustfmt"}}}}),
            "pipeline.gates.format",
        ),
    ];
    for (config, path) in cases {
        let error = alone(&config).expect_err("a malformed parent");
        assert_eq!(alone_path(&error), path, "{config}");
    }
    let error = document_formatters("config.yaml", b"- a list\n").expect_err("a list root");
    assert_eq!(alone_path(&error), "");
}

#[test]
fn alone_absent_or_null_parents_read_as_none() {
    let cases = [
        json!({}),
        json!({"pipeline": null}),
        json!({"pipeline": {}}),
        json!({"pipeline": {"gates": null}}),
        json!({"pipeline": {"gates": {}}}),
        json!({"pipeline": {"gates": {"format": null}}}),
        json!({"pipeline": {"gates": {"format": []}}}),
    ];
    for config in cases {
        assert_eq!(alone(&config).expect("no formatters"), [], "{config}");
    }
    for text in ["~\n", "null\n"] {
        let formatters = document_formatters("config.yaml", text.as_bytes())
            .expect("a null document reads as empty");
        assert!(formatters.is_empty(), "{text:?}");
    }
}

#[test]
fn alone_text_that_does_not_parse_is_refused() {
    // empty text holds no YAML document, which the loader refuses as it refuses it in the full
    // load
    for text in ["", "pipeline: [\n", "a: b\n  c: d\n", "a: 1\na: 2\n"] {
        let error = document_formatters("config.yaml", text.as_bytes())
            .expect_err("text that does not parse");
        assert!(
            matches!(&error, ProjectConfigError::Document { document, .. } if document == "config.yaml"),
            "{text:?}: {error:?}"
        );
    }
    let error = document_formatters("config.yaml", &[0xff, 0xfe]).expect_err("not UTF-8");
    assert!(
        matches!(error, ProjectConfigError::Document { .. }),
        "{error:?}"
    );
}

#[test]
fn alone_a_key_outside_the_formatters_is_not_checked() {
    let mut config = with_format(json!([rustfmt()]));
    config
        .pointer_mut("/pipeline")
        .and_then(Value::as_object_mut)
        .expect("the config has a pipeline mapping")
        .insert("no-such-block".to_owned(), json!({"x": 1}));
    let formatters = alone(&config).expect("the unknown block is not read");
    assert_eq!(formatters.len(), 1);
    assert_eq!(formatters[0].name, "rustfmt");
    let error = load(config).expect_err("the full load refuses the unknown block");
    assert_eq!(error.path(), "pipeline.no-such-block");
}

#[test]
fn duplicate_name_names_the_first_entry() {
    let error = load(with_format(json!([rustfmt(), rustfmt()]))).expect_err("a duplicate");
    assert_eq!(
        error.message(),
        "rustfmt is already the name of pipeline.gates.format[0]"
    );
}

#[test]
fn absent_null_or_empty_format_reads_as_none() {
    let mut absent = real();
    absent
        .pointer_mut("/pipeline/gates")
        .and_then(Value::as_object_mut)
        .expect("the config has a gates mapping")
        .remove("format");
    let unchanged = load(absent.clone()).expect("the config without pipeline.gates.format loads");
    assert!(unchanged.formatters().is_empty());
    assert_eq!(unchanged.value(), &absent);
    for format in [Value::Null, json!([])] {
        let loaded = load(with_format(format.clone())).expect("the config loads");
        assert!(loaded.formatters().is_empty(), "{format}");
    }
}

#[test]
fn non_list_format_is_rejected() {
    let error = load(with_format(json!({"name": "rustfmt"}))).expect_err("a mapping");
    assert_eq!(error.path(), "pipeline.gates.format");
    assert_eq!(error.message(), "must be a list, not a mapping");
}
