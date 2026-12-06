//! `mintswarm-runner tool related check --artefact PATH`: the relation stop rule on one stage
//! artefact, for a design, which has no floor, before its approval package is posted.
//!
//! PATH is read as UTF-8, relative to the working directory, through
//! [`mintswarm_rules::frontmatter::read`]. Its related list is checked against the `must_decide`
//! questions of its frontmatter header by [`mintswarm_rules::related::unquestioned`], the rule the
//! plan and decomposition floors apply:
//!
//! - each `duplicate` or `contradicts` row that no `must_decide` question names is one finding
//!   line on stdout, `<relation> <item>: no must_decide question names it`, then `related: hit`,
//!   exit 1;
//! - otherwise `related: clean`, exit 0.
//!
//! Wrong arguments, a file that cannot be read or is not UTF-8, a document the reader refuses and
//! a kind that carries no related list are one `related: ` line on stderr, exit 2 and nothing on
//! stdout.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::question::QuestionKind;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter::read;
use mintswarm_rules::io_phrase::{NOT_UTF8, read_phrase};
use mintswarm_rules::related::unquestioned;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool related check --artefact PATH";

/// Runs the tool on `argv`, the arguments after `tool related` exactly as given, in the working
/// directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match check(argv, cwd) {
        Ok(findings) => {
            let mut text: String = findings.iter().map(|line| format!("{line}\n")).collect();
            let verdict = if findings.is_empty() {
                Verdict::Clean
            } else {
                Verdict::Hit
            };
            text.push_str(match verdict {
                Verdict::Clean => "related: clean\n",
                Verdict::Hit => "related: hit\n",
            });
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(verdict)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "related: {unusable}");
            Err(unusable)
        }
    }
}

/// The findings of the artefact the arguments name.
fn check(argv: &[OsString], cwd: &Path) -> Result<Vec<String>, Unusable> {
    let strs: Option<Vec<&str>> = argv.iter().map(|arg| arg.to_str()).collect();
    let path = match strs.as_deref() {
        Some(["check", "--artefact", path]) if !path.is_empty() => *path,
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
    let rows = document.frontmatter.related().ok_or_else(|| {
        Unusable::new(format!(
            "{shown}: a {} carries no related list",
            document.frontmatter.header().artefact.as_str()
        ))
    })?;
    let must_decide: Vec<&str> = document
        .frontmatter
        .header()
        .questions
        .iter()
        .filter(|question| question.kind == QuestionKind::MustDecide)
        .map(|question| question.question.as_str())
        .collect();
    Ok(unquestioned(rows, &must_decide))
}
