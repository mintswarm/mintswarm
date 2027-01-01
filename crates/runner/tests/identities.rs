//! `mintswarm-runner tool identities`, run as the built binary with fixture App configs: the bee's
//! login, the keeper's login and the bee cut-over, and the refusals. Failures are checked by exit
//! code and the `identities: ` prefix, never by a config error's wording.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A complete App config with `slug`.
fn app_config(slug: &str) -> Value {
    json!({
        "app_id": 1,
        "slug": slug,
        "client_id": "Iv1.fixture",
        "keychain_service": "mintswarm-fixture",
        "bot_user_id": 7,
    })
}

/// `tool identities` with `args`, the environment cleared but for `env`.
fn identities(dir: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(BIN);
    command
        .args(["tool", "identities"])
        .args(args)
        .current_dir(dir)
        .env_clear();
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().expect("mintswarm-runner runs")
}

/// A directory with `keeper.json` and `bee.json` holding `keeper` and `bee`.
fn configs(keeper: &Value, bee: &Value) -> TempDir {
    let dir = TempDir::new().expect("a temporary directory");
    fs::write(dir.path().join("keeper.json"), keeper.to_string()).expect("written");
    fs::write(dir.path().join("bee.json"), bee.to_string()).expect("written");
    dir
}

/// That `output` is a refusal: exit 2, nothing on stdout, one `identities: ` line.
fn refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("identities: "), "{output:?}");
    assert_eq!(stderr.lines().count(), 1, "{output:?}");
}

#[test]
fn the_configs_named_by_the_environment_give_the_three_lines() {
    let dir = configs(&app_config("keeper"), &app_config("bee"));
    let keeper = dir.path().join("keeper.json");
    let bee = dir.path().join("bee.json");
    let output = identities(
        dir.path(),
        &[],
        &[("MSW_KEEPER_CONFIG", &keeper), ("MSW_APP_CONFIG", &bee)],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "bee[bot]\nkeeper[bot]\n2026-12-01T00:00:00Z\n"
    );
}

#[test]
fn without_the_variables_the_configs_under_home_are_read() {
    let home = TempDir::new().expect("a temporary directory");
    let under = home.path().join(".config/mintswarm");
    fs::create_dir_all(&under).expect("a directory");
    fs::write(
        under.join("keeper-app.json"),
        app_config("acme-keeper").to_string(),
    )
    .expect("written");
    fs::write(
        under.join("bee-app.json"),
        app_config("acme-bee").to_string(),
    )
    .expect("written");
    let output = identities(home.path(), &[], &[("HOME", home.path())]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "acme-bee[bot]\nacme-keeper[bot]\n2026-12-01T00:00:00Z\n"
    );
}

#[test]
fn a_missing_or_slugless_config_exits_2() {
    let good = app_config("keeper");
    for (keeper, bee) in [
        (good.clone(), app_config("acme bee")),
        (
            json!({"app_id": 1, "client_id": "Iv1.x"}),
            app_config("bee"),
        ),
        (good.clone(), json!({"slug": "bee"})),
    ] {
        let dir = configs(&keeper, &bee);
        let output = identities(
            dir.path(),
            &[],
            &[
                ("MSW_KEEPER_CONFIG", &dir.path().join("keeper.json")),
                ("MSW_APP_CONFIG", &dir.path().join("bee.json")),
            ],
        );
        refused(&output);
    }
    let dir = configs(&good, &good);
    refused(&identities(
        dir.path(),
        &[],
        &[
            ("MSW_KEEPER_CONFIG", &dir.path().join("keeper.json")),
            ("MSW_APP_CONFIG", &dir.path().join("missing.json")),
        ],
    ));
    refused(&identities(dir.path(), &[], &[]));
}

#[test]
fn any_argument_and_a_worktree_exit_2() {
    let dir = configs(&app_config("keeper"), &app_config("bee"));
    let env = [
        ("MSW_KEEPER_CONFIG", dir.path().join("keeper.json")),
        ("MSW_APP_CONFIG", dir.path().join("bee.json")),
    ];
    let env: Vec<(&str, &Path)> = env.iter().map(|(n, p)| (*n, p.as_path())).collect();
    for args in [&["x"][..], &["--keeper"][..], &["--", "x"][..]] {
        refused(&identities(dir.path(), args, &env));
    }
    let output = identities(dir.path(), &["--worktree", "."], &env);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}
