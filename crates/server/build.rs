//! Checks the build commit in `MINTSWARM_BUILD_COMMIT` and hands the crate the checked commit,
//! empty when there is none, and the version line, through `cargo:rustc-env`.
//!
//! The check is the library's own, from the same source file. A non-empty value that is not a
//! full commit id fails the build.

use std::env;
use std::process::ExitCode;

#[path = "src/build_commit.rs"]
mod build_commit;

fn main() -> ExitCode {
    // Read at run time: in a shared target, cargo may run a script compiled in another source
    // folder, which `env!` would name.
    // gate-inputs: none
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/build_commit.rs");
    println!("cargo:rerun-if-env-changed={}", build_commit::VARIABLE);
    let Ok(version) = env::var("CARGO_PKG_VERSION") else {
        eprintln!("CARGO_PKG_VERSION is not set");
        return ExitCode::FAILURE;
    };
    // A value that is not UTF-8 keeps its replacement characters, which the check refuses.
    let value =
        env::var_os(build_commit::VARIABLE).map(|value| value.to_string_lossy().into_owned());
    match build_commit::check(value.as_deref()) {
        Ok(commit) => emit(&version, commit),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Emits the checked commit, empty when there is none, and the version line.
fn emit(version: &str, commit: Option<&str>) -> ExitCode {
    println!(
        "cargo:rustc-env={}={}",
        build_commit::VARIABLE,
        commit.unwrap_or("")
    );
    println!(
        "cargo:rustc-env=MINTSWARM_SERVER_VERSION={}",
        build_commit::version_line(version, commit)
    );
    ExitCode::SUCCESS
}
