//! `mintswarm-runner tool size analysis PATH | plan PATH`, the port of
//! `.mintswarm/dogfood/plan-approval/size.py`: it reads the size of an analysis or a plan from
//! its frontmatter, and prints a plan's size for the approval package.
//!
//! PATH is read as UTF-8, relative to the working directory, and its frontmatter with
//! [`frontmatter::read`], which the domain reader has checked. An analysis's size is its `size`
//! key; a plan's is its `size` key beside its footprint's `production_lines`. Prose is never read.
//!
//! Modes:
//!
//! - `analysis`: exit 0 and print `size: V` when the frontmatter reads as an analysis's and holds
//!   a size; exit 1 and print one `unusable size: <reason>` line when it does not read, is another
//!   kind's, or holds no size, as a `failed` analysis may.
//! - `plan`: exit 0 printing the approval package's size lines, from the judged size and the
//!   lines floor [`floor`] of the footprint's `production_lines`: `size: <judged>` when the
//!   judged size is at or above the floor; `size: <floor>` and
//!   `size raised from <judged> to <floor> by planned lines` when it is below.
//!
//! Wrong arguments, an unknown mode, a file that cannot be read or is not UTF-8, and in `plan`
//! mode a frontmatter that does not read, is not a plan's, or holds no footprint or no size, are
//! one `size: ` line on stderr, exit 2 and nothing on stdout. It runs no process.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::scale::Size;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter;
use mintswarm_rules::io_phrase::{NOT_UTF8, read_phrase};
use mintswarm_rules::size::floor;

/// The usage line.
pub const USAGE: &str =
    "usage: mintswarm-runner tool size analysis PATH | mintswarm-runner tool size plan PATH";

/// Runs the tool on `argv`, the arguments after `tool size` exactly as given, in the working
/// directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match size(argv, cwd) {
        Ok((verdict, lines)) => {
            for line in lines {
                let _ = writeln!(stdout, "{line}");
            }
            let _ = stdout.flush();
            Ok(verdict)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "size: {unusable}");
            Err(unusable)
        }
    }
}

/// The verdict and the stdout lines of a run.
fn size(argv: &[OsString], cwd: &Path) -> Result<(Verdict, Vec<String>), Unusable> {
    let [mode, path] = argv else {
        return Err(Unusable::new(USAGE));
    };
    let analysis = match mode.to_str() {
        Some("analysis") => true,
        Some("plan") => false,
        _ => {
            return Err(Unusable::new(format!(
                "unknown mode {:?}; {USAGE}",
                mode.to_string_lossy()
            )));
        }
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
    if analysis {
        return Ok(match analysis_size(&text) {
            Ok(size) => (Verdict::Clean, vec![format!("size: {size}")]),
            Err(reason) => (Verdict::Hit, vec![format!("unusable size: {reason}")]),
        });
    }
    let (judged, planned) = plan_size(&text).map_err(Unusable::new)?;
    let lowest = floor(u64::from(planned));
    let lines = if judged >= lowest {
        vec![format!("size: {judged}")]
    } else {
        vec![
            format!("size: {lowest}"),
            format!("size raised from {judged} to {lowest} by planned lines"),
        ]
    };
    Ok((Verdict::Clean, lines))
}

/// The size an analysis's frontmatter holds, or why there is none.
fn analysis_size(text: &str) -> Result<Size, String> {
    let document = frontmatter::read(text).map_err(|error| error.to_string())?;
    let data = document.frontmatter.analysis().ok_or_else(|| {
        format!(
            "the document is a {}, not an analysis",
            document.frontmatter.header().artefact.as_str()
        )
    })?;
    data.size
        .as_ref()
        .map(|size| size.value)
        .ok_or_else(|| "the frontmatter holds no size".to_owned())
}

/// The judged size and the footprint's `production_lines` a plan's frontmatter holds, or why it
/// holds none.
fn plan_size(text: &str) -> Result<(Size, u32), String> {
    let document = frontmatter::read(text)
        .map_err(|error| format!("the plan's frontmatter is not usable: {error}"))?;
    let data = document.frontmatter.plan().ok_or_else(|| {
        format!(
            "the document's artefact is {}, not plan",
            document.frontmatter.header().artefact.as_str()
        )
    })?;
    let footprint = data
        .footprint
        .as_ref()
        .ok_or("the plan's frontmatter holds no footprint")?;
    let size = data
        .size
        .as_ref()
        .ok_or("the plan's frontmatter holds no size")?;
    Ok((size.value, footprint.production_lines))
}
