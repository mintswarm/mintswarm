//! Shared test support for the subcommands that mint as an App: a throwaway RSA key, temporary
//! directories under `CARGO_TARGET_TMPDIR`, a home directory with App configs and a `file` key
//! store, the scripted mint, the built binary, and the checks that no secret reaches the output.
#![allow(
    dead_code,
    unused_imports,
    reason = "each test crate uses a different part of the shared support"
)]

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, Tools};
use tempfile::TempDir;

pub const BEE_SLUG: &str = "mintswarm-dev-bee";
pub const BEE_CLIENT: &str = "Iv23liBeeTokenTest";
pub const BEE_APP_ID: u64 = 1;
pub const KEEPER_SLUG: &str = "mintswarm-dev-keeper";
pub const KEEPER_CLIENT: &str = "Iv23liKeeperTokenTest";
pub const KEEPER_APP_ID: u64 = 2;
pub const ENVOY_SLUG: &str = "mintswarm-dev-envoy";
pub const ENVOY_CLIENT: &str = "Iv23liEnvoyTokenTest";
pub const ENVOY_APP_ID: u64 = 3;

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
pub fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = temp_dir();
        let path = dir.path().join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&path)
            .arg("2048")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key, and is missing");
        assert!(status.success(), "openssl genrsa failed");
        std::fs::read(&path).expect("cannot read the private key")
    })
}

/// The PEM public key of [`private_key`], derived with `openssl` once per test binary.
pub fn public_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = temp_dir();
        let private = dir.path().join("private.pem");
        let public = dir.path().join("public.pem");
        std::fs::write(&private, private_key()).expect("cannot write the private key");
        let status = Command::new("openssl")
            .args(["rsa", "-pubout", "-in"])
            .arg(&private)
            .arg("-out")
            .arg(&public)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("openssl is needed on PATH to derive the test public key, and is missing");
        assert!(status.success(), "openssl rsa -pubout failed");
        std::fs::read(&public).expect("cannot read the public key")
    })
}

pub fn temp_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("mintswarm-server-test-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("cannot create a temporary directory")
}

/// A home directory with the bee's App config and a `file` key store holding its key, and a fake
/// `git` that says the key store is outside any work tree.
pub struct Home {
    dir: TempDir,
    pub tools: Tools,
}

impl Home {
    /// A home in a fresh directory under `CARGO_TARGET_TMPDIR`.
    pub fn new() -> Self {
        Self::in_dir(temp_dir())
    }

    /// A home at `parent/h`, which must not exist yet: for a test whose home must lie outside
    /// any git work tree, as the `file` key store requires when the real `git` checks it.
    pub fn new_in(parent: &Path) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("h")
            .rand_bytes(0)
            .tempdir_in(parent)
            .expect("cannot create the home directory");
        Self::in_dir(dir)
    }

    fn in_dir(dir: TempDir) -> Self {
        std::fs::create_dir_all(dir.path().join(".config").join("mintswarm"))
            .expect("cannot create the config directory");
        let git = dir.path().join("fake-git");
        std::fs::write(&git, "#!/bin/sh\necho false\n").expect("cannot write the fake git");
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))
            .expect("cannot make the fake git executable");
        let home = Self {
            dir,
            tools: Tools {
                git,
                ..Tools::default()
            },
        };
        home.put_config("bee-app.json", BEE_APP_ID, BEE_SLUG, BEE_CLIENT);
        home.put_key(BEE_SLUG, BEE_CLIENT, private_key());
        home
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn config(&self, name: &str) -> PathBuf {
        self.path().join(".config").join("mintswarm").join(name)
    }

    /// Writes the App config `name` for the App `app_id` with `slug`, whose key is
    /// `slug@client_id` in the file store. Distinct Apps take distinct ids, as real Apps have.
    pub fn put_config(&self, name: &str, app_id: u64, slug: &str, client_id: &str) -> PathBuf {
        let path = self.config(name);
        let config = serde_json::json!({
            "app_id": app_id,
            "slug": slug,
            "client_id": client_id,
            "keychain_service": slug,
            "key_store": "file",
        });
        std::fs::write(&path, config.to_string()).expect("cannot write the App config");
        path
    }

    /// The keeper's App config at the default path, with its own id, slug and key.
    pub fn put_keeper(&self) -> PathBuf {
        self.put_key(KEEPER_SLUG, KEEPER_CLIENT, private_key());
        self.put_config("keeper-app.json", KEEPER_APP_ID, KEEPER_SLUG, KEEPER_CLIENT)
    }

    /// The envoy's key-less role config at the default path, with its own id, slug and client
    /// id.
    pub fn put_envoy(&self) -> PathBuf {
        let path = self.config("envoy-app.json");
        let config = serde_json::json!({
            "app_id": ENVOY_APP_ID,
            "slug": ENVOY_SLUG,
            "client_id": ENVOY_CLIENT,
        });
        std::fs::write(&path, config.to_string()).expect("cannot write the envoy config");
        path
    }

    /// Writes `value` to the file store as `service@account`, 0600 in a 0700 directory.
    pub fn put_key(&self, service: &str, account: &str, value: &[u8]) {
        let keys = self.config("keys");
        std::fs::create_dir_all(&keys).expect("cannot create the keys directory");
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700))
            .expect("cannot set the keys directory's mode");
        let file = keys.join(format!("{service}@{account}"));
        std::fs::write(&file, value).expect("cannot write the key file");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
            .expect("cannot set the key file's mode");
    }

    pub fn remove_key(&self, service: &str, account: &str) {
        std::fs::remove_file(self.config("keys").join(format!("{service}@{account}")))
            .expect("cannot remove the key file");
    }

    pub fn key_env(&self) -> Result<KeyStoreEnv, KeyStoreError> {
        Ok(KeyStoreEnv::new(self.path().to_owned()))
    }
}

/// Scripts the installation lookup and the token's creation, answering `token`.
pub fn script_mint(server: &Responder, token: &str) {
    server.reply(200, r#"{"id": 4242}"#);
    server.reply(
        201,
        format!(
            r#"{{"token": "{token}", "expires_at": "2099-01-01T00:00:00Z",
                "permissions": {{"contents": "write", "issues": "read"}}}}"#
        ),
    );
}

/// Runs the built binary with only `PATH` and `vars` in its environment.
pub fn binary(args: &[&str], vars: &[(&str, &OsString)]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mintswarm-server"));
    command.args(args).env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    for (name, value) in vars {
        command.env(name, value);
    }
    command
        .stdin(Stdio::null())
        .output()
        .expect("cannot run mintswarm-server")
}

/// Splits `stderr` into the warnings of the process's log, as JSON, and every other line.
pub fn split_warnings(stderr: &str) -> (Vec<serde_json::Value>, Vec<&str>) {
    let (mut warnings, mut rest) = (Vec::new(), Vec::new());
    for line in stderr.lines() {
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(json) if json["level"] == "WARN" => warnings.push(json),
            _ => rest.push(line),
        }
    }
    (warnings, rest)
}

/// Text with PEM armour lines and every line break removed.
pub fn pem_body(pem: &[u8]) -> String {
    String::from_utf8_lossy(pem)
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect::<String>()
}

/// Every 16-character window of `text`.
pub fn windows(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .windows(16)
        .map(|window| window.iter().collect())
        .collect()
}

/// Asserts that no needle is in `output`, and no `eyJ`, the start of any base64url JSON object.
pub fn assert_no_leak(what: &str, output: &str, needles: &[String]) {
    assert!(!output.contains("eyJ"), "{what}: a JWT part in {output:?}");
    for needle in needles {
        assert!(
            !output.contains(needle.as_str()),
            "{what}: {needle:?} in {output:?}"
        );
    }
}

/// The SecretStore entry of the bee's App key in `apps` ([`apps_yaml`]).
pub const BEE_ENTRY: &str = "bee-private-key";
/// The SecretStore entry of the keeper's App key in `apps` ([`apps_yaml`]).
pub const KEEPER_ENTRY: &str = "keeper-private-key";

/// The `apps:` block of the settings: the keeper, and the bee when `bee` is set, each with its
/// slug, App id and the SecretStore entry of its private key.
pub fn apps_yaml(bee: bool) -> String {
    let mut text = format!(
        "apps:\n  keeper:\n    slug: {KEEPER_SLUG}\n    id: {KEEPER_APP_ID}\n    private_key: {KEEPER_ENTRY}\n"
    );
    if bee {
        text.push_str(&format!(
            "  bee:\n    slug: {BEE_SLUG}\n    id: {BEE_APP_ID}\n    private_key: {BEE_ENTRY}\n"
        ));
    }
    text
}

/// A SecretStore entry holding `bytes`, as a read of the store gives it.
pub fn secret_entry(bytes: &[u8]) -> mintswarm_core::ext::SecretEntry {
    mintswarm_core::ext::SecretEntry {
        version: mintswarm_core::ext::SecretVersion(uuid::Uuid::now_v7()),
        value: mintswarm_github::SecretBytes::new(bytes.to_vec()),
    }
}

/// How a project setup file of [`put_project_setup`] names a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    /// As its tracking tracker, the decision tracker, and its code repository.
    Tracking,
    /// As a source tracker, whose work goes to a tracking tracker on `octo/home`.
    Source,
}

/// Writes a project setup file `project-setup.yaml` under `dir` naming `repo` as `named` says,
/// with its other repositories, locations and memories on `octo/home`, and gives its path.
pub fn put_project_setup(dir: &Path, repo: &str, named: Named) -> PathBuf {
    let (code, trackers, decision) = match named {
        Named::Tracking => (
            repo.to_owned(),
            format!("  - {{ tracker_key: own, repo: {repo} }}\n"),
            "own",
        ),
        Named::Source => (
            "octo/home".to_owned(),
            format!(
                "  - {{ tracker_key: home, repo: octo/home }}\n  - {{ tracker_key: upstream, \
                 repo: {repo}, role: source, target: home }}\n"
            ),
            "home",
        ),
    };
    let text = format!(
        "project: widgets\n\
         repositories:\n  - {{ repo_key: code, repo: {code}, work_branch: main }}\n\
         trackers:\n{trackers}\
         locations:\n  definitions: {{ repo: octo/home, ref: main, path: .mintswarm }}\n  \
         settings: {{ repo: octo/home, ref: main, path: .mintswarm }}\n\
         memories: {{ backend: github-branch, repo: octo/home, branch: mintswarm-memories }}\n\
         decision_tracker: {decision}\n"
    );
    let path = dir.join("project-setup.yaml");
    std::fs::write(&path, text).expect("cannot write the project setup");
    path
}

/// Writes a project setup file `project-setup.yaml` under `dir` whose decision tracker is the
/// tracking tracker `tracking`, with the code repositories `code` and a source tracker for each
/// of `sources`, sending its work to `tracking`, and its locations and memories on `tracking`,
/// and gives its path.
pub fn put_project_setup_with(
    dir: &Path,
    tracking: &str,
    code: &[&str],
    sources: &[&str],
) -> PathBuf {
    let repositories: String = code
        .iter()
        .enumerate()
        .map(|(n, repo)| format!("  - {{ repo_key: code{n}, repo: {repo}, work_branch: main }}\n"))
        .collect();
    let source_trackers: String = sources
        .iter()
        .enumerate()
        .map(|(n, repo)| {
            format!("  - {{ tracker_key: source{n}, repo: {repo}, role: source, target: own }}\n")
        })
        .collect();
    let text = format!(
        "project: widgets\n\
         repositories:\n{repositories}\
         trackers:\n  - {{ tracker_key: own, repo: {tracking} }}\n{source_trackers}\
         locations:\n  definitions: {{ repo: {tracking}, ref: main, path: .mintswarm }}\n  \
         settings: {{ repo: {tracking}, ref: main, path: .mintswarm }}\n\
         memories: {{ backend: github-branch, repo: {tracking}, branch: mintswarm-memories }}\n\
         decision_tracker: own\n"
    );
    std::fs::create_dir_all(dir).expect("cannot make the setup's directory");
    let path = dir.join("project-setup.yaml");
    std::fs::write(&path, text).expect("cannot write the project setup");
    path
}

/// The record options of a project setup file under `dir/records` naming `repo` as its
/// tracking tracker and code repository, with no source: the records a command on `repo` is
/// resolved against when the test is not about them.
pub fn tracking_records(dir: &Path, repo: &str) -> mintswarm_server::records::RecordArgs {
    let records = dir.join("records");
    std::fs::create_dir_all(&records).expect("cannot make the records directory");
    mintswarm_server::records::RecordArgs {
        config: None,
        project_setup: Some(put_project_setup(&records, repo, Named::Tracking)),
    }
}

/// Writes a plane config `mintswarm.yaml` under `dir`, whose one project names `repo` as its
/// tracking tracker and code repository and whose database is at `url`, and gives its path.
pub fn put_plane_config(dir: &Path, repo: &str, url: &str) -> PathBuf {
    let key = repo.replace('/', "--");
    let text = format!(
        "listen: 127.0.0.1:8080\n\
         database:\n  url: {url}\n\
         secret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    \
         account: plane\n\
         projects:\n  - project_id: widgets\n    repositories:\n      - repo_key: {key}\n        \
         repo: {repo}\n        work_branch: main\n    trackers:\n      - tracker_key: {key}\n        \
         repo: {repo}\n        mapping: default\n    locations:\n      definitions:\n        \
         repo: {repo}\n        ref: main\n        path: .mintswarm\n      settings:\n        \
         repo: {repo}\n        ref: mintswarm-settings\n        path: ''\n    \
         decision_tracker: {key}\n"
    );
    let path = dir.join("mintswarm.yaml");
    std::fs::write(&path, text).expect("cannot write the plane config");
    path
}

/// A database URL nobody listens on.
pub const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/none?connect_timeout=5";
