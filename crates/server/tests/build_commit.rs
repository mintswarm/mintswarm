//! The build commit's check and version line, and the built binary's version output.

use std::process::Command;

use mintswarm_server::build_commit::{NotACommit, check, version_line};
use mintswarm_server::{BUILD_COMMIT, VERSION};

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-server");

const FULL: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn unset_and_empty_are_no_build_commit() {
    assert_eq!(check(None), Ok(None));
    assert_eq!(check(Some("")), Ok(None));
}

#[test]
fn a_full_commit_id_is_that_commit() {
    assert_eq!(check(Some(FULL)), Ok(Some(FULL)));
}

#[test]
fn anything_else_is_refused() {
    let upper = FULL.to_uppercase();
    let padded = format!(" {FULL}\n");
    let non_hex = format!("{}g", &FULL[..39]);
    for value in [
        &FULL[..39],
        &format!("{FULL}0"),
        upper.as_str(),
        non_hex.as_str(),
        padded.as_str(),
        "abc1234",
    ] {
        assert_eq!(
            check(Some(value)),
            Err(NotACommit(value.to_owned())),
            "{value:?}"
        );
    }
}

#[test]
fn the_refusal_names_the_variable_and_the_value() {
    let message = NotACommit("abc".to_owned()).to_string();
    assert!(message.contains("MINTSWARM_BUILD_COMMIT"), "{message}");
    assert!(message.contains("\"abc\""), "{message}");
    assert!(message.contains("40 lower-case hex digits"), "{message}");
}

#[test]
fn the_version_line_brackets_the_commit() {
    assert_eq!(version_line("0.1.0", None), "0.1.0");
    assert_eq!(version_line("0.1.0", Some(FULL)), format!("0.1.0 ({FULL})"));
}

#[test]
fn the_binary_reports_its_version_line() {
    let output = Command::new(BIN)
        .arg("--version")
        .output()
        .expect("the binary runs");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).expect("UTF-8"),
        format!("mintswarm-server {VERSION}\n")
    );
}

#[test]
fn a_build_without_a_commit_reports_the_bare_version() {
    if BUILD_COMMIT.is_none() {
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
        assert!(!VERSION.contains('('), "{VERSION}");
    } else {
        assert_eq!(
            VERSION,
            version_line(env!("CARGO_PKG_VERSION"), BUILD_COMMIT)
        );
    }
}
