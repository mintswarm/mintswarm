//! `tracker.ingest` loads into a [`Trust`], and [`Trust::eligible`] judges an issue by who set
//! its trusted label. `tracker.actions` loads into an [`ActionTable`] with a row for every
//! [`Action`], and the loader refuses a table that is not one. [`IntakeTrust::eligible`] adds the
//! permission rule.

#![cfg(test)]

use mintswarm_config::{
    Action, ActionTable, ActionTrust, Eligibility, IntakeTrust, People, Trust, TrustPermission,
    load_repo_config,
};
use mintswarm_domain::tracker::{LabelSetter, LabelSetters, Login, RepoRole, SetBy, is_bot};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

const INGEST: &str = "/tracker/ingest";

/// A variant of the real config, written as pretty JSON.
fn variant(change: impl FnOnce(&mut Value)) -> String {
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    change(&mut config);
    serde_json::to_string_pretty(&config).expect("a JSON value serialises") + "\n"
}

fn ingest(config: &mut Value) -> &mut serde_json::Map<String, Value> {
    config
        .pointer_mut(INGEST)
        .and_then(Value::as_object_mut)
        .expect("tracker.ingest is a mapping")
}

fn trust_of(text: &str) -> Trust {
    load_repo_config(text)
        .expect("the config loads")
        .trust()
        .clone()
}

fn trust() -> Trust {
    Trust {
        labels: vec!["mintswarm".to_owned()],
        authors: vec![Login("zmij".to_owned())],
        ..Trust::default()
    }
}

#[test]
fn ingest_loads_into_trust() {
    let no_ingest = variant(|c| {
        c.pointer_mut("/tracker")
            .and_then(Value::as_object_mut)
            .expect("tracker is a mapping")
            .remove("ingest");
    });
    assert_eq!(trust_of(&no_ingest), Trust::default());
    assert_eq!(
        Trust::default(),
        Trust {
            labels: Vec::new(),
            authors: Vec::new(),
            own: Vec::new(),
        }
    );
}

#[test]
fn a_match_key_is_accepted_and_not_read() {
    let without = variant(|c| {
        ingest(c).remove("match");
    });
    assert_eq!(trust_of(&without), trust());
    for value in [json!("any"), json!("all"), json!("some"), Value::Null] {
        let with = variant(|c| {
            ingest(c).insert("match".to_owned(), value.clone());
        });
        assert_eq!(trust_of(&with), trust(), "match: {value}");
    }
}

const TRACKER: &str = "/tracker";

/// The App the repository trusts to merge, and only to merge.
const KEEPER: &str = "mintswarm-dev-keeper";

/// The keeper check the repository requires for a merge.
const CLA: &str = "mintswarm/cla";

/// The row the repository's own config gives `action`.
fn repository_row(action: Action) -> ActionTrust {
    match action {
        Action::ApprovePlan | Action::ApproveDesign | Action::ApproveDecomposition => ActionTrust {
            people: People::IssueOwner,
            apps: Vec::new(),
            required_checks: Vec::new(),
        },
        Action::ApprovePr => ActionTrust {
            people: People::Codeowners,
            apps: Vec::new(),
            required_checks: Vec::new(),
        },
        Action::Merge => ActionTrust {
            people: People::None,
            apps: vec![KEEPER.to_owned()],
            required_checks: vec![CLA.to_owned()],
        },
    }
}

fn people_name(people: People) -> &'static str {
    People::NAMES
        .iter()
        .find(|(_, known)| *known == people)
        .map(|(name, _)| *name)
        .expect("every rule has a name")
}

/// `tracker.actions` as JSON, one row per action from `row`; `required_checks` is written only
/// when it is not empty.
fn actions_value(mut row: impl FnMut(Action) -> ActionTrust) -> Value {
    let rows = Action::ALL
        .iter()
        .map(|&action| {
            let ActionTrust {
                people,
                apps,
                required_checks,
            } = row(action);
            let mut value = json!({ "people": people_name(people), "apps": apps });
            if !required_checks.is_empty() {
                value["required_checks"] = json!(required_checks);
            }
            (action.as_str().to_owned(), value)
        })
        .collect::<serde_json::Map<_, _>>();
    Value::Object(rows)
}

/// A variant of the real config whose `tracker.actions` is `actions`.
fn with_actions(change: impl FnOnce(&mut serde_json::Map<String, Value>)) -> String {
    variant(|c| {
        let mut actions = actions_value(repository_row);
        change(actions.as_object_mut().expect("the table is a mapping"));
        c.pointer_mut(TRACKER)
            .and_then(Value::as_object_mut)
            .expect("tracker is a mapping")
            .insert("actions".to_owned(), actions);
    })
}

fn row(
    actions: &mut serde_json::Map<String, Value>,
    action: Action,
) -> &mut serde_json::Map<String, Value> {
    actions
        .get_mut(action.as_str())
        .and_then(Value::as_object_mut)
        .expect("the row is a mapping")
}

fn refused_at(text: &str) -> String {
    load_repo_config(text)
        .expect_err("the config is refused")
        .path()
        .to_owned()
}

fn actions_path(action: Action) -> String {
    format!("tracker.actions.{}", action.as_str())
}

#[test]
fn actions_load_into_the_table() {
    let config = load_repo_config(&with_actions(|_| {})).expect("the config loads");
    for action in Action::ALL {
        assert_eq!(
            config.actions().get(action),
            &repository_row(action),
            "{action:?}"
        );
    }
}

#[test]
fn absent_actions_trust_no_one() {
    let text = variant(|c| {
        c.pointer_mut(TRACKER)
            .and_then(Value::as_object_mut)
            .expect("tracker is a mapping")
            .remove("actions");
    });
    let config = load_repo_config(&text).expect("the config loads");
    assert_eq!(config.actions(), &ActionTable::default());
    for action in Action::ALL {
        assert_eq!(
            ActionTable::default().get(action),
            &ActionTrust {
                people: People::None,
                apps: Vec::new(),
                required_checks: Vec::new(),
            }
        );
    }
}

#[test]
fn missing_action_is_refused() {
    for action in Action::ALL {
        let text = with_actions(|actions| {
            actions.remove(action.as_str());
        });
        assert_eq!(refused_at(&text), actions_path(action));
    }
}

#[test]
fn unknown_action_is_refused() {
    let text = with_actions(|actions| {
        actions.insert(
            "approve_release".to_owned(),
            json!({ "people": "none", "apps": [] }),
        );
    });
    assert_eq!(refused_at(&text), "tracker.actions.approve_release");
}

#[test]
fn row_keys_are_checked() {
    for action in Action::ALL {
        for key in ["people", "apps"] {
            let text = with_actions(|actions| {
                row(actions, action).remove(key);
            });
            assert_eq!(refused_at(&text), format!("{}.{key}", actions_path(action)));
        }
        let text = with_actions(|actions| {
            row(actions, action).insert("logins".to_owned(), json!([]));
        });
        assert_eq!(
            refused_at(&text),
            format!("{}.logins", actions_path(action))
        );
        let text = with_actions(|actions| {
            actions.insert(action.as_str().to_owned(), json!("none"));
        });
        assert_eq!(refused_at(&text), actions_path(action));
        for apps in [
            json!([1]),
            json!([""]),
            json!([format!("{KEEPER}[bot]")]),
            json!(["Mintswarm-Dev-Keeper"]),
            json!(["mintswarm dev"]),
            json!(["mintswarm_dev"]),
            json!([KEEPER, KEEPER]),
        ] {
            let text = with_actions(|actions| {
                row(actions, action).insert("apps".to_owned(), apps.clone());
            });
            assert_eq!(
                refused_at(&text),
                format!("{}.apps", actions_path(action)),
                "{apps}"
            );
        }
    }
}

#[test]
fn app_outside_merge_is_refused() {
    for action in Action::ALL {
        let text = with_actions(|actions| {
            row(actions, action).insert("apps".to_owned(), json!([KEEPER]));
        });
        if action == Action::Merge {
            load_repo_config(&text).expect("merge may trust an App");
            let text = with_actions(|actions| {
                row(actions, action).insert("apps".to_owned(), json!([KEEPER, "other-app-2"]));
            });
            load_repo_config(&text).expect("merge may trust several Apps");
        } else {
            assert_eq!(refused_at(&text), format!("{}.apps", actions_path(action)));
        }
    }
}

#[test]
fn merge_row_loads_required_checks() {
    let text = with_actions(|actions| {
        row(actions, Action::Merge).insert(
            "required_checks".to_owned(),
            json!([CLA, "mintswarm/landing"]),
        );
    });
    let config = load_repo_config(&text).expect("the config loads");
    assert_eq!(
        config.actions().get(Action::Merge).required_checks,
        [CLA, "mintswarm/landing"]
    );
}

#[test]
fn required_checks_absent_is_empty() {
    let text = with_actions(|actions| {
        row(actions, Action::Merge).remove("required_checks");
    });
    let config = load_repo_config(&text).expect("the config loads");
    for action in Action::ALL {
        assert!(
            config.actions().get(action).required_checks.is_empty(),
            "{action:?}"
        );
    }
}

#[test]
fn required_checks_outside_merge_is_refused() {
    for action in Action::ALL {
        if action == Action::Merge {
            continue;
        }
        for value in [json!([CLA]), json!([])] {
            let text = with_actions(|actions| {
                row(actions, action).insert("required_checks".to_owned(), value.clone());
            });
            assert_eq!(
                refused_at(&text),
                format!("{}.required_checks", actions_path(action)),
                "{value}"
            );
        }
    }
}

#[test]
fn required_checks_entries_are_checked() {
    for value in [
        json!([1]),
        json!([""]),
        json!([CLA, CLA]),
        json!(CLA),
        Value::Null,
    ] {
        let text = with_actions(|actions| {
            row(actions, Action::Merge).insert("required_checks".to_owned(), value.clone());
        });
        assert_eq!(
            refused_at(&text),
            format!("{}.required_checks", actions_path(Action::Merge)),
            "{value}"
        );
    }
}

#[test]
fn people_rule_outside_its_rows_is_refused() {
    for action in Action::ALL {
        for (name, people) in People::NAMES {
            let text = with_actions(|actions| {
                row(actions, action).insert("people".to_owned(), json!(name));
            });
            if people.allowed_in(action) {
                load_repo_config(&text).expect("the rule is allowed in the row");
            } else {
                assert_eq!(
                    refused_at(&text),
                    format!("{}.people", actions_path(action))
                );
            }
        }
        for value in [json!("maintainers"), json!(["none"]), Value::Null] {
            let text = with_actions(|actions| {
                row(actions, action).insert("people".to_owned(), value.clone());
            });
            assert_eq!(
                refused_at(&text),
                format!("{}.people", actions_path(action))
            );
        }
    }
    assert!(People::IssueOwner.allowed_in(Action::ApprovePlan));
    assert!(!People::Codeowners.allowed_in(Action::ApprovePlan));
    assert!(!People::IssueOwner.allowed_in(Action::ApprovePr));
    assert!(People::Codeowners.allowed_in(Action::ApprovePr));
    assert!(!People::Codeowners.allowed_in(Action::Merge));
}

#[test]
fn action_names_follow_the_variants() {
    for (n, (name, action)) in Action::NAMES.into_iter().enumerate() {
        assert_eq!(Action::ALL[n], action);
        assert_eq!(action.as_str(), name);
    }
}

/// Every owner permission the rule can be given: each [`RepoRole`], and `None` for unknown.
const OWNER_ROLES: [Option<RepoRole>; 7] = [
    Some(RepoRole::Admin),
    Some(RepoRole::Maintain),
    Some(RepoRole::Write),
    Some(RepoRole::Triage),
    Some(RepoRole::Read),
    Some(RepoRole::NoAccess),
    None,
];

/// Every configured permission.
const PERMISSIONS: [TrustPermission; 4] = [
    TrustPermission::Write,
    TrustPermission::Maintain,
    TrustPermission::Admin,
    TrustPermission::Off,
];

/// Whether `role` is at or above `permission`, spelled out for the table.
fn at_or_above(role: Option<RepoRole>, permission: TrustPermission) -> bool {
    let rank = |role: RepoRole| match role {
        RepoRole::Admin => 3,
        RepoRole::Maintain => 2,
        RepoRole::Write => 1,
        RepoRole::Triage | RepoRole::Read | RepoRole::NoAccess => 0,
    };
    let needed = match permission {
        TrustPermission::Write => 1,
        TrustPermission::Maintain => 2,
        TrustPermission::Admin => 3,
        TrustPermission::Off => return false,
    };
    role.is_some_and(|role| rank(role) >= needed)
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn logins(names: &[&str]) -> Vec<Login> {
    names.iter().map(|name| Login((*name).to_owned())).collect()
}

/// Who set each label of an issue: a login, `None` for an unknown setter.
fn set_by(setters: &[(&str, Option<&str>)]) -> LabelSetters {
    let mut read = LabelSetters::default();
    for &(label, login) in setters {
        let set_by = login.map_or(SetBy::Unknown, |login| {
            SetBy::Known(LabelSetter {
                login: Login(login.to_owned()),
                bot: is_bot(login, None),
            })
        });
        read.insert(label, set_by);
    }
    read
}

#[test]
fn an_issue_is_eligible_by_who_set_its_trusted_label() {
    use Eligibility::{Trusted, Unread, Untrusted};

    let trust = Trust {
        labels: strings(&["mintswarm", "factory"]),
        authors: logins(&["zmij"]),
        ..Trust::default()
    }
    .with_own(logins(&["mintswarm-dev-bee[bot]"]));
    let both = &["mintswarm", "factory"][..];
    for (case, labels, setters, expected) in [
        (
            "a listed person",
            &["mintswarm"][..],
            &[("mintswarm", Some("zmij"))][..],
            Trusted,
        ),
        (
            "in another case",
            &["MintSwarm"],
            &[("mintswarm", Some("ZMIJ"))],
            Trusted,
        ),
        (
            "an unlisted one",
            &["mintswarm"],
            &[("mintswarm", Some("ann"))],
            Untrusted,
        ),
        (
            "an own App",
            &["mintswarm"],
            &[("mintswarm", Some("mintswarm-dev-bee[bot]"))],
            Trusted,
        ),
        (
            "a person named like an App's slug",
            &["mintswarm"],
            &[("mintswarm", Some("mintswarm-dev-bee"))],
            Untrusted,
        ),
        (
            "an unknown setter",
            &["mintswarm"],
            &[("mintswarm", None)],
            Untrusted,
        ),
        ("a setter not read", &["mintswarm"], &[], Unread),
        ("no label", &[], &[], Untrusted),
        (
            "no trusted label",
            &["other"],
            &[("other", Some("zmij"))],
            Untrusted,
        ),
        (
            "a trusted label that is gone",
            &["other"],
            &[("mintswarm", Some("zmij"))],
            Untrusted,
        ),
        (
            "two, one set well",
            both,
            &[("mintswarm", Some("ann")), ("factory", Some("zmij"))],
            Trusted,
        ),
        (
            "two, one not read",
            both,
            &[("mintswarm", Some("ann"))],
            Unread,
        ),
        (
            "two, one not read beside a good one",
            both,
            &[("factory", Some("zmij"))],
            Trusted,
        ),
    ] {
        let answer = trust.eligible(&strings(labels), &set_by(setters));
        assert_eq!(answer, expected, "{case}");
    }

    assert_eq!(trust.carried(&strings(&["other", "Factory"])), ["Factory"]);
    let set = set_by(&[("mintswarm", Some("zmij"))]);
    let labels = strings(&["mintswarm"]);
    let no_labels = Trust {
        labels: Vec::new(),
        ..trust.clone()
    };
    let no_authors = Trust {
        authors: Vec::new(),
        ..trust
    };
    for trust in [no_labels, no_authors, Trust::default()] {
        assert_eq!(trust.eligible(&labels, &set), Untrusted, "{trust:?}");
    }
}

#[test]
fn the_permission_rule_judges_the_setter_when_no_author_is_listed() {
    let labels = strings(&["mintswarm"]);
    let own = logins(&["mintswarm-dev-bee[bot]"]);
    let verdict = |trusted| {
        if trusted {
            Eligibility::Trusted
        } else {
            Eligibility::Untrusted
        }
    };
    for permission in PERMISSIONS {
        for role in OWNER_ROLES {
            let eligible = |authors: &[&str], setter: Option<&str>| {
                IntakeTrust {
                    labels: labels.clone(),
                    permission,
                    authors: logins(authors),
                }
                .eligible(&own, &labels, &set_by(&[("mintswarm", setter)]), |_| role)
            };
            let case = format!("{permission:?}, {role:?}");
            assert_eq!(
                eligible(&[], Some("ann")),
                verdict(at_or_above(role, permission)),
                "{case}"
            );
            // A list decides alone.
            assert_eq!(eligible(&["zmij"], Some("ann")), verdict(false), "{case}");
            assert_eq!(eligible(&["zmij"], Some("Zmij")), verdict(true), "{case}");
            let bee = Some("mintswarm-dev-bee[bot]");
            assert_eq!(eligible(&["zmij"], bee), verdict(true), "{case}");
            assert_eq!(eligible(&[], None), verdict(false), "{case}");
        }
    }
}

#[test]
fn permission_names_follow_the_variants() {
    let names: Vec<&str> = TrustPermission::NAMES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(names, ["write", "maintain", "admin", "none"]);
    let values: Vec<TrustPermission> = TrustPermission::NAMES
        .iter()
        .map(|(_, value)| *value)
        .collect();
    assert_eq!(values, PERMISSIONS);
}

#[test]
fn action_homes() {
    use mintswarm_config::DocumentKind;
    for (action, home) in [
        (Action::ApprovePlan, DocumentKind::Settings),
        (Action::ApproveDesign, DocumentKind::Settings),
        (Action::ApproveDecomposition, DocumentKind::Settings),
        (Action::ApprovePr, DocumentKind::RepositorySettings),
        (Action::Merge, DocumentKind::RepositorySettings),
    ] {
        assert_eq!(action.home(), home, "{}", action.as_str());
        assert_eq!(Action::from_name(action.as_str()), Some(action));
    }
    assert_eq!(Action::from_name("approve"), None);
}
