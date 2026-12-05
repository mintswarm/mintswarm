//! `mintswarm-runner tool corpus`: the tools over the runner's tracker corpus, design #848 §7.1
//! and §14. [`dispatch`] runs `sync` through [`sync::run`]; any other subcommand is the usage
//! line on stderr and exit 2.

pub mod sync;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_rules::exit::{Outcome, Unusable};

use super::run_gates::Env;
use crate::corpus::embed::Embedder;

/// The usage line, listing every subcommand as `main.rs` does.
pub const USAGE: &str = sync::USAGE;

/// Opens the embedder of a runner directory, or says why it cannot.
pub type OpenEmbedder<'a> = &'a dyn Fn(&Path) -> Result<Box<dyn Embedder>, String>;

/// What `tool corpus` reads from its environment.
pub struct Context<'a> {
    /// The working directory, which relative paths resolve against.
    pub cwd: PathBuf,
    /// The environment, read for `MSW_TOKEN`, `HOME` and the App config variables.
    pub env: Env<'a>,
    /// The GitHub API the source reads.
    pub api_base: &'a str,
    /// Opens the embedder of the runner directory: `corpus::embed::model_dir::open` in the
    /// binary.
    pub embedder: OpenEmbedder<'a>,
}

/// Runs `tool corpus` on `argv`, the arguments after `tool corpus`.
pub fn dispatch(
    argv: &[OsString],
    context: &Context<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match argv.split_first() {
        Some((command, rest)) if command == "sync" => sync::run(rest, context, stdout, stderr),
        _ => {
            let _ = writeln!(stderr, "corpus: {USAGE}");
            Err(Unusable::new(USAGE))
        }
    }
}
