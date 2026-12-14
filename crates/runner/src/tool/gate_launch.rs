//! `mintswarm-runner tool gate-launch`: the trusted local entry to gate selection. It runs the
//! merge base's own `gate-select.sh`, or prints every gate when the merge base has none it can
//! run.
//!
//! It opens the worktree's repository and resolves `--base`, `--head` (default `HEAD`)
//! and `--tree` (default the head) as [`super::gate_select`] does, and takes their merge base.
//! The merge base's `.mintswarm/dogfood/gate-select.sh`, `runner-at-base.sh`, `project-setup.py`
//! and `project-setup.yaml`, read from git objects, are copied into
//! `build/runner-at-base/launch/<merge-base>/` at the top of the working tree: each one the merge
//! base has, through [`atomic_write::write`], and only when the copy there does not already hold
//! its bytes.
//!
//! `bash <copy>/gate-select.sh --protocol` then lists the protocols the helper speaks. At the
//! highest of 1 and 2 it lists, the tool runs `bash <copy>/gate-select.sh --protocol N --base B
//! --head H [--tree T] [--all]` in the job's worktree, with the full commit ids, adding
//! `--cache DIR` or `--no-cache` only on protocol 2. The helper's stdout is captured and written
//! on, its stderr reaches the caller as it comes, and its exit code is the tool's, 2 included,
//! with no fallback after it. Both helper runs have stdin closed and the runner's neutral git
//! environment applied to them, never to the tool's own process.
//!
//! When the merge base has no `gate-select.sh`, or its `--protocol` fails, prints anything but a
//! list of numbers, or lists neither 1 nor 2, the tool prints the fallback: the tree's config, the
//! checkout repository's view of the project config at the tree as [`super::gate_select`] reads it,
//! selected by [`gate_select`] in [`Mode::Fallback`], or [`Mode::All`] with `--all`, with nothing
//! declared at the merge base, so every gate runs over the whole workspace and no unit has a key.
//! The `selection` block's `cache` names the reason.
//!
//! `--checkout DIR`, which `runner-at-base.sh --checkout` appends, is accepted once and ignored:
//! the tool reads the merge base only from git objects, and the copied `gate-select.sh` passes
//! its own `--checkout` on protocol 2.
//!
//! Any unusable input is one `gate-launch: ` line on stderr, exit 2 and nothing on stdout. The
//! tool itself makes no network call.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::gate_select::{
    self, Base, Declarations, Document, Gates, Header, Mode, PROTOCOL,
};

use super::atomic_write;
use super::changed::{self, failure, setup_error};
use super::gate_select::{record_at, switch, view_at};
use super::msw_vcs::{JobScope, checked_base};
use super::plan_args::{self, Spec};
use crate::exec::git::{GitError, GitStore, remove_dropped_env};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool gate-launch --worktree DIR --base COMMIT [--head COMMIT] [--tree COMMIT] [--all] [--checkout DIR] [--cache DIR] [--no-cache]";

/// Where the merge base's helper files are, in its tree.
const HELPERS_DIR: &str = ".mintswarm/dogfood";
/// The helper the tool runs.
const GATE_SELECT: &str = "gate-select.sh";
/// The files copied from [`HELPERS_DIR`] at the merge base: the helper and its siblings.
const HELPERS: [&str; 4] = [
    GATE_SELECT,
    "runner-at-base.sh",
    "project-setup.py",
    "project-setup.yaml",
];
/// Where the copies go, under the top of the working tree, in a directory per merge base.
const LAUNCH_DIR: &str = "build/runner-at-base/launch";
/// The protocols the tool speaks with the helper, lowest first.
const PROTOCOLS: [u64; 2] = [1, 2];
/// The `selection` block's `cache` in the fallback.
const FALLBACK_CACHE: &str = "off: no compatible gate selection at the merge base";

/// The flags with values.
const SPEC: Spec = Spec {
    required: &["--base"],
    optional: &["--head", "--tree", "--checkout", "--cache"],
    usage: USAGE,
    issue: false,
};

/// What the tool was asked for.
struct Request {
    /// The resolved commits.
    scope: JobScope,
    /// Whether `--tree` was given, so it is forwarded to the helper.
    tree_given: bool,
    /// The commit the config is read at.
    tree: RevId,
    /// `--all`.
    all: bool,
    /// `--cache DIR`.
    cache: Option<String>,
    /// `--no-cache`.
    no_cache: bool,
}

/// What the tool does once the helper files are copied.
enum Launch {
    /// The fallback document, ready to print.
    Fallback(String),
    /// The helper at the protocol both speak.
    Helper(Command),
}

/// Runs the tool on `argv`, the arguments after `tool gate-launch` exactly as given, in the
/// job's worktree `worktree`, writing the document to `stdout` or the one error line to `stderr`,
/// and returns the exit code. Failures to write either are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let outcome = launch(argv, worktree).and_then(|launch| match launch {
        Launch::Fallback(text) => Ok((text.into_bytes(), 0)),
        Launch::Helper(command) => run_helper(command),
    });
    match outcome {
        Ok((bytes, code)) => {
            let _ = stdout.write_all(&bytes);
            let _ = stdout.flush();
            code
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "gate-launch: {unusable}");
            2
        }
    }
}

/// The helper's stdout and exit code; unusable when it does not start or has no exit code.
fn run_helper(mut command: Command) -> Result<(Vec<u8>, u8), Unusable> {
    let output = command.output().map_err(|error| {
        tracing::warn!(error = %error, "cannot run gate-select.sh");
        Unusable::new("cannot run the merge base's gate-select.sh")
    })?;
    let code = output
        .status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .ok_or_else(|| Unusable::new("the merge base's gate-select.sh gave no exit code"))?;
    Ok((output.stdout, code))
}

/// The arguments read, the helper files copied, and what to run or print.
fn launch(argv: &[OsString], cwd: &Path) -> Result<Launch, Unusable> {
    let (argv, [all, no_cache]) = switch(argv, USAGE)?;
    let args = plan_args::parse(&argv, &SPEC)?;
    if args.get("--cache").is_some() && no_cache {
        return Err(Unusable::new(format!(
            "--cache and --no-cache exclude each other; {USAGE}"
        )));
    }

    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err(Unusable::new("not in a repository")),
        Err(error) => return Err(failure(&error)),
    };
    let store = &checkout.store;
    let base = checked_base(store, args.required("--base"))
        .map_err(|setup| setup_error(&setup, "--base"))?;
    let head = match args.get("--head") {
        None | Some("HEAD") => checkout
            .head
            .clone()
            .ok_or_else(|| Unusable::new("--head is not a commit"))?,
        Some(head) => checked_base(store, head).map_err(|setup| setup_error(&setup, "--head"))?,
    };
    let tree = match args.get("--tree") {
        None => head.clone(),
        Some(tree) => checked_base(store, tree).map_err(|setup| setup_error(&setup, "--tree"))?,
    };
    let scope = JobScope::new(store, base, head).map_err(|setup| setup_error(&setup, ""))?;
    let request = Request {
        tree_given: args.get("--tree").is_some(),
        tree,
        all,
        cache: args.get("--cache").map(str::to_owned),
        no_cache,
        scope,
    };

    let dir = checkout
        .top
        .join(LAUNCH_DIR)
        .join(&request.scope.merge_base.0);
    let mut has_helper = false;
    for name in HELPERS {
        let path = RepoPath(format!("{HELPERS_DIR}/{name}").into_bytes());
        let Some(bytes) = store
            .read_blob(&request.scope.merge_base, &path)
            .map_err(|error| failure(&error))?
        else {
            continue;
        };
        copy(&dir.join(name), &bytes)?;
        has_helper |= name == GATE_SELECT;
    }

    let helper = dir.join(GATE_SELECT);
    let protocol = if has_helper {
        probe(&helper, cwd)
    } else {
        None
    };
    match protocol {
        Some(protocol) => Ok(Launch::Helper(helper_command(
            &helper, cwd, protocol, &request,
        ))),
        None => fallback(store, &request).map(Launch::Fallback),
    }
}

/// Writes `bytes` to `path` through a temporary file and a rename, unless `path` already holds
/// them.
fn copy(path: &Path, bytes: &[u8]) -> Result<(), Unusable> {
    if std::fs::read(path).is_ok_and(|there| there == bytes) {
        return Ok(());
    }
    atomic_write::write(path, bytes).map_err(|error| {
        tracing::warn!(error = %error, path = %path.display(), "cannot copy a helper file");
        Unusable::new("cannot copy the merge base's helper files")
    })
}

/// A `bash` command on the copied `helper`, in `cwd`, with stdin closed, stderr inherited, stdout
/// captured and the neutral git environment.
fn bash(helper: &Path, cwd: &Path) -> Command {
    let mut command = Command::new("bash");
    remove_dropped_env(&mut command);
    command
        .arg(helper)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    command
}

/// The highest protocol both the tool and the copied `helper` speak, or `None`.
fn probe(helper: &Path, cwd: &Path) -> Option<u64> {
    let output = bash(helper, cwd).arg("--protocol").output().ok()?;
    if !output.status.success() {
        return None;
    }
    shared_protocol(std::str::from_utf8(&output.stdout).ok()?)
}

/// The highest of [`PROTOCOLS`] that `listed`, the helper's `--protocol` output, names; `None`
/// when it names none, or holds anything but whitespace-separated numbers.
fn shared_protocol(listed: &str) -> Option<u64> {
    let listed: Vec<u64> = listed
        .split_whitespace()
        .map(|word| word.parse().ok())
        .collect::<Option<_>>()?;
    PROTOCOLS
        .iter()
        .rev()
        .copied()
        .find(|protocol| listed.contains(protocol))
}

/// The copied `helper` at `protocol`, with the request's arguments.
fn helper_command(helper: &Path, cwd: &Path, protocol: u64, request: &Request) -> Command {
    let mut command = bash(helper, cwd);
    command
        .arg("--protocol")
        .arg(protocol.to_string())
        .args(["--base", &request.scope.base.0])
        .args(["--head", &request.scope.head.0]);
    if request.tree_given {
        command.args(["--tree", &request.tree.0]);
    }
    if request.all {
        command.arg("--all");
    }
    if protocol == 2 {
        if let Some(dir) = &request.cache {
            command.args(["--cache", dir]);
        }
        if request.no_cache {
            command.arg("--no-cache");
        }
    }
    command
}

/// The fallback document's JSON and a newline: every gate of the tree's config, in
/// [`Mode::Fallback`], or [`Mode::All`] with `--all`.
fn fallback(store: &GitStore, request: &Request) -> Result<String, Unusable> {
    let record = record_at(store, &request.scope.merge_base)?;
    let (config, sources) = view_at(store, &record, &request.tree, "the tree")?;
    let paths = changed::paths(store, &request.scope)?;
    let mode = if request.all {
        Mode::All
    } else {
        Mode::Fallback
    };
    let declarations = Declarations::default();
    let selection = gate_select::select_from(
        Gates::new(&config, &sources),
        Base {
            declarations: &declarations,
            graph: None,
        },
        &paths,
        mode,
    )?;
    let document = Document {
        gates: selection.gates,
        selection: Header {
            protocol: PROTOCOL,
            base: request.scope.base.0.clone(),
            merge_base: request.scope.merge_base.0.clone(),
            head: request.scope.head.0.clone(),
            tree: request.tree.0.clone(),
            mode,
            changed: paths.len() as u64,
            cache: FALLBACK_CACHE.to_owned(),
        },
    };
    let mut text = serde_json::to_string(&document)
        .map_err(|_| Unusable::new("cannot serialise the selection"))?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_highest_shared_protocol_is_chosen() {
        assert_eq!(shared_protocol("1 2\n"), Some(2));
        assert_eq!(shared_protocol("2 1"), Some(2));
        assert_eq!(shared_protocol("1\n"), Some(1));
        assert_eq!(shared_protocol("1 3"), Some(1));
    }

    #[test]
    fn no_protocol_in_common_gives_none() {
        assert_eq!(shared_protocol("3\n"), None);
        assert_eq!(shared_protocol(""), None);
        assert_eq!(shared_protocol("\n"), None);
        assert_eq!(shared_protocol("1 two"), None);
        assert_eq!(shared_protocol("usage: gate-select.sh"), None);
    }

    /// The refusal `argv` gets before the repository is opened.
    fn refusal(argv: &[&str]) -> Option<String> {
        launch(&os(argv), Path::new("/nonexistent"))
            .err()
            .map(|unusable| unusable.to_string())
    }

    #[test]
    fn arguments_are_refused_before_any_git() {
        let missing = refusal(&["--head", "HEAD"]).expect("a refusal");
        assert!(missing.contains("--base"), "{missing}");
        assert!(missing.ends_with(USAGE), "{missing}");
        let both = refusal(&["--base", "b", "--cache", "d", "--no-cache"]).expect("a refusal");
        assert!(both.starts_with("--cache and --no-cache"), "{both}");
        let twice = refusal(&["--base", "b", "--checkout", "x", "--checkout", "y"]);
        assert!(
            twice
                .expect("a refusal")
                .starts_with("--checkout given twice")
        );
        let all = refusal(&["--all", "--base", "b", "--all"]).expect("a refusal");
        assert!(all.starts_with("--all given twice"), "{all}");
        assert!(all.ends_with(USAGE), "{all}");
        let unknown = refusal(&["--base", "b", "--protocol", "2"]).expect("a refusal");
        assert!(unknown.starts_with("unknown argument"), "{unknown}");
    }
}
