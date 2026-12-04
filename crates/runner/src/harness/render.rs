//! Stage definitions rendered from the trusted store at a job's base commit, design §7.
//!
//! A stage's instructions are `.mintswarm/stages/<stage>.md`, read with [`Vcs::read_blob`] at a
//! full commit id and never from a worktree, so nothing a stage writes reaches the next one's
//! instructions. [`parse`] reads its frontmatter by `.mintswarm/stages/README.md`'s subset, as
//! `render-agents.py` does, and keeps the body byte for byte. [`choose_agent`] picks harness,
//! model and effort per key from `pipeline.<stage>.agent`, then `pipeline.agent`, and the model
//! last from the stage's tier, out of a repository config: [`render`] takes it from the
//! repository's view of the project config ([`RepoView`]). [`render`] splices in the fragments
//! the stage includes, read
//! at the same commit from `.mintswarm/stages/fragments/<name>.md`, at each one's
//! `<!-- fragment: <name> -->` marker line or else appended in `includes` order, as
//! [`splice`] does; it binds the stage file, `.mintswarm/stages.md` and each fragment to the
//! sha256 of the bytes read. [`check_fragments`] checks the whole tree at a commit: every
//! fragment file is a fragment some stage includes.

use mintswarm_config::{RepoConfig, RepoView};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::Bound;
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::binding::bind;
use serde_json::{Map, Value};

/// The directory of the stage definitions.
pub const STAGES_DIR: &str = ".mintswarm/stages";

/// The rules every stage follows, which the definitions refer to.
pub const CONVENTIONS: &str = ".mintswarm/stages.md";

/// The frontmatter keys, all required, in the order a missing one is reported.
pub const KEYS: [&str; 4] = ["name", "description", "capabilities", "tier"];

/// The optional frontmatter keys.
pub const OPTIONAL_KEYS: [&str; 1] = ["includes"];

/// The directory of the fragments, shared sections a stage includes.
pub const FRAGMENTS_DIR: &str = ".mintswarm/stages/fragments";

/// The path of the fragment `name`.
pub fn fragment_path(name: &str) -> String {
    format!("{FRAGMENTS_DIR}/{name}.md")
}

/// What a stage needs from its harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    /// Read files in the worktree.
    Read,
    /// Search file names and contents.
    Search,
    /// Run shell commands.
    Shell,
    /// Edit and create files in the repository.
    Edit,
}

impl Capability {
    /// Every capability.
    pub const ALL: [Capability; 4] = [
        Capability::Read,
        Capability::Search,
        Capability::Shell,
        Capability::Edit,
    ];

    /// The capability a definition names `name`.
    pub fn from_name(name: &str) -> Option<Capability> {
        Capability::ALL
            .into_iter()
            .find(|capability| capability.name() == name)
    }

    /// Its name in a definition.
    pub fn name(self) -> &'static str {
        match self {
            Capability::Read => "read",
            Capability::Search => "search",
            Capability::Shell => "shell",
            Capability::Edit => "edit",
        }
    }
}

/// A stage's default model class, used when the config names no model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tier {
    /// The most capable model.
    Strong,
    /// A balanced model.
    Standard,
    /// A small, fast model.
    Light,
}

impl Tier {
    /// Every tier.
    pub const ALL: [Tier; 3] = [Tier::Strong, Tier::Standard, Tier::Light];

    /// The tier a definition names `name`.
    pub fn from_name(name: &str) -> Option<Tier> {
        Tier::ALL.into_iter().find(|tier| tier.name() == name)
    }

    /// Its name in a definition.
    pub fn name(self) -> &'static str {
        match self {
            Tier::Strong => "strong",
            Tier::Standard => "standard",
            Tier::Light => "light",
        }
    }
}

/// The model a tier gives on `harness`, for the harnesses that have a tier table.
pub fn tier_model(harness: &str, tier: Tier) -> Option<&'static str> {
    match harness {
        "claude" => Some(match tier {
            Tier::Strong => "opus",
            Tier::Standard => "sonnet",
            Tier::Light => "haiku",
        }),
        _ => None,
    }
}

/// A stage definition's frontmatter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontmatter {
    /// The stage's name, equal to the file name without `.md`.
    pub name: String,
    /// The description, as written.
    pub description: String,
    /// The capabilities in source order, duplicates kept.
    pub capabilities: Vec<Capability>,
    /// The default model class.
    pub tier: Tier,
    /// The fragments the stage includes, in source order; empty when `includes` is absent.
    pub includes: Vec<String>,
}

/// The harness, model and effort a stage runs with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    /// The harness, such as `claude`.
    pub harness: String,
    /// The model, configured or the tier's.
    pub model: String,
    /// The effort, when configured.
    pub effort: Option<String>,
}

/// A stage rendered at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedStage {
    /// The definition's frontmatter.
    pub frontmatter: Frontmatter,
    /// The instructions: everything after the closing `---` line, byte for byte, with the
    /// included fragments spliced in.
    pub body: String,
    /// The agent the stage runs with.
    pub agent: Agent,
    /// The commit both files were read at.
    pub instructions: RevId,
    /// The stage file, bound to the sha256 of its bytes.
    pub stage_file: Bound,
    /// `.mintswarm/stages.md`, bound to the sha256 of its bytes.
    pub conventions: Bound,
    /// Each included fragment, in `includes` order, bound to the sha256 of its bytes.
    pub fragments: Vec<Bound>,
}

/// Why a stage could not be rendered; each variant is one rule.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    /// The definition is not UTF-8.
    #[error("the stage definition is not UTF-8")]
    NotUtf8,
    /// The first line is not `---`.
    #[error("the stage definition must start with a `---` line")]
    NoOpening,
    /// A frontmatter line is not `key: value`.
    #[error("line {line}: expected `key: value`")]
    NotKeyValue {
        /// The line, counted from 1.
        line: usize,
    },
    /// A frontmatter key is not one of [`KEYS`].
    #[error("line {line}: unknown key {key:?}")]
    UnknownKey {
        /// The line, counted from 1.
        line: usize,
        /// The key.
        key: String,
    },
    /// A frontmatter key is given twice.
    #[error("line {line}: duplicate key {key:?}")]
    DuplicateKey {
        /// The line, counted from 1.
        line: usize,
        /// The key.
        key: String,
    },
    /// No `---` line closes the frontmatter.
    #[error("the frontmatter has no closing `---` line")]
    NoClosing,
    /// Required keys are missing.
    #[error("missing keys: {}", .0.join(", "))]
    MissingKeys(Vec<&'static str>),
    /// `name` is not the file name without `.md`.
    #[error("name {name:?} does not match the file name {stage:?}")]
    NameMismatch {
        /// The `name` given.
        name: String,
        /// The file name without `.md`.
        stage: String,
    },
    /// `description` holds characters that are not allowed.
    #[error("the description contains characters that are not allowed: {}", code_points(.0))]
    DescriptionCharacters(Vec<char>),
    /// `capabilities` is not a `[ ]` list.
    #[error("capabilities must be a [ ] list")]
    CapabilitiesNotList,
    /// `capabilities` is an empty list.
    #[error("capabilities must not be empty")]
    CapabilitiesEmpty,
    /// `capabilities` names unknown capabilities.
    #[error("unknown capabilities: {}", .0.join(", "))]
    UnknownCapabilities(Vec<String>),
    /// `tier` is not a known tier.
    #[error("unknown tier {0:?}")]
    UnknownTier(String),
    /// `includes` is not a `[ ]` list.
    #[error("includes must be a [ ] list")]
    IncludesNotList,
    /// A fragment name, in `includes` or a fragment's file name, is not a lowercase stem.
    #[error(
        "`{0}` is not a fragment name: ASCII lowercase letters, digits and `-`, starting with a letter or digit"
    )]
    InvalidFragmentName(String),
    /// `includes` names a fragment twice.
    #[error("fragment `{0}` is included twice")]
    IncludedTwice(String),
    /// An included fragment has no file.
    #[error("includes fragment `{name}`, but {path} does not exist")]
    MissingFragment {
        /// The fragment.
        name: String,
        /// Its path.
        path: String,
    },
    /// A fragment is not UTF-8.
    #[error("{path} is not UTF-8")]
    FragmentNotUtf8 {
        /// The fragment's path.
        path: String,
    },
    /// A fragment starts with a frontmatter line.
    #[error("{path}: a fragment must not have frontmatter")]
    FragmentFrontmatter {
        /// The fragment's path.
        path: String,
    },
    /// A marker names a fragment the stage does not include.
    #[error("line {line}: marker for fragment `{name}`, which is not in includes")]
    MarkerNotIncluded {
        /// The line of the stage file, counted from 1.
        line: usize,
        /// The fragment the marker names.
        name: String,
    },
    /// A second marker names the same fragment.
    #[error("line {line}: second marker for fragment `{name}`")]
    SecondMarker {
        /// The line of the stage file, counted from 1.
        line: usize,
        /// The fragment.
        name: String,
    },
    /// A fragment file that no stage includes.
    #[error("{path}: fragment `{name}` is included by no stage")]
    OrphanFragment {
        /// The fragment.
        name: String,
        /// Its path.
        path: String,
    },
    /// Neither `pipeline.<stage>.agent` nor `pipeline.agent` names a harness.
    #[error("no harness is configured for the stage {stage:?}")]
    NoHarness {
        /// The stage.
        stage: String,
    },
    /// No model is configured and the harness has no tier table.
    #[error("no model is configured and the harness {harness:?} has no tier table")]
    NoModel {
        /// The harness.
        harness: String,
    },
    /// The stage name is not a lowercase stem.
    #[error(
        "the stage name {0:?} is not ASCII lowercase letters, digits and `-` starting with a letter"
    )]
    InvalidName(String),
    /// The stage file is not a file at the commit.
    #[error("{path} is not a file at the commit")]
    MissingStage {
        /// The stage file's path.
        path: String,
    },
    /// `.mintswarm/stages.md` is not a file at the commit.
    #[error("{path} is not a file at the commit")]
    MissingConventions {
        /// The conventions file's path.
        path: String,
    },
    /// The trusted store could not be read.
    #[error("{path} could not be read from the trusted store")]
    Store {
        /// The path being read.
        path: String,
        /// What the store reported.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// `U+XXXX` for each character, comma-separated.
fn code_points(chars: &[char]) -> String {
    chars
        .iter()
        .map(|c| format!("U+{:04X}", u32::from(*c)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Python's `str.isspace`: Unicode white space and the separators U+001C–U+001F.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's `str.strip()` with no arguments.
fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// Whether `c` may not appear in a description.
fn disallowed(c: char) -> bool {
    c != '\t' && (c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}' | '\u{2028}' | '\u{2029}'))
}

/// A frontmatter value: text, or the `capabilities` or `includes` list.
enum Field {
    Text(String),
    List(Vec<String>),
}

/// Parse the definition of `stage` from its bytes; the frontmatter and the body.
///
/// The rules are `render-agents.py` `parse()`'s, checked in its order: the input splits on
/// LF only, one trailing CR is removed from each frontmatter line, values are not trimmed, and
/// only `capabilities` and `includes` are read as `[ ]` lists.
pub fn parse(stage: &str, bytes: &[u8]) -> Result<(Frontmatter, String), RenderError> {
    let text = std::str::from_utf8(bytes).map_err(|_| RenderError::NotUtf8)?;
    let pieces: Vec<&str> = text.split('\n').collect();
    let first = pieces[0];
    if first.strip_suffix('\r').unwrap_or(first) != "---" {
        return Err(RenderError::NoOpening);
    }
    let all: Vec<&str> = KEYS.iter().chain(&OPTIONAL_KEYS).copied().collect();
    let mut fields: [Option<Field>; 5] = [None, None, None, None, None];
    let mut body = None;
    for (index, piece) in pieces.iter().enumerate().skip(1) {
        let line = index + 1;
        let stripped = piece.strip_suffix('\r').unwrap_or(piece);
        if stripped == "---" {
            body = Some(pieces[index + 1..].join("\n"));
            break;
        }
        if strip(stripped).is_empty() || stripped.trim_start_matches(is_space).starts_with('#') {
            continue;
        }
        let Some((key, value)) = stripped.split_once(": ") else {
            return Err(RenderError::NotKeyValue { line });
        };
        let Some(slot) = all.iter().position(|known| *known == key) else {
            return Err(RenderError::UnknownKey {
                line,
                key: key.to_owned(),
            });
        };
        if fields[slot].is_some() {
            return Err(RenderError::DuplicateKey {
                line,
                key: key.to_owned(),
            });
        }
        fields[slot] = Some(
            if matches!(all[slot], "capabilities" | "includes")
                && value.starts_with('[')
                && value.ends_with(']')
            {
                let inner = value.get(1..value.len() - 1).unwrap_or("");
                Field::List(
                    inner
                        .split(',')
                        .map(strip)
                        .filter(|item| !item.is_empty())
                        .map(str::to_owned)
                        .collect(),
                )
            } else {
                Field::Text(value.to_owned())
            },
        );
    }
    let body = body.ok_or(RenderError::NoClosing)?;

    let missing: Vec<&'static str> = KEYS
        .iter()
        .zip(&fields)
        .filter(|(_, field)| field.is_none())
        .map(|(key, _)| *key)
        .collect();
    if !missing.is_empty() {
        return Err(RenderError::MissingKeys(missing));
    }
    let [
        Some(name),
        Some(description),
        Some(capabilities),
        Some(tier),
        includes,
    ] = fields
    else {
        unreachable!("every required key is present");
    };
    // Only `capabilities` and `includes` are ever read as lists.
    let text = |field: Field| match field {
        Field::Text(text) => text,
        Field::List(_) => unreachable!("only capabilities and includes are lists"),
    };
    let (name, description, tier) = (text(name), text(description), text(tier));
    if name != stage {
        return Err(RenderError::NameMismatch {
            name,
            stage: stage.to_owned(),
        });
    }
    let control: Vec<char> = description.chars().filter(|c| disallowed(*c)).collect();
    if !control.is_empty() {
        return Err(RenderError::DescriptionCharacters(control));
    }
    let Field::List(capabilities) = capabilities else {
        return Err(RenderError::CapabilitiesNotList);
    };
    if capabilities.is_empty() {
        return Err(RenderError::CapabilitiesEmpty);
    }
    let unknown: Vec<String> = capabilities
        .iter()
        .filter(|item| Capability::from_name(item).is_none())
        .cloned()
        .collect();
    if !unknown.is_empty() {
        return Err(RenderError::UnknownCapabilities(unknown));
    }
    let capabilities = capabilities
        .iter()
        .filter_map(|item| Capability::from_name(item))
        .collect();
    let Some(tier) = Tier::from_name(&tier) else {
        return Err(RenderError::UnknownTier(tier));
    };
    let includes = match includes {
        None => Vec::new(),
        Some(Field::List(includes)) => includes,
        Some(Field::Text(_)) => return Err(RenderError::IncludesNotList),
    };
    for (index, name) in includes.iter().enumerate() {
        if !valid_fragment_name(name) {
            return Err(RenderError::InvalidFragmentName(name.clone()));
        }
        if includes[index + 1..].contains(name) || includes[..index].contains(name) {
            return Err(RenderError::IncludedTwice(name.clone()));
        }
    }
    Ok((
        Frontmatter {
            name,
            description,
            capabilities,
            tier,
            includes,
        },
        body,
    ))
}

/// Whether `name` is ASCII lowercase letters, digits and `-`, starting with a letter or digit.
fn valid_fragment_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The text of the fragment at `path` from its bytes: no frontmatter, and its trailing CRs and
/// LFs dropped.
pub fn fragment_text(path: &str, bytes: &[u8]) -> Result<String, RenderError> {
    let text = std::str::from_utf8(bytes).map_err(|_| RenderError::FragmentNotUtf8 {
        path: path.to_owned(),
    })?;
    let first = text.split('\n').next().unwrap_or("");
    if first.strip_suffix('\r').unwrap_or(first) == "---" {
        return Err(RenderError::FragmentFrontmatter {
            path: path.to_owned(),
        });
    }
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

/// The line of `source` on which `body`, a suffix of it, starts, counted from 1.
pub fn body_line(source: &str, body: &str) -> usize {
    source[..source.len() - body.len()].matches('\n').count() + 1
}

/// `body` with the fragments spliced in: `fragments` holds the text of each of `includes`, in
/// order, as [`fragment_text`] gives it; `first_line` is the stage file's line the body starts
/// on. A fragment replaces its marker line, keeping that line's CR; the fragments with no
/// marker follow the body, its trailing LFs replaced by one, each after a blank line and
/// ending in an LF.
pub fn splice(
    body: &str,
    first_line: usize,
    includes: &[String],
    fragments: &[String],
) -> Result<String, RenderError> {
    let mut placed: Vec<&str> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for (index, line) in body.split('\n').enumerate() {
        let (bare, ending) = match line.strip_suffix('\r') {
            Some(bare) => (bare, "\r"),
            None => (line, ""),
        };
        let Some(name) = bare
            .strip_prefix("<!-- fragment: ")
            .and_then(|rest| rest.strip_suffix(" -->"))
        else {
            lines.push(line.to_owned());
            continue;
        };
        let line = first_line + index;
        let Some(slot) = includes.iter().position(|included| included == name) else {
            return Err(RenderError::MarkerNotIncluded {
                line,
                name: name.to_owned(),
            });
        };
        if placed.contains(&name) {
            return Err(RenderError::SecondMarker {
                line,
                name: name.to_owned(),
            });
        }
        placed.push(&includes[slot]);
        lines.push(format!("{}{ending}", fragments[slot]));
    }
    let mut out = lines.join("\n");
    let rest: Vec<usize> = (0..includes.len())
        .filter(|slot| !placed.contains(&includes[*slot].as_str()))
        .collect();
    if !rest.is_empty() {
        out.truncate(out.trim_end_matches('\n').len());
        out.push('\n');
        for slot in rest {
            out.push('\n');
            out.push_str(&fragments[slot]);
            out.push('\n');
        }
    }
    Ok(out)
}

/// `value` as a mapping, when it is one.
fn mapping(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// `key` from the stage's own entry when it has the key, otherwise from the default; a value
/// that is not a string counts as absent.
fn agent_key(
    own: Option<&Map<String, Value>>,
    default: Option<&Map<String, Value>>,
    key: &str,
) -> Option<String> {
    let value = match own {
        Some(own) if own.contains_key(key) => own.get(key),
        _ => default.and_then(|default| default.get(key)),
    };
    value.and_then(Value::as_str).map(str::to_owned)
}

/// The agent `stage` runs with: each of harness, model and effort from `pipeline.<stage>.agent`
/// when given there, otherwise from `pipeline.agent`, and the model last from `tier`. A stage
/// with no block, such as `assess-decomposition`, gets the default agent.
pub fn choose_agent(config: &RepoConfig, stage: &str, tier: Tier) -> Result<Agent, RenderError> {
    let pipeline = mapping(config.value().get("pipeline"));
    let default = mapping(pipeline.and_then(|pipeline| pipeline.get("agent")));
    let own = mapping(
        pipeline
            .and_then(|pipeline| mapping(pipeline.get(stage)))
            .and_then(|block| block.get("agent")),
    );
    let Some(harness) = agent_key(own, default, "harness") else {
        return Err(RenderError::NoHarness {
            stage: stage.to_owned(),
        });
    };
    let model = match agent_key(own, default, "model") {
        Some(model) => model,
        None => match tier_model(&harness, tier) {
            Some(model) => model.to_owned(),
            None => return Err(RenderError::NoModel { harness }),
        },
    };
    Ok(Agent {
        harness,
        model,
        effort: agent_key(own, default, "effort"),
    })
}

/// Whether `stage` is ASCII lowercase letters, digits and `-`, starting with a letter.
fn valid_name(stage: &str) -> bool {
    let mut chars = stage.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The bytes at `path` in `commit`, or `None` when it is not a file there.
fn read<V: Vcs>(vcs: &V, commit: &RevId, path: &str) -> Result<Option<Vec<u8>>, RenderError> {
    vcs.read_blob(commit, &RepoPath(path.as_bytes().to_vec()))
        .map_err(|source| RenderError::Store {
            path: path.to_owned(),
            source: Box::new(source),
        })
}

/// Render `stage` from the trusted store at `commit`, a full commit id, with the agent the
/// repository config of `view` chooses.
pub fn render<V: Vcs>(
    vcs: &V,
    commit: &RevId,
    stage: &str,
    view: &RepoView,
) -> Result<RenderedStage, RenderError> {
    if !valid_name(stage) {
        return Err(RenderError::InvalidName(stage.to_owned()));
    }
    let stage_path = format!("{STAGES_DIR}/{stage}.md");
    let Some(stage_bytes) = read(vcs, commit, &stage_path)? else {
        return Err(RenderError::MissingStage { path: stage_path });
    };
    let Some(conventions_bytes) = read(vcs, commit, CONVENTIONS)? else {
        return Err(RenderError::MissingConventions {
            path: CONVENTIONS.to_owned(),
        });
    };
    let (frontmatter, body) = parse(stage, &stage_bytes)?;
    let mut texts = Vec::new();
    let mut fragments = Vec::new();
    for name in &frontmatter.includes {
        let path = fragment_path(name);
        let Some(bytes) = read(vcs, commit, &path)? else {
            return Err(RenderError::MissingFragment {
                name: name.clone(),
                path,
            });
        };
        texts.push(fragment_text(&path, &bytes)?);
        fragments.push(bind(path, &bytes));
    }
    // `parse` accepted the bytes as UTF-8 and `body` is a suffix of them.
    let source = std::str::from_utf8(&stage_bytes).map_err(|_| RenderError::NotUtf8)?;
    let body = splice(
        &body,
        body_line(source, &body),
        &frontmatter.includes,
        &texts,
    )?;
    let agent = choose_agent(view.config(), stage, frontmatter.tier)?;
    Ok(RenderedStage {
        frontmatter,
        body,
        agent,
        instructions: commit.clone(),
        stage_file: bind(stage_path, &stage_bytes),
        conventions: bind(CONVENTIONS, &conventions_bytes),
        fragments,
    })
}

/// Check the fragments of the tree at `commit`: each file directly under
/// `.mintswarm/stages/fragments/` ending in `.md` has a fragment name and is included by a
/// stage, every `.mintswarm/stages/<stage>.md` but `README.md` parsed for its `includes`.
pub fn check_fragments<V: Vcs>(vcs: &V, commit: &RevId) -> Result<(), RenderError> {
    let entries = vcs.list_tree(commit).map_err(|source| RenderError::Store {
        path: STAGES_DIR.to_owned(),
        source: Box::new(source),
    })?;
    let mut included: Vec<String> = Vec::new();
    let mut fragments: Vec<String> = Vec::new();
    for entry in &entries {
        let Ok(path) = std::str::from_utf8(&entry.path.0) else {
            continue;
        };
        if let Some(file) = path.strip_prefix(&format!("{FRAGMENTS_DIR}/")) {
            if let Some(name) = file.strip_suffix(".md").filter(|_| !file.contains('/')) {
                if !valid_fragment_name(name) {
                    return Err(RenderError::InvalidFragmentName(name.to_owned()));
                }
                fragments.push(name.to_owned());
            }
            continue;
        }
        let Some(file) = path.strip_prefix(&format!("{STAGES_DIR}/")) else {
            continue;
        };
        let Some(stage) = file.strip_suffix(".md") else {
            continue;
        };
        if file.contains('/') || file == "README.md" {
            continue;
        }
        let Some(bytes) = read(vcs, commit, path)? else {
            continue;
        };
        included.extend(parse(stage, &bytes)?.0.includes);
    }
    fragments.sort();
    match fragments.into_iter().find(|name| !included.contains(name)) {
        Some(name) => Err(RenderError::OrphanFragment {
            path: fragment_path(&name),
            name,
        }),
        None => Ok(()),
    }
}
