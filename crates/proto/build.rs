//! Compiles every `.proto` under `api/proto/` with `protox` and generates
//! the Rust code with `tonic-prost-build` into `OUT_DIR`.
//!
//! `mintswarm.common.v1.Secret` is generated without a derived `Debug`:
//! `src/lib.rs` implements one that prints `Secret(<redacted>)`, so no secret
//! is ever logged (the runner protocol design on #156, §9.5).
//!
//! Every message implements `prost::Name` with its full proto name, and the
//! full descriptor set `protox` compiles is written to
//! `OUT_DIR/descriptors.bin`, in protox's encoding that keeps extension
//! options, `google.api.http` and `artefact_class` included, and source info,
//! comments included. `src/lib.rs` builds the proto3 JSON mapping on the two,
//! through `prost-reflect`, and exposes the set to tests. The well-known
//! types, such as `google.protobuf.Timestamp`, are `prost-reflect`'s
//! re-export of `prost-types`.
//!
//! The vendored googleapis files under `api/proto/google/api/` and
//! `api/proto/google/rpc/` stay in `descriptors.bin`, so the descriptor pool
//! resolves the imports of the protos that use them, but they are dropped
//! from the set given to code generation: no Rust module is generated for
//! `google.api` or `google.rpc`. No generated type refers to `google.api`;
//! only method options do. No generated type refers to `google.rpc` either;
//! its files are vendored so that the Control API's error contract can name
//! `google.rpc.Status` and `ErrorInfo`.
//!
//! `ProbeResult.Known.facts` is generated as a `BTreeMap`, so the facts keep
//! the sorted order in which the runner's stored form writes them.
//!
//! The transport helpers are not generated: tonic's `connect(dst)` constructor
//! on `RunnerServiceClient<Channel>` would clash with the client method of the
//! `Connect` RPC, which is also named `connect`. `build_transport(false)`
//! applies to every client, so every client, `WatchServiceClient` included,
//! is built with `new(channel)` from a `tonic::transport::Channel`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    // Read at run time: in a shared target, cargo may run a script compiled in another source
    // folder, which `env!` would name. Cargo reruns it for this folder only if a watched path
    // starts with `manifest` as given, so never make them all relative or shorten with `parent()`.
    // gate-inputs: api/proto/**
    let manifest = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is not set")?,
    );
    let root = manifest.join("../../api/proto");
    println!("cargo:rerun-if-changed={}", root.display());

    let mut files = Vec::new();
    collect_protos(&root, &mut files)?;
    files.sort();
    // The root line alone makes Cargo watch the whole tree; the per-file lines
    // also list in `-vv` output exactly which protos this build compiles.
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
    }

    let mut compiler = protox::Compiler::new([&root])?;
    compiler
        .include_source_info(true)
        .include_imports(true)
        .open_files(&files)?;
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    // Unlike `prost_types` descriptors, this encoding keeps extension options.
    fs::write(
        out_dir.join("descriptors.bin"),
        compiler.encode_file_descriptor_set(),
    )?;
    let mut fds = compiler.file_descriptor_set();
    // Only the HTTP annotations, which are method options, refer to
    // `google.api`, and nothing generated refers to `google.rpc`; see the
    // module doc.
    fds.file
        .retain(|file| !matches!(file.package(), "google.api" | "google.rpc"));

    let mut config = tonic_prost_build::Config::new();
    // `prost::Name` gives `src/lib.rs` each message's descriptor in the set.
    config.enable_type_names();
    tonic_prost_build::configure()
        // Without `compile_well_known_types`, prost maps `.google.protobuf`
        // to `::prost_types` itself and refuses a second mapping; with it,
        // the `extern_path` decides, and none of them is compiled here.
        .compile_well_known_types(true)
        .extern_path(".google.protobuf", "::prost_reflect::prost_types")
        // `RunnerServiceClient::connect(dst)` would clash with the `Connect`
        // RPC's `connect` method; see the module doc.
        .build_transport(false)
        .skip_debug([".mintswarm.common.v1.Secret"])
        // A `BTreeMap`, so the facts keep the sorted order in which the
        // runner's stored form writes them.
        .btree_map(".mintswarm.runner.v1.ProbeResult.Known.facts")
        // `Hello` is far larger than the other cases; it is sent once per
        // stream, so it stays unboxed.
        .enum_attribute(
            ".mintswarm.runner.v1.ConnectRequest.body",
            "#[allow(clippy::large_enum_variant)]",
        )
        // `HelloAck`, and its `HelloAccepted`, are far larger than the other
        // cases; they are sent once per stream, so they stay unboxed.
        .enum_attribute(
            ".mintswarm.runner.v1.ConnectResponse.body",
            "#[allow(clippy::large_enum_variant)]",
        )
        .enum_attribute(
            ".mintswarm.runner.v1.HelloAck.result",
            "#[allow(clippy::large_enum_variant)]",
        )
        // One message per send, so `WatchEvent` stays unboxed.
        .enum_attribute(
            ".mintswarm.watch.v1.SubscribeResponse.message",
            "#[allow(clippy::large_enum_variant)]",
        )
        // One event per message, so `GitHubWebhook` stays unboxed beside the
        // small invalidation bodies.
        .enum_attribute(
            ".mintswarm.watch.v1.WatchEvent.body",
            "#[allow(clippy::large_enum_variant)]",
        )
        // One answer per poll, so the finished case's `Session` stays unboxed
        // beside the empty `DevicePending`.
        .enum_attribute(
            ".mintswarm.auth.v1.PollFreshSignInResponse.result",
            "#[allow(clippy::large_enum_variant)]",
        )
        .compile_fds_with_config(fds, config)?;
    Ok(())
}

/// Collects every `*.proto` file under `dir`, recursively.
fn collect_protos(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_protos(&path, files)?;
        } else if path.extension().is_some_and(|ext| ext == "proto") {
            files.push(path);
        }
    }
    Ok(())
}
