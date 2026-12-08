//! `mintswarm-runner tool template <name>`: the template authoring tools. [`render`] renders one
//! template of a definitions directory and pack directories over example data and prints the
//! text, or with `--each` the `texts` kind as JSON; [`files`] collects and keys the template
//! files.
//!
//! The first operand names the tool, and the tool reads the rest. A missing or unknown name is
//! one `template: ` line on stderr, exit 2 and nothing on stdout.

pub(crate) mod files;
pub mod render;

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_rules::exit::{Outcome, Unusable};

/// The usage line, appended to the refusal of a missing or unknown name.
pub const USAGE: &str = render::USAGE;

/// Runs the tool `argv` names first, on the rest of `argv`, in the working directory `cwd`.
/// Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match argv.first().and_then(|name| name.to_str()) {
        Some("render") => render::run(&argv[1..], cwd, stdout, stderr),
        Some(name) => refuse(stderr, format!("unknown tool {name:?}; {USAGE}")),
        None if argv.is_empty() => refuse(stderr, format!("names no tool; {USAGE}")),
        None => refuse(stderr, format!("unknown tool; {USAGE}")),
    }
}

fn refuse(stderr: &mut impl Write, message: String) -> Outcome {
    let unusable = Unusable::new(message);
    let _ = writeln!(stderr, "template: {unusable}");
    Err(unusable)
}
