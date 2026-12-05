//! `LocalEmbedder` on the real bge-small-en-v1.5 files: the pin comes from this crate's
//! `tests/fixtures/bge-small-en-v1.5.tsv`, and the files from `MINTSWARM_EMBED_DIR`'s
//! `models/`, which `cargo xtask model-fetch` fills once per checkout. The test never downloads,
//! and it fails, rather than skips, when the files are absent.

use std::fs;
use std::path::Path;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_runner::corpus::embed::local::{LocalEmbedder, ModelPin, PinnedFile};
use mintswarm_runner::corpus::embed::{EmbedError, Embedder};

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
