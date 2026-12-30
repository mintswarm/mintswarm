//! `tracker.decision`: where a Decision issue's state is kept (#764, "Decisions").
//!
//! The block takes the location keys of `tracker.state`, `source`, `field` and `label` (an
//! organisation issue field, or one label per state where fields are unavailable), and
//! `options`, the list of the decision states written out: each of `standing`, `superseded` and
//! `revoked`, the names of [`DecisionState`], exactly once. A missing state is refused at
//! `<path>.options`, naming it; an unknown or repeated entry at `<path>.options[i]`; anything but
//! a list at `<path>.options`.

use mintswarm_domain::corpus::document::DecisionState;
use mintswarm_domain::field::{FieldRef, FieldSource};
use serde_json::Value;

use crate::schema::{check_location, kind, known, mapping};
use crate::{Error, Path};

/// `tracker.decision`, typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionSettings {
    /// Where the state lives on the tracker.
    pub source: FieldSource,
    /// `options`, in config order: every decision state once.
    pub options: Vec<DecisionState>,
}

impl DecisionSettings {
    /// The field the tracker reads and writes: the source and the state names, in config order.
    pub fn field_ref(&self) -> FieldRef {
        FieldRef {
            source: self.source.clone(),
            options: self
                .options
                .iter()
                .map(|state| state.as_str().to_owned())
                .collect(),
        }
    }
}

/// `tracker.decision` at `path`, checked and typed.
pub(crate) fn check_decision(value: &Value, path: &Path) -> Result<DecisionSettings, Error> {
    let block = mapping(value, path)?;
    known(block, path, &["source", "field", "label", "options"])?;
    let (source, _) = check_location(block, path, false)?;
    let options_path = path.key("options");
    let items = match block.get("options") {
        Some(Value::Array(items)) => items,
        Some(other) => {
            return Err(Error::schema(
                &options_path,
                format!("must be a list, not {}", kind(other)),
            ));
        }
        None => return Err(Error::schema(&options_path, "is missing")),
    };
    let mut options: Vec<DecisionState> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item_path = options_path.index(index);
        let state = match item {
            Value::String(name) => DecisionState::ALL
                .iter()
                .copied()
                .find(|state| state.as_str() == name),
            _ => None,
        };
        let Some(state) = state else {
            return Err(Error::schema(
                &item_path,
                format!("must be one of {}", names(DecisionState::ALL)),
            ));
        };
        if options.contains(&state) {
            return Err(Error::schema(&item_path, format!("repeats {state}")));
        }
        options.push(state);
    }
    let missing: Vec<DecisionState> = DecisionState::ALL
        .iter()
        .copied()
        .filter(|state| !options.contains(state))
        .collect();
    if !missing.is_empty() {
        return Err(Error::schema(
            &options_path,
            format!("must list {}", names(&missing)),
        ));
    }
    Ok(DecisionSettings { source, options })
}

/// The states' names, comma-joined.
fn names(states: &[DecisionState]) -> String {
    states
        .iter()
        .map(|state| state.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}
