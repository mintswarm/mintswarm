//! The creation steps' report model: every step and state renders, a failure has its four lines
//! with the facts they name, each id round-trips through its parse, a state foreign to its step
//! or a missing fact is refused, and the permission and event differences are listed.
#![cfg(test)]

use mintswarm_github::AppPermissions;
use mintswarm_github::app_creation::{
    Facts, OUTCOMES, Outcome, Report, ReportError, STEPS, State, Step, differences, render,
};

const NAME: &str = "mintswarm-acme";

/// Facts with every one set, so each outcome's required facts are there.
fn full() -> Facts {
    let mut facts = Facts::new(NAME);
    facts.owner = Some("acme".to_owned());
    facts.web = "https://github.test".to_owned();
    facts.id = Some(1_424_242);
    facts.status = Some(422);
    facts.fields = vec!["permission:contents=read".to_owned()];
    facts.page_file = Some("/etc/mintswarm/setup-apps-page.html".to_owned());
    facts.page_url = Some("http://127.0.0.1:8765/".to_owned());
    facts.rerun = Some("store-credentials.sh bot-id".to_owned());
    facts.recover = Some("mintswarm-server setup apps --recover --client-id Iv1".to_owned());
    facts.detail = Some("the store is down".to_owned());
    facts
}

fn report(step: Step, state: State, facts: Facts) -> Report {
    Report::new(step, state, facts).expect("a report")
}

#[test]
fn every_step_and_state_renders_in_its_shape() {
    for step in STEPS {
        for state in State::all(step) {
            let report = report(step, state, full());
            let lines = report.lines();
            assert_eq!(render(&report), format!("{}\n", lines.join("\n")));
            assert!(
                lines[0].starts_with(&format!(
                    "{}: {}: ",
                    step.id(),
                    match state {
                        State::Done => "done",
                        State::Waiting => "waiting",
                        State::Failed(_) => "failed",
                    }
                )),
                "{lines:?}"
            );
            match state {
                State::Failed(_) => {
                    assert_eq!(lines.len(), 4, "{lines:?}");
                    assert!(lines[1].starts_with("on GitHub: "), "{lines:?}");
                    assert!(lines[2].starts_with("here: "), "{lines:?}");
                    assert!(lines[3].starts_with("next: "), "{lines:?}");
                    assert!(report.failed());
                }
                _ => {
                    assert!((1..=2).contains(&lines.len()), "{lines:?}");
                    if lines.len() == 2 {
                        assert!(lines[1].starts_with("next: "), "{lines:?}");
                    }
                    assert!(!report.failed());
                }
            }
            for line in &lines {
                assert!(!line.contains('\n'), "{line}");
                assert!(!line.ends_with(' '), "{line}");
                assert!(line.len() > "next: ".len() + 5, "{line}");
            }
        }
    }
}

#[test]
fn every_id_round_trips() {
    for step in STEPS {
        assert_eq!(Step::parse(step.id()), Some(step));
        assert_eq!(step.to_string(), step.id());
        for state in State::all(step) {
            assert_eq!(State::parse(state.id()), Some(state));
        }
        assert!(step.outcomes().contains(&step.stopped()));
    }
    for outcome in OUTCOMES {
        assert_eq!(State::parse(outcome.id()), Some(State::Failed(outcome)));
        assert!(
            STEPS.iter().any(|step| step.outcomes().contains(&outcome)),
            "{outcome:?} belongs to no step"
        );
    }
    assert_eq!(Step::parse("nope"), None);
    assert_eq!(State::parse("failed"), None);
    assert_eq!(Step::Redirect.stopped(), Outcome::NoRedirect);
}

#[test]
fn a_foreign_state_or_a_missing_fact_is_refused() {
    assert_eq!(
        Report::new(Step::Form, State::Failed(Outcome::Spent), full()),
        Err(ReportError::ForeignState {
            step: Step::Form,
            state: "spent"
        })
    );
    assert!(matches!(
        Report::new(Step::Manifest, State::Done, Facts::new("")),
        Err(ReportError::MissingFact { fact: "--name", .. })
    ));
    let bare = || Facts::new(NAME);
    for (step, outcome, fact) in [
        (Step::Manifest, Outcome::Invalid, "--field"),
        (Step::Permissions, Outcome::Differ, "--field"),
        (Step::Conversion, Outcome::OtherApp, "--field"),
        (Step::AppKey, Outcome::OtherApp, "--field"),
        (Step::Conversion, Outcome::Refused, "--status"),
        (Step::AppKey, Outcome::Refused, "--status"),
        (Step::WebhookSecret, Outcome::Refused, "--status"),
        (Step::BotUser, Outcome::NotFound, "--rerun"),
    ] {
        assert!(
            matches!(
                Report::new(step, State::Failed(outcome), bare()),
                Err(ReportError::MissingFact { fact: f, .. }) if f == fact
            ),
            "{step} {outcome:?}"
        );
    }
    let mut broken = bare();
    broken.detail = Some("two\nlines".to_owned());
    assert_eq!(
        Report::new(Step::KeyStore, State::Failed(Outcome::Unavailable), broken),
        Err(ReportError::ControlCharacter { fact: "--detail" })
    );
}

fn lines(step: Step, outcome: Outcome, facts: Facts) -> Vec<String> {
    report(step, State::Failed(outcome), facts).lines()
}

#[test]
fn a_failure_before_the_page_says_nothing_was_created() {
    let mut facts = Facts::new(NAME);
    facts.fields = vec!["name: longer than 34 characters".to_owned()];
    let manifest = lines(Step::Manifest, Outcome::Invalid, facts);
    assert!(
        manifest[0].contains("name: longer than 34 characters"),
        "{manifest:?}"
    );
    for (step, outcome) in [
        (Step::KeyStore, Outcome::Unavailable),
        (Step::Settings, Outcome::NotInsertable),
        (Step::Name, Outcome::Taken),
        (Step::Page, Outcome::NotServed),
        (Step::Manifest, Outcome::Stopped),
    ] {
        let lines = lines(step, outcome, Facts::new(NAME));
        assert_eq!(lines[1], "on GitHub: nothing was created", "{lines:?}");
        assert_eq!(lines[2], "here: nothing was stored", "{lines:?}");
        assert!(lines[3].contains("run again"), "{lines:?}");
    }
    let name = lines(Step::Name, Outcome::Taken, Facts::new(NAME));
    assert!(
        name[0].contains("GET /apps/mintswarm-acme answered 200"),
        "{name:?}"
    );
    assert_eq!(
        name[3],
        "next: choose another App name (the base name, or the manifest's name) and run again"
    );
}

#[test]
fn a_malformed_code_says_to_paste_again_while_the_page_is_served() {
    let mut waiting = Facts::new(NAME);
    waiting.page_url = Some("http://127.0.0.1:8765/".to_owned());
    let pasting = lines(Step::Code, Outcome::Malformed, waiting);
    assert_eq!(
        pasting[3],
        "next: paste the address of GitHub's redirect again, exactly as the browser shows it; \
         the command keeps waiting for a valid code"
    );
    let exited = lines(Step::Code, Outcome::Malformed, Facts::new(NAME));
    assert!(exited[3].starts_with("next: delete it at "), "{exited:?}");
}

#[test]
fn a_keyless_app_s_permission_reports_say_only_its_config_is_stored() {
    let mut facts = Facts::new(NAME);
    facts.id = Some(1_424_242);
    facts.fields = vec!["permission:contents=read".to_owned()];
    facts.keyless = true;
    for outcome in [Outcome::Differ, Outcome::Uncompared, Outcome::Stopped] {
        let lines = lines(Step::Permissions, outcome, facts.clone());
        assert_eq!(
            lines[2],
            "here: only its key-less config is stored; its key and secrets were discarded",
            "{outcome:?}"
        );
    }
}

#[test]
fn permissions_that_cannot_be_compared_say_where_to_compare_them() {
    let mut facts = Facts::new(NAME);
    facts.id = Some(1_424_242);
    let lines = lines(Step::Permissions, Outcome::Uncompared, facts);
    assert!(
        lines[0].contains("cannot be compared with the manifest"),
        "{lines:?}"
    );
    assert_eq!(lines[2], "here: its credentials are stored");
    assert!(lines[3].starts_with("next: compare them on "), "{lines:?}");
}

#[test]
fn a_missed_redirect_says_the_app_is_unknown_and_where_to_look() {
    let mut facts = Facts::new(NAME);
    facts.owner = Some("acme".to_owned());
    let lines = lines(Step::Redirect, Outcome::NoRedirect, facts);
    assert!(
        lines[1].contains("a private App cannot be seen without credentials"),
        "{lines:?}"
    );
    assert!(
        lines[1].contains("https://github.com/organizations/acme/settings/apps"),
        "{lines:?}"
    );
    assert_eq!(lines[2], "here: nothing was stored");
    assert!(
        lines[3].contains("a renamed App holds its old slug"),
        "{lines:?}"
    );
    assert!(
        lines[3].contains(
            "delete it at https://github.com/organizations/acme/settings/apps/mintswarm-acme"
        ),
        "{lines:?}"
    );
}

#[test]
fn a_conversion_failure_names_the_app_the_status_and_the_recovery() {
    let mut facts = Facts::new(NAME);
    facts.recover = Some("mintswarm-server setup apps --recover --client-id ID".to_owned());
    let spent = lines(Step::Conversion, Outcome::Spent, facts.clone());
    assert!(
        spent[0].contains("codes work once and expire an hour after GitHub issues them"),
        "{spent:?}"
    );
    assert!(
        spent[1].contains("GitHub cannot give its secrets again"),
        "{spent:?}"
    );
    assert_eq!(spent[2], "here: nothing was stored");
    assert!(
        spent[3].starts_with("next: recover it with `mintswarm-server setup apps --recover"),
        "{spent:?}"
    );
    facts.status = Some(422);
    let refused = lines(Step::Conversion, Outcome::Refused, facts.clone());
    assert!(refused[0].contains("status 422"), "{refused:?}");
    let unreachable = lines(Step::Conversion, Outcome::Unreachable, facts);
    assert!(
        unreachable[0].contains("never sent again"),
        "{unreachable:?}"
    );
    // Without a recovery command, recovery is deleting and creating the App again.
    let mut script = Facts::new(NAME);
    script.owner = Some("mintswarm".to_owned());
    let deleted = lines(Step::Conversion, Outcome::Spent, script);
    assert_eq!(
        deleted[3],
        "next: delete it at https://github.com/organizations/mintswarm/settings/apps/mintswarm-acme and run again"
    );
}

#[test]
fn a_failure_after_the_store_says_what_is_stored() {
    let mut facts = Facts::new(NAME);
    facts.id = Some(7);
    facts.fields = vec![
        "mintswarm-acme-private-key".to_owned(),
        "mintswarm-acme-client-secret".to_owned(),
    ];
    facts.recover = Some("setup apps --recover --client-id Iv1".to_owned());
    let settings = lines(Step::Settings, Outcome::WriteFailed, facts);
    assert_eq!(settings[1], "on GitHub: mintswarm-acme (id 7) exists");
    assert_eq!(
        settings[2],
        "here: stored: mintswarm-acme-private-key, mintswarm-acme-client-secret; nothing is written to the settings"
    );
    assert_eq!(
        settings[3],
        "next: finish it with `setup apps --recover --client-id Iv1`"
    );
    let mut keeper = Facts::new(NAME);
    keeper.id = Some(7);
    keeper.cleanup = Some("key-store.sh delete svc Iv1".to_owned());
    let store = lines(Step::KeyStore, Outcome::WriteFailed, keeper);
    assert!(
        store[2].contains("`key-store.sh delete svc Iv1` deletes it"),
        "{store:?}"
    );
    assert!(
        store[3].contains("its key with `key-store.sh delete svc Iv1`"),
        "{store:?}"
    );
}

#[test]
fn the_recovery_s_failures_say_github_is_unchanged() {
    let mut facts = Facts::new(NAME);
    facts.status = Some(401);
    let refused = lines(Step::AppKey, Outcome::Refused, facts);
    assert!(refused[0].contains("status 401"), "{refused:?}");
    assert_eq!(refused[1], "on GitHub: mintswarm-acme exists, unchanged");
    assert!(
        refused[3].contains("generate and download a new private key"),
        "{refused:?}"
    );
    let mut facts = Facts::new(NAME);
    facts.fields = vec!["slug:someone-else".to_owned()];
    let other = lines(Step::AppKey, Outcome::OtherApp, facts);
    assert!(other[0].contains("slug:someone-else"), "{other:?}");
}

#[test]
fn a_bot_user_failure_names_the_rerun() {
    let mut facts = Facts::new(NAME);
    facts.rerun = Some("MSW_APP_CONFIG=x store-credentials.sh bot-id".to_owned());
    let lines = lines(Step::BotUser, Outcome::NotFound, facts);
    assert_eq!(
        lines[3],
        "next: run `MSW_APP_CONFIG=x store-credentials.sh bot-id`"
    );
}

#[test]
fn the_differences_list_each_permission_and_event() {
    let spec = [("contents", "write"), ("metadata", "read")];
    let events = ["push", "team"];
    let mut got = AppPermissions::new();
    got.insert("contents".to_owned(), "read".to_owned());
    got.insert("metadata".to_owned(), "read".to_owned());
    got.insert("actions".to_owned(), "write".to_owned());
    let got_events = vec!["team".to_owned(), "issues".to_owned()];
    assert_eq!(
        differences(&spec, &events, &got, &got_events),
        [
            "permission:actions=write",
            "permission:contents=read",
            "event:issues=subscribed",
            "event:push=none",
        ]
    );
    let mut same = AppPermissions::new();
    same.insert("contents".to_owned(), "write".to_owned());
    same.insert("metadata".to_owned(), "read".to_owned());
    let same_events = vec!["push".to_owned(), "team".to_owned()];
    assert!(differences(&spec, &events, &same, &same_events).is_empty());
}
