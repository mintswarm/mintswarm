//! The local embedding backend: bge-small-en-v1.5 run by fastembed on onnxruntime, from model
//! files already on disk.
//!
//! [`LocalEmbedder::open`] takes the directory whose `models/<name>/` holds the files and the
//! [`ModelPin`] its caller expects. It checks every pinned file's SHA-256 before it loads
//! anything, and it loads the model through fastembed's user-defined path, so fastembed never
//! downloads. The pin carries no URL: this backend reads files and never fetches them.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use fastembed::{
    InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};
use mintswarm_domain::digest::sha256_hex;

use super::{EmbedError, Embedder, ModelId, normalise};

/// The one model this backend serves.
pub const MODEL_NAME: &str = "bge-small-en-v1.5";

/// The length of a bge-small-en-v1.5 vector.
pub const DIMS: usize = 384;

/// The instruction bge-small-en-v1.5 wants before a search query, and only before a query.
pub const QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";

/// The model file, whose hash is the model's id.
const MODEL_FILE: &str = "model.onnx";

/// The tokenizer files fastembed reads, besides the model file.
const TOKENIZER_FILES: [&str; 4] = [
    "tokenizer.json",
    "config.json",
    "special_tokens_map.json",
    "tokenizer_config.json",
];

/// One file of a model, with the SHA-256 it must have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedFile {
    pub name: String,
    pub sha256: String,
}

/// The model a caller expects: its name and each of its files with its SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPin {
    pub name: String,
    pub files: Vec<PinnedFile>,
}

impl ModelPin {
    /// The pinned hash of the file named `name`.
    fn sha256(&self, name: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|file| file.name == name)
            .map(|file| file.sha256.as_str())
    }
}

/// bge-small-en-v1.5 on fastembed, loaded from pinned files.
pub struct LocalEmbedder {
    model: ModelId,
    embedding: TextEmbedding,
}

impl LocalEmbedder {
    /// Loads the model `expected` names from `dir/models/<name>/`, after checking every file
    /// the pin lists against its SHA-256. Refuses a pin for another model or without a file the
    /// backend needs, a missing file and a file with another hash, before any onnxruntime
    /// session exists.
    pub fn open(dir: &Path, expected: &ModelPin) -> Result<Self, EmbedError> {
        if expected.name != MODEL_NAME {
            return Err(EmbedError::UnsupportedPin(format!(
                "this backend serves {MODEL_NAME}, not {}",
                expected.name
            )));
        }
        let needed = std::iter::once(MODEL_FILE).chain(TOKENIZER_FILES);
        if let Some(missing) = needed.clone().find(|name| expected.sha256(name).is_none()) {
            return Err(EmbedError::UnsupportedPin(format!(
                "the pin lists no {missing}"
            )));
        }
        let model_dir = dir.join("models").join(&expected.name);
        let mut read = HashMap::with_capacity(expected.files.len());
        for file in &expected.files {
            let bytes = read_checked(&model_dir.join(&file.name), &file.sha256)?;
            read.insert(file.name.as_str(), bytes);
        }
        let mut take = |name: &str| read.remove(name).unwrap_or_default();
        let tokenizer = TokenizerFiles {
            tokenizer_file: take("tokenizer.json"),
            config_file: take("config.json"),
            special_tokens_map_file: take("special_tokens_map.json"),
            tokenizer_config_file: take("tokenizer_config.json"),
        };
        let user_defined =
            UserDefinedEmbeddingModel::new(take(MODEL_FILE), tokenizer).with_pooling(Pooling::Cls);
        let embedding =
            TextEmbedding::try_new_from_user_defined(user_defined, InitOptionsUserDefined::new())
                .map_err(|e| EmbedError::Backend(e.to_string()))?;
        let model = ModelId {
            name: expected.name.clone(),
            sha256: expected.sha256(MODEL_FILE).unwrap_or_default().to_owned(),
        };
        Ok(LocalEmbedder { model, embedding })
    }

    /// The vectors of `texts`, each checked for length and normalised.
    fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let vectors = self
            .embedding
            .embed(texts, None)
            .map_err(|e| EmbedError::Backend(e.to_string()))?;
        if vectors.len() != texts.len() {
            return Err(EmbedError::Backend(format!(
                "{} vectors for {} texts",
                vectors.len(),
                texts.len()
            )));
        }
        vectors
            .into_iter()
            .map(|vector| {
                if vector.len() != DIMS {
                    return Err(EmbedError::WrongDimension {
                        expected: DIMS,
                        actual: vector.len(),
                    });
                }
                normalise(vector)
            })
            .collect()
    }
}

impl Embedder for LocalEmbedder {
    fn model(&self) -> &ModelId {
        &self.model
    }

    fn dims(&self) -> usize {
        DIMS
    }

    fn embed_documents(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed(texts)
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let query = format!("{QUERY_PREFIX}{text}");
        self.embed(&[&query])?
            .pop()
            .ok_or_else(|| EmbedError::Backend("no vector for the query".into()))
    }
}

/// The bytes of the file at `path`, when its SHA-256 is `expected`.
fn read_checked(path: &Path, expected: &str) -> Result<Vec<u8>, EmbedError> {
    let shown = path.display().to_string();
    let bytes = fs::read(path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            EmbedError::MissingFile {
                path: shown.clone(),
            }
        } else {
            EmbedError::Read {
                path: shown.clone(),
                source,
            }
        }
    })?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(EmbedError::HashMismatch {
            path: shown,
            expected: expected.to_owned(),
            actual,
        });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [&str; 5] = [
        "model.onnx",
        "tokenizer.json",
        "config.json",
        "special_tokens_map.json",
        "tokenizer_config.json",
    ];

    /// A model directory holding made-up files, and the pin that records their hashes.
    fn scratch() -> (tempfile::TempDir, ModelPin) {
        let scratch = tempfile::tempdir().unwrap();
        let model_dir = scratch.path().join("models").join(MODEL_NAME);
        fs::create_dir_all(&model_dir).unwrap();
        let files = FILES
            .iter()
            .map(|name| {
                let body = format!("not really {name}");
                fs::write(model_dir.join(name), &body).unwrap();
                PinnedFile {
                    name: (*name).to_owned(),
                    sha256: sha256_hex(body.as_bytes()),
                }
            })
            .collect();
        let pin = ModelPin {
            name: MODEL_NAME.into(),
            files,
        };
        (scratch, pin)
    }

    fn open_error(dir: &Path, pin: &ModelPin) -> EmbedError {
        match LocalEmbedder::open(dir, pin) {
            Ok(_) => panic!("opened a model the test made up"),
            Err(error) => error,
        }
    }

    #[test]
    fn a_file_with_another_hash_is_refused() {
        let (scratch, pin) = scratch();
        let path = scratch
            .path()
            .join("models")
            .join(MODEL_NAME)
            .join("tokenizer.json");
        fs::write(&path, "altered").unwrap();
        match open_error(scratch.path(), &pin) {
            EmbedError::HashMismatch {
                path: named,
                expected,
                actual,
            } => {
                assert!(named.ends_with("tokenizer.json"), "{named}");
                assert_eq!(expected, pin.sha256("tokenizer.json").unwrap());
                assert_eq!(actual, sha256_hex(b"altered"));
            }
            other => panic!("not a hash mismatch: {other}"),
        }
    }

    #[test]
    fn a_missing_file_is_refused_by_name() {
        let (scratch, pin) = scratch();
        fs::remove_file(
            scratch
                .path()
                .join("models")
                .join(MODEL_NAME)
                .join("model.onnx"),
        )
        .unwrap();
        match open_error(scratch.path(), &pin) {
            EmbedError::MissingFile { path } => assert!(path.ends_with("model.onnx"), "{path}"),
            other => panic!("not a missing file: {other}"),
        }
    }

    #[test]
    fn a_pin_for_another_model_is_refused() {
        let (scratch, mut pin) = scratch();
        pin.name = "bge-base-en-v1.5".into();
        assert!(matches!(
            open_error(scratch.path(), &pin),
            EmbedError::UnsupportedPin(_)
        ));
    }

    #[test]
    fn a_pin_without_a_needed_file_is_refused() {
        let (scratch, mut pin) = scratch();
        pin.files.retain(|file| file.name != "config.json");
        match open_error(scratch.path(), &pin) {
            EmbedError::UnsupportedPin(why) => assert!(why.contains("config.json"), "{why}"),
            other => panic!("not an unsupported pin: {other}"),
        }
    }
}
