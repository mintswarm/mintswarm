//! Generates `OUT_DIR/artefact_kind.rs`, the domain `ArtefactKind`, from the proto
//! `ArtefactKind` in `api/proto/mintswarm/runner/v1/artefact.proto`, the one list of kinds.
//!
//! The proto is compiled with `protox`, and each value's `artefact_class` option is read through
//! the `prost-reflect` pool `protox` builds, which keeps extension options; `prost_types`
//! descriptors drop them. The generator is `src/artefact/codegen.rs`, included by `#[path]` so its
//! unit tests run with the crate's. A value without a class, or with it unspecified, fails the
//! build, naming the value.
//!
//! Only the proto, this file and the generator are watched, so no other proto edit reruns it.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use prost_reflect::Value;

#[path = "src/artefact/codegen.rs"]
mod codegen;

/// The proto, relative to `api/proto`.
const PROTO: &str = "mintswarm/runner/v1/artefact.proto";

/// The full name of the enum the kinds come from.
const ENUM: &str = "mintswarm.runner.v1.ArtefactKind";

/// The full name of the class option on its values.
const OPTION: &str = "mintswarm.runner.v1.artefact_class";

fn main() -> ExitCode {
    // gate-inputs: api/proto/**
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../../api/proto");
    println!("cargo:rerun-if-changed={}", root.join(PROTO).display());
    println!("cargo:rerun-if-changed=build.rs");
    // The generator is compiled into this script, so an edit to it must rerun it.
    println!("cargo:rerun-if-changed=src/artefact/codegen.rs");

    match generate(&root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{PROTO}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Reads the values and their classes, and writes the generated enum.
fn generate(root: &Path) -> Result<(), String> {
    let mut compiler = protox::Compiler::new([root]).map_err(|error| error.to_string())?;
    compiler
        .open_file(root.join(PROTO))
        .map_err(|error| error.to_string())?;
    let pool = compiler.descriptor_pool();
    let kinds = pool
        .get_enum_by_name(ENUM)
        .ok_or_else(|| format!("{ENUM} is not defined"))?;
    let option = pool
        .get_extension_by_name(OPTION)
        .ok_or_else(|| format!("{OPTION} is not defined"))?;

    let values: Vec<(String, Option<i32>)> = kinds
        .values()
        .filter(|value| value.number() != 0)
        .map(|value| {
            let options = value.options();
            let class = options
                .has_extension(&option)
                .then(|| match options.get_extension(&option).as_ref() {
                    Value::EnumNumber(number) => Some(*number),
                    _ => None,
                })
                .flatten();
            (value.name().to_owned(), class)
        })
        .collect();
    let source = codegen::generate(&values)?;

    let out = env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .ok_or("OUT_DIR is not set")?;
    fs::write(out.join("artefact_kind.rs"), source).map_err(|error| error.to_string())
}
