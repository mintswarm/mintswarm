//! The container backend: `docker` or `podman` runs an image it already holds, never pulling,
//! with the data on a tmpfs, a random password, and the port on loopback assigned by the
//! runtime.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::watchdog::{Cleanup, Watchdog};
use super::{PgHarnessError, Started, command};

/// The label every harness container carries, so that leaked ones can be found.
const LABEL: &str = "mintswarm.pg-tests=1";
/// The image's variable for the superuser's password, passed through the environment of the
/// runtime's client so that it never appears in a command line.
const PASSWORD_VAR: &str = "POSTGRES_PASSWORD";

/// A started container, for checking that it is still running.
#[derive(Debug, Clone)]
pub(crate) struct Container {
    /// The `docker` or `podman` executable.
    pub(crate) runtime: PathBuf,
    /// The name the harness gave it.
    pub(crate) name: String,
    /// The id the runtime printed for it.
    pub(crate) id: String,
}

impl Container {
    /// Returns [`PgHarnessError::ContainerExited`] with the container's logs once it is no
    /// longer running. Only whether `ps` prints anything is looked at. `ps` and `logs` each get
    /// `limit`.
    pub(crate) fn ensure_running(&self, limit: Duration) -> Result<(), PgHarnessError> {
        let filter = format!("id={}", self.id);
        let ps = checked(
            "ps",
            Command::new(&self.runtime).args(["ps", "-q", "--filter", &filter]),
            limit,
        )?;
        if !ps.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        Err(PgHarnessError::ContainerExited {
            logs: self.logs(limit),
        })
    }

    /// What the container wrote, or why its logs could not be read.
    fn logs(&self, limit: Duration) -> String {
        match output(
            "logs",
            Command::new(&self.runtime).args(["logs", &self.name]),
            limit,
        ) {
            Ok(logs) => combined(&logs),
            Err(err) => err.to_string(),
        }
    }

    /// The loopback port the runtime assigned to the server.
    fn port(&self, limit: Duration) -> Result<u16, PgHarnessError> {
        let port = checked(
            "port",
            Command::new(&self.runtime).args(["port", &self.name, "5432/tcp"]),
            limit,
        )?;
        parse_port(&String::from_utf8_lossy(&port.stdout))
            .ok_or_else(|| failed(&self.runtime, &port))
    }
}

/// Starts a container of `image` with `runtime`, giving each of the runtime's commands `limit`.
pub(crate) fn start(
    runtime: &Path,
    image: &str,
    limit: Duration,
) -> Result<Started, PgHarnessError> {
    check_image(runtime, image, limit)?;
    let password = password()?;
    let (container, watchdog) = launch(runtime, image, &password, limit)?;
    let port = container.port(limit)?;

    let mut config = tokio_postgres::Config::new();
    config
        .host("127.0.0.1")
        .port(port)
        .user("postgres")
        .password(password)
        .dbname("postgres");
    Ok(Started {
        config,
        dir: None,
        server: None,
        container: Some(container),
        watchdog,
    })
}

/// Returns [`PgHarnessError::ImageMissing`] unless `runtime` holds `image`.
fn check_image(runtime: &Path, image: &str, limit: Duration) -> Result<(), PgHarnessError> {
    let inspect = output(
        "image inspect",
        Command::new(runtime).args(["image", "inspect", image]),
        limit,
    )?;
    if inspect.status.success() {
        return Ok(());
    }
    Err(PgHarnessError::ImageMissing {
        image: image.to_owned(),
        output: combined(&inspect),
    })
}

/// Runs a container of `image`, with the watchdog that removes it.
fn launch(
    runtime: &Path,
    image: &str,
    password: &str,
    limit: Duration,
) -> Result<(Container, Watchdog), PgHarnessError> {
    let name = container_name();
    // Started and armed with the name first, so that a container is never left without one.
    let mut watchdog = Watchdog::spawn(Cleanup::Container {
        runtime: runtime.to_owned(),
    })?;
    watchdog.arm(&name)?;
    let run = checked(
        "run",
        Command::new(runtime)
            .args(run_args(image, &name))
            .env(PASSWORD_VAR, password),
        limit,
    )?;
    let id = String::from_utf8_lossy(&run.stdout).trim().to_owned();
    if id.is_empty() || id.contains(char::is_whitespace) {
        return Err(failed(runtime, &run));
    }
    let container = Container {
        runtime: runtime.to_owned(),
        name,
        id,
    };
    Ok((container, watchdog))
}

/// The arguments of `<runtime> run`: detached, named, never pulled, data on a tmpfs, the
/// password from the client's environment, loopback only, and durability off. The container
/// is not run with `--rm`, so that its logs outlive it; the watchdog removes it.
fn run_args(image: &str, name: &str) -> Vec<String> {
    [
        "run",
        "-d",
        "--name",
        name,
        "--pull=never",
        "--label",
        LABEL,
        "--tmpfs",
        "/var/lib/postgresql/data",
        "-e",
        PASSWORD_VAR,
        "-p",
        "127.0.0.1::5432",
        image,
        "-c",
        "fsync=off",
        "-c",
        "synchronous_commit=off",
        "-c",
        "full_page_writes=off",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// A container name unique to this process and moment.
fn container_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("msw-pg-{}-{nanos}", std::process::id())
}

/// A random password for one instance, from `/dev/urandom`, hex-encoded.
fn password() -> Result<String, PgHarnessError> {
    let mut bytes = [0_u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // Writing to a `String` cannot fail.
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

/// Reads the host port from the `127.0.0.1:<port>` line of `<runtime> port` output.
fn parse_port(text: &str) -> Option<u16> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix("127.0.0.1:")?.parse().ok())
}

/// Runs `command`, a runtime's `subcommand`, and returns its output. At the limit the error names
/// `<runtime> <subcommand>`.
fn output(
    subcommand: &str,
    command: &mut Command,
    limit: Duration,
) -> Result<Output, PgHarnessError> {
    let runtime = Path::new(command.get_program());
    let runtime = runtime.file_name().unwrap_or(runtime.as_os_str());
    let step = format!("{} {subcommand}", runtime.display());
    command::output(&step, command, limit)
}

/// Runs `command` as [`output`] does and returns its output when it succeeds.
fn checked(
    subcommand: &str,
    command: &mut Command,
    limit: Duration,
) -> Result<Output, PgHarnessError> {
    let output = output(subcommand, command, limit)?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(failed(Path::new(command.get_program()), &output))
    }
}

/// Standard output followed by standard error, as text.
fn combined(output: &Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    text
}

fn failed(runtime: &Path, output: &Output) -> PgHarnessError {
    PgHarnessError::CommandFailed {
        program: runtime.display().to_string(),
        status: output.status,
        output: combined(output),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// A runtime that never answers, except to `rm`: it records that call beside itself and
    /// prints the container's name, as `docker` does.
    const SILENT_RUNTIME: &str = r#"case $1 in
rm) echo "$@" >>"$0.calls"; echo "$3" ;;
*) exec sleep 60 ;;
esac"#;
    const SHORT: Duration = Duration::from_millis(200);

    /// The step `result` gave up on.
    fn gave_up_on<T: std::fmt::Debug>(result: Result<T, PgHarnessError>) -> String {
        match result {
            Err(PgHarnessError::TimedOut { step, .. }) => step,
            other => panic!("not timed out: {other:?}"),
        }
    }

    #[test]
    fn every_silent_runtime_command_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let container = Container {
            runtime: command::fake(dir.path(), "docker", SILENT_RUNTIME),
            name: "msw-pg-1-2".to_owned(),
            id: "1".to_owned(),
        };
        let inspect = check_image(&container.runtime, "postgres:17", SHORT);
        assert_eq!(gave_up_on(inspect), "docker image inspect");
        assert_eq!(gave_up_on(container.port(SHORT)), "docker port");
        assert_eq!(gave_up_on(container.ensure_running(SHORT)), "docker ps");
        assert_eq!(
            container.logs(SHORT),
            "gave up after 200ms waiting for docker logs"
        );
    }

    #[test]
    fn the_container_of_a_killed_run_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = command::fake(dir.path(), "docker", SILENT_RUNTIME);
        let run = launch(&runtime, "postgres:17", "secret", SHORT);
        assert_eq!(gave_up_on(run), "docker run");

        let calls = dir.path().join("docker.calls");
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let calls = std::fs::read_to_string(&calls).unwrap_or_default();
            if calls.starts_with("rm -f msw-pg-") && calls.ends_with('\n') {
                break;
            }
            assert!(Instant::now() < deadline, "no removal in: {calls:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn run_never_pulls() {
        let args = run_args("postgres:17", "msw-pg-1-2");
        assert!(args.iter().any(|arg| arg == "--pull=never"));
        assert!(!args.iter().any(|arg| arg == "pull"));
        assert_eq!(args[0], "run");
    }

    #[test]
    fn run_turns_durability_off() {
        let args = run_args("postgres:17", "msw-pg-1-2").join(" ");
        assert!(args.contains("-c fsync=off"));
        assert!(args.contains("-c synchronous_commit=off"));
        assert!(args.contains("-c full_page_writes=off"));
    }

    #[test]
    fn run_is_named_and_keeps_the_password_off_the_command_line() {
        let args = run_args("postgres:17", "msw-pg-1-2");
        assert!(args.windows(2).any(|pair| pair == ["--name", "msw-pg-1-2"]));
        assert!(args.windows(2).any(|pair| pair == ["-e", PASSWORD_VAR]));
        assert!(!args.iter().any(|arg| arg.contains("trust")));
        assert!(
            !args
                .iter()
                .any(|arg| arg.starts_with(&format!("{PASSWORD_VAR}=")))
        );
    }

    #[test]
    fn passwords_differ() {
        let first = password().unwrap();
        let second = password().unwrap();
        assert_eq!(first.len(), 32);
        assert_ne!(first, second);
    }

    #[test]
    fn port_is_read_from_the_loopback_mapping() {
        assert_eq!(parse_port("127.0.0.1:49153\n"), Some(49153));
        assert_eq!(parse_port("[::1]:5000\n127.0.0.1:5001\n"), Some(5001));
        assert_eq!(parse_port("[::1]:5000\n"), None);
        assert_eq!(parse_port(""), None);
    }
}
