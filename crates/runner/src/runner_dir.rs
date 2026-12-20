//! The runner directory, design §12: the binary's work directory, `--work-dir` or else the
//! directory it is started in, which holds its `runner.yaml`, once it has joined a plane its
//! Ed25519 key [`KEY_FILE`] and, when the plane's CA was pinned, that CA [`CA_FILE`], its
//! store, the service file that
//! starts it, its project's tracker corpus
//! ([`crate::corpus::OWNED_ENTRIES`]: `corpus.sqlite` with its `-wal` and `-shm` files,
//! `corpus.lock` and `models`), the machine's probe definitions `probes/`
//! ([`PROBES_DIR`]) and the daemon's run directory `run/` (mode 0700), which holds
//! the job tools socket `run/tools.sock` and the job records `run/jobs/`, and nothing else.
//! `runner.yaml`'s `embedding_model_dir` names the directory holding the embedding model files
//! ([`crate::corpus::embed::model_dir`]), and its `plane_address` the plane the daemon connects
//! to.
//!
//! A runner serves exactly one project, the one its registration ties it to, so its directory
//! holds one corpus and names no project in its files. To serve several projects from one
//! machine, set up a separate runner directory for each, each with its own `join`.
//!
//! [`claim`] makes a directory a runner directory (`mintswarm-runner join`), [`claim_joined`]
//! does so for a runner a plane has registered (`mintswarm-runner join <connection string>`,
//! [`crate::join`]), [`open`] opens one
//! to run in it (`mintswarm-runner run`), and [`add_service`] writes the systemd unit or launchd
//! plist that runs it (`mintswarm-runner add-service`). None of them reads the environment: the
//! caller passes the directory, which the binary takes from its work directory.

use std::ffi::OsStr;
use std::fs::{OpenOptions, Permissions};
use std::io::Write;
use std::net::IpAddr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use mintswarm_config::{RunnerConfig, load_runner_config};
use sha2::{Digest, Sha256};

use crate::corpus;
use crate::exec::store::{self, OutboxMode, Store, StoreError, SystemClock};

/// The runner config, at the top of the runner directory.
pub const RUNNER_YAML: &str = "runner.yaml";

/// What [`claim`] writes to a new `runner.yaml`: every key at its default.
const RUNNER_YAML_TEXT: &str = "\
# The mintswarm runner config of this runner directory.
# Every key is optional; a key that is absent takes its default. `run` and
# `add-service` need plane_address, the URL of the plane the runner connects to.
{}
";

/// The runner's Ed25519 key, PKCS#8 in PEM, mode 0600, at the top of the runner directory.
pub const KEY_FILE: &str = "key.ed25519";

/// The plane's pinned CA certificate, in PEM, at the top of the runner directory.
pub const CA_FILE: &str = "ca.pem";

/// The machine's capability probe definitions, at the top of the runner directory: `*.yaml`
/// files that replace the built-in definitions by id ([`crate::probe::machine`]).
pub const PROBES_DIR: &str = "probes";

/// The daemon's run directory, at the top of the runner directory: mode 0700, holding the job
/// tools socket [`TOOLS_SOCKET`] and the job records `run/jobs/`.
pub const RUN_DIR: &str = "run";

/// The job tools socket, relative to the runner directory.
pub const TOOLS_SOCKET: &str = "run/tools.sock";

/// The longest path, in bytes, a Unix socket can be bound at on every supported host: macOS's
/// `sun_path` holds 104 bytes with the terminating NUL.
pub const MAX_SOCKET_PATH: usize = 103;

/// The start of a service file name and of a launchd `Label`.
const SERVICE_PREFIX: &str = "mintswarm-runner-";

/// How many hexadecimal digits of the directory's hash a service name carries.
const SERVICE_HASH_DIGITS: usize = 12;

/// The systemd unit template.
const UNIT_TEMPLATE: &str = include_str!("../../../packaging/systemd/mintswarm-runner.service");

/// The launchd plist template.
const PLIST_TEMPLATE: &str = include_str!("../../../packaging/launchd/mintswarm-runner.plist");

/// What went wrong with a runner directory.
#[derive(Debug, thiserror::Error)]
pub enum RunnerDirError {
    /// `join` in a directory that holds `runner.yaml` already.
    #[error("this directory is a runner directory already: it holds {RUNNER_YAML}")]
    AlreadyJoined,
    /// `join` in a directory that holds entries a runner does not own, by name, sorted.
    #[error("this directory holds files that are not a runner's: {}", names(.0))]
    ForeignFiles(Vec<PathBuf>),
    /// `run` or `add-service` in a directory without `runner.yaml`.
    #[error(
        "this directory is not a runner directory: it has no {RUNNER_YAML}; run `mintswarm-runner join` first"
    )]
    NotJoined,
    /// `runner.yaml` is not a valid runner config.
    #[error("{RUNNER_YAML}: {0}")]
    Config(mintswarm_config::Error),
    /// `run` or `add-service` in a directory whose `runner.yaml` has no `plane_address`.
    #[error(
        "{RUNNER_YAML} has no {key}: the runner needs the URL of the plane it connects to",
        key = RunnerConfig::PLANE_ADDRESS
    )]
    NoPlaneAddress,
    /// `runner.yaml`'s `plane_address` is one this build cannot connect to.
    #[error("{RUNNER_YAML}: {key} {address}: {reason}", key = RunnerConfig::PLANE_ADDRESS)]
    PlaneAddress {
        /// The address as written.
        address: String,
        /// Why the runner cannot connect to it.
        reason: &'static str,
    },
    /// The job tools socket's path is longer than [`MAX_SOCKET_PATH`] bytes.
    #[error(
        "the job tools socket path {} is {} bytes, over the {MAX_SOCKET_PATH} a Unix socket can \
         be bound at; move the runner directory to a shorter path",
        .0.display(),
        .0.as_os_str().len()
    )]
    SocketPathTooLong(PathBuf),
    /// `run` is not a directory: a symbolic link or another kind of file.
    #[error("{} is not a directory; remove it and start the runner again", .0.display())]
    RunNotDirectory(PathBuf),
    /// The store refused the directory, for example for its mode or its lock.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The service file is in the runner directory already.
    #[error("{} exists already; remove it to write it again", .0.display())]
    ServiceExists(PathBuf),
    /// A path a service file cannot hold: not UTF-8, with a control character, for the unit's
    /// `WorkingDirectory=` starting or ending with whitespace or ending with `\`, or for the
    /// unit's program holding `$`.
    #[error("{} cannot be written into a service file", .0.display())]
    UnrenderablePath(PathBuf),
    /// A file operation failed. The text is `context` alone; the underlying error is only the
    /// `source()`.
    #[error("{context}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
}

/// `names`, comma-separated, for [`RunnerDirError::ForeignFiles`].
fn names(names: &[PathBuf]) -> String {
    names
        .iter()
        .map(|name| name.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Map an IO error to [`RunnerDirError::Io`] with `what` and `path` as the context.
fn io(path: &Path, what: &str) -> impl FnOnce(std::io::Error) -> RunnerDirError {
    let context = format!("{what} {}", path.display());
    move |source| RunnerDirError::Io { context, source }
}

/// The kind of service file the host's init system loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceKind {
    /// A systemd user unit, `.service`.
    Systemd,
    /// A launchd agent, `.plist`.
    Launchd,
}

impl ServiceKind {
    /// The kind for this host: launchd on macOS, systemd on every other host.
    pub fn host() -> ServiceKind {
        if cfg!(target_os = "macos") {
            ServiceKind::Launchd
        } else {
            ServiceKind::Systemd
        }
    }

    /// The file name extension, without the dot.
    fn extension(self) -> &'static str {
        match self {
            ServiceKind::Systemd => "service",
            ServiceKind::Launchd => "plist",
        }
    }
}

/// Whether a runner owns the top-level entry `name`: one of the store's entries, one of the
/// corpus's, `runner.yaml`, the runner's key `key.ed25519`, the plane's CA `ca.pem`, the machine's probe definitions `probes/`, the run directory `run/`
/// (with the job tools socket `run/tools.sock` and the job records `run/jobs/`), or a service
/// file `mintswarm-runner-<12 hex digits>.service` or `.plist`.
pub fn is_owned(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    name == RUNNER_YAML
        || name == KEY_FILE
        || name == CA_FILE
        || name == RUN_DIR
        || name == PROBES_DIR
        || store::owned_entries().any(|owned| owned == name)
        || corpus::OWNED_ENTRIES.contains(&name)
        || is_service(name)
}

/// Whether `name` is a service file name that [`add_service`] writes.
fn is_service(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    let Some(hash) = stem.strip_prefix(SERVICE_PREFIX) else {
        return false;
    };
    [ServiceKind::Systemd, ServiceKind::Launchd]
        .iter()
        .any(|kind| kind.extension() == extension)
        && hash.len() == SERVICE_HASH_DIGITS
        && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Make `dir` a runner directory: `mintswarm-runner join`.
///
/// It fails as [`check_claim`] does, without changing anything. Otherwise it sets `dir` to mode
/// 0700, opens and closes the store there, and writes a `runner.yaml` with every key at its
/// default.
pub fn claim(dir: &Path) -> Result<(), RunnerDirError> {
    check_claim(dir)?;
    prepare(dir)?;
    create_runner_yaml(dir, RUNNER_YAML_TEXT)
}

/// What a plane's `Register` gave a runner, which [`claim_joined`] writes.
pub struct Joined<'a> {
    /// The runner's Ed25519 key, PKCS#8 in PEM.
    pub key_pem: &'a str,
    /// The plane's pinned CA certificate in PEM, when one was pinned.
    pub ca_pem: Option<&'a str>,
    /// The URL of the plane.
    pub plane_address: &'a str,
    /// The runner id the plane answered.
    pub runner_id: &'a str,
    /// The audience the plane answered.
    pub audience: &'a str,
}

/// Make `dir` the runner directory of a runner a plane has registered: `mintswarm-runner join`
/// with a connection string, after `Register` succeeded.
///
/// It fails as [`check_claim`] does, without changing anything. Otherwise it sets `dir` to mode
/// 0700, opens and closes the store there, and writes [`KEY_FILE`] with mode 0600, then
/// [`CA_FILE`] when a CA was pinned (removing a leftover one when none was), then a
/// `runner.yaml` with `plane_address`, `runner_id` and `audience`. A leftover key from a join
/// that failed later is overwritten. `runner.yaml` is written last, so its presence still marks
/// a joined directory.
pub fn claim_joined(dir: &Path, joined: &Joined<'_>) -> Result<(), RunnerDirError> {
    check_claim(dir)?;
    prepare(dir)?;
    let key = dir.join(KEY_FILE);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&key)
        .map_err(io(&key, "cannot create"))?;
    std::fs::set_permissions(&key, Permissions::from_mode(0o600))
        .map_err(io(&key, "cannot set the mode of"))?;
    file.write_all(joined.key_pem.as_bytes())
        .map_err(io(&key, "cannot write"))?;
    let ca = dir.join(CA_FILE);
    match joined.ca_pem {
        Some(pem) => std::fs::write(&ca, pem).map_err(io(&ca, "cannot write"))?,
        None => match std::fs::remove_file(&ca) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(io(&ca, "cannot remove")(err)),
        },
    }
    let text = format!(
        "# The mintswarm runner config of this runner directory, written by\n\
         # `mintswarm-runner join`. plane_address, runner_id and audience name the plane\n\
         # and what its Register answered; every other key is optional and takes its default.\n\
         {}: {}\n{}: {}\n{}: {}\n",
        RunnerConfig::PLANE_ADDRESS,
        yaml_scalar(joined.plane_address),
        RunnerConfig::RUNNER_ID,
        yaml_scalar(joined.runner_id),
        RunnerConfig::AUDIENCE,
        yaml_scalar(joined.audience),
    );
    create_runner_yaml(dir, &text)
}

/// `text` as a double-quoted YAML scalar: its JSON string form, which YAML reads alike.
fn yaml_scalar(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// Check that `dir` can be made a runner directory, changing nothing.
///
/// It fails with [`RunnerDirError::AlreadyJoined`] when `dir` holds `runner.yaml`, and with
/// [`RunnerDirError::ForeignFiles`] when it holds an entry a runner does not own.
pub fn check_claim(dir: &Path) -> Result<(), RunnerDirError> {
    let entries = std::fs::read_dir(dir).map_err(io(dir, "cannot list"))?;
    let mut foreign = Vec::new();
    for entry in entries {
        let name = entry.map_err(io(dir, "cannot list"))?.file_name();
        if name == RUNNER_YAML {
            return Err(RunnerDirError::AlreadyJoined);
        }
        if !is_owned(&name) {
            foreign.push(PathBuf::from(name));
        }
    }
    if !foreign.is_empty() {
        foreign.sort();
        return Err(RunnerDirError::ForeignFiles(foreign));
    }
    Ok(())
}

/// Set `dir` to mode 0700 and open and close the store there.
fn prepare(dir: &Path) -> Result<(), RunnerDirError> {
    std::fs::set_permissions(dir, Permissions::from_mode(0o700))
        .map_err(io(dir, "cannot set the mode of"))?;
    drop(Store::open(dir, SystemClock, OutboxMode::Suppressed)?);
    Ok(())
}

/// Create `dir`'s `runner.yaml` with `text`; one that exists is left as it is.
fn create_runner_yaml(dir: &Path, text: &str) -> Result<(), RunnerDirError> {
    let path = dir.join(RUNNER_YAML);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(io(&path, "cannot create"))?;
    file.write_all(text.as_bytes())
        .map_err(io(&path, "cannot write"))
}

/// The config in `dir`'s `runner.yaml`, or [`RunnerDirError::NotJoined`] when it has none.
///
/// It only reads `runner.yaml`: it takes no lock and needs no store, so it works while a daemon
/// or a corpus sync holds the directory.
pub fn read_config(dir: &Path) -> Result<RunnerConfig, RunnerDirError> {
    let path = dir.join(RUNNER_YAML);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(RunnerDirError::NotJoined);
        }
        Err(err) => return Err(io(&path, "cannot read")(err)),
    };
    load_runner_config(&text).map_err(RunnerDirError::Config)
}

/// Check that the runner in `dir` can start with `config`, without touching anything:
///
/// 1. `plane_address` is set, or [`RunnerDirError::NoPlaneAddress`];
/// 2. it is not an `https` address, as `run` does not connect over TLS yet, or
///    [`RunnerDirError::PlaneAddress`];
/// 3. a plain `http` address names a loopback host, so that no token crosses the network
///    unencrypted, or [`RunnerDirError::PlaneAddress`];
/// 4. the job tools socket's absolute path, [`TOOLS_SOCKET`] under `dir`, is at most
///    [`MAX_SOCKET_PATH`] bytes, or [`RunnerDirError::SocketPathTooLong`].
pub fn check_start(dir: &Path, config: &RunnerConfig) -> Result<(), RunnerDirError> {
    let address = config
        .plane_address()
        .ok_or(RunnerDirError::NoPlaneAddress)?;
    let refused = |reason| RunnerDirError::PlaneAddress {
        address: address.to_owned(),
        reason,
    };
    if address.starts_with("https://") {
        return Err(refused(
            "`run` does not connect over TLS yet, only over plain http to a loopback host",
        ));
    }
    let uri: tonic::codegen::http::Uri =
        address.parse().map_err(|_| refused("is not a valid URL"))?;
    if !uri.host().is_some_and(is_loopback) {
        return Err(refused(
            "plain http is allowed only to a loopback host, so tokens never cross the network \
             unencrypted",
        ));
    }
    let dir = std::path::absolute(dir).map_err(io(dir, "cannot resolve"))?;
    let socket = dir.join(TOOLS_SOCKET);
    if socket.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(RunnerDirError::SocketPathTooLong(socket));
    }
    Ok(())
}

/// Whether the URL host `host` is a loopback host: `localhost`, or a loopback IP address, an
/// IPv6 one in brackets.
pub(crate) fn is_loopback(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Open the runner directory `dir` to run in it: `mintswarm-runner run`.
///
/// It fails with [`RunnerDirError::NotJoined`] before touching anything when `dir` has no
/// `runner.yaml`, with [`RunnerDirError::Config`] when that is not a valid runner config, and
/// with the errors of [`check_start`] when the runner cannot start with it. It then opens the
/// store, which refuses a directory of another mode than 0700 and one whose lock another runner
/// holds; the lock is held while the returned [`Store`] lives. Last, it makes the run directory
/// [`RUN_DIR`] a directory of mode 0700, refusing a symbolic link or another kind of file there
/// with [`RunnerDirError::RunNotDirectory`]. The outbox stays suppressed, as the daemon uploads
/// no events yet.
pub fn open(dir: &Path) -> Result<(RunnerConfig, Store), RunnerDirError> {
    let config = read_config(dir)?;
    check_start(dir, &config)?;
    let store = Store::open(dir, SystemClock, OutboxMode::Suppressed)?;
    make_run_dir(dir)?;
    Ok((config, store))
}

/// Make `dir`'s run directory a directory of mode 0700: create it when it is missing and set the
/// mode of one that exists. A symbolic link or another kind of file there is refused, and left
/// as it is.
fn make_run_dir(dir: &Path) -> Result<(), RunnerDirError> {
    let run = dir.join(RUN_DIR);
    match std::fs::symlink_metadata(&run) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => return Err(RunnerDirError::RunNotDirectory(run)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&run)
                .map_err(io(&run, "cannot create"))?;
        }
        Err(err) => return Err(io(&run, "cannot read")(err)),
    }
    std::fs::set_permissions(&run, Permissions::from_mode(0o700))
        .map_err(io(&run, "cannot set the mode of"))
}

/// Check that `dir` is a runner directory that [`open`] would open, without taking its lock or
/// changing anything: a runner may be running in it.
pub fn check_service_dir(dir: &Path) -> Result<RunnerConfig, RunnerDirError> {
    let config = read_config(dir)?;
    check_start(dir, &config)?;
    store::check_root(dir)?;
    Ok(config)
}

/// The service name of the absolute runner directory `dir`: `mintswarm-runner-` and the first
/// 12 hexadecimal digits of the sha256 of its bytes. It names the unit file, the plist file and
/// the plist's `Label`.
pub fn service_name(dir: &Path) -> String {
    let digest = Sha256::digest(dir.as_os_str().as_bytes());
    let mut name = String::from(SERVICE_PREFIX);
    for byte in digest.iter().take(SERVICE_HASH_DIGITS / 2) {
        name.push_str(&format!("{byte:02x}"));
    }
    name
}

/// `template` with each `{{name}}` token replaced by the value of `name` in `values`, in one
/// pass: an inserted value is never scanned again. A token of another name stays as it is.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let value = after.find("}}").and_then(|end| {
            values
                .iter()
                .find(|(name, _)| *name == &after[..end])
                .map(|(_, value)| (end, *value))
        });
        match value {
            Some((end, value)) => {
                out.push_str(value);
                rest = &after[end + 2..];
            }
            None => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `path` as UTF-8 text without control characters, or [`RunnerDirError::UnrenderablePath`].
fn renderable(path: &Path) -> Result<&str, RunnerDirError> {
    path.to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or_else(|| RunnerDirError::UnrenderablePath(path.to_path_buf()))
}

/// The systemd unit that runs `binary run` in the runner directory `dir`, both absolute.
///
/// `%` starts a specifier everywhere in a unit, so it is written `%%`. `ExecStart=` quotes the
/// binary in `"`, inside which `\` and `"` are escaped with `\`. A binary path holding `$` is
/// refused with [`RunnerDirError::UnrenderablePath`]: systemd expands variables in the
/// arguments but not in the program path, so neither `$` nor `$$` reaches the program path
/// intact. `WorkingDirectory=` takes the path unquoted: systemd strips leading and trailing
/// whitespace from a value and a trailing `\` continues the line, so a directory that starts or
/// ends with whitespace, or ends with `\`, is refused too, and so is a path that is not UTF-8 or
/// holds a control character.
pub fn render_unit(dir: &Path, binary: &Path) -> Result<String, RunnerDirError> {
    let directory = renderable(dir)?;
    if directory.starts_with(char::is_whitespace)
        || directory.ends_with(char::is_whitespace)
        || directory.ends_with('\\')
    {
        return Err(RunnerDirError::UnrenderablePath(dir.to_path_buf()));
    }
    let program = renderable(binary)?;
    if program.contains('$') {
        return Err(RunnerDirError::UnrenderablePath(binary.to_path_buf()));
    }
    let mut exec_start = String::from("\"");
    for c in program.chars() {
        match c {
            '\\' | '"' => {
                exec_start.push('\\');
                exec_start.push(c);
            }
            '%' => exec_start.push_str("%%"),
            c => exec_start.push(c),
        }
    }
    exec_start.push_str("\" run");
    let label = service_name(dir);
    Ok(fill(
        UNIT_TEMPLATE,
        &[
            ("label", &label),
            ("working_directory", &directory.replace('%', "%%")),
            ("exec_start", &exec_start),
        ],
    ))
}

/// `text` with the XML special characters written as entities.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The launchd plist that runs `binary run` in the runner directory `dir`, both absolute, with
/// the XML special characters as entities. A path that is not UTF-8 or holds a control
/// character is refused with [`RunnerDirError::UnrenderablePath`].
pub fn render_plist(dir: &Path, binary: &Path) -> Result<String, RunnerDirError> {
    let directory = xml_escape(renderable(dir)?);
    let program = xml_escape(renderable(binary)?);
    let label = service_name(dir);
    Ok(fill(
        PLIST_TEMPLATE,
        &[
            ("label", &label),
            ("working_directory", &directory),
            ("program", &program),
        ],
    ))
}

/// `text` in single quotes for a POSIX shell, each `'` written `'\''`.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The commands that load the service file `file` named `name`, as `add-service` prints them.
///
/// For launchd the plist is copied into `~/Library/LaunchAgents`, where a new login session
/// finds it, and the copy is bootstrapped. Whenever the file is written again the loaded agent
/// is booted out first, as a second bootstrap of a loaded label fails, and the copy and the
/// bootstrap are repeated. For systemd the unit is linked and enabled, with a note that a user unit stops
/// at logout unless lingering is on.
pub fn instructions(kind: ServiceKind, file: &Path, name: &str) -> String {
    let file = shell_quote(&file.to_string_lossy());
    let refresh =
        "If the binary moves, remove the file and run `mintswarm-runner add-service` again";
    match kind {
        ServiceKind::Systemd => format!(
            "To start the runner now and at every login:\n\
             \x20 systemctl --user link {file}\n\
             \x20 systemctl --user enable --now {name}\n\
             A user unit stops when you log out unless lingering is on: \
             loginctl enable-linger\n\
             {refresh}, then run systemctl --user daemon-reload and restart {name}.\n"
        ),
        ServiceKind::Launchd => {
            let agent = format!("~/Library/LaunchAgents/{name}.plist");
            let copy = format!("cp {file} {agent}");
            let bootstrap = format!("launchctl bootstrap gui/$(id -u) {agent}");
            format!(
                "To start the runner now and at every login:\n\
                 \x20 {copy}\n\
                 \x20 {bootstrap}\n\
                 launchd reads the copy. {refresh}; after `mintswarm-runner add-service` is run \
                 again, boot the loaded agent out, then repeat the cp and the bootstrap:\n\
                 \x20 launchctl bootout gui/$(id -u)/{name}\n\
                 \x20 {copy}\n\
                 \x20 {bootstrap}\n"
            )
        }
    }
}

/// Write the service file of the runner directory `dir` for `kind`, running `binary run`:
/// `mintswarm-runner add-service`. Both paths are made absolute first.
///
/// It refuses a directory that [`open`] would refuse, apart from the lock, and a service file
/// that is there already, which it leaves as it is. It writes only into `dir`, and returns the
/// file's path and the [`instructions`] that load it.
pub fn add_service(
    dir: &Path,
    binary: &Path,
    kind: ServiceKind,
) -> Result<(PathBuf, String), RunnerDirError> {
    let dir = std::path::absolute(dir).map_err(io(dir, "cannot resolve"))?;
    let binary = std::path::absolute(binary).map_err(io(binary, "cannot resolve"))?;
    check_service_dir(&dir)?;
    let text = match kind {
        ServiceKind::Systemd => render_unit(&dir, &binary)?,
        ServiceKind::Launchd => render_plist(&dir, &binary)?,
    };
    let name = service_name(&dir);
    let path = dir.join(format!("{name}.{}", kind.extension()));
    let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(RunnerDirError::ServiceExists(path));
        }
        Err(err) => return Err(io(&path, "cannot create")(err)),
    };
    file.write_all(text.as_bytes())
        .map_err(io(&path, "cannot write"))?;
    let instructions = instructions(kind, &path, &name);
    Ok((path, instructions))
}
