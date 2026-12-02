//! The Claude agent format of a stage: one source for `tool render-agents`, which writes
//! `.claude/agents/msw-<stage>.md`, and `tool check sync`, which checks the committed agents
//! against it.
//!
//! An agent is the frontmatter, with the header line naming its sources and generator, `name`,
//! the quoted `description`, the `tools` the capabilities give in [`TOOL_ORDER`] and the tier's
//! Claude `model`, then the body with its fragments spliced in.

use std::io;
use std::path::Path;

use mintswarm_rules::io_phrase::read_phrase;

use super::render::{Capability, Frontmatter, body_line, fragment_text, splice, tier_model};

/// The generator every agent's header names, the dogfood renderer the agents were first written
/// by. `tool render-agents` keeps it, so its agents are byte-identical to the script's, and
/// renaming it belongs with retiring the script.
pub const GENERATOR: &str = ".mintswarm/dogfood/render-agents.py";

/// The file in a stage directory that is not a stage.
pub const STAGE_README: &str = "README.md";

/// The subdirectory of a stage directory that holds the fragments.
pub const FRAGMENTS: &str = "fragments";

/// The prefix of an agent file's name, before the stage.
pub const AGENT_PREFIX: &str = "msw-";

/// The start of an agent's header line, before its sources.
pub const HEADER_START: &str = "# Generated from ";
/// What stands between the sources and the generator in an agent's header line.
pub const HEADER_BY: &str = " by ";
/// The end of an agent's header line, after its generator.
pub const HEADER_END: &str = "; do not edit.";

/// The Claude tools in the order an agent lists them.
pub const TOOL_ORDER: [&str; 6] = ["Read", "Grep", "Glob", "Bash", "Edit", "Write"];

/// The files directly in `dir` whose names end in `.md`, by name, sorted; an absent directory
/// holds none when `absent_is_empty`.
pub fn markdown_files(dir: &Path, absent_is_empty: bool) -> io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if absent_is_empty && error.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.path().is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str().filter(|n| n.ends_with(".md")) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The stage's `body`, from its source `bytes`, with the fragments it includes spliced in, read
/// from `fragments_dir` under `root`; messages show the paths under `fragments_dir`. A fragment
/// that cannot be read is named with the fixed phrase of [`read_phrase`].
pub fn spliced(
    root: &Path,
    fragments_dir: &Path,
    bytes: &[u8],
    frontmatter: Frontmatter,
    body: &str,
) -> Result<(Frontmatter, String), String> {
    let mut texts = Vec::new();
    for name in &frontmatter.includes {
        let path = fragments_dir.join(format!("{name}.md"));
        let shown = path.display().to_string();
        let bytes = std::fs::read(root.join(&path)).map_err(|error| {
            format!(
                "fragment `{name}` cannot be read from {shown}: {}",
                read_phrase(error.kind())
            )
        })?;
        texts.push(fragment_text(&shown, &bytes).map_err(|error| error.to_string())?);
    }
    // `parse` accepted the bytes as UTF-8 and `body` is a suffix of them.
    let source = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let body = splice(body, body_line(source, body), &frontmatter.includes, &texts)
        .map_err(|error| error.to_string())?;
    Ok((frontmatter, body))
}

/// The sources an agent's header names: the stage file in `given`, then its fragments.
pub fn sources(given: &Path, frontmatter: &Frontmatter) -> String {
    let dir = given.display().to_string();
    let dir = dir.trim_end_matches('/');
    std::iter::once(format!("{dir}/{}.md", frontmatter.name))
        .chain(
            frontmatter
                .includes
                .iter()
                .map(|name| format!("{dir}/{FRAGMENTS}/{name}.md")),
        )
        .collect::<Vec<_>>()
        .join(" and ")
}

/// The line, counted from 1, at which `committed` first differs from `expected`, or `None` when
/// they are equal.
pub fn first_difference(committed: &str, expected: &str) -> Option<usize> {
    if committed == expected {
        return None;
    }
    let mut left = committed.split('\n');
    let mut right = expected.split('\n');
    let mut line = 1;
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) if a == b => line += 1,
            _ => return Some(line),
        }
    }
}

/// The Claude tools for a capability.
pub fn tools(capability: Capability) -> &'static [&'static str] {
    match capability {
        Capability::Read => &["Read"],
        Capability::Search => &["Grep", "Glob"],
        Capability::Shell => &["Bash"],
        Capability::Edit => &["Edit", "Write"],
    }
}

/// `value` as a double-quoted scalar.
pub fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The Claude agent of a parsed stage with the spliced `body`, its header naming `sources` and
/// `generator`.
pub fn claude_agent(
    frontmatter: &Frontmatter,
    body: &str,
    sources: &str,
    generator: &str,
) -> String {
    let wanted: Vec<&str> = frontmatter
        .capabilities
        .iter()
        .flat_map(|capability| tools(*capability).iter().copied())
        .collect();
    let ordered: Vec<&str> = TOOL_ORDER
        .into_iter()
        .filter(|tool| wanted.contains(tool))
        .collect();
    let model = tier_model("claude", frontmatter.tier).unwrap_or_default();
    format!(
        "---\n\
         {HEADER_START}{sources}{HEADER_BY}{generator}{HEADER_END}\n\
         name: {AGENT_PREFIX}{}\n\
         description: {}\n\
         tools: {}\n\
         model: {model}\n\
         ---\n\
         {body}",
        frontmatter.name,
        quote(&frontmatter.description),
        ordered.join(", "),
    )
}
