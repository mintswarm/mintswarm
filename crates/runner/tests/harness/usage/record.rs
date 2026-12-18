//! The example `record_usage`: records one usage report of each signed-in harness for the runner's
//! tests, with nothing of the account in it. Only the maintainer runs it, from the top of the
//! work tree, on the machine where Claude Code and Codex are signed in:
//!
//! ```text
//! cargo run --locked -p mintswarm-runner --example record_usage
//! ```
//!
//! It writes `claude.jsonl` and `codex.jsonl` to the git-ignored `build/harness/usage/` and
//! prints both with a summary. It exits with 0 when both are written, 1 when one is not or a
//! signal stopped it, and 2 when it cannot run. What it runs, keeps and prints is in `recording.rs`.

mod recording;

use std::path::Path;
use std::process::ExitCode;

use mintswarm_runner::harness::usage::Setup;

/// Where the recordings go, from the top of the work tree.
const OUT: &str = "build/harness/usage";

fn main() -> ExitCode {
    if !Path::new("crates/runner/Cargo.toml").is_file() {
        eprintln!("record_usage: run it from the top of the mintswarm work tree");
        return ExitCode::from(2);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let host = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned();
    let recorded = runtime.and_then(|runtime| {
        runtime.block_on(async {
            let mut setup = Setup::new(std::env::vars_os().collect());
            setup.stop = Some(recording::stop_on_signals()?);
            recording::record(&setup, &host, Path::new(OUT), &mut std::io::stdout()).await
        })
    });
    match recorded {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            // An I/O error's kind names no path.
            eprintln!("record_usage: {}", error.kind());
            ExitCode::from(2)
        }
    }
}
