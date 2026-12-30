//! The typed sections of a tracker mapping, `mappings/<mapping-name>.yaml`: [`TrackerMapping`]
//! reads a [`MappingDocument`]'s kinds, state, short title, verdicts, decision state and fields.
//!
//! The state takes either form a mapping may hold, and both give one [`StateSettings`]. The flat
//! form's `options` stay as written. The section form, `states` and `extra` beside the location
//! keys, gives each lifecycle state's option, in lifecycle order, with its option name and status
//! as [`StateSection`](crate::StateSection) resolves them, then the extra options in mapping
//! order.

use mintswarm_domain::field::{FieldMap, FieldSource};
use mintswarm_domain::projection::LifecycleState;
use mintswarm_domain::role::Role;
use mintswarm_domain::tracker::Kinds;
use serde_json::Value;

use crate::decision::{DecisionSettings, check_decision};
use crate::documents::MappingDocument;
use crate::schema::{check_kinds, check_location, field_spec, known, mapping};
use crate::state::{check_options, check_state_section};
use crate::{Error, Path, StateOption, StateSettings};

/// A tracker mapping's sections, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerMapping {
    kinds: Option<Kinds>,
    state: Option<StateSettings>,
    short_title: Option<FieldSource>,
    plan_verdict: Option<FieldSource>,
    decomp_verdict: Option<FieldSource>,
    decision: Option<DecisionSettings>,
    fields: Option<Value>,
}

impl TrackerMapping {
    /// The typed sections of `document`, each checked as the loader checks it, with the key path
    /// from the mapping's root.
    pub fn from_document(document: &MappingDocument) -> Result<TrackerMapping, Error> {
        let root = Path::root();
        let location = |value: &Option<Value>, key: &str| -> Result<Option<FieldSource>, Error> {
            value
                .as_ref()
                .map(|block| {
                    let path = root.key(key);
                    check_location(mapping(block, &path)?, &path, false).map(|(source, _)| source)
                })
                .transpose()
        };
        Ok(TrackerMapping {
            kinds: document
                .kinds
                .as_ref()
                .map(|block| check_kinds(block, &root.key("kinds")))
                .transpose()?,
            state: document
                .state
                .as_ref()
                .map(|block| state(block, &root.key("state")))
                .transpose()?,
            short_title: location(&document.short_title, "short_title")?,
            plan_verdict: location(&document.plan_verdict, "plan_verdict")?,
            decomp_verdict: location(&document.decomp_verdict, "decomp_verdict")?,
            decision: document
                .decision
                .as_ref()
                .map(|block| check_decision(block, &root.key("decision")))
                .transpose()?,
            fields: document.fields.clone(),
        })
    }

    /// How an issue's kind is read, from `kinds`, `None` when the mapping has none.
    pub fn kinds(&self) -> Option<&Kinds> {
        self.kinds.as_ref()
    }

    /// `state`, in either form, `None` when the mapping has none.
    pub fn state(&self) -> Option<&StateSettings> {
        self.state.as_ref()
    }

    /// Where `short_title` lives on the tracker, `None` when the mapping has none.
    pub fn short_title(&self) -> Option<&FieldSource> {
        self.short_title.as_ref()
    }

    /// Where `plan_verdict` lives on the tracker, `None` when the mapping has none.
    pub fn plan_verdict(&self) -> Option<&FieldSource> {
        self.plan_verdict.as_ref()
    }

    /// Where `decomp_verdict` lives on the tracker, `None` when the mapping has none.
    pub fn decomp_verdict(&self) -> Option<&FieldSource> {
        self.decomp_verdict.as_ref()
    }

    /// `decision`, where a Decision issue's state is kept, `None` when the mapping has none.
    pub fn decision(&self) -> Option<&DecisionSettings> {
        self.decision.as_ref()
    }

    /// The role's map from `fields.<role>`, with its mode, `None` when the entry is absent or
    /// `off`, as [`RepoConfig::field_map`](crate::RepoConfig::field_map) gives it.
    pub fn field_map<R: Role>(&self) -> Option<FieldMap<R::Scale>> {
        let entry = self.fields.as_ref()?.get(R::NAME)?;
        let path = Path::root().key("fields").key(R::NAME);
        let spec = field_spec(entry, &path).ok()??;
        FieldMap::new(spec).ok()
    }
}

/// Whether the state block `block` is in the section form: it holds `states` or `extra`.
pub(crate) fn is_section_form(block: &Value) -> bool {
    block
        .as_object()
        .is_some_and(|state| state.contains_key("states") || state.contains_key("extra"))
}

/// The state block `block` at `path`, in either form, as one [`StateSettings`].
fn state(block: &Value, path: &Path) -> Result<StateSettings, Error> {
    let map = mapping(block, path)?;
    if !is_section_form(block) {
        known(
            map,
            path,
            &["source", "field", "label", "status", "options"],
        )?;
        let (source, status) = check_location(map, path, true)?;
        let options = check_options(map.get("options"), &path.key("options"))?;
        return Ok(StateSettings {
            source,
            status: status.ok_or_else(|| Error::schema(&path.key("status"), "is missing"))?,
            options,
        });
    }
    known(
        map,
        path,
        &["source", "field", "label", "status", "states", "extra"],
    )?;
    let (source, status) = check_location(map, path, true)?;
    let section = check_state_section(block, path)?;
    let mut options: Vec<StateOption> = LifecycleState::ALL
        .iter()
        .map(|&state| StateOption {
            name: section.option(state).to_owned(),
            status: section.status(state).map(str::to_owned),
        })
        .collect();
    options.extend(section.extra.iter().cloned());
    Ok(StateSettings {
        source,
        status: status.ok_or_else(|| Error::schema(&path.key("status"), "is missing"))?,
        options,
    })
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::tracker::{IssueType, KindSource};
    use serde_json::json;

    use super::{MappingDocument, TrackerMapping};

    fn typed(kinds: Option<serde_json::Value>) -> Result<TrackerMapping, crate::Error> {
        TrackerMapping::from_document(&MappingDocument {
            kinds,
            ..MappingDocument::default()
        })
    }

    #[test]
    fn issue_type_kinds_are_typed() {
        let mapping = typed(Some(json!({
            "plan": { "issue_type": "Epic" },
            "design": { "issue_type": "Blueprint" },
        })))
        .expect("the mapping is typed");
        let kinds = mapping.kinds().expect("kinds");
        assert_eq!(kinds.source(), KindSource::IssueTypes);
        assert_eq!(kinds.name_of(IssueType::Plan), Some("Epic"));
        assert_eq!(kinds.name_of(IssueType::Design), Some("Blueprint"));
        assert_eq!(kinds.name_of(IssueType::Implementation), None);
    }

    #[test]
    fn label_kinds_are_typed() {
        let mapping = typed(Some(json!({
            "source": "labels",
            "plan": { "label": "kind:plan" },
        })))
        .expect("the mapping is typed");
        let kinds = mapping.kinds().expect("kinds");
        assert_eq!(kinds.source(), KindSource::Labels);
        assert_eq!(kinds.name_of(IssueType::Plan), Some("kind:plan"));
    }

    #[test]
    fn a_mapping_without_kinds_has_none() {
        assert_eq!(typed(None).expect("the mapping is typed").kinds(), None);
    }

    #[test]
    fn a_malformed_kinds_block_is_refused_at_its_path() {
        let error = typed(Some(json!({ "plan": { "label": "Plan" } })))
            .expect_err("issue-types mode takes no label");
        assert_eq!(error.path(), "kinds.plan.label", "{error}");
    }
}
