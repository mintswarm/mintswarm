//! `LocalEmbedder` on the real bge-small-en-v1.5 files: the pin comes from this crate's
//! `tests/fixtures/bge-small-en-v1.5.tsv`, and the files from `MINTSWARM_EMBED_DIR`'s
//! `models/`, which `cargo xtask model-fetch` fills once per checkout. The test never downloads,
//! and it fails, rather than skips, when the files are absent. The same files open through a
//! runner directory's `runner.yaml` key `embedding_model_dir`.

use std::fs;
use std::path::Path;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_runner::corpus::embed::local::{LocalEmbedder, MODEL_NAME, ModelPin, PinnedFile};
use mintswarm_runner::corpus::embed::model_dir::{self, ModelDirError};
use mintswarm_runner::corpus::embed::{EmbedError, Embedder, ModelId};

/// The pin the fixture records.
fn pin() -> ModelPin {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bge-small-en-v1.5.tsv");
    let text = fs::read_to_string(&path).expect("the pins fixture is readable");
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("file\turl\tsha256"));
    let files = lines
        .map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            assert_eq!(columns.len(), 3, "{line}");
            PinnedFile {
                name: columns[0].to_owned(),
                sha256: columns[2].to_owned(),
            }
        })
        .collect();
    ModelPin {
        name: "bge-small-en-v1.5".to_owned(),
        files,
    }
}

fn norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|&v| f64::from(v) * f64::from(v))
        .sum::<f64>()
        .sqrt()
}

#[test]
fn bge_small_embeds_unit_vectors_and_names_its_model() {
    let dir = Path::new(env!("MINTSWARM_EMBED_DIR"));
    let pin = pin();
    let mut embedder = match LocalEmbedder::open(dir, &pin) {
        Ok(embedder) => embedder,
        Err(EmbedError::MissingFile { path }) => panic!(
            "{path} is missing: run `cargo xtask model-fetch --pins \
             crates/runner/tests/fixtures/bge-small-en-v1.5.tsv --dir build` once in this checkout"
        ),
        Err(error) => panic!("cannot open the model: {error}"),
    };
    assert_eq!(embedder.dims(), 384);

    let text = "The runner embeds corpus chunks locally.";
    let query = embedder.embed_query(text).unwrap();
    let documents = embedder
        .embed_documents(&[text, "Gates run on every pull request."])
        .unwrap();
    assert_eq!(documents.len(), 2);
    for vector in std::iter::once(&query).chain(&documents) {
        assert_eq!(vector.len(), 384);
        assert!((norm(vector) - 1.0).abs() < 1e-5, "norm {}", norm(vector));
    }
    assert_ne!(query, documents[0], "the query prefix changes the vector");
    assert!(embedder.embed_documents(&[]).unwrap().is_empty());

    let model_file = dir.join("models/bge-small-en-v1.5/model.onnx");
    let model = embedder.model();
    assert_eq!(model.name, "bge-small-en-v1.5");
    assert_eq!(model.sha256, sha256_hex(&fs::read(model_file).unwrap()));
}

/// What to run when the model files are absent from this checkout.
const FETCH: &str = "run `cargo xtask model-fetch --pins \
                     crates/runner/tests/fixtures/bge-small-en-v1.5.tsv --dir build` once in this \
                     checkout";

#[test]
fn a_runner_yaml_key_opens_the_model_and_names_it() {
    let models = Path::new(env!("MINTSWARM_EMBED_DIR"))
        .join("models")
        .join(MODEL_NAME);
    let models = std::path::absolute(&models).unwrap();
    let pinned = pin();
    let expected = ModelId {
        name: MODEL_NAME.to_owned(),
        sha256: pinned
            .files
            .iter()
            .find(|file| file.name == "model.onnx")
            .expect("the pin lists model.onnx")
            .sha256
            .clone(),
    };

    let runner = tempfile::tempdir().unwrap();
    fs::create_dir(runner.path().join("models")).unwrap();
    std::os::unix::fs::symlink(&models, runner.path().join("models").join(MODEL_NAME)).unwrap();
    let relative = format!("embedding_model_dir: models/{MODEL_NAME}\n");
    let absolute = format!("embedding_model_dir: '{}'\n", models.display());
    for config in [relative, absolute] {
        fs::write(runner.path().join("runner.yaml"), &config).unwrap();
        let mut embedder = match model_dir::open(runner.path()) {
            Ok(embedder) => embedder,
            Err(ModelDirError::Open {
                source: EmbedError::MissingFile { path },
                ..
            }) => panic!("{path} is missing: {FETCH}"),
            Err(error) => panic!("cannot open the model with {config:?}: {error}"),
        };
        assert_eq!(embedder.model(), &expected, "{config:?}");
        let vectors = embedder
            .embed_documents(&["The runner reads its model from runner.yaml."])
            .unwrap();
        assert_eq!(vectors.len(), 1);
        assert_eq!(vectors[0].len(), 384);
        assert!(
            (norm(&vectors[0]) - 1.0).abs() < 1e-5,
            "norm {}",
            norm(&vectors[0])
        );
    }
}
