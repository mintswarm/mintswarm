//! The Claude agent format of a stage: one source for `tool render-agents`, which writes
//! `.claude/agents/msw-<stage>.md`, and `tool check sync`, which checks the committed agents
//! against it.
//!
//! An agent is the frontmatter, with the header line naming its sources and generator, `name`,
//! the quoted `description`, the `tools` the capabilities give in [`TOOL_ORDER`] and the tier's
//! Claude `model`, then the body with its fragments spliced in.
//!
//! A per-job agent, which `tool job-agent` writes as `.claude/agents/msw-job-<job>--<step>.md`
//! ([`claude_job_agent`]), is the same agent with its own header generator and `name`, the
//! [`JOB_TOOLS`] after the stage's tools, and an `mcpServers` list holding one inline entry, the
//! job MCP bound to the job and step.
//!
//! The Claude Code adapter is in its submodules: [`pins`], the versions `versions.toml`
//! validates and the flags each spells; [`stream`], the reader of the stream-json output;
//! [`launch`], the launch of a stage session; and [`adapter`], the `HarnessAdapter` over them.

pub mod adapter;
pub mod launch;
pub mod pins;
pub mod stream;

use std::io;
use std::path::Path;

use mintswarm_config::StageFrontmatter;
use mintswarm_domain::permissions::Capability;
use mintswarm_rules::io_phrase::read_phrase;

use super::render::{body_line, fragment_text, splice, tier_model};

/// The generator every agent's header names, the dogfood renderer the agents were first written
/// by. `tool render-agents` keeps it, so its agents are byte-identical to the script's, and
/// renaming it belongs with retiring the script.
pub const GENERATOR: &str = ".mintswarm/dogfood/render-agents.py";

/// The file in a stage directory that is not a stage.
pub const STAGE_README: &str = "README.md";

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

/// The prefix of a per-job agent file's name, before the job id; `tool render-agents` and `tool
/// check sync` leave such files alone.
pub const JOB_AGENT_PREFIX: &str = "msw-job-";

/// What stands between the job id and the step in a per-job agent's name.
pub const JOB_STEP_SEPARATOR: &str = "--";

/// The name of the job MCP's inline entry in a per-job agent's `mcpServers`.
pub const JOB_SERVER: &str = "mintswarm-job";

/// The job MCP tools a per-job agent grants after the stage's tools.
pub const JOB_TOOLS: [&str; 2] = [
    "mcp__mintswarm-job__save_memory",
    "mcp__mintswarm-job__recall",
];

/// An inline stdio MCP server entry of an agent's `mcpServers`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServer {
    /// The entry's name.
    pub name: String,
    /// The program the entry runs.
    pub command: String,
    /// The program's arguments.
    pub args: Vec<String>,
}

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
    frontmatter: StageFrontmatter,
    body: &str,
) -> Result<(StageFrontmatter, String), String> {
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
    // `parse_stage_definition` accepted the bytes as UTF-8 and `body` is a suffix of them.
    let source = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let body = splice(body, body_line(source, body), &frontmatter.includes, &texts)
        .map_err(|error| error.to_string())?;
    Ok((frontmatter, body))
}

/// The sources an agent's header names: the stage file in the stage directory `given`, then its
/// fragments in the fragments directory `fragments`.
pub fn sources(given: &Path, fragments: &Path, frontmatter: &StageFrontmatter) -> String {
    let dir = given.display().to_string();
    let dir = dir.trim_end_matches('/');
    let fragments = fragments.display().to_string();
    let fragments = fragments.trim_end_matches('/');
    std::iter::once(format!("{dir}/{}.md", frontmatter.name))
        .chain(
            frontmatter
                .includes
                .iter()
                .map(|name| format!("{fragments}/{name}.md")),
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

/// The Claude tools a stage's capabilities give, in [`TOOL_ORDER`].
pub fn stage_tools(frontmatter: &StageFrontmatter) -> Vec<&'static str> {
    let wanted: Vec<&str> = frontmatter
        .capabilities
        .iter()
        .flat_map(|capability| tools(*capability).iter().copied())
        .collect();
    TOOL_ORDER
        .into_iter()
        .filter(|tool| wanted.contains(tool))
        .collect()
}

/// The tools a per-job agent of a stage grants: the stage's, then the [`JOB_TOOLS`].
pub fn job_agent_tools(frontmatter: &StageFrontmatter) -> Vec<&'static str> {
    let mut tools = stage_tools(frontmatter);
    tools.extend(JOB_TOOLS);
    tools
}

/// An agent's frontmatter up to and including `model`, with `name` as given.
fn agent_head(
    frontmatter: &StageFrontmatter,
    sources: &str,
    generator: &str,
    name: &str,
    tools: &[&str],
) -> String {
    let model = tier_model("claude", frontmatter.tier).unwrap_or_default();
    format!(
        "---\n\
         {HEADER_START}{sources}{HEADER_BY}{generator}{HEADER_END}\n\
         name: {name}\n\
         description: {}\n\
         tools: {}\n\
         model: {model}\n",
        quote(&frontmatter.description),
        tools.join(", "),
    )
}

/// The Claude agent of a parsed stage with the spliced `body`, its header naming `sources` and
/// `generator`.
pub fn claude_agent(
    frontmatter: &StageFrontmatter,
    body: &str,
    sources: &str,
    generator: &str,
) -> String {
    let name = format!("{AGENT_PREFIX}{}", frontmatter.name);
    let head = agent_head(
        frontmatter,
        sources,
        generator,
        &name,
        &stage_tools(frontmatter),
    );
    format!("{head}---\n{body}")
}

/// The name of the per-job agent of `job` and `step`, `msw-job-<job>--<step>`.
pub fn job_agent_name(job: &str, step: &str) -> String {
    format!("{JOB_AGENT_PREFIX}{job}{JOB_STEP_SEPARATOR}{step}")
}

/// The per-job Claude agent of a parsed stage with the spliced `body` for `job` and `step`: its
/// header naming `sources` and `generator`, `name` [`job_agent_name`], the given `tools`, and an
/// `mcpServers` list holding `server` as its one inline stdio entry.
pub fn claude_job_agent(
    frontmatter: &StageFrontmatter,
    body: &str,
    sources: &str,
    generator: &str,
    (job, step): (&str, &str),
    tools: &[&str],
    server: &McpServer,
) -> String {
    let head = agent_head(
        frontmatter,
        sources,
        generator,
        &job_agent_name(job, step),
        tools,
    );
    let args: Vec<String> = server.args.iter().map(|arg| quote(arg)).collect();
    format!(
        "{head}mcpServers:\n\
         \x20 - {}:\n\
         \x20     type: stdio\n\
         \x20     command: {}\n\
         \x20     args: [{}]\n\
         ---\n\
         {body}",
        server.name,
        quote(&server.command),
        args.join(", "),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        JOB_SERVER, McpServer, claude_agent, claude_job_agent, job_agent_name, job_agent_tools,
    };
    use mintswarm_config::{StageFrontmatter, Tier};
    use mintswarm_domain::permissions::Capability;

    fn stage() -> StageFrontmatter {
        StageFrontmatter {
            name: "plan".to_owned(),
            description: "The \"plan\" stage.".to_owned(),
            capabilities: vec![Capability::Shell, Capability::Read, Capability::Search],
            tier: Tier::Strong,
            includes: Vec::new(),
        }
    }

    fn server(args: &[&str]) -> McpServer {
        McpServer {
            name: JOB_SERVER.to_owned(),
            command: "node".to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    #[test]
    fn a_job_agent_extends_the_stage_agent_frontmatter() {
        let stage = stage();
        let text = claude_job_agent(
            &stage,
            "# Plan\n",
            "s/plan.md",
            "gen",
            ("j", "plan"),
            &job_agent_tools(&stage),
            &server(&["/m/index.mjs", "--job", "j", "--step", "plan"]),
        );
        assert_eq!(
            text,
            "---\n\
             # Generated from s/plan.md by gen; do not edit.\n\
             name: msw-job-j--plan\n\
             description: \"The \\\"plan\\\" stage.\"\n\
             tools: Read, Grep, Glob, Bash, mcp__mintswarm-job__save_memory, \
             mcp__mintswarm-job__recall\n\
             model: opus\n\
             mcpServers:\n\
             \x20 - mintswarm-job:\n\
             \x20     type: stdio\n\
             \x20     command: \"node\"\n\
             \x20     args: [\"/m/index.mjs\", \"--job\", \"j\", \"--step\", \"plan\"]\n\
             ---\n\
             # Plan\n"
        );
        assert_eq!(
            claude_agent(&stage, "# Plan\n", "s/plan.md", "gen"),
            "---\n\
             # Generated from s/plan.md by gen; do not edit.\n\
             name: msw-plan\n\
             description: \"The \\\"plan\\\" stage.\"\n\
             tools: Read, Grep, Glob, Bash\n\
             model: opus\n\
             ---\n\
             # Plan\n"
        );
    }

    #[test]
    fn job_agent_args_are_quoted() {
        let stage = stage();
        let text = claude_job_agent(
            &stage,
            "",
            "s",
            "g",
            ("j", "plan"),
            &[],
            &server(&["/a b/index.mjs", "say \"hi\"", "back\\slash"]),
        );
        assert!(
            text.contains("args: [\"/a b/index.mjs\", \"say \\\"hi\\\"\", \"back\\\\slash\"]\n"),
            "{text}"
        );
    }

    #[test]
    fn a_job_agent_name_joins_job_and_step() {
        assert_eq!(
            job_agent_name("mintswarm-1399-job-agent", "plan"),
            "msw-job-mintswarm-1399-job-agent--plan"
        );
    }
}
