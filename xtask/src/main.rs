//! `cargo xtask`: repository tasks.
//!
//! - `schemas` writes the schemas generated from Rust types under `api/schemas/` (the tenet
//!   ones as YAML);
//!   `schemas --check` fails when a committed schema differs from the generated one.
//! - `tenet-imports` validates the tenet packs `.mintswarm/config.yaml` imports from other
//!   repositories, at their pins, with this workspace's validator.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod schemas;
mod tenet_imports;

const USAGE: &str = "usage: cargo xtask schemas [--check]\n       cargo xtask tenet-imports";

/// The workspace root: the directory above this crate.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the xtask crate sits one directory below the workspace root")
        .to_path_buf()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = workspace_root();
    let result = match args.as_slice() {
        ["schemas"] => schemas::write(&root).map_err(|e| e.to_string()),
        ["schemas", "--check"] => schemas::check(&root).map_err(|e| e.to_string()),
        ["tenet-imports"] => tenet_imports::check(&root),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
