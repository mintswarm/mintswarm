//! Generates `OUT_DIR/artefact_kind.rs`, the domain `ArtefactKind`, from the proto
//! `ArtefactKind` in `api/proto/mintswarm/runner/v1/artefact.proto`, the one list of kinds.
//!
//! The proto is compiled with `protox`, and each value's `artefact_class`, `artefact_data` and
//! `artefact_without_frontmatter` options are read through the `prost-reflect` pool `protox`
//! builds, which keeps extension options; `prost_types` descriptors drop them. The generator is
//! `src/artefact/codegen.rs`, included by `#[path]` so its unit tests run with the crate's. A
//! value without a class, or with it unspecified, a malformed data name or both frontmatter
//! options fails the build, naming the value.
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

/// The full name of the data message option on its values.
const DATA: &str = "mintswarm.runner.v1.artefact_data";

/// The full name of the option that marks a kind without frontmatter.
const WITHOUT_FRONTMATTER: &str = "mintswarm.runner.v1.artefact_without_frontmatter";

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

/// Reads the values and their options, and writes the generated enum.
fn generate(root: &Path) -> Result<(), String> {
    let mut compiler = protox::Compiler::new([root]).map_err(|error| error.to_string())?;
    compiler
        .open_file(root.join(PROTO))
        .map_err(|error| error.to_string())?;
    let pool = compiler.descriptor_pool();
    let kinds = pool
        .get_enum_by_name(ENUM)
        .ok_or_else(|| format!("{ENUM} is not defined"))?;
    let extension = |name: &str| {
        pool.get_extension_by_name(name)
            .ok_or_else(|| format!("{name} is not defined"))
    };
    let option = extension(OPTION)?;
    let data = extension(DATA)?;
    let without_frontmatter = extension(WITHOUT_FRONTMATTER)?;

    let values: Vec<codegen::Value> = kinds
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
            let data = options
                .has_extension(&data)
                .then(|| match options.get_extension(&data).as_ref() {
                    Value::String(name) => Some(name.clone()),
                    _ => None,
                })
                .flatten();
            let without_frontmatter = options.has_extension(&without_frontmatter)
                && matches!(
                    options.get_extension(&without_frontmatter).as_ref(),
                    Value::Bool(true)
                );
            codegen::Value {
                name: value.name().to_owned(),
                class,
                data,
                without_frontmatter,
            }
        })
        .collect();
    let source = codegen::generate(&values)?;

    let out = env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .ok_or("OUT_DIR is not set")?;
    fs::write(out.join("artefact_kind.rs"), source).map_err(|error| error.to_string())
}
