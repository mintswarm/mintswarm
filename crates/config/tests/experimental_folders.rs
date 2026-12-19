//! `pipeline.experimental_folders`: absent and null read as empty, a list of literal folders is
//! read back as written, and every other value is refused at the key.

#![cfg(test)]

use mintswarm_config::{Error, RepoConfig, load_repo_config};
use serde_json::{Value, json};

const KEY: &str = "pipeline.experimental_folders";

/// The snapshot config with the key set to `value`, or without it.
fn load(value: Option<Value>) -> Result<RepoConfig, Error> {
    let mut config: Value = serde_json::from_str(include_str!("conformance/repo-config.json"))
        .expect("repo-config.json is JSON");
    let pipeline = config
        .pointer_mut("/pipeline")
        .and_then(Value::as_object_mut)
        .expect("the config has a pipeline mapping");
    pipeline.remove("experimental_folders");
    if let Some(value) = value {
        pipeline.insert("experimental_folders".to_owned(), value);
    }
    load_repo_config(&serde_json::to_string_pretty(&config).expect("a JSON value serialises"))
}

#[test]
fn absent_null_and_empty_name_no_folder() {
    for value in [None, Some(Value::Null), Some(json!([]))] {
        let config = load(value.clone()).expect("the config loads");
        assert!(config.experimental_folders().is_empty(), "{value:?}");
    }
}

#[test]
fn literal_folders_are_read_back_as_written() {
    let folders = [
        "experiments",
        "web/lab",
        "lab.d",
        "Lab",
        ".lab",
        "lab",
        "@lab/my_lab-2",
        "лаб",
    ];
    let config = load(Some(json!(folders))).expect("the config loads");
    assert_eq!(config.experimental_folders(), folders);
}

#[test]
fn anything_else_is_refused_at_the_key() {
    let mut values = vec![
        json!("lab"),
        json!({ "lab": true }),
        json!(["lab", 1]),
        json!([null]),
        json!(["lab", "web", "lab"]),
    ];
    for folder in [
        "",
        "  ",
        "/",
        "/lab",
        "lab/",
        "lab//a",
        ".",
        "..",
        "./lab",
        "lab/../crates",
        "lab/.",
        "lab*",
        "la?",
        "[lab",
        "lab]",
        "{lab",
        "lab}",
        "!lab",
        "lab\\a",
        "my lab",
        "c++lab",
        "lab:a",
        "lab's",
        "$lab",
        "lab\n",
        ".mintswarm",
        ".mintswarm/lab",
        ".git",
        ".git/lab",
    ] {
        values.push(json!(["fine", folder]));
    }
    for value in values {
        let error = load(Some(value.clone())).expect_err("the config is refused");
        assert_eq!(error.path(), KEY, "{value}: {error}");
    }
}
