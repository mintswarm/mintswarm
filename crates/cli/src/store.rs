//! The session token store: the token `mintswarm login` got, kept by the plane's origin in the
//! OS keychain when its tool is found, else in a 0600 file, as the console MCP keeps its own.
//!
//! - **macOS:** `security`, service `mintswarm-cli` and account the origin. A write runs
//!   `security -i` with `add-generic-password -U -s mintswarm-cli -a <origin> -w <token>` on its
//!   stdin, `find-generic-password ... -w` reads and `delete-generic-password` removes.
//! - **Linux:** `secret-tool store --label "mintswarm CLI" service mintswarm-cli origin <origin>`
//!   with exactly the token on its stdin; `lookup` reads and `clear` removes.
//! - **The file:** `mintswarm/cli/tokens.json` under the config directory, one JSON object from
//!   origin to token, in a 0700 directory, written 0600 through a temporary file renamed over
//!   it. It is used on other platforms, and when the tool is missing, fails or runs past its
//!   limit, each such write with one stderr line naming the file.
//!
//! A token is never in a tool's argv, and one outside base64url never goes to the keychain. A
//! tool's stdout is captured and used only as a read's value, and its stderr is discarded, so
//! neither ever reaches the CLI's output. Each tool run is killed after 5 seconds. Reads try the
//! file first. A keychain write is read back, and only a read that returns the token written
//! removes the origin's file entry, and the file once it holds none; otherwise the token goes to
//! the file. The store's reads, writes and removals run one at a time within the process.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::Mutex;
use tonic::metadata::{Ascii, MetadataValue};

use crate::config::config_dir;
use crate::error::Error;

/// The keychain service name.
const SERVICE: &str = "mintswarm-cli";

/// The label of a `secret-tool` entry.
const LABEL: &str = "mintswarm CLI";

/// The tokens file under the config directory.
const FILE: &str = "mintswarm/cli/tokens.json";

/// How long one keychain tool may run before it is killed.
const TOOL_LIMIT: Duration = Duration::from_secs(5);

/// A mintswarm session token. Its `Debug` never shows it, and it has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionToken(String);

impl std::fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionToken(<redacted>)")
    }
}

impl SessionToken {
    /// `token` as a session token, `None` when it is empty or holds anything but visible ASCII,
    /// which a header could not carry.
    pub fn new(token: String) -> Option<Self> {
        (!token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic()))
            .then_some(Self(token))
    }

    /// The token itself, for a request field or a store.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The `authorization` value `Bearer <token>`, marked sensitive.
    pub fn bearer(&self) -> MetadataValue<Ascii> {
        let mut value = MetadataValue::try_from(format!("Bearer {}", self.0))
            .expect("a session token is visible ASCII, so its header value is valid");
        value.set_sensitive(true);
        value
    }

    /// Whether the token is base64url, the only tokens the keychain is given.
    fn is_base64url(&self) -> bool {
        self.0
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    }
}

/// A keychain, through its command-line tool, with every token on stdin.
#[derive(Debug, Clone, Copy)]
enum Keychain {
    /// macOS's keychain, through `security`.
    Security,
    /// The Secret Service, through `secret-tool`.
    SecretTool,
}

impl Keychain {
    /// The host platform's keychain, `None` where the CLI has no backend.
    fn of_platform() -> Option<Self> {
        if cfg!(target_os = "macos") {
            Some(Self::Security)
        } else if cfg!(target_os = "linux") {
            Some(Self::SecretTool)
        } else {
            None
        }
    }

    /// The tool's file name.
    fn tool(self) -> &'static str {
        match self {
            Self::Security => "security",
            Self::SecretTool => "secret-tool",
        }
    }

    /// The arguments that read the entry of `origin`.
    fn lookup(self, origin: &str) -> Vec<String> {
        let args: &[&str] = match self {
            Self::Security => &["find-generic-password", "-s", SERVICE, "-a", origin, "-w"],
            Self::SecretTool => &["lookup", "service", SERVICE, "origin", origin],
        };
        args.iter().map(|&arg| arg.to_owned()).collect()
    }

    /// The arguments and the stdin that store `token` for `origin`.
    fn store(self, origin: &str, token: &SessionToken) -> (Vec<String>, String) {
        match self {
            Self::Security => (
                vec!["-i".to_owned()],
                format!(
                    "add-generic-password -U -s {SERVICE} -a {origin} -w {}\n",
                    token.expose()
                ),
            ),
            Self::SecretTool => (
                [
                    "store", "--label", LABEL, "service", SERVICE, "origin", origin,
                ]
                .iter()
                .map(|&arg| arg.to_owned())
                .collect(),
                token.expose().to_owned(),
            ),
        }
    }

    /// The arguments that remove the entry of `origin`.
    fn remove(self, origin: &str) -> Vec<String> {
        let args: &[&str] = match self {
            Self::Security => &["delete-generic-password", "-s", SERVICE, "-a", origin],
            Self::SecretTool => &["clear", "service", SERVICE, "origin", origin],
        };
        args.iter().map(|&arg| arg.to_owned()).collect()
    }
}

/// The tokens file's entries, by origin.
type Entries = BTreeMap<String, String>;

/// Where the CLI keeps its session tokens.
#[derive(Debug)]
pub struct Store {
    /// The config directory the tokens file is under, `None` when it is unknown.
    dir: Option<PathBuf>,
    /// The search path the keychain tool is found through.
    path: Option<OsString>,
    /// Holds the store's operations to one at a time.
    lock: Mutex<()>,
}

impl Store {
    /// A store under the config directory `dir`, finding its keychain tool through `path`.
    pub fn new(dir: Option<PathBuf>, path: Option<OsString>) -> Self {
        Self {
            dir,
            path,
            lock: Mutex::new(()),
        }
    }

    /// The store under the user's config directory, finding its tool through `$PATH`.
    pub fn from_env() -> Self {
        Self::new(config_dir(), std::env::var_os("PATH"))
    }

    /// The token stored for `origin`, from the file first, then the keychain; `None` when
    /// neither holds one.
    pub async fn read(&self, origin: &str) -> Option<SessionToken> {
        let _held = self.lock.lock().await;
        if let Some(token) = self.entries().remove(origin).and_then(SessionToken::new) {
            return Some(token);
        }
        self.keychain_read(origin).await
    }

    /// Stores `token` for `origin`: in the keychain when it takes it, which removes the
    /// origin's file entry, else in the file, with one stderr line naming it.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the keychain does not take the token and the file cannot be
    /// written, or there is no config directory to write it under.
    pub async fn write(&self, origin: &str, token: &SessionToken) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        if token.is_base64url()
            && let Some((tool, keychain)) = self.keychain()
        {
            let (args, input) = keychain.store(origin, token);
            if run(&tool, &args, Some(input.as_bytes())).await.is_some()
                && self.keychain_read(origin).await.as_ref() == Some(token)
            {
                if let Err(error) = self.remove_entry(origin) {
                    warn(&error.to_string());
                }
                return Ok(());
            }
        }
        let file = self.file().ok_or_else(|| {
            Error::Config(
                "cannot keep the session: no keychain takes it and neither XDG_CONFIG_HOME nor \
                 HOME is set"
                    .to_owned(),
            )
        })?;
        let mut entries = self.entries();
        entries.insert(origin.to_owned(), token.expose().to_owned());
        write_file(&file, &entries)?;
        warn(&format!("the session is kept in {}", file.display()));
        Ok(())
    }

    /// Removes the token of `origin` from the file and the keychain; the keychain is read
    /// back afterwards, so an entry the tool failed to remove is told.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the file holds the origin's entry and cannot be rewritten, or
    /// the keychain still holds an entry for `origin` after the removal.
    pub async fn remove(&self, origin: &str) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        let removed = self.remove_entry(origin);
        if let Some((tool, keychain)) = self.keychain() {
            // The tool also fails when it finds no entry, so the read back tells.
            let _ = run(&tool, &keychain.remove(origin), None).await;
            if self.keychain_read(origin).await.is_some() {
                return Err(Error::Config(format!(
                    "the keychain still holds the session stored for {origin} (service \
                     {SERVICE}), which {} could not remove",
                    keychain.tool()
                )));
            }
        }
        removed
    }

    /// The tokens file, when the config directory is known.
    fn file(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(FILE))
    }

    /// The keychain tool found on the search path, with its keychain.
    fn keychain(&self) -> Option<(PathBuf, Keychain)> {
        let keychain = Keychain::of_platform()?;
        let path = self.path.as_ref()?;
        std::env::split_paths(path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(keychain.tool()))
            .find(|candidate| is_executable(candidate))
            .map(|tool| (tool, keychain))
    }

    /// The keychain's entry for `origin`, `None` when the tool is missing, fails, runs past
    /// its limit or prints no usable token.
    async fn keychain_read(&self, origin: &str) -> Option<SessionToken> {
        let (tool, keychain) = self.keychain()?;
        let stdout = run(&tool, &keychain.lookup(origin), None).await?;
        let mut value = String::from_utf8(stdout).ok()?;
        if value.ends_with('\n') {
            value.pop();
        }
        SessionToken::new(value)
    }

    /// The file's entries, none when it is missing; one stderr line, naming the file and never
    /// its content, when it cannot be read or parsed, which then counts as empty.
    fn entries(&self) -> Entries {
        let Some(file) = self.file() else {
            return Entries::new();
        };
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Entries::new(),
            Err(error) => {
                warn(&format!("cannot read {}: {error}", file.display()));
                return Entries::new();
            }
        };
        serde_json::from_str(&text).unwrap_or_else(|_| {
            warn(&format!(
                "{} is not a JSON object of tokens, so it is ignored",
                file.display()
            ));
            Entries::new()
        })
    }

    /// Removes the entry of `origin` from the file, and the file once it holds none.
    fn remove_entry(&self, origin: &str) -> Result<(), Error> {
        let Some(file) = self.file() else {
            return Ok(());
        };
        let mut entries = self.entries();
        if entries.remove(origin).is_none() {
            return Ok(());
        }
        if entries.is_empty() {
            return match std::fs::remove_file(&file) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(Error::Config(format!(
                    "cannot remove {}: {error}",
                    file.display()
                ))),
            };
        }
        write_file(&file, &entries)
    }
}

/// Writes `entries` to `file` through a 0600 temporary file renamed over it, in a directory
/// created 0700.
fn write_file(file: &Path, entries: &Entries) -> Result<(), Error> {
    let failed = |what: &str, path: &Path, error: std::io::Error| {
        Error::Config(format!("cannot {what} {}: {error}", path.display()))
    };
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|error| failed("create", dir, error))?;
    let text = serde_json::to_string_pretty(entries)
        .map_err(|error| Error::Internal(format!("cannot encode the tokens: {error}")))?;
    let temporary = dir.join(format!(".tokens.json.{}.tmp", uuid::Uuid::now_v7()));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut out| {
            out.write_all(text.as_bytes())?;
            out.write_all(b"\n")?;
            out.sync_all()
        });
    if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, file)) {
        let _ = std::fs::remove_file(&temporary);
        return Err(failed("write", file, error));
    }
    Ok(())
}

/// Whether `path` is a file someone may execute.
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// Runs `tool` with `args`, writes `input` to its stdin, or none, and closes it; its stdout
/// when it exits 0 within [`TOOL_LIMIT`], else `None`. Its stderr is discarded, and it is
/// killed when it runs past the limit.
async fn run(tool: &Path, args: &[String], input: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut child = Command::new(tool)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let finished = async move {
        if let Some(mut stdin) = child.stdin.take() {
            if let Some(input) = input {
                // A tool that exits before it reads its stdin closes the pipe; its exit
                // status tells.
                let _ = stdin.write_all(input).await;
            }
            drop(stdin);
        }
        child.wait_with_output().await
    };
    match tokio::time::timeout(TOOL_LIMIT, finished).await {
        Ok(Ok(output)) if output.status.success() => Some(output.stdout),
        _ => None,
    }
}

/// Writes `line` to stderr as `mintswarm: warning: <line>`.
fn warn(line: &str) {
    eprintln!("mintswarm: warning: {line}");
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    const ORIGIN: &str = "http://127.0.0.1:8788";

    /// A temporary config directory and tool path for a store.
    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().expect("a temporary directory"),
            }
        }

        fn config(&self) -> PathBuf {
            self.dir.path().join("config")
        }

        fn bin(&self) -> PathBuf {
            self.dir.path().join("bin")
        }

        fn ran(&self) -> PathBuf {
            self.dir.path().join("ran")
        }

        fn file(&self) -> PathBuf {
            self.config().join(FILE)
        }

        /// A store with an empty tool path.
        fn store(&self) -> Store {
            std::fs::create_dir_all(self.bin()).expect("the bin directory is created");
            Store::new(Some(self.config()), Some(self.bin().into_os_string()))
        }

        /// Writes the platform's keychain tool as a script that records that it ran, saves
        /// its stdin on a write, and prints `read` on a read.
        fn fake_tool(&self, write_exit: i32, read: &str) {
            self.fake_tool_removing(write_exit, read, 0);
        }

        /// As [`Fixture::fake_tool`], with the removal exiting `remove_exit`.
        fn fake_tool_removing(&self, write_exit: i32, read: &str, remove_exit: i32) {
            let Some(keychain) = Keychain::of_platform() else {
                return;
            };
            std::fs::create_dir_all(self.bin()).expect("the bin directory is created");
            let script = format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\necho \"$1\" >> '{ran}'\ncat > /dev/null\n\
                 case \"$1\" in\n  -i|store) exit {write_exit} ;;\n  \
                 find-generic-password|lookup) printf '{read}' ;;\n  \
                 delete-generic-password|clear) exit {remove_exit} ;;\nesac\nexit 0\n",
                ran = self.ran().display(),
            );
            let tool = self.bin().join(keychain.tool());
            std::fs::write(&tool, script).expect("the fake tool is written");
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                .expect("the fake tool is executable");
        }

        fn tool_ran(&self) -> String {
            std::fs::read_to_string(self.ran()).unwrap_or_default()
        }
    }

    fn token(text: &str) -> SessionToken {
        SessionToken::new(text.to_owned()).expect("a valid token")
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("the path exists")
            .permissions()
            .mode()
            & 0o777
    }

    #[tokio::test]
    async fn a_file_round_trip() {
        let fixture = Fixture::new();
        let store = fixture.store();
        store
            .write(ORIGIN, &token("c2Vzc2lvbg"))
            .await
            .expect("the token is kept");
        assert_eq!(store.read(ORIGIN).await, Some(token("c2Vzc2lvbg")));
        assert_eq!(store.read("http://other").await, None);
    }

    #[tokio::test]
    async fn the_file_is_0600_in_a_0700_directory() {
        let fixture = Fixture::new();
        fixture
            .store()
            .write(ORIGIN, &token("c2Vzc2lvbg"))
            .await
            .expect("the token is kept");
        assert_eq!(mode(&fixture.file()), 0o600);
        assert_eq!(
            mode(fixture.file().parent().expect("the file has a directory")),
            0o700
        );
    }

    #[tokio::test]
    async fn removing_the_last_entry_deletes_the_file() {
        let fixture = Fixture::new();
        let store = fixture.store();
        store
            .write(ORIGIN, &token("YQ"))
            .await
            .expect("the token is kept");
        store
            .write("http://other", &token("Yg"))
            .await
            .expect("the token is kept");
        store.remove(ORIGIN).await.expect("the token is removed");
        assert!(fixture.file().exists());
        assert_eq!(store.read(ORIGIN).await, None);
        store
            .remove("http://other")
            .await
            .expect("the token is removed");
        assert!(!fixture.file().exists());
    }

    #[tokio::test]
    async fn a_corrupt_file_reads_as_empty() {
        let fixture = Fixture::new();
        let store = fixture.store();
        std::fs::create_dir_all(fixture.file().parent().expect("a directory"))
            .expect("the directory is created");
        std::fs::write(fixture.file(), "{not json").expect("the file is written");
        assert_eq!(store.read(ORIGIN).await, None);
        store
            .write(ORIGIN, &token("YQ"))
            .await
            .expect("the corrupt file is replaced");
        assert_eq!(store.read(ORIGIN).await, Some(token("YQ")));
    }

    #[tokio::test]
    async fn a_token_outside_base64url_never_reaches_the_tool() {
        let fixture = Fixture::new();
        fixture.fake_tool(0, "");
        let store = fixture.store();
        store
            .write(ORIGIN, &token("not.base64url"))
            .await
            .expect("the token is kept");
        assert_eq!(fixture.tool_ran(), "");
        assert_eq!(store.read(ORIGIN).await, Some(token("not.base64url")));
    }

    #[tokio::test]
    async fn a_read_trims_one_newline_and_an_empty_line_is_no_entry() {
        if Keychain::of_platform().is_none() {
            return;
        }
        let fixture = Fixture::new();
        fixture.fake_tool(0, "value\\n");
        assert_eq!(fixture.store().read(ORIGIN).await, Some(token("value")));
        fixture.fake_tool(0, "\\n");
        assert_eq!(fixture.store().read(ORIGIN).await, None);
    }

    #[tokio::test]
    async fn a_keychain_write_that_reads_back_removes_the_file_entry() {
        if Keychain::of_platform().is_none() {
            return;
        }
        let fixture = Fixture::new();
        let store = fixture.store();
        store
            .write(ORIGIN, &token("YQ"))
            .await
            .expect("the token is kept");
        assert!(fixture.file().exists());
        fixture.fake_tool(0, "YQ\\n");
        store
            .write(ORIGIN, &token("YQ"))
            .await
            .expect("the token is kept");
        assert!(!fixture.file().exists());
    }

    #[tokio::test]
    async fn a_keychain_write_that_does_not_read_back_stays_in_the_file() {
        if Keychain::of_platform().is_none() {
            return;
        }
        let fixture = Fixture::new();
        fixture.fake_tool(0, "");
        let store = fixture.store();
        store
            .write(ORIGIN, &token("YQ"))
            .await
            .expect("the token is kept");
        assert!(
            fixture.tool_ran().lines().count() >= 2,
            "written and read back"
        );
        let entries: Entries = serde_json::from_str(
            &std::fs::read_to_string(fixture.file()).expect("the file is written"),
        )
        .expect("the file parses");
        assert_eq!(entries.get(ORIGIN).map(String::as_str), Some("YQ"));
    }

    #[tokio::test]
    async fn a_failed_keychain_write_goes_to_the_file() {
        if Keychain::of_platform().is_none() {
            return;
        }
        let fixture = Fixture::new();
        fixture.fake_tool(1, "YQ\\n");
        let store = fixture.store();
        store
            .write(ORIGIN, &token("YQ"))
            .await
            .expect("the token is kept");
        assert!(fixture.file().exists());
    }

    #[tokio::test]
    async fn a_failed_keychain_removal_is_an_error() {
        if Keychain::of_platform().is_none() {
            return;
        }
        let fixture = Fixture::new();
        fixture.fake_tool_removing(0, "YQ\\n", 1);
        assert!(matches!(
            fixture.store().remove(ORIGIN).await,
            Err(Error::Config(_))
        ));
        fixture.fake_tool_removing(0, "", 1);
        assert!(fixture.store().remove(ORIGIN).await.is_ok());
    }

    #[tokio::test]
    async fn without_a_keychain_or_a_directory_the_write_fails() {
        let store = Store::new(None, Some(OsStr::new("").to_owned()));
        assert!(matches!(
            store.write(ORIGIN, &token("YQ")).await,
            Err(Error::Config(_))
        ));
    }

    #[test]
    fn the_debug_form_hides_the_token() {
        let text = format!("{:?}", token("c2VjcmV0"));
        assert!(!text.contains("c2VjcmV0"), "{text}");
        assert_eq!(text, "SessionToken(<redacted>)");
    }

    #[test]
    fn a_token_is_visible_ascii() {
        assert!(SessionToken::new(String::new()).is_none());
        assert!(SessionToken::new("a b".to_owned()).is_none());
        assert!(SessionToken::new("a\n".to_owned()).is_none());
        assert!(token("a.b").bearer().is_sensitive());
    }
}
