//! `mintswarm-server project fields`: the usage errors and refusals of the three commands, and
//! `setup` against a fake GitHub, whose settings location holds a mapping shaped like this
//! repository's `tracker.fields` and whose organisation holds the issue fields. Setup's runs name
//! a database nobody listens on, which it never opens.

#[path = "project_fields/fake.rs"]
mod fake;

use std::collections::BTreeSet;
use std::path::Path;

use axum::http::Method;
use fake::{
    CreateAnswer, Fake, ORG, PRIORITIES, REPO, SIZES, TRACKER, mapping, priority_entry,
    put_settings, run_in, size_entry, widgets,
};
use tempfile::TempDir;

/// A database URL nobody listens on.
const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/none?connect_timeout=5";

/// A fake serving the project with both field roles in field mode, and a directory with its
/// settings and token file.
fn world() -> (Fake, TempDir) {
    let fake = Fake::start();
    fake.repo(
        REPO,
        widgets(&mapping(&[size_entry("field"), priority_entry("field")])),
    );
    let dir = TempDir::new().expect("a temporary directory");
    put_settings(dir.path(), NO_DATABASE, "mintswarm-settings", "");
    (fake, dir)
}

/// Runs `project fields <command> widgets --tracker <tracker>` in `dir` on `fake`, with the
/// token file.
fn fields(fake: &Fake, dir: &Path, command: &str, tracker: &str) -> (Option<i32>, String, String) {
    run_in(
        dir,
        &[
            "project",
            "fields",
            command,
            "widgets",
            "--tracker",
            tracker,
            "--token-file",
            "operator-token",
            "--config",
            "mintswarm.yaml",
            "--github-api",
            fake.url(),
        ],
        &[],
    )
}

/// The names of `options`.
fn names(options: &[(u64, String)]) -> Vec<&str> {
    options.iter().map(|(_, name)| name.as_str()).collect()
}

/// Every file under `dir`, with its bytes.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("the directory reads") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("the file reads");
                files.push((path.display().to_string(), bytes));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn setup_and_check_without_a_token_file_are_usage_errors_and_send_nothing() {
    let (fake, dir) = world();
    for command in ["setup", "check"] {
        let (code, stdout, stderr) = run_in(
            dir.path(),
            &[
                "project",
                "fields",
                command,
                "widgets",
                "--tracker",
                TRACKER,
                "--github-api",
                fake.url(),
            ],
            &[],
        );
        assert_eq!(code, Some(2), "{command}: {stderr}");
        assert!(stdout.is_empty(), "{command}: {stdout}");
        assert!(stderr.contains("--token-file"), "{command}: {stderr}");
        assert!(stderr.contains("Usage:"), "{command}: {stderr}");
    }
    assert!(fake.seen().is_empty(), "{:?}", fake.seen());
}

#[test]
fn an_unknown_project_or_tracker_is_refused_before_any_request() {
    let (fake, dir) = world();
    for command in ["setup", "check"] {
        let (code, _, stderr) = fields(&fake, dir.path(), command, "nowhere");
        assert_eq!(code, Some(2), "{command}: {stderr}");
        assert!(
            stderr.starts_with(&format!("mintswarm-server project fields {command}: ")),
            "{stderr}"
        );
        assert!(stderr.contains("nowhere"), "{stderr}");
        let (code, _, stderr) = run_in(
            dir.path(),
            &[
                "project",
                "fields",
                command,
                "gadgets",
                "--tracker",
                TRACKER,
                "--token-file",
                "operator-token",
                "--github-api",
                fake.url(),
            ],
            &[],
        );
        assert_eq!(code, Some(2), "{command}: {stderr}");
        assert!(stderr.contains("gadgets"), "{stderr}");
    }
    let (code, _, stderr) = run_in(dir.path(), &["project", "fields", "status", "gadgets"], &[]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(fake.seen().is_empty(), "{:?}", fake.seen());
}

#[test]
fn setup_adds_the_missing_options_keeps_the_others_and_creates_the_missing_field() {
    let (fake, dir) = world();
    let effort = fake.field(ORG, "Effort", &["Low", "Medium", "High", "Custom"]);
    let held = fake.fields(ORG)[0].options.clone();
    let before = snapshot(dir.path());

    let (code, stdout, stderr) = fields(&fake, dir.path(), "setup", TRACKER);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stderr.is_empty(), "{stderr}");

    let writes = fake.writes();
    let patches: Vec<_> = writes
        .iter()
        .filter(|seen| seen.method == Method::PATCH)
        .collect();
    assert_eq!(patches.len(), 1, "{writes:?}");
    assert_eq!(
        patches[0].path,
        format!("/orgs/{ORG}/issue-fields/{effort}")
    );
    let sent = patches[0].body["options"].as_array().expect("options");
    for (id, name) in &held {
        assert!(
            sent.iter()
                .any(|option| option["id"] == *id && option["name"] == name.as_str()),
            "{name} is kept by id: {sent:?}"
        );
    }
    let posts: Vec<_> = writes
        .iter()
        .filter(|seen| seen.method == Method::POST)
        .collect();
    assert_eq!(posts.len(), 1, "{writes:?}");
    assert_eq!(posts[0].path, format!("/orgs/{ORG}/issue-fields"));
    assert_eq!(posts[0].body["name"], "Priority");
    assert_eq!(posts[0].body["data_type"], "single_select");
    assert_eq!(writes.len(), 2, "only the issue-field writes: {writes:?}");

    let now = fake.fields(ORG);
    let effort_now = now
        .iter()
        .find(|field| field.name == "Effort")
        .expect("Effort");
    for kept in &held {
        assert!(
            effort_now.options.contains(kept),
            "{kept:?} kept and not renamed"
        );
    }
    let mut wanted: BTreeSet<&str> = SIZES.into_iter().collect();
    wanted.extend(["Low", "Medium", "High", "Custom"]);
    assert_eq!(
        names(&effort_now.options)
            .into_iter()
            .collect::<BTreeSet<_>>(),
        wanted
    );
    let priority = now
        .iter()
        .find(|field| field.name == "Priority")
        .expect("Priority is created");
    assert_eq!(
        names(&priority.options)
            .into_iter()
            .collect::<BTreeSet<_>>(),
        PRIORITIES.into_iter().collect::<BTreeSet<_>>()
    );

    assert!(stdout.contains("present field \"Effort\"\n"), "{stdout}");
    assert!(
        stdout.contains("present option \"Effort\" \"Low\"\n"),
        "{stdout}"
    );
    for size in SIZES {
        assert!(
            stdout.contains(&format!("created option \"Effort\" \"{size}\"\n")),
            "{stdout}"
        );
    }
    assert!(stdout.contains("created field \"Priority\"\n"), "{stdout}");
    for priority in PRIORITIES {
        assert!(
            stdout.contains(&format!("created option \"Priority\" \"{priority}\"\n")),
            "{stdout}"
        );
    }
    assert!(!stdout.contains("Custom"), "{stdout}");
    assert_eq!(snapshot(dir.path()), before, "setup writes no file");

    fake.forget();
    let (code, stdout, stderr) = fields(&fake, dir.path(), "setup", TRACKER);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert!(!stdout.contains("created"), "{stdout}");
}

#[test]
fn a_create_answered_422_is_present_when_the_second_listing_shows_it() {
    let (fake, dir) = world();
    fake.field(ORG, "Effort", &SIZES);
    fake.answer_create("Priority", CreateAnswer::UnprocessableMade);
    let (code, stdout, stderr) = fields(&fake, dir.path(), "setup", TRACKER);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("present field \"Priority\"\n"), "{stdout}");
}

#[test]
fn a_create_answered_422_is_refused_when_the_second_listing_does_not_show_it() {
    let (fake, dir) = world();
    fake.field(ORG, "Effort", &SIZES);
    fake.answer_create("Priority", CreateAnswer::Unprocessable);
    let (code, stdout, stderr) = fields(&fake, dir.path(), "setup", TRACKER);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains("refused 422 field \"Priority\"\n"),
        "{stdout}"
    );
}

#[test]
fn a_refused_create_exits_1_and_the_rest_is_still_made() {
    let (fake, dir) = world();
    fake.field(ORG, "Effort", &["Low", "Medium", "High"]);
    fake.answer_create("Priority", CreateAnswer::Forbidden);
    let (code, stdout, stderr) = fields(&fake, dir.path(), "setup", TRACKER);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains("refused 403 field \"Priority\"\n"),
        "{stdout}"
    );
    let effort = fake
        .fields(ORG)
        .into_iter()
        .find(|field| field.name == "Effort")
        .expect("Effort");
    for size in SIZES {
        assert!(names(&effort.options).contains(&size), "{size} is added");
    }
}

#[test]
fn a_user_account_is_refused_naming_2518_before_any_write() {
    let (fake, dir) = world();
    fake.change_repo(REPO, |repo| repo.owner_type = "User".to_owned());
    for command in ["setup", "check"] {
        let (code, _, stderr) = fields(&fake, dir.path(), command, TRACKER);
        assert_eq!(code, Some(2), "{command}: {stderr}");
        assert!(stderr.contains("#2518"), "{command}: {stderr}");
    }
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

#[test]
fn setup_with_no_field_in_field_mode_has_nothing_to_set_up() {
    let fake = Fake::start();
    fake.repo(REPO, widgets(&mapping(&[size_entry("labels")])));
    let dir = TempDir::new().expect("a temporary directory");
    put_settings(dir.path(), NO_DATABASE, "mintswarm-settings", "");
    let (code, stdout, stderr) = fields(&fake, dir.path(), "setup", TRACKER);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.starts_with("nothing to set up"), "{stdout}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}
