//! Compiles the spike proto and the copied `google.rpc` protos with `protox`, with
//! `api/proto` on the include path for `google/api`, as `crates/proto/build.rs` does.
//!
//! The whole compiled set, `google.rpc` and `google.api` included, goes to
//! `OUT_DIR/descriptors.bin`, so the proxy's descriptor pool resolves the HTTP bindings and
//! `ErrorInfo`; code is generated for `spike.v1` only, since the Rust `ErrorInfo` comes from
//! tonic-types.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let own = manifest.join("proto");
    let api = manifest
        .ancestors()
        .nth(3)
        .ok_or("crates/core/transcode-spike has no repository root above it")?
        .join("api/proto");
    println!("cargo:rerun-if-changed={}", own.display());
    println!(
        "cargo:rerun-if-changed={}",
        api.join("google/api").display()
    );

    let files = [
        own.join("spike/v1/spike.proto"),
        own.join("google/rpc/status.proto"),
        own.join("google/rpc/error_details.proto"),
    ];
    let mut compiler = protox::Compiler::new([&own, &api])?;
    compiler
        .include_source_info(true)
        .include_imports(true)
        .open_files(&files)?;
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    fs::write(
        out_dir.join("descriptors.bin"),
        compiler.encode_file_descriptor_set(),
    )?;
    let mut fds = compiler.file_descriptor_set();
    fds.file
        .retain(|file| file.package() != "google.api" && file.package() != "google.rpc");

    tonic_prost_build::configure()
        .compile_well_known_types(true)
        .extern_path(".google.protobuf", "::prost_reflect::prost_types")
        .compile_fds(fds)?;
    Ok(())
}
