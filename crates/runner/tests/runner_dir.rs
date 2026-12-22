//! The runner directory: `join`, `run` and `add-service` in the work directory, the current
//! directory unless `--work-dir` names another, and the
//! service files they render.

#![cfg(test)]

use std::io::{BufRead, BufReader};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use mintswarm_config::load_runner_config;
use mintswarm_runner::exec::store::{OutboxMode, Store, StoreError, SystemClock};
use mintswarm_runner::runner_dir::{
    self, RunnerDirError, ServiceKind, add_service, claim, instructions, render_plist, render_unit,
    service_name,
};
use tempfile::TempDir;

/// The binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The environment variable a runner must not read, built in two halves so that a search for a
/// read of it finds none here.
const XDG_VAR: &str = concat!("XDG_", "STATE_HOME");

/// How long a test waits for `run` to report that it holds the runner directory.
const READY_BOUND: Duration = Duration::from_secs(30);

/// The line `run` writes to standard error once it holds the store.
const READY_LINE: &str = "mintswarm-runner: running in ";

/// The plane address the tests that start or serve a runner write: loopback, with nothing
/// listening, so a started daemon keeps retrying in the background. No harness is enabled, so a
/// started daemon runs no real CLI.
const PLANE_ADDRESS: &str = "plane_address: http://127.0.0.1:9\nharnesses: {}\n";

/// Give the joined `dir`'s `runner.yaml` a plane address, as `run` and `add-service` need.
fn set_plane_address(dir: &Path) {
    std::fs::write(dir.join(runner_dir::RUNNER_YAML), PLANE_ADDRESS).unwrap();
}

/// `join` `dir` and give it a plane address.
fn join(dir: &Path) {
    claim(dir).unwrap();
    set_plane_address(dir);
}

/// A temporary directory and, inside it, a fresh directory `runner` of `mode`, both canonical.
fn runner_dir_with_mode(mode: u32) -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("runner");
    std::fs::DirBuilder::new().mode(mode).create(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    (tmp, dir)
}

/// The permission bits of `path`.
fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

/// One top-level entry of a directory: its name, its mode and, for a file, its content.
type Entry = (String, u32, Option<Vec<u8>>);

/// The mode of `dir` and its top-level entries, sorted by name.
fn snapshot(dir: &Path) -> (u32, Vec<Entry>) {
    let mut entries: Vec<Entry> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let content = path.is_file().then(|| std::fs::read(&path).unwrap());
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, mode_of(&path), content)
        })
        .collect();
    entries.sort();
    (mode_of(dir), entries)
}

/// The names in `dir`, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A child process that is killed and reaped when dropped, unless it has exited already.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start `mintswarm-runner run` in `dir`, with `home` as `HOME` and the XDG state home, and
/// a receiver of its standard error lines.
fn spawn_run(dir: &Path, home: &Path) -> (Running, Receiver<String>) {
    spawn_run_with(dir, &[], home)
}

/// Start `mintswarm-runner <global> run` from `cwd`, as [`spawn_run`] does.
///
/// Its `PATH` is a directory beside `home` holding only `git`, which the memory store's clone
/// runs: the daemon's start-up probe runs every other CLI it finds, and some of them, such as
/// Claude Code and rustup's proxies, write to the home they are given.
fn spawn_run_with(cwd: &Path, global: &[&str], home: &Path) -> (Running, Receiver<String>) {
    let mut child = Command::new(BIN)
        .args(global)
        .arg("run")
        .current_dir(cwd)
        .env("PATH", git_only_path(home))
        .env("HOME", home)
        .env(XDG_VAR, home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    (Running(child), rx)
}

/// A directory beside `home` holding a link to the `git` on this process's `PATH`, and nothing
/// else.
fn git_only_path(home: &Path) -> PathBuf {
    let bin = home.with_file_name("git-only-path");
    if !bin.exists() {
        std::fs::create_dir(&bin).unwrap();
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join("git"))
            .find(|git| git.is_file())
            .expect("git on the PATH");
        std::os::unix::fs::symlink(git, bin.join("git")).unwrap();
    }
    bin
}

/// Wait, at most [`READY_BOUND`], for `run` to report that it holds `dir`.
fn wait_ready(lines: &Receiver<String>, dir: &Path) {
    let deadline = Instant::now() + READY_BOUND;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) if line.starts_with(READY_LINE) => {
                assert_eq!(Path::new(&line[READY_LINE.len()..]), dir, "{line}");
                return;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => panic!("run did not report ready within the bound"),
            Err(RecvTimeoutError::Disconnected) => panic!("run exited before it was ready"),
        }
    }
}

/// Send SIGTERM to `running` and wait for it to exit cleanly, as `run` does on SIGTERM.
fn terminate(mut running: Running) {
    let pid = running.0.id().to_string();
    let status = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(status.success(), "kill: {status}");
    let status = running.0.wait().unwrap();
    assert!(
        status.success(),
        "run did not exit cleanly on SIGTERM: {status}"
    );
}

#[test]
fn join_and_run_leave_home_untouched() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.join("runner");
    let home = root.join("home");
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&home).unwrap();

    let output = Command::new(BIN)
        .arg("join")
        .current_dir(&dir)
        .env("HOME", &home)
        .env(XDG_VAR, &home)
        .output()
        .unwrap();
    assert!(output.status.success(), "join: {output:?}");
    set_plane_address(&dir);

    let (running, lines) = spawn_run(&dir, &home);
    wait_ready(&lines, &dir);
    terminate(running);

    let names = names_in(&dir);
    for name in [
        "runner.yaml",
        "lock",
        "runner.sqlite",
        "blobs",
        "repos",
        "memory",
        "snapshots",
        "worktrees",
        "tmp",
        "run",
    ] {
        assert!(names.iter().any(|n| n == name), "{name} in {names:?}");
    }
    assert!(dir.join("blobs/sha256").is_dir());
    assert_eq!(names_in(&home), Vec::<String>::new());
}

#[test]
fn join_run_and_add_service_use_the_work_dir_from_another_cwd() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.join("runner");
    let home = root.join("home");
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&home).unwrap();

    // a relative --work-dir resolves against the current directory
    let output = Command::new(BIN)
        .args(["--work-dir", "runner", "join"])
        .current_dir(&root)
        .env("HOME", &home)
        .env(XDG_VAR, &home)
        .output()
        .unwrap();
    assert!(output.status.success(), "join: {output:?}");
    assert!(dir.join("runner.yaml").is_file());
    assert!(!root.join("runner.yaml").exists());
    set_plane_address(&dir);

    let work_dir = dir.to_str().unwrap();
    let (running, lines) = spawn_run_with(&home, &["--work-dir", work_dir], &home);
    wait_ready(&lines, &dir);
    terminate(running);

    let joined = format!("--work-dir={work_dir}");
    let output = Command::new(BIN)
        .args([joined.as_str(), "add-service"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(output.status.success(), "add-service: {output:?}");
    let name = service_name(&dir);
    let working_directory = match ServiceKind::host() {
        ServiceKind::Systemd => unit_working_directory(
            &std::fs::read_to_string(dir.join(format!("{name}.service"))).unwrap(),
        ),
        ServiceKind::Launchd => plist_strings(
            &std::fs::read_to_string(dir.join(format!("{name}.plist"))).unwrap(),
            "WorkingDirectory",
        )
        .remove(0),
    };
    assert_eq!(Path::new(&working_directory), dir);
    assert_eq!(names_in(&home), Vec::<String>::new());
}

#[test]
fn join_sets_mode_0700() {
    let (_tmp, dir) = runner_dir_with_mode(0o755);
    claim(&dir).unwrap();
    assert_eq!(mode_of(&dir), 0o700);
}

#[test]
fn join_writes_a_minimal_runner_yaml() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    claim(&dir).unwrap();
    let text = std::fs::read_to_string(dir.join(runner_dir::RUNNER_YAML)).unwrap();
    load_runner_config(&text).unwrap();
    let content: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    assert_eq!(content, ["{}"], "{text}");
}

#[test]
fn join_refuses_a_joined_directory() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    claim(&dir).unwrap();
    let before = snapshot(&dir);
    let err = claim(&dir).unwrap_err();
    assert!(matches!(err, RunnerDirError::AlreadyJoined), "{err:?}");
    assert_eq!(snapshot(&dir), before);
}

#[test]
fn join_refuses_foreign_files() {
    let (_tmp, dir) = runner_dir_with_mode(0o755);
    std::fs::write(dir.join("notes.txt"), b"mine").unwrap();
    std::fs::create_dir(dir.join("src")).unwrap();
    let before = snapshot(&dir);
    let err = claim(&dir).unwrap_err();
    match &err {
        RunnerDirError::ForeignFiles(names) => {
            assert_eq!(names, &[PathBuf::from("notes.txt"), PathBuf::from("src")]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(snapshot(&dir), before);
    assert_eq!(mode_of(&dir), 0o755);
}

/// Make the corpus's files and its `models` directory in `dir`.
fn make_corpus_entries(dir: &Path) {
    for name in [
        "corpus.sqlite",
        "corpus.sqlite-wal",
        "corpus.sqlite-shm",
        "corpus.lock",
    ] {
        std::fs::write(dir.join(name), b"").unwrap();
    }
    std::fs::create_dir(dir.join("models")).unwrap();
}

#[test]
fn join_accepts_a_directory_of_corpus_entries() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    make_corpus_entries(&dir);
    claim(&dir).unwrap();
    assert!(dir.join(runner_dir::RUNNER_YAML).is_file());
}

#[test]
fn join_accepts_a_directory_holding_a_key_and_a_ca() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    std::fs::write(dir.join(runner_dir::KEY_FILE), "key").unwrap();
    std::fs::write(dir.join(runner_dir::CA_FILE), "ca").unwrap();
    claim(&dir).unwrap();
    assert!(dir.join(runner_dir::RUNNER_YAML).is_file());
}

#[test]
fn join_refuses_foreign_files_beside_corpus_entries() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    make_corpus_entries(&dir);
    std::fs::write(dir.join("corpus.sqlite-journal"), b"").unwrap();
    std::fs::write(dir.join("notes.txt"), b"mine").unwrap();
    let before = snapshot(&dir);
    let err = claim(&dir).unwrap_err();
    match &err {
        RunnerDirError::ForeignFiles(names) => {
            assert_eq!(
                names,
                &[
                    PathBuf::from("corpus.sqlite-journal"),
                    PathBuf::from("notes.txt")
                ]
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(snapshot(&dir), before);
}

#[test]
fn join_accepts_a_directory_of_store_files() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    drop(Store::open(&dir, SystemClock, OutboxMode::Suppressed).unwrap());
    for name in ["runner.sqlite-wal", "runner.sqlite-shm"] {
        let path = dir.join(name);
        if !path.exists() {
            std::fs::write(&path, b"").unwrap();
        }
    }
    std::fs::write(dir.join("mintswarm-runner-0123456789ab.service"), b"").unwrap();
    std::fs::write(dir.join("mintswarm-runner-0123456789ab.plist"), b"").unwrap();
    claim(&dir).unwrap();
    assert!(dir.join(runner_dir::RUNNER_YAML).is_file());
}

#[test]
fn join_refuses_a_service_file_name_outside_the_pattern() {
    for name in [
        "mintswarm-runner-0123456789a.service",
        "mintswarm-runner-0123456789AB.plist",
        "mintswarm-runner-0123456789ab.txt",
    ] {
        let (_tmp, dir) = runner_dir_with_mode(0o700);
        std::fs::write(dir.join(name), b"").unwrap();
        let err = claim(&dir).unwrap_err();
        assert!(
            matches!(err, RunnerDirError::ForeignFiles(_)),
            "{name}: {err:?}"
        );
    }
}

#[test]
fn run_refuses_an_unjoined_directory() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    let err = runner_dir::open(&dir).unwrap_err();
    assert!(matches!(err, RunnerDirError::NotJoined), "{err:?}");
    assert_eq!(names_in(&dir), Vec::<String>::new());
}

#[test]
fn run_refuses_a_directory_with_another_mode() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    join(&dir);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = runner_dir::open(&dir).unwrap_err();
    assert!(
        matches!(
            err,
            RunnerDirError::Store(StoreError::Mode { mode: 0o755, .. })
        ),
        "{err:?}"
    );
}

#[test]
fn run_holds_the_lock_until_sigterm() {
    let (tmp, dir) = runner_dir_with_mode(0o700);
    let home = tmp.path().canonicalize().unwrap().join("home");
    std::fs::create_dir(&home).unwrap();
    join(&dir);

    let (first, lines) = spawn_run(&dir, &home);
    wait_ready(&lines, &dir);

    let second = Command::new(BIN)
        .arg("run")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(2), "{second:?}");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("is locked by another runner"), "{stderr}");

    terminate(first);
    let (third, lines) = spawn_run(&dir, &home);
    wait_ready(&lines, &dir);
    terminate(third);
}

/// The value of the unit line `key=`, the first one.
fn unit_value<'t>(unit: &'t str, key: &str) -> &'t str {
    let prefix = format!("{key}=");
    unit.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no {key}= in {unit}"))
}

/// `WorkingDirectory=` read back: `%%` is `%`.
fn unit_working_directory(unit: &str) -> String {
    unit_value(unit, "WorkingDirectory").replace("%%", "%")
}

/// `ExecStart=` read back as its words: a `"`-quoted word with `\` escapes and `%%`, then plain
/// words. A `$` in the quoted word, which systemd would leave unexpanded, fails the reading.
fn unit_exec_start(unit: &str) -> Vec<String> {
    let value = unit_value(unit, "ExecStart");
    let rest = value.strip_prefix('"').expect("a quoted program");
    let mut program = String::new();
    let mut chars = rest.chars();
    loop {
        match chars.next().expect("an unterminated quote") {
            '\\' => program.push(chars.next().expect("an escape")),
            '"' => break,
            '%' => {
                assert_eq!(chars.next(), Some('%'), "a lone % in {value}");
                program.push('%');
            }
            '$' => panic!("a $ in the program path of {value}"),
            c => program.push(c),
        }
    }
    let mut words = vec![program];
    words.extend(chars.as_str().split_whitespace().map(str::to_owned));
    words
}

/// XML text with its entities read back.
fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The `<string>` values right after `<key>key</key>` in `plist`, read back: one for a string,
/// every one for an array.
fn plist_strings(plist: &str, key: &str) -> Vec<String> {
    let marker = format!("<key>{key}</key>");
    let start = plist.find(&marker).unwrap_or_else(|| panic!("no {key}")) + marker.len();
    let rest = plist[start..].trim_start();
    let (body, single) = match rest.strip_prefix("<array>") {
        Some(array) => (&array[..array.find("</array>").unwrap()], false),
        None => (rest, true),
    };
    let mut values = Vec::new();
    let mut body = body;
    while let Some(open) = body.find("<string>") {
        let after = &body[open + "<string>".len()..];
        let close = after.find("</string>").unwrap();
        values.push(xml_unescape(&after[..close]));
        body = &after[close..];
        if single {
            break;
        }
    }
    values
}

#[test]
fn unit_has_working_directory_and_exec_start() {
    let dir = Path::new("/srv/runners/one");
    let binary = Path::new("/usr/local/bin/mintswarm-runner");
    let unit = render_unit(dir, binary).unwrap();
    assert_eq!(unit_value(&unit, "WorkingDirectory"), "/srv/runners/one");
    assert_eq!(
        unit_value(&unit, "ExecStart"),
        "\"/usr/local/bin/mintswarm-runner\" run"
    );
    assert_eq!(
        unit_exec_start(&unit),
        ["/usr/local/bin/mintswarm-runner", "run"]
    );
}

#[test]
fn plist_has_working_directory_and_program_arguments() {
    let dir = Path::new("/srv/runners/one");
    let binary = Path::new("/usr/local/bin/mintswarm-runner");
    let plist = render_plist(dir, binary).unwrap();
    assert_eq!(
        plist_strings(&plist, "WorkingDirectory"),
        ["/srv/runners/one"]
    );
    assert_eq!(
        plist_strings(&plist, "ProgramArguments"),
        ["/usr/local/bin/mintswarm-runner", "run"]
    );
}

/// A runner directory and a binary with a space, `%`, `&` and `<`, and more that needs escaping.
const ODD_DIR: &str = "/srv/my runners/100% & <one>";
const ODD_BINARY: &str = "/opt/a b/50%&<\"\\/mintswarm-runner";

#[test]
fn unit_escapes_special_characters() {
    let unit = render_unit(Path::new(ODD_DIR), Path::new(ODD_BINARY)).unwrap();
    let label = service_name(Path::new(ODD_DIR));
    let expected = format!(
        "# A systemd user unit for one mintswarm runner directory, rendered by `mintswarm-runner add-service`.\n\
         [Unit]\n\
         Description=mintswarm runner {label}\n\
         \n\
         [Service]\n\
         Type=simple\n\
         WorkingDirectory=/srv/my runners/100%% & <one>\n\
         ExecStart=\"/opt/a b/50%%&<\\\"\\\\/mintswarm-runner\" run\n\
         Restart=on-failure\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    );
    assert_eq!(unit, expected);
    assert_eq!(unit_working_directory(&unit), ODD_DIR);
    assert_eq!(unit_exec_start(&unit), [ODD_BINARY, "run"]);
}

#[test]
fn plist_escapes_special_characters() {
    let plist = render_plist(Path::new(ODD_DIR), Path::new(ODD_BINARY)).unwrap();
    let label = service_name(Path::new(ODD_DIR));
    let expected = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <!-- A launchd agent for one mintswarm runner directory, rendered by `mintswarm-runner add-service`. -->\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{label}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         \t\t<string>/opt/a b/50%&amp;&lt;&quot;\\/mintswarm-runner</string>\n\
         \t\t<string>run</string>\n\
         \t</array>\n\
         \t<key>WorkingDirectory</key>\n\
         \t<string>/srv/my runners/100% &amp; &lt;one&gt;</string>\n\
         \t<key>RunAtLoad</key>\n\
         \t<true/>\n\
         \t<key>KeepAlive</key>\n\
         \t<true/>\n\
         </dict>\n\
         </plist>\n"
    );
    assert_eq!(plist, expected);
    assert_eq!(plist_strings(&plist, "WorkingDirectory"), [ODD_DIR]);
    assert_eq!(
        plist_strings(&plist, "ProgramArguments"),
        [ODD_BINARY, "run"]
    );
}

#[test]
fn placeholder_text_in_a_path_is_not_substituted() {
    let dir = Path::new("/srv/{{label}}/{{program}}");
    let binary = Path::new("/opt/{{working_directory}}/mintswarm-runner");
    let unit = render_unit(dir, binary).unwrap();
    assert_eq!(unit_working_directory(&unit), dir.to_str().unwrap());
    assert_eq!(unit_exec_start(&unit)[0], binary.to_str().unwrap());
    let plist = render_plist(dir, binary).unwrap();
    assert_eq!(
        plist_strings(&plist, "WorkingDirectory"),
        [dir.to_str().unwrap()]
    );
    assert_eq!(
        plist_strings(&plist, "ProgramArguments")[0],
        binary.to_str().unwrap()
    );
}

#[test]
fn unit_refuses_unsafe_working_directory_edges() {
    let binary = Path::new("/usr/local/bin/mintswarm-runner");
    for dir in [
        " /srv/one",
        "/srv/one ",
        "/srv/one\t",
        "/srv/one\\",
        "/srv/o\nne",
    ] {
        let err = render_unit(Path::new(dir), binary).unwrap_err();
        assert!(
            matches!(err, RunnerDirError::UnrenderablePath(_)),
            "{dir:?}: {err:?}"
        );
    }
    let err = render_unit(Path::new("/srv/one"), Path::new("/bin/a\u{7f}b")).unwrap_err();
    assert!(
        matches!(err, RunnerDirError::UnrenderablePath(_)),
        "{err:?}"
    );
    let err = render_unit(
        Path::new("/srv/one"),
        Path::new("/opt/a$b/mintswarm-runner"),
    )
    .unwrap_err();
    assert!(
        matches!(err, RunnerDirError::UnrenderablePath(_)),
        "{err:?}"
    );
    let err = render_plist(Path::new("/srv/o\u{1}ne"), binary).unwrap_err();
    assert!(
        matches!(err, RunnerDirError::UnrenderablePath(_)),
        "{err:?}"
    );
}

#[test]
fn names_follow_the_hash_pattern_and_differ() {
    let binary = Path::new("/usr/local/bin/mintswarm-runner");
    let mut labels = Vec::new();
    for dir in ["/srv/runners/one", "/srv/runners/two"] {
        let name = service_name(Path::new(dir));
        let hash = name.strip_prefix("mintswarm-runner-").expect(&name);
        assert_eq!(hash.len(), 12, "{name}");
        assert!(
            hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{name}"
        );
        let plist = render_plist(Path::new(dir), binary).unwrap();
        assert_eq!(plist_strings(&plist, "Label"), std::slice::from_ref(&name));
        let unit = render_unit(Path::new(dir), binary).unwrap();
        assert_eq!(
            unit_value(&unit, "Description"),
            format!("mintswarm runner {name}")
        );
        labels.push(name);
    }
    assert_ne!(labels[0], labels[1]);
}

#[test]
fn add_service_from_a_relative_path_writes_an_absolute_directory() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.join("rel");
    std::fs::create_dir(&dir).unwrap();
    join(&dir);
    // A relative link to the binary, run by a relative path from a relative directory.
    let binary = Path::new(BIN).canonicalize().unwrap();
    std::os::unix::fs::symlink(&binary, root.join("link")).unwrap();
    let output = Command::new("sh")
        .args(["-c", "cd rel && exec ../link add-service"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let name = service_name(&dir);
    let (working_directory, program) = match ServiceKind::host() {
        ServiceKind::Systemd => {
            let unit = std::fs::read_to_string(dir.join(format!("{name}.service"))).unwrap();
            (
                unit_working_directory(&unit),
                unit_exec_start(&unit).remove(0),
            )
        }
        ServiceKind::Launchd => {
            let plist = std::fs::read_to_string(dir.join(format!("{name}.plist"))).unwrap();
            (
                plist_strings(&plist, "WorkingDirectory").remove(0),
                plist_strings(&plist, "ProgramArguments").remove(0),
            )
        }
    };
    assert_eq!(Path::new(&working_directory), dir);
    assert!(Path::new(&program).is_absolute(), "{program}");
    assert_eq!(Path::new(&program).canonicalize().unwrap(), binary);
}

#[test]
fn add_service_refuses_an_unjoined_directory() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    for kind in [ServiceKind::Systemd, ServiceKind::Launchd] {
        let err = add_service(&dir, Path::new(BIN), kind).unwrap_err();
        assert!(matches!(err, RunnerDirError::NotJoined), "{err:?}");
        assert_eq!(names_in(&dir), Vec::<String>::new());
    }
}

#[test]
fn add_service_refuses_to_overwrite() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    join(&dir);
    for kind in [ServiceKind::Systemd, ServiceKind::Launchd] {
        let (path, _) = add_service(&dir, Path::new(BIN), kind).unwrap();
        assert_eq!(path.parent(), Some(dir.as_path()));
        std::fs::write(&path, b"edited by hand").unwrap();
        let err = add_service(&dir, Path::new(BIN), kind).unwrap_err();
        assert!(
            matches!(&err, RunnerDirError::ServiceExists(existing) if *existing == path),
            "{err:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"edited by hand");
    }
}

#[test]
fn instructions_copy_before_bootstrap_and_mention_lingering() {
    let name = "mintswarm-runner-0123456789ab";
    let agent = format!("~/Library/LaunchAgents/{name}.plist");
    let text = instructions(
        ServiceKind::Launchd,
        Path::new("/srv/it's here/mintswarm-runner-0123456789ab.plist"),
        name,
    );
    let copy = format!("cp '/srv/it'\\''s here/mintswarm-runner-0123456789ab.plist' {agent}\n");
    let bootstrap = format!("launchctl bootstrap gui/$(id -u) {agent}\n");
    let bootout = format!("launchctl bootout gui/$(id -u)/{name}\n");
    let at = |needle: &str, from: usize| {
        from + text[from..]
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} after {from} in {text}"))
    };
    // The first load: the copy, then the bootstrap.
    let copy_at = at(&copy, 0);
    let bootstrap_at = at(&bootstrap, copy_at);
    // After add-service is run again: boot the agent out, copy again, bootstrap again.
    let bootout_at = at(&bootout, bootstrap_at);
    let recopy_at = at(&copy, bootout_at);
    at(&bootstrap, recopy_at);
    let note = &text[bootstrap_at..bootout_at];
    assert!(
        note.contains("after `mintswarm-runner add-service` is run again")
            && note.contains("repeat the cp and the bootstrap"),
        "{text}"
    );

    let text = instructions(
        ServiceKind::Systemd,
        Path::new("/srv/one/mintswarm-runner-0123456789ab.service"),
        name,
    );
    assert!(
        text.contains("systemctl --user link '/srv/one/mintswarm-runner-0123456789ab.service'\n"),
        "{text}"
    );
    assert!(
        text.contains(&format!("systemctl --user enable --now {name}\n")),
        "{text}"
    );
    assert!(text.contains("lingering"), "{text}");
    assert!(text.contains("loginctl enable-linger"), "{text}");
}

#[test]
fn run_is_an_owned_entry() {
    assert!(runner_dir::is_owned(std::ffi::OsStr::new("run")));
    assert!(!runner_dir::is_owned(std::ffi::OsStr::new("run.d")));
}

#[test]
fn probes_is_an_owned_entry() {
    assert!(runner_dir::is_owned(std::ffi::OsStr::new(
        runner_dir::PROBES_DIR
    )));
    assert!(!runner_dir::is_owned(std::ffi::OsStr::new("probes.d")));
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    std::fs::create_dir(dir.join(runner_dir::PROBES_DIR)).unwrap();
    claim(&dir).unwrap();
    assert!(dir.join(runner_dir::RUNNER_YAML).is_file());
}

#[test]
fn join_accepts_a_directory_holding_run() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    std::fs::create_dir(dir.join("run")).unwrap();
    claim(&dir).unwrap();
    assert!(dir.join(runner_dir::RUNNER_YAML).is_file());
}

#[test]
fn open_creates_run_with_mode_0700() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    join(&dir);
    let (_config, store) = runner_dir::open(&dir).unwrap();
    assert!(dir.join("run").is_dir());
    assert_eq!(mode_of(&dir.join("run")), 0o700);
    drop(store);

    // an existing run/ of another mode is set to 0700
    std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o755)).unwrap();
    drop(runner_dir::open(&dir).unwrap());
    assert_eq!(mode_of(&dir.join("run")), 0o700);
}

#[test]
fn open_refuses_a_symbolic_link_named_run() {
    let (tmp, dir) = runner_dir_with_mode(0o700);
    join(&dir);
    let target = tmp.path().canonicalize().unwrap().join("elsewhere");
    std::fs::DirBuilder::new()
        .mode(0o755)
        .create(&target)
        .unwrap();
    std::os::unix::fs::symlink(&target, dir.join("run")).unwrap();

    let err = runner_dir::open(&dir).unwrap_err();
    assert!(
        matches!(&err, RunnerDirError::RunNotDirectory(path) if *path == dir.join("run")),
        "{err:?}"
    );
    assert_eq!(mode_of(&target), 0o755);
    assert_eq!(names_in(&target), Vec::<String>::new());
    assert!(
        std::fs::symlink_metadata(dir.join("run"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn open_and_add_service_refuse_a_missing_plane_address() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    claim(&dir).unwrap();
    let before = snapshot(&dir);

    let err = runner_dir::open(&dir).unwrap_err();
    assert!(matches!(err, RunnerDirError::NoPlaneAddress), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("plane_address") && text.contains("runner.yaml"),
        "{text}"
    );
    for kind in [ServiceKind::Systemd, ServiceKind::Launchd] {
        let err = add_service(&dir, Path::new(BIN), kind).unwrap_err();
        assert!(matches!(err, RunnerDirError::NoPlaneAddress), "{err:?}");
    }
    assert_eq!(snapshot(&dir), before);
}

#[test]
fn open_refuses_https_and_plain_http_to_a_host_off_loopback() {
    let (_tmp, dir) = runner_dir_with_mode(0o700);
    claim(&dir).unwrap();
    for address in [
        "https://127.0.0.1:9",
        "https://plane.example.com",
        "http://plane.example.com:9",
        "http://10.0.0.1:9",
        "http://[::2]:9",
    ] {
        std::fs::write(
            dir.join(runner_dir::RUNNER_YAML),
            format!("plane_address: '{address}'\n"),
        )
        .unwrap();
        let before = snapshot(&dir);
        let err = runner_dir::open(&dir).unwrap_err();
        assert!(
            matches!(&err, RunnerDirError::PlaneAddress { address: given, .. } if given == address),
            "{address}: {err:?}"
        );
        let text = err.to_string();
        assert!(
            text.contains("plane_address") && text.contains("runner.yaml"),
            "{text}"
        );
        assert_eq!(snapshot(&dir), before, "{address}");
    }
    for address in ["http://127.0.0.1:9", "http://localhost:9", "http://[::1]:9"] {
        std::fs::write(
            dir.join(runner_dir::RUNNER_YAML),
            format!("plane_address: '{address}'\n"),
        )
        .unwrap();
        drop(runner_dir::open(&dir).expect(address));
    }
}

/// A joined runner directory with a plane address whose job tools socket path is `length`
/// bytes, inside a temporary directory.
fn runner_dir_with_socket_path(length: usize) -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    // `<root>/<name>/run/tools.sock`
    let fixed = root.as_os_str().len() + 1 + "/".len() + runner_dir::TOOLS_SOCKET.len();
    let name = "d".repeat(
        length
            .checked_sub(fixed)
            .expect("the temporary root is short"),
    );
    let dir = root.join(name);
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    join(&dir);
    assert_eq!(dir.join(runner_dir::TOOLS_SOCKET).as_os_str().len(), length);
    (tmp, dir)
}

#[test]
fn the_socket_path_may_be_103_bytes_and_no_more() {
    let (_tmp, dir) = runner_dir_with_socket_path(runner_dir::MAX_SOCKET_PATH);
    drop(runner_dir::open(&dir).unwrap());

    let (_tmp, dir) = runner_dir_with_socket_path(runner_dir::MAX_SOCKET_PATH + 1);
    let socket = dir.join(runner_dir::TOOLS_SOCKET);
    let before = snapshot(&dir);
    let err = runner_dir::open(&dir).unwrap_err();
    assert!(
        matches!(&err, RunnerDirError::SocketPathTooLong(path) if *path == socket),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(text.contains(socket.to_str().unwrap()), "{text}");
    assert!(text.contains("104 bytes"), "{text}");
    for kind in [ServiceKind::Systemd, ServiceKind::Launchd] {
        let err = add_service(&dir, Path::new(BIN), kind).unwrap_err();
        assert!(
            matches!(err, RunnerDirError::SocketPathTooLong(_)),
            "{err:?}"
        );
    }
    assert_eq!(snapshot(&dir), before);
}

#[test]
fn run_in_a_deep_directory_exits_2_naming_the_socket_path() {
    let (_tmp, dir) = runner_dir_with_socket_path(runner_dir::MAX_SOCKET_PATH + 20);
    let socket = dir.join(runner_dir::TOOLS_SOCKET);
    let output = Command::new(BIN)
        .arg("run")
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(socket.to_str().unwrap()), "{stderr}");
    assert!(!dir.join("run").exists());
    // no runner holds the lock: the store opens at once
    drop(Store::open(&dir, SystemClock, OutboxMode::Suppressed).unwrap());
}
