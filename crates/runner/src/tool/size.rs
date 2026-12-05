//! `mintswarm-runner tool size analysis PATH | plan PATH`, the port of
//! `.mintswarm/dogfood/plan-approval/size.py`: it reads the size of an analysis from its
//! frontmatter, or the `## Size` section of a plan, and prints a plan's size for the approval
//! package.
//!
//! PATH is read as UTF-8, relative to the working directory. An analysis's size is the `size` key
//! of its frontmatter, read with [`frontmatter::read`], which the domain reader has checked. A
//! plan's section is the one the plan stage writes:
//!
//! - lines are split at LF, and a trailing CR is dropped, as [`document_lines`] gives them;
//! - there is exactly one level-2 `## Size` heading among [`headings`], and the section runs to
//!   the next heading;
//! - the heading just before it is `## Footprint`;
//! - ignoring blank lines, and with trailing spaces and tabs stripped, its first line is exactly
//!   `size: V`, V a [`Size`] by its canonical name;
//! - then come one to three lines, each `- ` followed by non-blank text; any other line makes
//!   the section unusable.
//!
//! Modes:
//!
//! - `analysis`: exit 0 and print `size: V` when the frontmatter reads as an analysis's and holds
//!   a size; exit 1 and print one `unusable size: <reason>` line when it does not read, is another
//!   kind's, or holds no size, as a `failed` analysis may.
//! - `plan`: read the section and the footprint's `production_lines` through
//!   [`footprint::parse`], whose lines floor [`floor`] gives, and exit 0 printing the approval
//!   package's size lines: `size: <judged>` when the judged size is at or above the floor;
//!   `size: <floor>` and `size raised from <judged> to <floor> by planned lines` when it is
//!   below; `size: <floor>` and [`NO_SIZE`] when the section is missing or malformed.
//!
//! Wrong arguments, an unknown mode, a file that cannot be read or is not UTF-8, and an unusable
//! footprint in `plan` mode are one `size: ` line on stderr, exit 2 and nothing on stdout. It runs
//! no process.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::scale::{Scale, Size};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter;
use mintswarm_rules::io_phrase::{NOT_UTF8, read_phrase};
use mintswarm_rules::markdown::{document_lines, headings, py_rstrip, py_strip};
use mintswarm_rules::plan_floor::footprint;
use mintswarm_rules::py::repr_str;
use mintswarm_rules::size::floor;

/// The usage line.
pub const USAGE: &str =
    "usage: mintswarm-runner tool size analysis PATH | mintswarm-runner tool size plan PATH";

/// The second line of a plan's size when its section is missing or malformed.
pub const NO_SIZE: &str = "the plan states no usable size; the size shown is the lines floor";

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
    let lines = document_lines(&text);
    let after = "## Footprint";
    let planned = footprint::parse(&text)
        .map_err(|error| Unusable::new(format!("the plan's footprint is unusable: {error}")))?
        .production_lines;
    let lowest = floor(planned);
    let lines = match read_size(&lines, after) {
        Err(_) => vec![format!("size: {lowest}"), NO_SIZE.to_owned()],
        Ok(judged) if judged >= lowest => vec![format!("size: {judged}")],
        Ok(judged) => vec![
            format!("size: {lowest}"),
            format!("size raised from {judged} to {lowest} by planned lines"),
        ],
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

/// The size the one `## Size` section of `lines` states, which must follow the heading `after`,
/// or why the section is missing or malformed.
fn read_size(lines: &[&str], after: &str) -> Result<Size, String> {
    let line = |index: usize| lines.get(index).copied().unwrap_or("");
    let marks = headings(lines);
    let starts: Vec<usize> = marks
        .iter()
        .enumerate()
        .filter(|(_, (index, level))| *level == 2 && py_rstrip(line(*index)) == "## Size")
        .map(|(n, _)| n)
        .collect();
    let n = match starts.as_slice() {
        [] => return Err("no '## Size' section".to_owned()),
        [n] => *n,
        _ => return Err(format!("{} '## Size' sections", starts.len())),
    };
    let previous = n
        .checked_sub(1)
        .and_then(|before| marks.get(before))
        .map(|(index, _)| py_rstrip(line(*index)));
    if previous != Some(after) {
        let follows = previous.map_or_else(|| "nothing".to_owned(), repr_str);
        return Err(format!(
            "'## Size' must follow '{after}', it follows {follows}"
        ));
    }
    let start = marks.get(n).map_or(0, |(index, _)| *index);
    let end = marks.get(n + 1).map_or(lines.len(), |(index, _)| *index);
    let body: Vec<(usize, &str)> = (start + 1..end)
        .map(|index| (index, line(index)))
        .filter(|(_, text)| !py_strip(text).is_empty())
        .map(|(index, text)| (index, text.trim_end_matches([' ', '\t'])))
        .collect();
    let Some(((first_index, first), reasons)) = body.split_first() else {
        return Err("'## Size' is empty".to_owned());
    };
    let names: Vec<&str> = Size::ALL.iter().map(|size| size.name()).collect();
    let Some(size) = first.strip_prefix("size: ").and_then(Size::parse) else {
        return Err(format!(
            "line {}: the first line must be exactly 'size: <{}>'",
            first_index + 1,
            names.join("|")
        ));
    };
    for (index, text) in reasons {
        let usable = text
            .strip_prefix("- ")
            .is_some_and(|reason| !py_strip(reason).is_empty());
        if !usable {
            return Err(format!(
                "line {}: '## Size' holds only the size line and '- ' reasons",
                index + 1
            ));
        }
    }
    if !(1..=3).contains(&reasons.len()) {
        return Err(format!(
            "'## Size' has {} reasons, expected one to three",
            reasons.len()
        ));
    }
    Ok(size)
}
