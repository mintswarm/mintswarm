//! `tracker.ingest` loads into a [`Trust`], and [`Trust::eligible`] judges an issue by who set
//! its trusted label. `tracker.actions` loads into an [`ActionTable`] with a row for every
//! [`Action`], and the loader refuses a table that is not one. [`IntakeTrust::eligible`] adds the
//! permission rule. [`Trust::accepts`] judges an issue's title and body by who edited them: the
//! one full table of every kind of actor, before, in the second of and after the starting point,
//! for an issue, a labelled parent and a parent judged from its creation.

#![cfg(test)]

use mintswarm_config::{
    Acceptance, Action, ActionTable, ActionTrust, Eligibility, IntakeTrust, People, StartedAt,
    TextEdit, TextPart, TextStart, Trust, TrustPermission, load_repo_config,
};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::issue_text::{BodyEdit, IssueText, TextChange, TextEvent};
use mintswarm_domain::tracker::{
    LabelChange, LabelSetter, LabelSetters, Login, RepoRole, SetBy, is_bot,
};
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

/// The trust the text tests judge by: `zmij` listed, with the keeper and the bee its own Apps.
fn text_trust() -> Trust {
    Trust {
        labels: strings(&["mintswarm", "factory"]),
        authors: logins(&["zmij"]),
        own: logins(&["acme-keeper[bot]", "acme-bee[bot]"]),
    }
}

/// Every kind of actor, and whether it is trusted.
const ACTORS: [(&str, Option<&str>, bool); 8] = [
    ("a listed person", Some("zmij"), true),
    ("the same in another letter case", Some("ZMIJ"), true),
    ("the keeper", Some("acme-keeper[bot]"), true),
    ("the bee", Some("acme-bee[bot]"), true),
    ("a person named like an App's slug", Some("acme-bee"), false),
    ("another App", Some("other[bot]"), false),
    ("an unlisted person", Some("ann"), false),
    ("no named editor", None, false),
];

/// A time on the day of the tests.
fn at(time: &str) -> String {
    format!("2026-12-18T{time}:00Z")
}

fn account(login: &str) -> LabelSetter {
    LabelSetter {
        login: Login(login.to_owned()),
        bot: is_bot(login, None),
    }
}

/// `actor` set `label`, or removed it.
fn label_event(time: &str, label: &str, added: bool, actor: Option<&str>) -> TextEvent {
    TextEvent {
        at: Some(at(time)),
        change: TextChange::Label(LabelChange {
            label: Some(label.to_owned()),
            added,
            actor: actor.map(account),
        }),
    }
}

fn title_event(time: &str, actor: Option<&str>) -> TextEvent {
    TextEvent {
        at: Some(at(time)),
        change: TextChange::Title(actor.map(account)),
    }
}

fn body_edit(time: &str, editor: Option<&str>) -> BodyEdit {
    BodyEdit {
        editor: editor.map(|login| Login(login.to_owned())),
        at: at(time),
    }
}

/// Issue 7, which `author` wrote at 08:00, carrying `labels`, with `events` and `edits` newest
/// first and a history that accounts for its text.
fn text(author: &str, labels: &[&str], events: Vec<TextEvent>, edits: Vec<BodyEdit>) -> IssueText {
    IssueText {
        number: IssueNumber(7),
        title: "An issue".to_owned(),
        body: "Its body".to_owned(),
        labels: strings(labels),
        author: Some(Login(author.to_owned())),
        created_at: at("08:00"),
        last_edited_at: edits.first().map(|edit| edit.at.clone()),
        events,
        edits,
        title_accounted: true,
        body_accounted: true,
    }
}

fn labelled(label: &str, setter: &str) -> StartedAt {
    StartedAt::Label {
        label: label.to_owned(),
        setter: Login(setter.to_owned()),
    }
}

fn edited(part: TextPart, editor: Option<&str>, time: &str, from: StartedAt) -> Acceptance {
    Acceptance::Edited {
        edit: TextEdit {
            part,
            editor: editor.map(|login| Login(login.to_owned())),
            at: at(time),
        },
        from,
    }
}

#[test]
fn an_edit_after_the_trusted_label_counts_only_when_a_trusted_actor_made_it() {
    let trust = text_trust();
    let set = || label_event("09:00", "mintswarm", true, Some("zmij"));
    let from = || labelled("mintswarm", "zmij");
    // For an issue, and for a parent that carries the label, whoever wrote either.
    for start in [TextStart::Label, TextStart::LabelOrAuthor] {
        for (case, actor, trusted) in ACTORS {
            for (time, after) in [("08:30", false), ("09:00", true), ("10:00", true)] {
                let expected = |part| {
                    if trusted || !after {
                        Acceptance::Accepted(from())
                    } else {
                        edited(part, actor, time, from())
                    }
                };
                let case = format!("{start:?}: {case} at {time}");
                let body = text(
                    "ann",
                    &["mintswarm"],
                    vec![set()],
                    vec![body_edit(time, actor)],
                );
                assert_eq!(
                    trust.accepts(&body, start),
                    expected(TextPart::Body),
                    "{case}: body"
                );

                // In the label's own second the title change counts as after it wherever the
                // timeline lists it.
                let change = || title_event(time, actor);
                let orders = match time {
                    "08:30" => vec![vec![set(), change()]],
                    "09:00" => vec![vec![set(), change()], vec![change(), set()]],
                    _ => vec![vec![change(), set()]],
                };
                for events in orders {
                    let title = text("ann", &["mintswarm"], events, Vec::new());
                    assert_eq!(
                        trust.accepts(&title, start),
                        expected(TextPart::Title),
                        "{case}: title, {:?}",
                        title.events
                    );
                }
            }
        }
    }
}

#[test]
fn a_parent_without_a_trusted_label_starts_at_its_creation_by_a_trusted_actor() {
    let trust = text_trust();
    let from = || StartedAt::Creation(Login("acme-bee[bot]".to_owned()));
    for (case, actor, trusted) in ACTORS {
        // The creation's own second is after it too.
        for time in ["08:00", "10:00"] {
            let expected = |part| {
                if trusted {
                    Acceptance::Accepted(from())
                } else {
                    edited(part, actor, time, from())
                }
            };
            let bee = "acme-bee[bot]";
            let body = text(bee, &["bug"], Vec::new(), vec![body_edit(time, actor)]);
            let title = text(bee, &[], vec![title_event(time, actor)], Vec::new());
            for (text, part) in [(body, TextPart::Body), (title, TextPart::Title)] {
                assert_eq!(
                    trust.accepts(&text, TextStart::LabelOrAuthor),
                    expected(part),
                    "{case} at {time}: {part:?}"
                );
                // An issue entering work needs the label, whoever wrote it.
                assert_eq!(
                    trust.accepts(&text, TextStart::Label),
                    Acceptance::NotTakenIn,
                    "{case} at {time}: {part:?}"
                );
            }
        }
        // Who wrote the parent decides as who edits it does.
        if let Some(author) = actor {
            let untouched = text(author, &[], Vec::new(), Vec::new());
            let expected = if trusted {
                Acceptance::Accepted(StartedAt::Creation(Login(author.to_owned())))
            } else {
                Acceptance::NotTakenIn
            };
            assert_eq!(
                trust.accepts(&untouched, TextStart::LabelOrAuthor),
                expected,
                "written by {case}"
            );
        }
    }
    let nobodys = IssueText {
        author: None,
        ..text("zmij", &[], Vec::new(), Vec::new())
    };
    assert_eq!(
        trust.accepts(&nobodys, TextStart::LabelOrAuthor),
        Acceptance::NotTakenIn
    );
    // A label an untrusted actor set is no starting point, and the author still is one.
    let set_badly = text(
        "zmij",
        &["mintswarm"],
        vec![label_event("09:00", "mintswarm", true, Some("ann"))],
        Vec::new(),
    );
    assert_eq!(
        trust.accepts(&set_badly, TextStart::LabelOrAuthor),
        Acceptance::Accepted(StartedAt::Creation(Login("zmij".to_owned())))
    );
    assert_eq!(
        trust.accepts(&set_badly, TextStart::Label),
        Acceptance::NotTakenIn
    );
}

#[test]
fn every_edit_since_the_newest_trusted_label_event_counts() {
    let trust = text_trust();
    let accepts = |labels: &[&str], events, edits| {
        trust.accepts(&text("ann", labels, events, edits), TextStart::Label)
    };
    let set = |time| label_event(time, "mintswarm", true, Some("zmij"));
    let from = || labelled("mintswarm", "zmij");

    // A trusted edit after one that does not count does not take the text in, and the oldest
    // that does not count is the one named, whichever part it changed.
    let later = || {
        vec![
            body_edit("12:00", Some("zmij")),
            body_edit("11:00", Some("bob")),
        ]
    };
    assert_eq!(
        accepts(&["mintswarm"], vec![set("09:00")], later()),
        edited(TextPart::Body, Some("bob"), "11:00", from())
    );
    assert_eq!(
        accepts(
            &["mintswarm"],
            vec![title_event("10:00", Some("ann")), set("09:00")],
            later()
        ),
        edited(TextPart::Title, Some("ann"), "10:00", from())
    );

    // The label set again after them takes the text in.
    let removed = || label_event("12:30", "mintswarm", false, Some("zmij"));
    assert_eq!(
        accepts(
            &["mintswarm"],
            vec![set("13:00"), removed(), set("09:00")],
            later()
        ),
        Acceptance::Accepted(from())
    );
    // Set again by someone who is not trusted, the label has no trusted setter left.
    let by_ann = label_event("13:00", "mintswarm", true, Some("ann"));
    assert_eq!(
        accepts(
            &["mintswarm"],
            vec![by_ann, removed(), set("09:00")],
            later()
        ),
        Acceptance::NotTakenIn
    );

    // Of two trusted labels the one set last is the start, when a trusted actor set it and the
    // issue still carries it.
    let factory = |actor| label_event("13:00", "factory", true, Some(actor));
    let both = &["mintswarm", "factory"][..];
    assert_eq!(
        accepts(both, vec![factory("acme-bee[bot]"), set("09:00")], later()),
        Acceptance::Accepted(labelled("factory", "acme-bee[bot]"))
    );
    for (labels, actor) in [(both, "ann"), (&["mintswarm"][..], "zmij")] {
        assert_eq!(
            accepts(labels, vec![factory(actor), set("09:00")], later()),
            edited(TextPart::Body, Some("bob"), "11:00", from()),
            "{labels:?} {actor}"
        );
    }
}

#[test]
fn a_history_that_does_not_account_for_the_text_is_no_answer() {
    let trust = text_trust();
    let base = |edits| {
        let set = label_event("09:00", "mintswarm", true, Some("zmij"));
        text("zmij", &["mintswarm"], vec![set], edits)
    };
    let accepted = || Acceptance::Accepted(labelled("mintswarm", "zmij"));
    let untitled = |text| IssueText {
        title_accounted: false,
        ..text
    };
    let unbodied = |text, last: Option<&str>| IssueText {
        body_accounted: false,
        last_edited_at: last.map(at),
        ..text
    };
    let early = || vec![body_edit("08:30", Some("ann"))];
    for (case, text, expected) in [
        ("the title", untitled(base(Vec::new())), Acceptance::Unread),
        (
            "an edit not listed",
            unbodied(base(early()), Some("10:00")),
            Acceptance::Unread,
        ),
        (
            "an edit not listed in the label's second",
            unbodied(base(early()), Some("09:00")),
            Acceptance::Unread,
        ),
        (
            "no known edit time",
            unbodied(base(Vec::new()), None),
            Acceptance::Unread,
        ),
        (
            "a listed edit after the label",
            unbodied(base(vec![body_edit("10:00", Some("zmij"))]), None),
            Acceptance::Unread,
        ),
        // Every known edit precedes the label, so none of them can matter.
        (
            "a late history",
            unbodied(base(early()), Some("08:40")),
            accepted(),
        ),
        // An edit that is listed and does not count needs no more of the history.
        (
            "an untrusted edit",
            untitled(unbodied(base(vec![body_edit("10:00", Some("ann"))]), None)),
            edited(
                TextPart::Body,
                Some("ann"),
                "10:00",
                labelled("mintswarm", "zmij"),
            ),
        ),
    ] {
        assert_eq!(trust.accepts(&text, TextStart::Label), expected, "{case}");
    }

    // From a creation every edit matters.
    let parent = |events, edits| text("zmij", &[], events, edits);
    for (case, text) in [
        ("a title", untitled(parent(Vec::new(), Vec::new()))),
        (
            "a body",
            unbodied(
                parent(Vec::new(), vec![body_edit("08:30", Some("zmij"))]),
                Some("08:30"),
            ),
        ),
    ] {
        assert_eq!(
            trust.accepts(&text, TextStart::LabelOrAuthor),
            Acceptance::Unread,
            "{case}"
        );
    }
    // An event not shown may be a title change, and no later read shows it: a parent judged from
    // its creation is held. That holds for a labelled parent too, when the event not shown is newer
    // than its label event and so may decide the label.
    let set = || label_event("09:00", "mintswarm", true, Some("zmij"));
    let written = || StartedAt::Creation(Login("zmij".to_owned()));
    for (case, labels, events) in [
        ("an unlabelled parent", &[][..], vec![TextEvent::unnamed()]),
        (
            "a labelled parent",
            &["mintswarm"][..],
            vec![TextEvent::unnamed(), set()],
        ),
    ] {
        let text = text("zmij", labels, events, Vec::new());
        assert_eq!(
            trust.accepts(&text, TextStart::LabelOrAuthor),
            Acceptance::Hidden(written()),
            "{case}"
        );
    }
    // A trusted label set again after it starts after it, and the text is taken in.
    let again = text(
        "zmij",
        &["mintswarm"],
        vec![set(), TextEvent::unnamed()],
        Vec::new(),
    );
    assert_eq!(trust.accepts(&again, TextStart::LabelOrAuthor), accepted());

    // For an issue, newer than the label event it may be the label's; older, it changes nothing.
    for (events, expected) in [
        (vec![TextEvent::unnamed(), set()], Acceptance::NotTakenIn),
        (vec![set(), TextEvent::unnamed()], accepted()),
    ] {
        let text = text("ann", &["mintswarm"], events, Vec::new());
        assert_eq!(trust.accepts(&text, TextStart::Label), expected);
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
