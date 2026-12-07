//! `corpus::embed::model_dir::open` on made-up files: every failure names `embedding_model_dir`
//! and the paths, writes nothing and downloads nothing, and a key naming a directory that does
//! not exist leaves the runner directory usable.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use mintswarm_runner::corpus::embed::EmbedError;
use mintswarm_runner::corpus::embed::model_dir::{self, ModelDirError};
use mintswarm_runner::runner_dir;

const KEY: &str = "embedding_model_dir";

const FILES: [&str; 5] = [
    "model.onnx",
    "tokenizer.json",
    "config.json",
    "special_tokens_map.json",
    "tokenizer_config.json",
];

/// A runner directory whose `runner.yaml` holds `config`, with made-up model files in
/// `models/bge-small-en-v1.5`.
fn runner_dir_with(config: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a scratch directory");
    fs::write(dir.path().join("runner.yaml"), config).expect("runner.yaml is written");
    let models = dir.path().join("models/bge-small-en-v1.5");
    fs::create_dir_all(&models).expect("the model directory is made");
    for name in FILES {
        fs::write(models.join(name), format!("not really {name}"))
            .expect("a model file is written");
    }
    dir
}

fn open_error(dir: &Path) -> ModelDirError {
    match model_dir::open(dir) {
        Ok(_) => panic!("opened a model the test made up"),
        Err(error) => error,
    }
}

/// Every path under `dir` with its size and mode.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u64, u32)> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path).expect("the directory is listed") {
            let path = entry.expect("an entry is read").path();
            let meta = fs::symlink_metadata(&path).expect("the entry is described");
            if meta.is_dir() {
                pending.push(path.clone());
            }
            entries.insert(path, (meta.len(), meta.permissions().mode()));
        }
    }
    entries
}

/// Asserts that `error` is an [`ModelDirError::Open`] naming the key, `config` and `path`, and
/// returns its cause.
fn open_failure(error: ModelDirError, config: &Path, path: &Path) -> EmbedError {
    let text = error.to_string();
    assert!(text.contains(KEY), "{text}");
    assert!(text.contains(&config.display().to_string()), "{text}");
    assert!(text.contains(&path.display().to_string()), "{text}");
    match error {
        ModelDirError::Open {
            config: named_config,
            path: named_path,
            source,
        } => {
            assert_eq!(named_config, config);
            assert_eq!(named_path, path);
            source
        }
        other => panic!("not an open failure: {other}"),
    }
}

#[test]
fn a_missing_runner_yaml_names_the_key_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("runner.yaml");
    let error = open_error(dir.path());
    let text = error.to_string();
    assert!(text.contains(KEY), "{text}");
    assert!(text.contains(&config.display().to_string()), "{text}");
    match error {
        ModelDirError::NoConfig { config: named } => assert_eq!(named, config),
        other => panic!("not a missing runner.yaml: {other}"),
    }
}

#[test]
fn a_runner_yaml_without_the_key_names_the_key_and_the_file() {
    let dir = runner_dir_with("workers: 2\n");
    let config = dir.path().join("runner.yaml");
    let error = open_error(dir.path());
    let text = error.to_string();
    assert!(text.contains(KEY), "{text}");
    assert!(text.contains(&config.display().to_string()), "{text}");
    match error {
        ModelDirError::NotSet { config: named } => assert_eq!(named, config),
        other => panic!("not an unset key: {other}"),
    }
}

#[test]
fn an_invalid_runner_yaml_names_the_key_and_the_file() {
    let dir = runner_dir_with("workers: 0\nembedding_model_dir: models/bge-small-en-v1.5\n");
    let config = dir.path().join("runner.yaml");
    let error = open_error(dir.path());
    let text = error.to_string();
    assert!(text.contains(KEY), "{text}");
    assert!(text.contains(&config.display().to_string()), "{text}");
    match error {
        ModelDirError::RunnerDir {
            config: named,
            source: runner_dir::RunnerDirError::Config(_),
        } => assert_eq!(named, config),
        other => panic!("not an invalid runner.yaml: {other}"),
    }
}

#[test]
fn a_missing_model_directory_names_the_key_and_the_resolved_path() {
    let dir = runner_dir_with("embedding_model_dir: models/elsewhere\n");
    let config = dir.path().join("runner.yaml");
    let path = dir.path().join("models/elsewhere");
    let cause = open_failure(open_error(dir.path()), &config, &path);
    assert!(
        matches!(cause, EmbedError::MissingFile { .. }),
        "not a missing file: {cause}"
    );
}

#[test]
fn a_missing_model_file_names_the_key_and_the_path() {
    let dir = runner_dir_with("embedding_model_dir: models/bge-small-en-v1.5\n");
    let path = dir.path().join("models/bge-small-en-v1.5");
    fs::remove_file(path.join("tokenizer_config.json")).unwrap();
    let config = dir.path().join("runner.yaml");
    match open_failure(open_error(dir.path()), &config, &path) {
        EmbedError::MissingFile { path } => {
            assert!(path.ends_with("tokenizer_config.json"), "{path}");
        }
        other => panic!("not a missing file: {other}"),
    }
}

#[test]
fn an_unreadable_model_file_names_the_key_and_the_path() {
    let dir = runner_dir_with("{}\n");
    let path = dir.path().join("models/bge-small-en-v1.5");
    fs::write(
        dir.path().join("runner.yaml"),
        format!("embedding_model_dir: '{}'\n", path.display()),
    )
    .unwrap();
    fs::remove_file(path.join("tokenizer.json")).unwrap();
    fs::create_dir(path.join("tokenizer.json")).unwrap();
    let config = dir.path().join("runner.yaml");
    match open_failure(open_error(dir.path()), &config, &path) {
        EmbedError::Read { path, .. } => assert!(path.ends_with("tokenizer.json"), "{path}"),
        other => panic!("not a read failure: {other}"),
    }
}

#[test]
fn a_failed_open_writes_nothing() {
    for config in [
        None,
        Some("{}\n"),
        Some("embedding_model_dir: models/elsewhere\n"),
        Some("embedding_model_dir: models/bge-small-en-v1.5\n"),
    ] {
        let dir = runner_dir_with("{}\n");
        match config {
            None => fs::remove_file(dir.path().join("runner.yaml")).unwrap(),
            Some(text) => fs::write(dir.path().join("runner.yaml"), text).unwrap(),
        }
        // A made-up model.onnx fails to load in the backend, after every file is read.
        let before = snapshot(dir.path());
        open_error(dir.path());
        assert_eq!(snapshot(dir.path()), before, "{config:?}");
        assert!(!dir.path().join("models/elsewhere").exists(), "{config:?}");
    }
    let empty = tempfile::tempdir().unwrap();
    open_error(empty.path());
    assert!(snapshot(empty.path()).is_empty());
}

#[test]
fn a_dangling_key_leaves_the_runner_directory_usable() {
    let dir = tempfile::tempdir().unwrap();
    runner_dir::claim(dir.path()).unwrap();
    fs::write(
        dir.path().join("runner.yaml"),
        "embedding_model_dir: models/no-such-model\nplane_address: http://127.0.0.1:9\n",
    )
    .unwrap();
    let config = runner_dir::check_service_dir(dir.path()).unwrap();
    assert_eq!(
        config.embedding_model_dir(),
        Some(Path::new("models/no-such-model"))
    );
    assert!(matches!(
        open_error(dir.path()),
        ModelDirError::Open {
            source: EmbedError::MissingFile { .. },
            ..
        }
    ));
}

#[test]
fn the_opener_names_no_network_crate() {
    // gate-inputs: none
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in [
        "src/corpus/embed.rs",
        "src/corpus/embed/local.rs",
        "src/corpus/embed/model_dir.rs",
    ] {
        let source = fs::read_to_string(dir.join(file)).expect("the source is read");
        for name in [
            "reqwest", "ureq", "hyper", "hf_hub", "hf-hub", "http://", "https://",
        ] {
            assert!(!source.contains(name), "{file}: {name}");
        }
    }
    let manifest = fs::read_to_string(dir.join("Cargo.toml")).expect("the manifest is read");
    assert!(!manifest.contains("hf-hub"));
}
