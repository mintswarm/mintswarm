//! The embedder of a runner directory: [`open`] reads the directory's `runner.yaml`, takes its
//! `embedding_model_dir` and loads [`LocalEmbedder`] from the files there.
//!
//! A relative `embedding_model_dir` resolves against the runner directory, and an absolute one
//! stands as it is. Every failure is a [`ModelDirError`] naming the key and the `runner.yaml`
//! path, and the resolved model path once there is one. Opening only reads: it writes nothing,
//! takes no lock and never downloads a model.

use std::path::{Path, PathBuf};

use mintswarm_config::RunnerConfig;

use super::EmbedError;
use super::local::{LocalEmbedder, MODEL_NAME};
use crate::runner_dir::{self, RUNNER_YAML, RunnerDirError};

/// The `runner.yaml` key naming the model directory.
const KEY: &str = RunnerConfig::EMBEDDING_MODEL_DIR;

/// Why a runner directory's embedder could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum ModelDirError {
    /// The runner directory has no `runner.yaml`.
    #[error("{} is missing, so nothing sets {KEY}; no model is downloaded", .config.display())]
    NoConfig {
        /// The `runner.yaml` path looked for.
        config: PathBuf,
    },
    /// `runner.yaml` does not set `embedding_model_dir`.
    #[error(
        "{} does not set {KEY}: set it to the directory holding the {MODEL_NAME} model files; no model is downloaded",
        .config.display()
    )]
    NotSet {
        /// The `runner.yaml` path read.
        config: PathBuf,
    },
    /// The model in the directory `embedding_model_dir` names could not be opened. The text
    /// names the key and both paths; the cause is only the `source()`.
    #[error(
        "cannot open the embedding model in {}, which {KEY} in {} names",
        .path.display(),
        .config.display()
    )]
    Open {
        /// The `runner.yaml` path read.
        config: PathBuf,
        /// The resolved model directory.
        path: PathBuf,
        /// Why the model could not be opened.
        #[source]
        source: EmbedError,
    },
    /// `runner.yaml` is not a valid runner config, or could not be read. The text names the key
    /// and the `runner.yaml` path; the cause is only the `source()`.
    #[error("cannot read {KEY} from {}", .config.display())]
    RunnerDir {
        /// The `runner.yaml` path read.
        config: PathBuf,
        /// Why `runner.yaml` could not be read.
        #[source]
        source: RunnerDirError,
    },
}

/// The embedder the runner directory `runner_dir` configures: [`LocalEmbedder::open_dir`] on
/// its `runner.yaml`'s `embedding_model_dir`, joined onto `runner_dir` when relative.
pub fn open(runner_dir: &Path) -> Result<LocalEmbedder, ModelDirError> {
    let config_path = runner_dir.join(RUNNER_YAML);
    let config = match runner_dir::read_config(runner_dir) {
        Ok(config) => config,
        Err(RunnerDirError::NotJoined) => {
            return Err(ModelDirError::NoConfig {
                config: config_path,
            });
        }
        Err(source) => {
            return Err(ModelDirError::RunnerDir {
                config: config_path,
                source,
            });
        }
    };
    let Some(model_dir) = config.embedding_model_dir() else {
        return Err(ModelDirError::NotSet {
            config: config_path,
        });
    };
    let path = runner_dir.join(model_dir);
    LocalEmbedder::open_dir(&path).map_err(|source| ModelDirError::Open {
        config: config_path,
        path,
        source,
    })
}
