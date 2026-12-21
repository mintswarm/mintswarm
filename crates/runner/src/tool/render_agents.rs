//! `mintswarm-runner tool render-agents --worktree DIR [--check]`, the port of
//! `.mintswarm/dogfood/render-agents.py`.
//!
//! It renders every stage under `.mintswarm/pipelines/agents/` of the job's worktree (`README.md`
//! and a `.md` that does not open with a `---` line, such as a pack agent fragment, aside), with the fragments it includes from `.mintswarm/pipelines/fragments/`, as the Claude
//! agent of [`crate::harness::claude`] whose header names [`GENERATOR`], so the agents it writes
//! are the ones `tool check sync` checks.
//!
//! - With no argument it writes each `.claude/agents/msw-<stage>.md` through
//!   [`atomic_write::write`](super::atomic_write::write), printing `wrote <path>`, then deletes
//!   each `msw-*.md` there with no stage, printing `removed <path>`, and exits 0.
//! - With `--check` it writes nothing. It prints `missing: <path>` for an agent that is not
//!   there, `differs: <path>` and then `line <N> differs from the rendered stage` for one that
//!   differs, and `orphan: <path>` for one with no stage; on any of them it prints
//!   `run mintswarm-runner tool render-agents --worktree . to regenerate` last and exits 1, and
//!   otherwise it prints nothing and exits 0.
//!
//! The per-job agents `msw-job-*.md` that `tool job-agent` writes ([`JOB_AGENT_PREFIX`]) are not
//! its own: it neither deletes nor reports them, and it refuses a stage whose name starts with
//! [`JOB_STAGE_PREFIX`], whose agent would carry that prefix.
//!
//! Any other argument is the usage line on stderr and exit 2. Sources it cannot use (no stage, a
//! stage named `job-*`, a stage that does not parse, a fragment that cannot be read or spliced
//! in, a fragment no stage includes) and files it cannot read, write or delete are one
//! `render-agents: ` line on stderr and exit 2, with nothing on stdout when it fails before
//! writing. OS errors are given in the fixed phrases of [`mintswarm_rules::io_phrase`]. It runs
//! no process.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_config::{StageFrontmatter, opens_with_frontmatter, parse_stage_definition};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::io_phrase::{read_phrase, write_phrase};

use super::atomic_write;
use crate::harness::claude::{
    AGENT_PREFIX, GENERATOR, JOB_AGENT_PREFIX, STAGE_README, claude_agent, first_difference,
    markdown_files, sources, spliced,
};
use crate::harness::render::{FRAGMENTS_DIR, STAGES_DIR};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool render-agents --worktree DIR [--check]";

/// The directory the agents are written to, relative to the job's worktree.
pub const AGENTS_DIR: &str = ".claude/agents";

/// The last line of a drift report.
pub const REGENERATE: &str = "run mintswarm-runner tool render-agents --worktree . to regenerate";

/// The prefix no stage name may start with: its agent's name would start with
/// [`JOB_AGENT_PREFIX`], which belongs to `tool job-agent`.
pub const JOB_STAGE_PREFIX: &str = "job-";

/// A stage of the job's worktree, parsed, with its fragments spliced in.
pub(crate) struct Stage {
    /// The stage's frontmatter.
    pub(crate) frontmatter: StageFrontmatter,
    /// The body, with the fragments spliced in.
    pub(crate) body: String,
    /// The sources an agent's header names, relative to the job's worktree.
    pub(crate) sources: String,
}

/// Runs the tool on `argv`, the arguments after `tool render-agents` exactly as given, in the
/// job's worktree `worktree`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let check = match argv {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => {
            let _ = writeln!(stderr, "{USAGE}");
            return Err(Unusable::new(USAGE));
        }
    };
    let outcome = render(worktree).and_then(|rendered| {
        if check {
            drift(worktree, &rendered, stdout)
        } else {
            write(worktree, &rendered, stdout)
        }
    });
    let _ = stdout.flush();
    if let Err(unusable) = &outcome {
        let _ = writeln!(stderr, "render-agents: {unusable}");
    }
    outcome
}

/// Why the file or directory `path` cannot be read.
fn cannot_read(path: &Path, error: &std::io::Error) -> Unusable {
    Unusable::new(format!(
        "cannot read {}: {}",
        path.display(),
        read_phrase(error.kind())
    ))
}

/// The agent path, relative to the job's worktree, of each stage, and its rendered text.
pub(crate) fn render(cwd: &Path) -> Result<Vec<(PathBuf, String)>, Unusable> {
    Ok(stages(cwd)?
        .into_iter()
        .map(|stage| {
            let text = claude_agent(&stage.frontmatter, &stage.body, &stage.sources, GENERATOR);
            let agent =
                Path::new(AGENTS_DIR).join(format!("{AGENT_PREFIX}{}.md", stage.frontmatter.name));
            (agent, text)
        })
        .collect())
}

/// Every stage of the job's worktree in name order, `README.md` and a file that does not open
/// with a `---` line aside, parsed and with its fragments spliced in. A stage named `job-*`, a stage that cannot be used and a fragment no
/// stage includes are refused.
pub(crate) fn stages(cwd: &Path) -> Result<Vec<Stage>, Unusable> {
    let stage_dir = Path::new(STAGES_DIR);
    let fragments_dir = Path::new(FRAGMENTS_DIR);
    let mut stage_files: Vec<(String, Vec<u8>)> = Vec::new();
    for file in markdown_files(&cwd.join(stage_dir), true)
        .map_err(|error| cannot_read(stage_dir, &error))?
    {
        if file == STAGE_README {
            continue;
        }
        let path = stage_dir.join(&file);
        let bytes = std::fs::read(cwd.join(&path)).map_err(|error| cannot_read(&path, &error))?;
        if opens_with_frontmatter(&bytes) {
            stage_files.push((file, bytes));
        }
    }
    if stage_files.is_empty() {
        return Err(Unusable::new(format!(
            "no stage definitions in {STAGES_DIR}"
        )));
    }
    let mut included: BTreeSet<String> = BTreeSet::new();
    let mut stages = Vec::new();
    for (file, bytes) in &stage_files {
        let stage = file.strip_suffix(".md").unwrap_or(file);
        let path = stage_dir.join(file);
        if stage.starts_with(JOB_STAGE_PREFIX) {
            return Err(Unusable::new(format!(
                "{}: a stage name may not start with `{JOB_STAGE_PREFIX}`: its agent would be \
                 named like the {JOB_AGENT_PREFIX}*.md agents of tool job-agent",
                path.display()
            )));
        }
        let (frontmatter, body) = parse_stage_definition(stage, bytes)
            .map_err(|error| Unusable::new(format!("{}: {error}", path.display())))?;
        included.extend(frontmatter.includes.iter().cloned());
        let (frontmatter, body) = spliced(cwd, fragments_dir, bytes, frontmatter, &body)
            .map_err(|error| Unusable::new(format!("{}: {error}", path.display())))?;
        let sources = sources(stage_dir, fragments_dir, &frontmatter);
        stages.push(Stage {
            frontmatter,
            body,
            sources,
        });
    }
    let fragments = markdown_files(&cwd.join(fragments_dir), true)
        .map_err(|error| cannot_read(fragments_dir, &error))?;
    for file in fragments {
        let name = file.strip_suffix(".md").unwrap_or(&file);
        if !included.contains(name) {
            return Err(Unusable::new(format!(
                "{}: fragment `{name}` is included by no stage",
                fragments_dir.join(&file).display()
            )));
        }
    }
    Ok(stages)
}

/// The `msw-*.md` files in the agents directory that no rendered agent names, relative to the
/// job's worktree, sorted; the per-job `msw-job-*.md` agents are not among them.
fn orphans(cwd: &Path, rendered: &[(PathBuf, String)]) -> Result<Vec<PathBuf>, Unusable> {
    let dir = Path::new(AGENTS_DIR);
    let files = markdown_files(&cwd.join(dir), true).map_err(|error| cannot_read(dir, &error))?;
    Ok(files
        .into_iter()
        .filter(|file| file.starts_with(AGENT_PREFIX) && !file.starts_with(JOB_AGENT_PREFIX))
        .map(|file| dir.join(file))
        .filter(|path| !rendered.iter().any(|(agent, _)| agent == path))
        .collect())
}

/// Writes every rendered agent and deletes the orphans, printing each path.
fn write(
    cwd: &Path,
    rendered: &[(PathBuf, String)],
    stdout: &mut impl Write,
) -> Result<Verdict, Unusable> {
    for (path, text) in rendered {
        atomic_write::write(&cwd.join(path), text.as_bytes()).map_err(|error| {
            Unusable::new(format!(
                "cannot write {}: {}",
                path.display(),
                write_phrase(error.kind())
            ))
        })?;
        let _ = writeln!(stdout, "wrote {}", path.display());
    }
    for path in orphans(cwd, rendered)? {
        std::fs::remove_file(cwd.join(&path)).map_err(|error| {
            Unusable::new(format!(
                "cannot remove {}: {}",
                path.display(),
                write_phrase(error.kind())
            ))
        })?;
        let _ = writeln!(stdout, "removed {}", path.display());
    }
    Ok(Verdict::Clean)
}

/// How the agents on disk differ from the rendered ones, as `--check` prints it before its last
/// line: `missing: <path>`, `differs: <path>` followed by `line <N> differs from the rendered
/// stage`, and `orphan: <path>`; empty when they do not differ.
pub(crate) fn drift_lines(
    cwd: &Path,
    rendered: &[(PathBuf, String)],
) -> Result<Vec<String>, Unusable> {
    let mut lines = Vec::new();
    for (path, text) in rendered {
        let bytes = match std::fs::read(cwd.join(path)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                lines.push(format!("missing: {}", path.display()));
                continue;
            }
            Err(error) => return Err(cannot_read(path, &error)),
        };
        if bytes == text.as_bytes() {
            continue;
        }
        let on_disk = String::from_utf8_lossy(&bytes);
        lines.push(format!("differs: {}", path.display()));
        // The bytes differ, so a difference is found: lossy decoding changes some line.
        let line = first_difference(&on_disk, text).unwrap_or(1);
        lines.push(format!("line {line} differs from the rendered stage"));
    }
    for path in orphans(cwd, rendered)? {
        lines.push(format!("orphan: {}", path.display()));
    }
    Ok(lines)
}

/// Reports how the agents on disk differ from the rendered ones, writing nothing.
fn drift(
    cwd: &Path,
    rendered: &[(PathBuf, String)],
    stdout: &mut impl Write,
) -> Result<Verdict, Unusable> {
    let mut lines = drift_lines(cwd, rendered)?;
    if lines.is_empty() {
        return Ok(Verdict::Clean);
    }
    lines.push(REGENERATE.to_owned());
    for line in lines {
        let _ = writeln!(stdout, "{line}");
    }
    Ok(Verdict::Hit)
}
