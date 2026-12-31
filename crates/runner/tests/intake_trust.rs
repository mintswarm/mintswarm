//! `mintswarm-runner tool intake-trust` against a scripted local GitHub, in a temporary git
//! repository whose config is committed at a base: `intake_trust::check` is called with an
//! environment closure and the responder's address, so the caller's `MSW_TOKEN`, App configs and
//! `HOME` play no part. Each exit class, who may set the label, what a later edit does to the
//! issue's text and its parent's, the files the judged text goes to, and what stops the tool. The
//! full table of who may edit what and when is the rule's own, in `crates/config`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_github::test_fixtures::reads::ISSUE_TEXT;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_rules::exit;
use mintswarm_runner::tool::intake_trust;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const TOKEN: &str = "ghs_1ntakeTrustT0ken";
const REFUSED: &str = "refused: issue-not-eligible\n";
const TEXT_REFUSED: &str = "refused: issue-text-not-accepted\n";

/// The files the judged text goes to, under the fixture's checkout.
const ISSUE_OUT: &str = "out/issue.json";
const PARENT_OUT: &str = "out/parent.json";

const SETUP_FILE: &str = ".mintswarm/dogfood/project-setup.yaml";

/// A setup file for `acme/widgets` on `master`, with both locations at `.mintswarm`.
const SETUP: &str = "project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: master }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: master, path: .mintswarm }
  settings: { repo: acme/widgets, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

/// A config trusting the labels `mintswarm` and `factory`, set by `zmij`.
const CONFIG: &str = "tracker:
  ingest:
    trusted: { labels: [mintswarm, factory], authors: [zmij] }
components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// What a tool run gave: its exit code, stdout and stderr.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A repository with the config committed at its base, and the two App configs outside it.
struct Fixture {
    repo: TempDir,
    apps: TempDir,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        Self::with_config(CONFIG)
    }

    /// A fixture whose config at the base is `config`.
    fn with_config(config: &str) -> Self {
        let repo = TempDir::new().unwrap();
        let apps = TempDir::new().unwrap();
        for (path, text) in [(SETUP_FILE, SETUP), (".mintswarm/config.yaml", config)] {
            let path = repo.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        for slug in ["keeper", "bee"] {
            let config = json!({
                "app_id": 1,
                "slug": format!("acme-{slug}"),
                "client_id": "Iv1.fixture",
                "keychain_service": "mintswarm-fixture",
                "bot_user_id": 7,
            });
            fs::write(apps.path().join(format!("{slug}.json")), config.to_string()).unwrap();
        }
        git(repo.path(), &["init", "-q"]);
        git(repo.path(), &["add", SETUP_FILE, ".mintswarm/config.yaml"]);
        git(repo.path(), &["commit", "-q", "-m", "config"]);
        let base = git(repo.path(), &["rev-parse", "HEAD"]);
        // The tool reads the base, never the work tree.
        fs::write(
            repo.path().join(".mintswarm/config.yaml"),
            "not: a config\n",
        )
        .unwrap();
        Self { repo, apps, base }
    }

    fn app(&self, role: &str) -> PathBuf {
        self.apps.path().join(format!("{role}.json"))
    }

    /// The tool on issue 7 at the base, against `api`, asked for the issue's text alone. Older
    /// files stand at both paths, and a run that is not accepted must leave none it was given.
    async fn run(&self, api: &str, token: bool) -> Ran {
        self.put_old();
        let ran = self.run_args(api, &self.args(), token).await;
        assert_eq!(self.read(ISSUE_OUT).is_some(), ran.code == 0, "{ran:?}");
        assert_eq!(self.read(PARENT_OUT).as_deref(), Some("old\n"));
        ran
    }

    /// The same, asked for the parent's text too.
    async fn run_with_parent(&self, api: &str) -> Ran {
        self.put_old();
        let mut args = self.args();
        args.extend(["--parent-text", PARENT_OUT]);
        let ran = self.run_args(api, &args, true).await;
        for path in [ISSUE_OUT, PARENT_OUT] {
            assert_eq!(self.read(path).is_some(), ran.code == 0, "{path}: {ran:?}");
        }
        ran
    }

    fn args(&self) -> Vec<&str> {
        vec![
            "--issue",
            "7",
            "--base",
            &self.base,
            "--repo",
            "acme/widgets",
            "--issue-text",
            ISSUE_OUT,
        ]
    }

    /// Puts an older file at both output paths.
    fn put_old(&self) {
        for path in [ISSUE_OUT, PARENT_OUT] {
            let path = self.repo.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "old\n").unwrap();
        }
    }

    /// The text at `path` under the checkout; `None` when there is no file.
    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.repo.path().join(path)).ok()
    }

    /// The JSON the tool wrote to `path`.
    fn written(&self, path: &str) -> Value {
        serde_json::from_str(&self.read(path).unwrap()).unwrap()
    }

    async fn run_args(&self, api: &str, args: &[&str], token: bool) -> Ran {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let env = |name: &str| match name {
            "MSW_TOKEN" if token => Some(OsString::from(TOKEN)),
            "MSW_KEEPER_CONFIG" => Some(self.app("keeper").into_os_string()),
            "MSW_APP_CONFIG" => Some(self.app("bee").into_os_string()),
            _ => None,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome =
            intake_trust::check(&argv, self.repo.path(), &env, api, &mut out, &mut err).await;
        Ran {
            code: exit::code(&outcome),
            stdout: String::from_utf8(out).unwrap(),
            stderr: String::from_utf8(err).unwrap(),
        }
    }
}

/// Runs git in `dir` with a fixed identity; its trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn person(login: &str) -> Value {
    json!({ "__typename": "User", "login": login })
}

fn app(slug: &str) -> Value {
    json!({ "__typename": "Bot", "login": slug })
}

/// When the issue was written, labelled, and edited or labelled again after that.
const CREATED: &str = "2026-12-18T07:00:00Z";
const LABELLED: &str = "2026-12-18T08:00:00Z";
const EDITED: &str = "2026-12-18T09:00:00Z";
const AGAIN: &str = "2026-12-18T10:00:00Z";

const TITLE: &str = "An issue's title";
const BODY: &str = "An issue's body";

/// `actor` set `label` at `time`.
fn set(time: &str, label: &str, actor: &Value) -> Value {
    json!({ "__typename": "LabeledEvent", "createdAt": time, "label": { "name": label },
        "actor": actor })
}

/// An issue `author` wrote, carrying `labels`, with `events` oldest first; its history accounts
/// for its text.
fn issue(author: &Value, labels: &[&str], events: &[Value]) -> Value {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    json!({
        "title": TITLE,
        "body": BODY,
        "createdAt": CREATED,
        "updatedAt": CREATED,
        "lastEditedAt": null,
        "includesCreatedEdit": false,
        "author": author,
        "labels": { "nodes": labels },
        "userContentEdits": {
            "totalCount": 0,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [],
        },
        "timelineItems": {
            "pageInfo": { "hasPreviousPage": false, "startCursor": null },
            "nodes": events,
        },
    })
}

/// `issue` with its body edited by `editor` at [`EDITED`].
fn edited(mut issue: Value, editor: &Value) -> Value {
    issue["lastEditedAt"] = json!(EDITED);
    issue["userContentEdits"]["totalCount"] = json!(1);
    issue["userContentEdits"]["nodes"] = json!([{ "editedAt": EDITED, "editor": editor }]);
    issue
}

/// `issue` with an edit after the label that its history does not list.
fn unlisted(mut issue: Value) -> Value {
    issue["lastEditedAt"] = json!(EDITED);
    issue
}

/// Issue 7, taken in by `zmij`.
fn taken_in() -> Value {
    let zmij = person("zmij");
    issue(
        &person("reporter"),
        &["mintswarm"],
        &[set(LABELLED, "mintswarm", &zmij)],
    )
}

/// The reply to the text query that shows `issue`.
fn reply(issue: &Value) -> String {
    json!({ "data": { "repository": { "issue": issue } } }).to_string()
}

/// A run on `issue`; every request is the text query and carries the token. Its second request
/// comes of a history that trails.
async fn judged(issue: &Value) -> Ran {
    let responder = Responder::start().await;
    responder.reply(200, reply(issue));
    responder.reply(200, reply(issue));
    let ran = Fixture::new().run(&responder.base, true).await;
    for request in responder.requests() {
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("POST", "/graphql")
        );
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    assert_no_text(&ran);
    ran
}

/// A run on issue 7 carrying `labels`, which each of `setters` set, oldest first.
async fn labelled(labels: &[&str], setters: &[(&str, Value)]) -> Ran {
    let events: Vec<Value> = setters
        .iter()
        .map(|(label, actor)| set(LABELLED, label, actor))
        .collect();
    judged(&issue(&person("reporter"), labels, &events)).await
}

/// Asserts that nothing `ran` printed holds an issue's text.
fn assert_no_text(ran: &Ran) {
    for text in [TITLE, BODY] {
        assert!(
            !ran.stdout.contains(text) && !ran.stderr.contains(text),
            "{ran:?}"
        );
    }
}

/// Asserts that `ran` is the refusal `code` for exactly `reason`.
fn assert_refused(ran: &Ran, code: &str, reason: &str) {
    assert_eq!(ran.code, 1, "{ran:?}");
    assert_eq!(ran.stdout, "");
    assert_eq!(ran.stderr, format!("{code}{reason}\n"));
}

#[tokio::test]
async fn a_label_a_trusted_actor_set_makes_the_issue_eligible() {
    // Neither App is listed in the config; the issue's author never is.
    for (actor, login) in [
        (person("ZMIJ"), "ZMIJ"),
        (app("acme-bee"), "acme-bee[bot]"),
        (app("acme-keeper"), "acme-keeper[bot]"),
    ] {
        let ran = labelled(
            &["bug", "mintswarm"],
            &[("bug", person("ann")), ("mintswarm", actor)],
        )
        .await;
        assert_eq!(ran.code, 0, "{ran:?}");
        assert_eq!(
            ran.stdout,
            format!("#7 is eligible: label \"mintswarm\" set by {login}\n")
        );
        assert_eq!(ran.stderr, "");
    }
    // One good label is enough, and it is the one named.
    let ran = labelled(
        &["mintswarm", "factory"],
        &[("mintswarm", person("ann")), ("factory", person("zmij"))],
    )
    .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert!(ran.stdout.contains("\"factory\" set by zmij"), "{ran:?}");
}

#[tokio::test]
async fn a_label_no_trusted_actor_set_is_refused_with_the_reason() {
    for (actor, reason) in [
        (person("ann"), "set by ann, who is not trusted"),
        // A person named like the bee's slug, and another App.
        (person("acme-bee"), "set by acme-bee, who is not trusted"),
        (app("other"), "set by other[bot], who is not trusted"),
        (Value::Null, "is unknown"),
    ] {
        let ran = labelled(&["mintswarm"], &[("mintswarm", actor)]).await;
        assert_eq!(ran.code, 1, "{ran:?}");
        assert_eq!(ran.stdout, "");
        assert!(ran.stderr.starts_with(REFUSED), "{ran:?}");
        assert!(ran.stderr.contains(reason), "{ran:?}");
        assert!(
            ran.stderr.contains("remove the label and set it again"),
            "{ran:?}"
        );
    }
}

#[tokio::test]
async fn an_issue_with_no_trusted_label_is_refused() {
    let bug = issue(
        &person("zmij"),
        &["bug"],
        &[set(LABELLED, "bug", &person("zmij"))],
    );
    let ran = judged(&bug).await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with(REFUSED), "{ran:?}");
    assert!(ran.stderr.contains("no trusted label"), "{ran:?}");
}

#[tokio::test]
async fn an_edit_that_does_not_count_is_refused_until_the_label_is_set_again() {
    let remedy = "a trusted actor reads the text as it stands, then removes the label \"mintswarm\" \
                  and sets it again to take it in";
    let held = edited(taken_in(), &person("ann"));
    assert_refused(
        &judged(&held).await,
        TEXT_REFUSED,
        &format!(
            "#7: its body was edited by ann at {EDITED}, after the trusted label was set, and ann \
             is not a trusted actor; {remedy}"
        ),
    );
    let ghost = edited(taken_in(), &Value::Null);
    assert_refused(
        &judged(&ghost).await,
        TEXT_REFUSED,
        &format!(
            "#7: its body was edited by an account GitHub does not name at {EDITED}, after the \
             trusted label was set, and that account is not a trusted actor; {remedy}"
        ),
    );
    let mut renamed = taken_in();
    renamed["timelineItems"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({ "__typename": "RenamedTitleEvent", "createdAt": EDITED,
            "currentTitle": TITLE, "actor": person("ann") }),
        );
    let ran = judged(&renamed).await;
    assert!(ran.stderr.starts_with(TEXT_REFUSED), "{ran:?}");
    assert!(
        ran.stderr.contains("#7: its title was changed by ann at"),
        "{ran:?}"
    );

    // The same history with a newer trusted label event takes the text in.
    let mut again = held;
    again["timelineItems"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(set(AGAIN, "mintswarm", &app("acme-bee")));
    let ran = judged(&again).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        ran.stdout,
        "#7 is eligible: label \"mintswarm\" set by acme-bee[bot]\n"
    );
}

#[tokio::test]
async fn a_history_that_does_not_account_for_the_text_is_no_verdict() {
    let ran = judged(&unlisted(taken_in())).await;
    assert_failed(&ran);
    assert!(
        ran.stderr.contains("#7") && ran.stderr.contains("its body"),
        "{ran:?}"
    );
}

#[tokio::test]
async fn the_recorded_history_of_an_issue_the_apps_edited_is_accepted() {
    let recorded = ISSUE_TEXT.replace("mintswarm-dev-bee", "acme-bee");
    let responder = Responder::start().await;
    responder.reply(200, recorded);
    let ran = Fixture::new().run(&responder.base, true).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn the_text_judged_is_written_byte_for_byte() {
    let body = "One \"quoted\" 'line'\r\n`ticks` $(touch ran) ${HOME} \\n\r\n\tnaïve — 猫\n\n";
    let mut text = taken_in();
    text["title"] = json!("A `title` with $(id) & \"quotes\"");
    text["body"] = json!(body);
    text["labels"] = json!({ "nodes": [{ "name": "mintswarm" }] });
    let responder = Responder::start().await;
    responder.reply(200, reply(&text));
    let fixture = Fixture::new();
    let ran = fixture.run(&responder.base, true).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        fixture.written(ISSUE_OUT),
        json!({
            "number": 7,
            "title": text["title"],
            "body": body,
            "labels": ["mintswarm"],
            "components": [],
        })
    );
    for part in ["quoted", "$(id)"] {
        assert!(
            !ran.stdout.contains(part) && !ran.stderr.contains(part),
            "{ran:?}"
        );
    }
}

/// [`CONFIG`] with its components labelled by `components`, a `tracker.components` block, and
/// the components `runner` and `docs`.
fn labelled_config(components: &str) -> String {
    CONFIG
        .replace(
            "components:\n  runner:",
            "components:\n  docs:\n    paths: [\"docs/**\"]\n  runner:",
        )
        .replace(
            "tracker:\n",
            &format!("tracker:\n  components:\n{components}"),
        )
}

#[tokio::test]
async fn the_components_the_labels_map_to_are_handed_over() {
    let mut text = taken_in();
    text["labels"] = json!({ "nodes": [
        { "name": "mintswarm" },
        { "name": "svc:runner" },
        { "name": "bug" },
        { "name": "Docs" },
        { "name": "runner" },
    ] });
    let responder = Responder::start().await;
    responder.reply(200, reply(&text));
    responder.reply(200, reply(&text));
    let fixture = Fixture::with_config(&labelled_config(
        "    source: labels\n    label: \"{name}\"\n    labels:\n      runner: \"svc:runner\"\n",
    ));
    let ran = fixture.run(&responder.base, true).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let written = fixture.written(ISSUE_OUT);
    assert_eq!(written["components"], json!(["runner", "docs"]));
    assert_eq!(
        written["labels"],
        json!(["mintswarm", "svc:runner", "bug", "Docs", "runner"])
    );
}

#[tokio::test]
async fn a_labels_mode_block_that_does_not_resolve_fails_the_run() {
    let responder = Responder::start().await;
    responder.reply(200, reply(&taken_in()));
    let fixture = Fixture::with_config(&labelled_config(
        "    source: labels\n    label: \"component\"\n",
    ));
    let ran = fixture.run(&responder.base, true).await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("intake-trust: "), "{ran:?}");
}

/// A run on issue 7 whose parent is `parent`, issue 5, judged with it: the run and its fixture.
async fn with_parent(parent: &Value) -> (Ran, Fixture) {
    let responder = Responder::start().await;
    responder.reply(200, reply(&taken_in()));
    responder.reply(200, json!({ "number": 5 }).to_string());
    responder.reply(200, reply(parent));
    responder.reply(200, reply(parent));
    let fixture = Fixture::new();
    let ran = fixture.run_with_parent(&responder.base).await;
    let requests = responder.requests();
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("GET", "/repos/acme/widgets/issues/7/parent")
    );
    let asked: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(asked["variables"]["number"], 5);
    assert_no_text(&ran);
    (ran, fixture)
}

#[tokio::test]
async fn the_parents_text_is_judged_by_the_same_rule_and_handed_over() {
    let by_bee = || issue(&app("acme-bee"), &[], &[]);
    let eligible = "#7 is eligible: label \"mintswarm\" set by zmij\n";
    for (parent, accepted) in [
        (taken_in(), "label \"mintswarm\" set by zmij"),
        (by_bee(), "written by acme-bee[bot]"),
        (
            edited(by_bee(), &person("zmij")),
            "written by acme-bee[bot]",
        ),
    ] {
        let (ran, fixture) = with_parent(&parent).await;
        assert_eq!(ran.code, 0, "{ran:?}");
        assert_eq!(
            ran.stdout,
            format!("{eligible}#5, the parent of #7, is accepted: {accepted}\n")
        );
        let labels: Vec<&Value> = parent["labels"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|label| &label["name"])
            .collect();
        assert_eq!(
            fixture.written(PARENT_OUT),
            json!({
                "number": 5,
                "title": TITLE,
                "body": BODY,
                "labels": labels,
                "components": [],
            })
        );
        assert_eq!(fixture.written(ISSUE_OUT)["number"], 7);
    }

    let again = "a trusted actor reads the text as it stands, then removes the label \
                 \"mintswarm\" and sets it again to take it in";
    let set_one = "a trusted actor reads the text as it stands, then sets a trusted label \
                   (\"mintswarm\", \"factory\") to take it in";
    let not_trusted = "and ann is not a trusted actor";
    for (parent, reason) in [
        (
            edited(taken_in(), &person("ann")),
            format!(
                "its body was edited by ann at {EDITED}, after the trusted label was set, \
                 {not_trusted}; {again}"
            ),
        ),
        (
            edited(by_bee(), &person("ann")),
            format!(
                "its body was edited by ann at {EDITED}, after it was created, {not_trusted}; \
                 {set_one}"
            ),
        ),
        (
            issue(&person("ann"), &[], &[]),
            format!("no trusted actor set a trusted label on it or wrote it; {set_one}"),
        ),
    ] {
        let (ran, _) = with_parent(&parent).await;
        assert_refused(
            &ran,
            TEXT_REFUSED,
            &format!("#5, the parent of #7: {reason}"),
        );
    }

    // An event GitHub does not show, newer than the label, may have renamed a parent that a trusted
    // actor wrote and labelled; setting the label again is the remedy.
    let zmij = person("zmij");
    for (labels, events, remedy) in [
        (
            &["mintswarm"][..],
            vec![set(LABELLED, "mintswarm", &zmij), Value::Null],
            again,
        ),
        (&[][..], vec![Value::Null], set_one),
    ] {
        let (ran, _) = with_parent(&issue(&zmij, labels, &events)).await;
        assert_refused(
            &ran,
            TEXT_REFUSED,
            &format!(
                "#5, the parent of #7: GitHub does not show an event made after it was created, \
                 which may have changed its title; {remedy}"
            ),
        );
    }

    let (ran, _) = with_parent(&unlisted(taken_in())).await;
    assert_failed(&ran);
    assert!(ran.stderr.contains("#5, the parent of #7"), "{ran:?}");
}

#[tokio::test]
async fn no_parent_is_null_and_any_other_failure_of_its_read_is_no_verdict() {
    let fixture = Fixture::new();
    let responder = Responder::start().await;
    responder.reply(200, reply(&taken_in()));
    responder.reply(404, r#"{"message": "No parent issue found"}"#);
    let ran = fixture.run_with_parent(&responder.base).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(fixture.read(PARENT_OUT).as_deref(), Some("null\n"));

    // A refusal, a server error for every attempt, a reply without a number, and a parent whose
    // text cannot be read.
    for replies in [
        vec![(422, "{}")],
        vec![(500, "{}"); 16],
        vec![(200, "{}")],
        vec![(200, r#"{"number": 5}"#), (404, "{}")],
    ] {
        let responder = Responder::start().await;
        responder.reply(200, reply(&taken_in()));
        for (status, body) in replies {
            responder.reply(status, body);
        }
        assert_failed(&fixture.run_with_parent(&responder.base).await);
    }
}

#[tokio::test]
async fn a_refused_issue_asks_for_no_parent() {
    let responder = Responder::start().await;
    responder.reply(200, reply(&edited(taken_in(), &person("ann"))));
    let ran = Fixture::new().run_with_parent(&responder.base).await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_text_that_cannot_be_put_in_place_leaves_neither_file() {
    let fixture = Fixture::new();
    let responder = Responder::start().await;
    responder.reply(200, reply(&taken_in()));
    responder.reply(404, "{}");
    // The parent's file cannot be made: a file stands where its directory belongs.
    fs::write(fixture.repo.path().join("blocked"), "").unwrap();
    fixture.put_old();
    let mut args = fixture.args();
    args.extend(["--parent-text", "blocked/parent.json"]);
    let ran = fixture.run_args(&responder.base, &args, true).await;
    assert_failed(&ran);
    assert_eq!(fixture.read(ISSUE_OUT), None);
}

/// Asserts that `ran` failed without a verdict.
fn assert_failed(ran: &Ran) {
    assert_eq!(ran.code, 2, "{ran:?}");
    assert_eq!(ran.stdout, "");
    assert!(ran.stderr.starts_with("intake-trust: "), "{ran:?}");
    assert_eq!(ran.stderr.lines().count(), 1, "{ran:?}");
    assert!(!ran.stderr.contains("refused:"), "{ran:?}");
}

#[tokio::test]
async fn an_app_config_that_cannot_be_read_fails_the_run_and_is_named() {
    for role in ["bee", "keeper"] {
        let fixture = Fixture::new();
        fs::remove_file(fixture.app(role)).unwrap();
        let responder = Responder::start().await;
        let ran = fixture.run(&responder.base, true).await;
        assert_failed(&ran);
        assert!(
            ran.stderr.contains(&format!("the {role}'s config")),
            "{ran:?}"
        );
        assert!(responder.requests().is_empty());
    }
}

#[tokio::test]
async fn a_missing_token_and_unusable_arguments_fail_before_any_request() {
    let fixture = Fixture::new();
    let responder = Responder::start().await;
    assert_failed(&fixture.run(&responder.base, false).await);
    let base = fixture.base.as_str();
    let repo = "acme/widgets";
    for args in [
        &["--issue", "7", "--base", base, "--issue-text", ISSUE_OUT][..],
        &[
            "--issue",
            "x",
            "--base",
            base,
            "--repo",
            repo,
            "--issue-text",
            ISSUE_OUT,
        ],
        // Without a file for its text an issue is not judged at all.
        &["--issue", "7", "--base", base, "--repo", repo],
        &[
            "--issue",
            "7",
            "--base",
            base,
            "--repo",
            repo,
            "--issue-text",
            ISSUE_OUT,
            "--parent-text",
            ISSUE_OUT,
        ],
    ] {
        assert_failed(&fixture.run_args(&responder.base, args, true).await);
    }
    // Arguments that can be read name the files, which a failure then leaves removed.
    for [at, repo] in [["master", repo], [base, "acme"]] {
        fixture.put_old();
        let args = [
            "--issue",
            "7",
            "--base",
            at,
            "--repo",
            repo,
            "--issue-text",
            ISSUE_OUT,
        ];
        assert_failed(&fixture.run_args(&responder.base, &args, true).await);
        assert_eq!(fixture.read(ISSUE_OUT), None);
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_failed_read_is_no_verdict() {
    let errors = json!({ "data": null, "errors": [{ "type": "FORBIDDEN", "message": "no" }] });
    for (status, body) in [
        (404, r#"{"message": "Not Found"}"#.to_owned()),
        (200, errors.to_string()),
        (200, reply(&Value::Null)),
    ] {
        let responder = Responder::start().await;
        responder.reply(status, body);
        assert_failed(&Fixture::new().run(&responder.base, true).await);
    }
}

#[test]
fn the_binary_needs_the_worktree() {
    let output = Command::new(BIN)
        .args(["tool", "intake-trust", "--issue", "7"])
        .env_remove("MSW_TOKEN")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("refused:"));
}
