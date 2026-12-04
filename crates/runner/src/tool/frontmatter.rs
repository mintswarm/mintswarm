//! `mintswarm-runner tool frontmatter show PATH | render PATH --key KEY`: a stage artefact's
//! frontmatter, read through [`mintswarm_rules::frontmatter::read`], printed for scripts or
//! rendered for people.
//!
//! PATH is read as UTF-8, relative to the working directory.
//!
//! - `show` prints the frontmatter, once it reads as its kind's, as compact JSON on one line
//!   followed by LF: the value the YAML gives, every key as written.
//! - `render` prints the markdown the renderer of the data key KEY writes, from the table the
//!   tool is given; the tool itself knows no key, so a renderer added to
//!   [`Renderers::default`] needs no change here.
//!
//! Both exit 0. Wrong arguments, a file that cannot be read or is not UTF-8, a document the
//! reader refuses and data the renderer refuses are one `frontmatter: ` line on stderr, exit 2
//! and nothing on stdout: the output is built in full before anything is written.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter::{Renderers, read, render_with};
use mintswarm_rules::io_phrase::{NOT_UTF8, read_phrase};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool frontmatter show PATH | mintswarm-runner tool frontmatter render PATH --key KEY";

/// Runs the tool on `argv`, the arguments after `tool frontmatter` exactly as given, in the
/// working directory `cwd`, with the built-in renderers.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    run_with(argv, cwd, &Renderers::default(), stdout, stderr)
}

/// Runs the tool as [`run`] does, with the renderers `renderers`. Failures to write either
/// stream are ignored.
pub fn run_with(
    argv: &[OsString],
    cwd: &Path,
    renderers: &Renderers,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match frontmatter(argv, cwd, renderers) {
        Ok(text) => {
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "frontmatter: {unusable}");
            Err(unusable)
        }
    }
}

/// The text a run prints on stdout.
fn frontmatter(argv: &[OsString], cwd: &Path, renderers: &Renderers) -> Result<String, Unusable> {
    let strs: Option<Vec<&str>> = argv.iter().map(|arg| arg.to_str()).collect();
    let (path, key) = match strs.as_deref() {
        Some(["show", path]) => (*path, None),
        Some(["render", path, "--key", key]) => (*path, Some(*key)),
        _ => return Err(Unusable::new(USAGE)),
    };
    let shown = Path::new(path).display();
    let bytes = std::fs::read(cwd.join(path)).map_err(|error| {
        Unusable::new(format!(
            "cannot read {shown}: {}",
            read_phrase(error.kind())
        ))
    })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("cannot read {shown}: {NOT_UTF8}")))?;
    let document = read(&text).map_err(|error| Unusable::new(format!("{shown}: {error}")))?;
    match key {
        None => Ok(format!("{}\n", document.value)),
        Some(key) => render_with(renderers, &document, key)
            .map_err(|error| Unusable::new(format!("{shown}: {error}"))),
    }
}
