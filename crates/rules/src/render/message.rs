//! The wording of the keeper's messages: the default templates built into the binary, the edited
//! ones a project's definitions may hold, and the check that an edited one still writes what code
//! reads back.
//!
//! Each message of [`decision`](super::decision) and the Commands section
//! ([`commands`](super::commands)) is rendered from its data by a template of [`NAMES`]. The
//! defaults are the files under `crates/rules/templates/messages/`, keyed as the files of a
//! project's definitions they stand for, `pipelines/templates/messages/<name>.md`. A project holds
//! such a file only where its wording differs from the default.
//!
//! Code writes every line it reads back, and every code span; a template places them. A
//! [`Messages`] with edited templates renders each message with them under
//! [`Missing::Fail`], and uses that text only when the readers ([`read`], [`answer_of`],
//! [`decision_line`], [`refusal_line`], [`bound`], [`merge_ready_head`] and [`decided_by`]) give
//! what they give on the default's text; otherwise it uses the default's text and names the
//! fault in the [`Rendered`] result, for one line on a tool's stderr. A default that does not
//! render is an error: in practice, a text over the engine's cap.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::{Map, Value};

use super::decision::{
    answer_of, bound, decided_by, decision_line, merge_ready_head, read, refusal_line,
};
use crate::template::{Input, Missing, RenderFault, TemplateSet, decode};

/// The directory of the message templates inside a project's definitions.
pub const DIRECTORY: &str = "pipelines/templates/messages/";

/// The names of the message templates, each the file `<name>.md` under [`DIRECTORY`].
pub const NAMES: [&str; 14] = [
    "record",
    "judged-record",
    "refusal",
    "reason",
    "set-back",
    "help",
    "hint",
    "commands",
    "commands-or-none",
    "pr-hint",
    "merge-ready",
    "merge-refused",
    "merge-reason",
    "review-again",
];

/// The default templates, in the order of [`NAMES`].
const DEFAULTS: [&str; 14] = [
    include_str!("../../templates/messages/record.md"),
    include_str!("../../templates/messages/judged-record.md"),
    include_str!("../../templates/messages/refusal.md"),
    include_str!("../../templates/messages/reason.md"),
    include_str!("../../templates/messages/set-back.md"),
    include_str!("../../templates/messages/help.md"),
    include_str!("../../templates/messages/hint.md"),
    include_str!("../../templates/messages/commands.md"),
    include_str!("../../templates/messages/commands-or-none.md"),
    include_str!("../../templates/messages/pr-hint.md"),
    include_str!("../../templates/messages/merge-ready.md"),
    include_str!("../../templates/messages/merge-refused.md"),
    include_str!("../../templates/messages/merge-reason.md"),
    include_str!("../../templates/messages/review-again.md"),
];

/// The key of the message template `name`: its path inside a project's definitions.
pub fn key(name: &str) -> String {
    format!("{DIRECTORY}{name}.md")
}

/// Why an edited template, or the directory it was to be read from, was not used: the default
/// was used in its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageFault {
    /// The template's key, or the directory's path.
    pub template: String,
    /// What is wrong with it.
    pub detail: String,
}

impl fmt::Display for MessageFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}` {}; the default template is used",
            self.template, self.detail
        )
    }
}

/// A rendered message, and the fault of an edited template its default stood in for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    /// The message's text.
    pub text: String,
    /// The edited template that was not used, and why; `None` when no default stood in.
    pub fault: Option<MessageFault>,
}

/// The message templates: the defaults, and the edited ones that parse.
#[derive(Clone, Debug)]
pub struct Messages {
    defaults: TemplateSet,
    edited: Option<TemplateSet>,
    faults: Vec<MessageFault>,
}

/// The default templates as files keyed by [`key`].
fn default_files() -> BTreeMap<String, String> {
    NAMES
        .iter()
        .zip(DEFAULTS)
        .map(|(name, source)| (key(name), source.to_owned()))
        .collect()
}

/// The loaded default templates.
fn defaults() -> &'static TemplateSet {
    static DEFAULTS_SET: OnceLock<TemplateSet> = OnceLock::new();
    DEFAULTS_SET.get_or_init(|| {
        TemplateSet::load(default_files(), BTreeMap::new())
            .expect("the default message templates parse")
    })
}

impl Messages {
    /// The default templates alone, as the plane renders its messages.
    pub fn builtin() -> Messages {
        Messages {
            defaults: defaults().clone(),
            edited: None,
            faults: Vec::new(),
        }
    }

    /// The defaults with `overrides`, edited templates keyed by their name in [`NAMES`]. An
    /// override of no such name, or one that does not parse, is dropped and named in
    /// [`Messages::faults`].
    pub fn with_overrides(overrides: BTreeMap<String, String>) -> Messages {
        let mut faults = Vec::new();
        let mut keyed = BTreeMap::new();
        for (name, source) in overrides {
            if NAMES.contains(&name.as_str()) {
                keyed.insert(key(&name), source);
            } else {
                faults.push(MessageFault {
                    template: key(&name),
                    detail: "is no message template".to_owned(),
                });
            }
        }
        let edited = loop {
            if keyed.is_empty() {
                break None;
            }
            match TemplateSet::load(default_files(), keyed.clone()) {
                Ok(set) => break Some(set),
                Err(load) => {
                    let before = keyed.len();
                    for fault in load {
                        if keyed.remove(&fault.key).is_some() {
                            faults.push(MessageFault {
                                template: fault.key.clone(),
                                detail: format!("does not parse ({fault})"),
                            });
                        }
                    }
                    if keyed.len() == before {
                        break None;
                    }
                }
            }
        };
        Messages {
            defaults: defaults().clone(),
            edited,
            faults,
        }
    }

    /// The defaults with the edited templates of the project definitions `definitions`, the
    /// files of [`NAMES`] under [`DIRECTORY`], read now. A missing file, or a missing
    /// [`DIRECTORY`], is no fault: the default stands. A `definitions` that is no directory, and
    /// a file that cannot be read as UTF-8 text, are named in [`Messages::faults`].
    pub fn read(definitions: &Path) -> Messages {
        if !definitions.is_dir() {
            let mut messages = Messages::builtin();
            messages.faults.push(MessageFault {
                template: definitions.display().to_string(),
                detail: "is no definitions directory".to_owned(),
            });
            return messages;
        }
        let mut overrides = BTreeMap::new();
        let mut faults = Vec::new();
        for name in NAMES {
            let path = definitions.join(key(name));
            match fs::read_to_string(&path) {
                Ok(source) => {
                    overrides.insert(name.to_owned(), source);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => faults.push(MessageFault {
                    template: key(name),
                    detail: format!("cannot be read ({})", error.kind()),
                }),
            }
        }
        let mut messages = Messages::with_overrides(overrides);
        faults.append(&mut messages.faults);
        messages.faults = faults;
        messages
    }

    /// The edited templates that were dropped when they were read or loaded, and why.
    pub fn faults(&self) -> &[MessageFault] {
        &self.faults
    }

    /// The message `name` renders, built by `build` over a template set: with the edited
    /// templates when their text reads back as the default's does, else the default's text with
    /// the fault. Errors only when the defaults do not render.
    pub(crate) fn render(
        &self,
        name: &str,
        build: impl Fn(&TemplateSet) -> Result<String, RenderFault>,
    ) -> Result<Rendered, RenderFault> {
        let default = build(&self.defaults)?;
        let Some(edited) = &self.edited else {
            return Ok(Rendered {
                text: default,
                fault: None,
            });
        };
        let fault = match build(edited) {
            Ok(text) if Parsed::of(&text) == Parsed::of(&default) => {
                return Ok(Rendered { text, fault: None });
            }
            Ok(_) => MessageFault {
                template: key(name),
                detail: "drops or moves a line code reads back".to_owned(),
            },
            Err(fault) => MessageFault {
                template: fault.template.clone().unwrap_or_else(|| key(name)),
                detail: format!("does not render ({fault})"),
            },
        };
        Ok(Rendered {
            text: default,
            fault: Some(fault),
        })
    }
}

/// What the readers take from a message's text.
#[derive(Debug, PartialEq, Eq)]
struct Parsed {
    marker: Option<super::decision::Marker>,
    answer: Option<u64>,
    decided: super::decision::Decided,
    refused: Option<super::decision::RefusalLine>,
    bound: Option<super::decision::Bound>,
    head: Option<mintswarm_domain::ids::RevId>,
    by: Option<(mintswarm_domain::tracker::Login, String)>,
}

impl Parsed {
    fn of(text: &str) -> Parsed {
        Parsed {
            marker: read(text),
            answer: answer_of(text),
            decided: decision_line(text),
            refused: refusal_line(text),
            bound: bound(text),
            head: merge_ready_head(text),
            by: decided_by(text),
        }
    }
}

/// Renders the message template `name` of `set` over `data`, a JSON object whose every key is
/// bound as one input.
pub(crate) fn render_data(
    set: &TemplateSet,
    name: &str,
    data: Value,
) -> Result<String, RenderFault> {
    let inputs: BTreeMap<String, Input> = match data {
        Value::Object(map) => map
            .into_iter()
            .map(|(input, data)| {
                (
                    input,
                    Input {
                        data,
                        prose: None,
                        path: None,
                    },
                )
            })
            .collect(),
        _ => BTreeMap::new(),
    };
    set.render(&key(name), &inputs, Missing::Fail)
}

/// The sentence the message template `name` of `set` writes for `reason`, decoded, as code then
/// puts in a code span.
pub(crate) fn sentence(
    set: &TemplateSet,
    name: &str,
    reason: Value,
) -> Result<String, RenderFault> {
    render_data(set, name, serde_json::json!({ "reason": reason })).map(|text| decode(&text))
}

/// A reason a command is refused or an approval set back: its name, by which `reason.md` gives
/// its sentence, and the values that sentence names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reason {
    name: String,
    values: Map<String, Value>,
}

impl Reason {
    /// The reason `name`, with no values.
    pub fn new(name: impl Into<String>) -> Reason {
        Reason {
            name: name.into(),
            values: Map::new(),
        }
    }

    /// The reason with the value `key` set to `value`.
    #[must_use]
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Reason {
        self.values.insert(key.to_owned(), value.into());
        self
    }

    /// The reason's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The reason as `reason.md` takes it: its values and its `name`.
    pub(crate) fn data(&self) -> Value {
        let mut data = self.values.clone();
        data.insert("name".to_owned(), Value::String(self.name.clone()));
        Value::Object(data)
    }
}
