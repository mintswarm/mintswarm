//! `mintswarm-runner tool corpus`: the tools over the tracker corpus of the runner's work
//! directory, design #848 §7.1, §10 and §14. [`dispatch`] runs `sync` through [`sync::run`] and
//! `seed` through [`seed::run`], and returns the process exit code; any other subcommand is the
//! usage on stderr and exit 2.

pub mod seed;
pub mod sync;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_rules::exit;

use super::run_gates::Env;
use crate::corpus::embed::Embedder;

/// The usage, listing every subcommand as `main.rs` does.
pub const USAGE: &str =
    "usage: mintswarm-runner [--work-dir DIR] tool corpus sync --project-setup FILE [--rebuild] [--full]
       mintswarm-runner [--work-dir DIR] tool corpus --worktree W seed --issue N --stage S --round R";

/// Opens the embedder of a runner directory, or says why it cannot.
pub type OpenEmbedder<'a> = &'a dyn Fn(&Path) -> Result<Box<dyn Embedder>, String>;

/// What `tool corpus` reads from its environment.
pub struct Context<'a> {
    /// The current directory, which `sync`'s `--project-setup` resolves against.
    pub cwd: PathBuf,
    /// The work directory, the runner directory whose corpus both subcommands read.
    pub work_dir: PathBuf,
    /// The job's worktree `--worktree` names: required by `seed`, which writes its files under
    /// it, and refused by `sync`.
    pub worktree: Option<PathBuf>,
    /// The environment, read for `MSW_TOKEN`, `HOME` and the App config variables.
    pub env: Env<'a>,
    /// The GitHub API the source reads.
    pub api_base: &'a str,
    /// Opens the embedder of the runner directory: `corpus::embed::model_dir::open` in the
    /// binary.
    pub embedder: OpenEmbedder<'a>,
    /// The local clock, in seconds since the Unix epoch, which `sync` compares with
    /// `meta.full_pass_at`: the system clock in the binary.
    pub now: u64,
}

/// Runs `tool corpus` on `argv`, the arguments after `tool corpus`, and returns the exit code:
/// `sync`'s verdict through [`exit::code`], `seed`'s own code.
pub fn dispatch(
    argv: &[OsString],
    context: &Context<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match argv.split_first() {
        Some((command, rest)) if command == "sync" => {
            exit::code(&sync::run(rest, context, stdout, stderr))
        }
        Some((command, rest)) if command == "seed" => seed::run(rest, context, stdout, stderr),
        _ => {
            let _ = writeln!(stderr, "corpus: {USAGE}");
            2
        }
    }
}
