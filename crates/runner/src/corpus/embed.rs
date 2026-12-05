//! The embedding facade: the one interface through which the runner turns corpus chunks and
//! search queries into vectors, whatever backend computes them.
//!
//! An [`Embedder`] names the model that makes its vectors, by name and model-file SHA-256
//! ([`ModelId`]), and returns vectors of [`Embedder::dims`] `f32` values with unit L2 norm. A
//! backend passes each vector through [`normalise`], so the unit norm holds whatever the model
//! returns. [`local::LocalEmbedder`] is the local backend, bge-small-en-v1.5 on fastembed, and
//! [`model_dir::open`] opens it from the model directory a runner directory's `runner.yaml`
//! names.

use std::fmt;

pub mod local;
pub mod model_dir;

/// The model that made a vector: its name and the SHA-256 of its model file, as lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelId {
    pub name: String,
    pub sha256: String,
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@sha256:{}", self.name, self.sha256)
    }
}

/// Why an embedding could not be made.
#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    /// A model file the backend needs is not in the model directory.
    #[error("model file {path} is missing")]
    MissingFile { path: String },
    /// A model file's SHA-256 is not the pinned one.
    #[error("model file {path} has SHA-256 {actual}, but the pin records {expected}")]
    HashMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    /// The pin names a model this backend does not serve, or lacks a file it needs.
    #[error("unsupported model pin: {0}")]
    UnsupportedPin(String),
    /// A model file could not be read.
    #[error("cannot read model file {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// The backend failed to load the model or to run it.
    #[error("the embedding backend failed: {0}")]
    Backend(String),
    /// The backend returned a vector of another length than the model's.
    #[error("the backend returned a vector of {actual} values, not {expected}")]
    WrongDimension { expected: usize, actual: usize },
    /// The backend returned a vector that has no direction: all zeros, or a non-finite value.
    #[error("the backend returned a zero or non-finite vector")]
    Degenerate,
}

/// Turns corpus chunks and search queries into unit-length vectors of one model.
pub trait Embedder {
    /// The model that makes this embedder's vectors.
    fn model(&self) -> &ModelId;

    /// The length of every vector this embedder returns.
    fn dims(&self) -> usize;

    /// One vector for each of `texts`, in order, each embedded as a document.
    fn embed_documents(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError>;

    /// The vector of a search query, embedded as the model wants queries to be.
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError>;
}

/// `vector` scaled to unit L2 norm; a zero vector, or one with a non-finite value, is refused.
pub fn normalise(mut vector: Vec<f32>) -> Result<Vec<f32>, EmbedError> {
    if vector.iter().any(|value| !value.is_finite()) {
        return Err(EmbedError::Degenerate);
    }
    let norm = vector
        .iter()
        .map(|&value| f64::from(value) * f64::from(value))
        .sum::<f64>()
        .sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return Err(EmbedError::Degenerate);
    }
    for value in &mut vector {
        *value = (f64::from(*value) / norm) as f32;
    }
    Ok(vector)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(vector: &[f32]) -> f64 {
        vector
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            .sqrt()
    }

    #[test]
    fn normalise_gives_a_unit_norm() {
        for vector in [vec![3.0, 4.0], vec![1e-20, 0.0, 0.0], vec![-2.5; 384]] {
            let unit = normalise(vector.clone()).unwrap();
            assert_eq!(unit.len(), vector.len());
            assert!((norm(&unit) - 1.0).abs() < 1e-6, "{unit:?}");
        }
        assert_eq!(normalise(vec![3.0, 4.0]).unwrap(), [0.6, 0.8]);
    }

    #[test]
    fn normalise_refuses_a_zero_or_non_finite_vector() {
        for vector in [
            vec![0.0; 384],
            vec![],
            vec![1.0, f32::NAN],
            vec![f32::INFINITY, 0.0],
        ] {
            assert!(matches!(normalise(vector), Err(EmbedError::Degenerate)));
        }
    }

    #[test]
    fn a_model_id_shows_its_name_and_hash() {
        let id = ModelId {
            name: "m".into(),
            sha256: "ab".into(),
        };
        assert_eq!(id.to_string(), "m@sha256:ab");
    }
}
