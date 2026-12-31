//! `mintswarm-server setup ownership` without a database: the edit of `installation.ownership`
//! into the settings text, added, replaced and refused, each edited text loaded back; the resolve
//! step's path, text and placement; and the run's refusals before any prompt, each with its own
//! line, against a database at a closed local port.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::io::Cursor;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mintswarm_config::{OwnershipSettings, StatedRules, load_plane_config};
use mintswarm_domain::auth::{AcceptancePolicy, OwnershipChanges};
use mintswarm_server::setup_ownership::{
    EditError, REFUSED, Request, insert_ownership, ownership_yaml, resolve, run,
};
use tempfile::TempDir;

/// The store's key: the base64 of 32 bytes.
const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// The keeper App, with the entry of its private key.
const APPS: &str = "apps:\n  keeper:\n    slug: mintswarm-dev-keeper\n    id: 2\n    private_key: keeper-private-key\n";

/// The one project, whose first code repository is `acme/widgets`.
const PROJECTS: &str = "projects:\n  - project_id: widgets\n    repositories:\n      - repo_key: \
     acme--widgets\n        repo: acme/widgets\n        work_branch: main\n    trackers:\n      - \
     tracker_key: acme--widgets\n        repo: acme/widgets\n        mapping: default\n    \
     locations:\n      definitions:\n        repo: acme/widgets\n        ref: main\n        path: \
     .mintswarm\n      settings:\n        repo: acme/widgets\n        ref: mintswarm-settings\n        \
     path: ''\n    decision_tracker: acme--widgets\n";

/// The settings' first lines: the listener, a database at `port` and a GitHub nobody answers on.
fn head(port: u16) -> String {
    format!(
        "# the plane's settings\nlisten: 127.0.0.1:8080\ndatabase:\n  url: \
         postgres://nobody@127.0.0.1:{port}/none?connect_timeout=5\ngithub:\n  api: \
         http://127.0.0.1:1\n  web: http://127.0.0.1:1\n"
    )
}

/// Settings with the keeper and the project, at a database on port 1.
fn base() -> String {
    format!("{}{APPS}{PROJECTS}", head(1))
}

fn key_only(name: &str) -> Option<OsString> {
    (name == "MINTSWARM_SECRET_STORE_KEY").then(|| OsString::from(KEY))
}

fn with_user(name: &str) -> Option<OsString> {
    match name {
        "USER" => Some(OsString::from("root")),
        _ => key_only(name),
    }
}

fn github() -> OwnershipSettings {
    OwnershipSettings {
        policy: AcceptancePolicy {
            changes: OwnershipChanges::Github,
            bypass_by_owner: false,
        },
        default_branch: None,
        settings_branch: None,
    }
}

fn reviewed_with_stated() -> OwnershipSettings {
    OwnershipSettings {
        policy: AcceptancePolicy {
            changes: OwnershipChanges::Reviewed,
            bypass_by_owner: true,
        },
        default_branch: Some(StatedRules {
            code_owner_review: true,
            dismiss_stale_approvals: false,
        }),
        settings_branch: Some(StatedRules {
            code_owner_review: false,
            dismiss_stale_approvals: true,
        }),
    }
}

/// The ownership settings `text` loads into.
fn loaded(text: &str) -> Option<OwnershipSettings> {
    load_plane_config(text, key_only)
        .expect("the edited settings load")
        .installation
        .ownership
}

#[test]
fn a_file_without_installation_gains_it_at_its_end() {
    let text = base();
    for ownership in [github(), reviewed_with_stated()] {
        let edited = insert_ownership(&text, &ownership).expect("the edit succeeds");
        assert!(edited.starts_with(&text), "every line is kept");
        assert_eq!(&edited[text.len()..], ownership_yaml(&ownership));
        assert_eq!(loaded(&edited), Some(ownership));
    }
}

#[test]
fn a_block_installation_without_ownership_gains_it_as_its_last_entry() {
    let text = format!("{}installation:\n  admin_window: 7200\n# after\n", base());
    let edited = insert_ownership(&text, &reviewed_with_stated()).expect("the edit succeeds");
    assert!(edited.contains("installation:\n  admin_window: 7200\n  ownership:\n"));
    assert!(edited.ends_with("# after\n"), "{edited}");
    assert_eq!(loaded(&edited), Some(reviewed_with_stated()));
    let config = load_plane_config(&edited, key_only).expect("the edited settings load");
    assert_eq!(config.installation.admin_window, Duration::from_secs(7200));
}

#[test]
fn an_ownership_with_stated_rules_is_replaced_and_its_stated_dropped() {
    let text = format!(
        "{}installation:\n  ownership:\n    changes: reviewed\n    bypass_by_owner: true\n    \
         stated:\n      default_branch: {{ code_owner_review: true, dismiss_stale_approvals: true }}\n  \
         admin_window: 7200\n",
        base()
    );
    let edited = insert_ownership(&text, &github()).expect("the edit succeeds");
    assert!(!edited.contains("stated"), "{edited}");
    assert!(!edited.contains("bypass_by_owner"), "{edited}");
    assert!(edited.ends_with("  ownership:\n    changes: github\n  admin_window: 7200\n"));
    assert_eq!(loaded(&edited), Some(github()));
}

#[test]
fn crlf_endings_and_comments_are_kept() {
    let text = format!(
        "{}installation: # the installation\n  # its window\n  admin_window: 7200\n",
        base()
    )
    .replace('\n', "\r\n");
    let edited = insert_ownership(&text, &reviewed_with_stated()).expect("the edit succeeds");
    assert!(
        edited
            .match_indices('\n')
            .all(|(i, _)| i > 0 && &edited[i - 1..i] == "\r"),
        "every line ends with CRLF: {edited:?}"
    );
    assert!(edited.contains("# the plane's settings\r\n"));
    assert!(edited.contains("installation: # the installation\r\n  # its window\r\n"));
    assert!(edited.starts_with(&text));
    assert_eq!(loaded(&edited), Some(reviewed_with_stated()));
}

#[test]
fn an_anchored_installation_without_an_alias_is_edited_and_keeps_its_anchor() {
    let text = format!("{}installation: &i\n  admin_window: 7200\n", base());
    let edited = insert_ownership(&text, &github()).expect("the edit succeeds");
    assert!(edited.contains("installation: &i\n  admin_window: 7200\n  ownership:\n"));
    assert_eq!(loaded(&edited), Some(github()));
}

#[test]
fn under_github_the_block_has_no_bypass_by_owner() {
    let edited = insert_ownership(&base(), &github()).expect("the edit succeeds");
    assert!(!edited.contains("bypass_by_owner"));
    assert!(!ownership_yaml(&github()).contains("bypass_by_owner"));
    let reviewed = insert_ownership(&base(), &reviewed_with_stated()).expect("the edit succeeds");
    assert!(reviewed.contains("    bypass_by_owner: true\n"));
}

#[test]
fn a_flow_installation_is_not_a_block() {
    let text = format!("{}installation: {{ admin_window: 7200 }}\n", base());
    assert_eq!(insert_ownership(&text, &github()), Err(EditError::NotBlock));
}

#[test]
fn installation_given_twice_is_repeated() {
    let text = format!(
        "{}installation:\n  admin_window: 7200\ninstallation:\n  admin_window: 60\n",
        base()
    );
    assert_eq!(insert_ownership(&text, &github()), Err(EditError::Repeated));
}

#[test]
fn ownership_given_twice_under_installation_is_repeated() {
    let text = format!(
        "{}installation:\n  ownership:\n    changes: github\n  ownership:\n    changes: reviewed\n",
        base()
    );
    assert_eq!(insert_ownership(&text, &github()), Err(EditError::Repeated));
}

#[test]
fn an_anchored_installation_with_an_alias_elsewhere_is_a_mismatch() {
    let text = format!(
        "{}installation: &i\n  admin_window: 7200\nelsewhere: *i\n",
        base()
    );
    assert_eq!(insert_ownership(&text, &github()), Err(EditError::Mismatch));
}

// ---------------------------------------------------------------------------------------------
// The resolve step and the run's refusals.

/// Writes `text` as `mintswarm.yaml` in a new directory.
fn settings_file(text: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("mintswarm.yaml");
    std::fs::write(&path, text).expect("the settings are written");
    (dir, path)
}

#[test]
fn resolve_gives_the_real_path_the_exact_text_and_the_config_repositorys_placement() {
    let text = base();
    let (_dir, path) = settings_file(&text);
    let resolved = resolve(&path, key_only).expect("the settings resolve");
    assert_eq!(resolved.path, std::fs::canonicalize(&path).unwrap());
    assert_eq!(resolved.text, text);
    assert_eq!(resolved.placement.project.0, "widgets");
    assert_eq!(resolved.placement.repository, "acme/widgets");
    assert_eq!(resolved.placement.settings.git_ref.0, "mintswarm-settings");
}

/// A local port nobody listens on: bound and dropped.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let port = listener.local_addr().expect("an address").port();
    drop(listener);
    port
}

/// What a run gave.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// Runs `setup ownership` on `path` with `lookup`, a 200 ms store wait and an empty stdin, within
/// 10 seconds.
async fn run_on<L>(path: &Path, lookup: L) -> Ran
where
    L: Fn(&str) -> Option<OsString>,
{
    let request = Request {
        config: path.to_path_buf(),
        store_wait: Duration::from_millis(200),
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let started = Instant::now();
    let code = tokio::time::timeout(
        Duration::from_secs(10),
        run(
            &request,
            lookup,
            &mut Cursor::new(Vec::new()),
            &mut stdout,
            &mut stderr,
        ),
    )
    .await
    .expect("the run ends within 10 seconds");
    assert!(started.elapsed() < Duration::from_secs(10));
    Ran {
        code,
        stdout: String::from_utf8(stdout).expect("UTF-8"),
        stderr: String::from_utf8(stderr).expect("UTF-8"),
    }
}

/// Checks that `ran` refused with exactly `line` and printed no prompt, and that the settings
/// at `path` still hold `text`.
fn assert_refused(ran: &Ran, line: &str, path: &Path, text: &str) {
    assert_eq!(ran.code, REFUSED);
    assert_eq!(ran.stdout, "", "no prompt");
    assert_eq!(
        ran.stderr,
        format!("mintswarm-server setup ownership: {line}\n")
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}

#[tokio::test]
async fn settings_with_no_config_repository_are_refused() {
    let text = format!("{}{APPS}", head(closed_port()));
    let (_dir, path) = settings_file(&text);
    let ran = run_on(&path, with_user).await;
    assert_refused(
        &ran,
        "the settings give no installation.config_repository; nothing was written",
        &path,
        &text,
    );
}

#[tokio::test]
async fn a_run_with_neither_user_nor_logname_is_refused() {
    let text = format!("{}{APPS}{PROJECTS}", head(closed_port()));
    let (_dir, path) = settings_file(&text);
    let ran = run_on(&path, key_only).await;
    assert_refused(
        &ran,
        "neither USER nor LOGNAME names the operator; nothing was written",
        &path,
        &text,
    );
}

#[tokio::test]
async fn a_store_of_secrets_not_read_in_time_is_refused() {
    let text = format!("{}{APPS}{PROJECTS}", head(closed_port()));
    let (_dir, path) = settings_file(&text);
    let ran = run_on(&path, with_user).await;
    assert_refused(
        &ran,
        "the store of secrets was not read within 200 ms; nothing was written",
        &path,
        &text,
    );
}
