//! `tracker.state`: the `msw-state` values and the issue status each one maps to, design §5.2.
//!
//! The values live in `tracker.state.options` only. The required set is the ten lifecycle states
//! the state projection derives, [`LifecycleState`] in [`mintswarm_domain::projection`], fixed in
//! code; its names are the only Rust copy of each, and the constants re-exported here derive from
//! it. A project may configure further values for its own tools, the extra options.
//! [`PLAN_APPROVED`] is not required and the projection never derives it; it stays for the
//! approval write until #815. [`StateSection`] is the state section of a mapping: a partial
//! `states` map from a lifecycle state to its option name and status, and `extra` options;
//! [`StateSettings::section`] reads the flat options list as one. [`TrackerField`] maps the
//! field names `tool field` takes to the `tracker` blocks they write.

use std::collections::BTreeMap;

use mintswarm_domain::field::{FieldRef, FieldSource};
use mintswarm_domain::projection::{self, LifecycleState};
use serde_json::Value;

use crate::schema::{kind, known, mapping};
use crate::{Error, Path};

pub use mintswarm_domain::projection::{
    AWAITING_APPROVAL, AWAITING_MERGE, BLOCKED, DONE, ESCALATED, IMPLEMENTING, IN_REVIEW, NONE,
    PLANNING, QUEUED,
};

/// The value the approval write sets on an issue whose plan is approved; not required, and
/// never derived by the state projection.
pub const PLAN_APPROVED: &str = "plan approved";
/// The names `tracker.state.options` must list, matched exactly: the state projection's ten
/// values, in lifecycle order.
pub const REQUIRED_OPTIONS: [&str; 10] = projection::VALUES;

/// `tracker.state.status`: whether setting a value also sets the issue status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusMode {
    /// A value with a `status` sets the GitHub issue status of that name.
    IssueStatus,
    /// The issue status is left alone.
    Off,
}

/// One `tracker.state.options` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateOption {
    /// The value's name, as the field or label holds it.
    pub name: String,
    /// The issue status the value sets, `None` to leave the status alone.
    pub status: Option<String>,
}

/// `tracker.state`, typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSettings {
    /// Where the value lives on the tracker.
    pub source: FieldSource,
    /// `status`.
    pub status: StatusMode,
    /// `options`, in config order.
    pub options: Vec<StateOption>,
}

impl StateSettings {
    /// The field the tracker reads and writes: the source and the option names, in order.
    pub fn field_ref(&self) -> FieldRef {
        FieldRef {
            source: self.source.clone(),
            options: self.options.iter().map(|o| o.name.clone()).collect(),
        }
    }

    /// The option of exactly that name.
    pub fn option(&self, name: &str) -> Option<&StateOption> {
        self.options.iter().find(|option| option.name == name)
    }

    /// The options as a state section: an option named after a lifecycle state is that state's
    /// entry, with its status and no option name of its own, and every other option is an
    /// extra, in config order.
    pub fn section(&self) -> StateSection {
        let mut section = StateSection {
            states: BTreeMap::new(),
            extra: Vec::new(),
        };
        for option in &self.options {
            match LifecycleState::from_name(&option.name) {
                Some(state) => {
                    section.states.insert(
                        state,
                        StateEntry {
                            option: None,
                            status: option.status.clone(),
                        },
                    );
                }
                None => section.extra.push(option.clone()),
            }
        }
        section
    }
}

/// One lifecycle state's entry in a state section's `states` map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateEntry {
    /// The option name the state writes, `None` for the state's own name.
    pub option: Option<String>,
    /// The issue status the state sets, `None` to leave the status alone.
    pub status: Option<String>,
}

/// The state section of a mapping: a partial map from lifecycle state to its entry, and the
/// extra options, which the plane accepts and reads but never writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSection {
    /// `states`: the entries of the states the section lists; a state it does not list writes
    /// an option of its own name and leaves the status alone.
    pub states: BTreeMap<LifecycleState, StateEntry>,
    /// `extra`, in config order; no name is a state's option name.
    pub extra: Vec<StateOption>,
}

impl StateSection {
    /// A state section from a block mapping's `states` and `extra` keys, either of which may be
    /// missing; the block's other keys are not read. Refused, with the key path from the block:
    /// a `states` key that is not a lifecycle state, two states that resolve to one option name
    /// in any case, and an `extra` name that is a state's option name in any case.
    pub fn from_block(block: &Value) -> Result<StateSection, Error> {
        check_state_section(block, &Path::root())
    }

    /// The option name `state` writes: its entry's `option`, or the state's own name.
    pub fn option(&self, state: LifecycleState) -> &str {
        self.states
            .get(&state)
            .and_then(|entry| entry.option.as_deref())
            .unwrap_or(state.as_str())
    }

    /// The issue status `state` sets, `None` to leave the status alone.
    pub fn status(&self, state: LifecycleState) -> Option<&str> {
        self.states
            .get(&state)
            .and_then(|entry| entry.status.as_deref())
    }
}

/// A tracker role a field name stands for, as `tool field --worktree DIR <name>` names it: each name maps to
/// one block of `tracker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerField {
    /// `state`, the block `tracker.state`.
    State,
    /// `short-title`, the block `tracker.short_title`.
    ShortTitle,
}

impl TrackerField {
    /// The role `name` stands for, matched exactly; `None` for any other name.
    pub fn from_name(name: &str) -> Option<TrackerField> {
        match name {
            "state" => Some(TrackerField::State),
            "short-title" => Some(TrackerField::ShortTitle),
            _ => None,
        }
    }

    /// The field's name, as [`from_name`](Self::from_name) takes it.
    pub fn name(self) -> &'static str {
        match self {
            TrackerField::State => "state",
            TrackerField::ShortTitle => "short-title",
        }
    }

    /// The key path of the role's block in the repository config.
    pub fn role(self) -> &'static str {
        match self {
            TrackerField::State => "tracker.state",
            TrackerField::ShortTitle => "tracker.short_title",
        }
    }
}

/// `tracker.state.options`, with the same shape checks as `msw-state.py` `settings`, in the same
/// order, failing at the first error, but with a different required set: the ten values of
/// [`REQUIRED_OPTIONS`] here against the script's eight.
pub(crate) fn check_options(value: Option<&Value>, path: &Path) -> Result<Vec<StateOption>, Error> {
    let options = match value {
        Some(value) => option_list(value, path)?,
        None => return Err(Error::schema(path, "is missing")),
    };
    let missing: Vec<&str> = REQUIRED_OPTIONS
        .into_iter()
        .filter(|required| !options.iter().any(|option| option.name == *required))
        .collect();
    if !missing.is_empty() {
        return Err(Error::schema(
            path,
            format!("must list {}", missing.join(", ")),
        ));
    }
    Ok(options)
}

/// A list of options, each a mapping with a non-empty `name` and an optional non-empty
/// `status`, with no name repeated in any case.
fn option_list(value: &Value, path: &Path) -> Result<Vec<StateOption>, Error> {
    let items = match value {
        Value::Array(items) => items,
        other => {
            return Err(Error::schema(
                path,
                format!("must be a list, not {}", kind(other)),
            ));
        }
    };
    let mut options: Vec<StateOption> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item_path = path.index(index);
        let entry = mapping(item, &item_path)?;
        known(entry, &item_path, &["name", "status"])?;
        let name_path = item_path.key("name");
        let name = match entry.get("name") {
            Some(Value::String(name)) if !name.trim().is_empty() => name,
            _ => return Err(Error::schema(&name_path, "must be a non-empty string")),
        };
        if let Some(earlier) = options
            .iter()
            .find(|option| option.name.eq_ignore_ascii_case(name))
        {
            return Err(Error::schema(
                &name_path,
                format!("repeats {:?} in any case", earlier.name),
            ));
        }
        options.push(StateOption {
            name: name.clone(),
            status: optional_text(entry.get("status"), &item_path.key("status"))?,
        });
    }
    Ok(options)
}

/// An optional non-empty string.
fn optional_text(value: Option<&Value>, path: &Path) -> Result<Option<String>, Error> {
    match value {
        None => Ok(None),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.clone())),
        Some(_) => Err(Error::schema(
            path,
            "must be a non-empty string when present",
        )),
    }
}

/// The state section of the block mapping `block` at `path`: its `states` and `extra` keys,
/// either of which may be missing; its other keys are left to the block's own loader. Refused,
/// at the first error:
///
/// - a `states` key that is not a lifecycle state, or an entry that is not a mapping of an
///   optional non-empty `option` and `status`;
/// - two states that resolve to one option name in any case, at the second of the two in
///   lifecycle order;
/// - an `extra` that is not a list of options as `tracker.state.options` takes them, or an
///   `extra` name that is a state's option name in any case.
pub(crate) fn check_state_section(block: &Value, path: &Path) -> Result<StateSection, Error> {
    let block = mapping(block, path)?;
    let states_path = path.key("states");
    let mut states = BTreeMap::new();
    if let Some(value) = block.get("states") {
        for (key, entry) in mapping(value, &states_path)? {
            let entry_path = states_path.key(key);
            let Some(state) = LifecycleState::from_name(key) else {
                return Err(Error::schema(&entry_path, "is not a lifecycle state"));
            };
            let entry = mapping(entry, &entry_path)?;
            known(entry, &entry_path, &["option", "status"])?;
            states.insert(
                state,
                StateEntry {
                    option: optional_text(entry.get("option"), &entry_path.key("option"))?,
                    status: optional_text(entry.get("status"), &entry_path.key("status"))?,
                },
            );
        }
    }
    let mut section = StateSection {
        states,
        extra: Vec::new(),
    };
    for (index, &state) in LifecycleState::ALL.iter().enumerate() {
        let option = section.option(state);
        let earlier = LifecycleState::ALL[..index]
            .iter()
            .copied()
            .find(|&earlier| section.option(earlier).eq_ignore_ascii_case(option));
        if let Some(earlier) = earlier {
            // A state that is not listed writes its own name, so the listed one of the two
            // carries the conflict.
            let (at, other) = if section.states.contains_key(&state) {
                (state, earlier)
            } else {
                (earlier, state)
            };
            return Err(Error::schema(
                &states_path.key(at.as_str()),
                format!(
                    "{at} resolves to option {:?}, as {other} does, in any case",
                    section.option(at)
                ),
            ));
        }
    }
    if let Some(value) = block.get("extra") {
        let extra_path = path.key("extra");
        let extra = option_list(value, &extra_path)?;
        for (index, option) in extra.iter().enumerate() {
            if let Some(&state) = LifecycleState::ALL
                .iter()
                .find(|&&state| section.option(state).eq_ignore_ascii_case(&option.name))
            {
                return Err(Error::schema(
                    &extra_path.index(index).key("name"),
                    format!("is the option name of lifecycle state {state}, in any case"),
                ));
            }
        }
        section.extra = extra;
    }
    Ok(section)
}
