//! `tracker.state` loads into [`StateSettings`], and each kind of bad `options` list is rejected
//! at its key path. A state section loads into [`StateSection`], and its refusals name their key.

#![cfg(test)]

use mintswarm_config::{
    AWAITING_APPROVAL, AWAITING_MERGE, ESCALATED, IMPLEMENTING, IN_REVIEW, PLANNING,
    REQUIRED_OPTIONS, RepoConfig, StateOption, StateSection, StatusMode, TrackerField,
    load_repo_config,
};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::projection::LifecycleState;
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");
const REPO_YAML: &str = include_str!("conformance/repo-config.yaml");

const STATE: &str = "/tracker/state";

/// A variant of the real config, written as pretty JSON.
fn variant(change: impl FnOnce(&mut Value)) -> Result<RepoConfig, mintswarm_config::Error> {
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    change(&mut config);
    load_repo_config(&(serde_json::to_string_pretty(&config).expect("JSON serialises") + "\n"))
}

fn state(config: &mut Value) -> &mut serde_json::Map<String, Value> {
    config
        .pointer_mut(STATE)
        .and_then(Value::as_object_mut)
        .expect("tracker.state is a mapping")
}

/// The real config with `options` set to the ten required names, then `extra` appended.
fn with_options(extra: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    variant(|c| {
        let mut options = vec![
            json!({"name": "none"}),
            json!({"name": "queued", "status": "Todo"}),
            json!({"name": "blocked", "status": "Todo"}),
            json!({"name": "planning", "status": "In progress"}),
            json!({"name": "awaiting approval", "status": "In review"}),
            json!({"name": "implementing", "status": "In progress"}),
            json!({"name": "in review", "status": "In review"}),
            json!({"name": "awaiting merge", "status": "In review"}),
            json!({"name": "escalated", "status": "In review"}),
            json!({"name": "done", "status": "Done"}),
        ];
        options.extend(extra.as_array().expect("a list").iter().cloned());
        state(c).insert("options".to_owned(), Value::Array(options));
    })
}

#[test]
fn the_repository_config_loads_its_state_settings() {
    let config = load_repo_config(REPO_YAML).expect("the snapshot loads");
    let settings = config.state().expect("tracker.state is present");
    assert_eq!(settings.status, StatusMode::IssueStatus);
    assert_eq!(
        settings.source,
        FieldSource::Field {
            name: "msw-state".to_owned()
        }
    );
    assert_eq!(settings.options.len(), 13);
    assert_eq!(
        settings.option("none"),
        Some(&StateOption {
            name: "none".to_owned(),
            status: None
        })
    );
    assert_eq!(
        settings
            .option("awaiting approval")
            .and_then(|o| o.status.as_deref()),
        Some("In review")
    );
    assert_eq!(settings.option("Done"), None, "names match exactly");
    let names: Vec<String> = settings.options.iter().map(|o| o.name.clone()).collect();
    let field = settings.field_ref();
    assert_eq!(field.options, names);
    assert_eq!(field.source, settings.source);
}

#[test]
fn labels_mode_gives_the_label_pattern() {
    let config = variant(|c| {
        let block = state(c);
        block.insert("source".to_owned(), json!("labels"));
        block.insert("status".to_owned(), json!("off"));
        block.remove("field");
    })
    .expect("labels mode loads");
    let settings = config.state().expect("tracker.state is present");
    assert_eq!(
        settings.source,
        FieldSource::Labels {
            label: "msw-state:{option}".to_owned()
        }
    );
    assert_eq!(settings.status, StatusMode::Off);
}

#[test]
fn an_absent_state_block_gives_none() {
    let config = variant(|c| {
        c.pointer_mut("/tracker")
            .and_then(Value::as_object_mut)
            .expect("tracker is a mapping")
            .remove("state");
    })
    .expect("a config without tracker.state loads");
    assert!(config.state().is_none());
}

#[test]
fn the_required_names() {
    assert_eq!(
        REQUIRED_OPTIONS,
        [
            "none",
            "queued",
            "blocked",
            "planning",
            "awaiting approval",
            "implementing",
            "in review",
            "awaiting merge",
            "escalated",
            "done"
        ]
    );
    let names: Vec<&str> = LifecycleState::ALL
        .iter()
        .map(|state| state.as_str())
        .collect();
    assert_eq!(REQUIRED_OPTIONS.as_slice(), names.as_slice());
}

#[test]
fn exactly_the_ten_required_names_load() {
    let config = with_options(json!([])).expect("the ten load");
    let settings = config.state().expect("tracker.state is present");
    let names: Vec<&str> = settings.options.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, REQUIRED_OPTIONS);
}

#[test]
fn values_outside_the_ten_load() {
    let config = with_options(json!([
        {"name": "plan approved", "status": "In progress"},
        {"name": "parked"}
    ]))
    .expect("the ten with extras load");
    let settings = config.state().expect("tracker.state is present");
    assert_eq!(settings.options.len(), 12);
    assert!(settings.option("plan approved").is_some());
    assert!(settings.option("parked").is_some());
}

#[test]
fn bad_options_are_rejected_at_their_path() {
    let options = "tracker.state.options";
    let cases = [
        (
            "exact duplicate",
            json!([{"name": "parked"}, {"name": "parked"}]),
            format!("{options}[11].name"),
        ),
        (
            "duplicate in another case",
            json!([{"name": "parked"}, {"name": "PARKED"}]),
            format!("{options}[11].name"),
        ),
        (
            "empty name",
            json!([{"name": ""}]),
            format!("{options}[10].name"),
        ),
        (
            "blank name",
            json!([{"name": " \t"}]),
            format!("{options}[10].name"),
        ),
        (
            "number status",
            json!([{"name": "parked", "status": 1}]),
            format!("{options}[10].status"),
        ),
        (
            "null status",
            json!([{"name": "parked", "status": null}]),
            format!("{options}[10].status"),
        ),
        (
            "list status",
            json!([{"name": "parked", "status": ["Todo"]}]),
            format!("{options}[10].status"),
        ),
    ];
    for (label, extra, path) in cases {
        let error = with_options(extra).expect_err(label);
        assert_eq!(error.path(), path, "{label}: {error}");
    }
}

#[test]
fn each_required_name_is_needed() {
    for required in REQUIRED_OPTIONS {
        let error = variant(|c| {
            let block = state(c);
            let options = block["options"].as_array_mut().expect("a list");
            options.retain(|o| o["name"] != required);
            options.push(json!({"name": "parked"}));
        })
        .expect_err(required);
        assert_eq!(error.path(), "tracker.state.options", "{required}: {error}");
        assert!(error.message().contains(required), "{required}: {error}");
    }
}

#[test]
fn approval_states_are_required() {
    let approval = [
        AWAITING_APPROVAL,
        PLANNING,
        IMPLEMENTING,
        IN_REVIEW,
        AWAITING_MERGE,
        ESCALATED,
    ];
    for required in approval {
        let error = variant(|c| {
            let options = state(c)["options"].as_array_mut().expect("a list");
            options.retain(|o| o["name"] != required);
        })
        .expect_err(required);
        assert_eq!(error.path(), "tracker.state.options", "{required}: {error}");
        assert!(error.message().contains(required), "{required}: {error}");
    }
    let error = variant(|c| {
        let options = state(c)["options"].as_array_mut().expect("a list");
        options.retain(|o| !approval.iter().any(|name| o["name"] == *name));
    })
    .expect_err("all six missing");
    assert_eq!(error.path(), "tracker.state.options", "{error}");
    for required in approval {
        assert!(error.message().contains(required), "{required}: {error}");
    }
}

#[test]
fn missing_options_are_rejected() {
    let error = variant(|c| drop(state(c).remove("options"))).expect_err("no options");
    assert_eq!(error.path(), "tracker.state.options", "{error}");
}

fn short_title(config: &mut Value) -> &mut serde_json::Map<String, Value> {
    config
        .pointer_mut("/tracker/short_title")
        .and_then(Value::as_object_mut)
        .expect("tracker.short_title is a mapping")
}

#[test]
fn the_short_title_block_gives_its_source() {
    let config = load_repo_config(REPO_YAML).expect("the snapshot loads");
    assert_eq!(
        config.short_title(),
        Some(&FieldSource::Field {
            name: "msw-short-title".to_owned()
        })
    );
    let config = variant(|c| {
        let block = short_title(c);
        block.insert("source".to_owned(), json!("labels"));
        block.remove("field");
    })
    .expect("labels mode loads");
    assert_eq!(
        config.short_title(),
        Some(&FieldSource::Labels {
            label: "msw-short-title:{option}".to_owned()
        })
    );
}

#[test]
fn an_absent_short_title_block_gives_none() {
    let config = variant(|c| {
        c.pointer_mut("/tracker")
            .and_then(Value::as_object_mut)
            .expect("tracker is a mapping")
            .remove("short_title");
    })
    .expect("a config without tracker.short_title loads");
    assert!(config.short_title().is_none());
}

#[test]
fn field_names_map_to_their_roles() {
    let state = TrackerField::from_name("state").expect("state has a role");
    assert_eq!(state, TrackerField::State);
    assert_eq!((state.name(), state.role()), ("state", "tracker.state"));
    let short = TrackerField::from_name("short-title").expect("short-title has a role");
    assert_eq!(short, TrackerField::ShortTitle);
    assert_eq!(
        (short.name(), short.role()),
        ("short-title", "tracker.short_title")
    );
    for name in ["colour", "size", "plan-verdict", "State", "short_title", ""] {
        assert_eq!(TrackerField::from_name(name), None, "{name:?}");
    }
}

#[test]
fn a_states_key_that_is_not_a_lifecycle_state_is_refused() {
    let error = StateSection::from_block(&json!({"states": {"analysing": {}}}))
        .expect_err("analysing is not a lifecycle state");
    assert_eq!(error.path(), "states.analysing", "{error}");
    assert!(error.to_string().contains("analysing"), "{error}");
}

#[test]
fn an_extra_naming_a_state_option_is_refused() {
    let cases = [
        (
            "a default name",
            json!({"states": {}, "extra": [{"name": "queued"}]}),
        ),
        (
            "a default name in another case",
            json!({"extra": [{"name": "parked"}, {"name": "QUEUED"}]}),
        ),
        (
            "a mapped option",
            json!({
                "states": {"queued": {"option": "waiting"}},
                "extra": [{"name": "waiting"}]
            }),
        ),
    ];
    for (label, block) in cases {
        let error = StateSection::from_block(&block).expect_err(label);
        let index = block["extra"].as_array().expect("a list").len() - 1;
        assert_eq!(
            error.path(),
            format!("extra[{index}].name"),
            "{label}: {error}"
        );
        assert!(error.message().contains("queued"), "{label}: {error}");
    }
}

#[test]
fn empty_states_resolve_to_their_own_names() {
    for block in [json!({"states": {}}), json!({})] {
        let section = StateSection::from_block(&block).expect("an empty section loads");
        assert!(section.states.is_empty());
        assert!(section.extra.is_empty());
        for state in LifecycleState::ALL {
            assert_eq!(section.option(*state), state.as_str());
            assert_eq!(section.status(*state), None, "{state}");
        }
    }
}

#[test]
fn plan_approved_under_extra_loads() {
    let section = StateSection::from_block(&json!({
        "states": {"done": {"status": "Done"}},
        "extra": [{"name": "plan approved", "status": "In progress"}]
    }))
    .expect("plan approved loads as an extra");
    assert_eq!(
        section.extra,
        [StateOption {
            name: "plan approved".to_owned(),
            status: Some("In progress".to_owned())
        }]
    );
    assert_eq!(section.status(LifecycleState::Done), Some("Done"));
    for state in LifecycleState::ALL {
        let option = section.option(*state);
        assert!(
            !section.extra.iter().any(|extra| extra.name == option),
            "{state} resolves to an extra"
        );
    }
}

#[test]
fn the_repository_config_reads_its_extras() {
    let config = load_repo_config(REPO_YAML).expect("the snapshot loads");
    let settings = config.state().expect("tracker.state is present");
    let section = settings.section();
    let extra: Vec<&str> = section.extra.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(extra, ["analysing", "designing", "plan approved"]);
    assert_eq!(section.states.len(), 10);
    for state in LifecycleState::ALL {
        let option = settings
            .option(state.as_str())
            .expect("the snapshot lists every state");
        let entry = section.states.get(state).expect("every state has an entry");
        assert_eq!(entry.option, None, "{state}");
        assert_eq!(entry.status, option.status, "{state}");
        assert_eq!(section.option(*state), state.as_str());
    }
    assert_eq!(section.status(LifecycleState::None), None);
    assert_eq!(section.status(LifecycleState::Done), Some("Done"));
}

#[test]
fn two_states_with_one_option_are_refused() {
    let error = StateSection::from_block(&json!({
        "states": {"done": {"option": "x"}, "blocked": {"option": "X"}}
    }))
    .expect_err("done and blocked both write x");
    assert_eq!(error.path(), "states.done", "{error}");
    let error = StateSection::from_block(&json!({"states": {"none": {"option": "Done"}}}))
        .expect_err("none writes done's own name");
    assert_eq!(
        error.path(),
        "states.none",
        "the listed state carries it: {error}"
    );
    assert_eq!(
        error.message(),
        "none resolves to option \"Done\", as done does, in any case"
    );
}

#[test]
fn bad_state_entries_are_refused_at_their_path() {
    let cases = [
        (
            "unknown key",
            json!({"states": {"queued": {"label": "q"}}}),
            "states.queued.label",
        ),
        (
            "not a mapping",
            json!({"states": {"queued": "waiting"}}),
            "states.queued",
        ),
        (
            "empty option",
            json!({"states": {"queued": {"option": ""}}}),
            "states.queued.option",
        ),
        (
            "empty status",
            json!({"states": {"queued": {"status": " "}}}),
            "states.queued.status",
        ),
        ("states not a mapping", json!({"states": []}), "states"),
        ("extra not a list", json!({"extra": {}}), "extra"),
        (
            "extra repeated in another case",
            json!({"extra": [{"name": "parked"}, {"name": "Parked"}]}),
            "extra[1].name",
        ),
    ];
    for (label, block, path) in cases {
        let error = StateSection::from_block(&block).expect_err(label);
        assert_eq!(error.path(), path, "{label}: {error}");
    }
}
