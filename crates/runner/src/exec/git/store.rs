//! Creating and opening the trusted store: mode 0700, bare, neither shallow nor partial, no
//! alternates and no attributes of its own, and a git that meets [`GIT_REQUIREMENT`]; and opening
//! a working directory's repository, which is not trusted, for `mintswarm-runner tool msw-vcs`.

use std::ffi::OsStr;
use std::fs::{DirBuilder, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use mintswarm_domain::ids::{JobId, RepoKey, RevId};
use mintswarm_domain::probe::{Check, ProbeResult, ProbeValue, VersionRequirement};
use mintswarm_domain::retry::RetryPolicy;

use super::env::success;
use super::read::id_text;
use super::{GitError, GitHostSettings, GitStore};

/// The git versions the store works with, checked against the `tool.git` probe result.
pub const GIT_REQUIREMENT: &str = ">= 2.45";

/// The probe whose result [`GitStore::open`] takes.
const GIT_PROBE: &str = "tool.git";

/// The mode of the store's directory.
const STORE_MODE: u32 = 0o700;

/// Words git reads as false in a boolean setting.
const FALSE_WORDS: &[&str] = &["false", "no", "off", "0"];

/// A working directory's repository, opened by [`GitStore::open_checkout`].
#[derive(Debug)]
pub struct Checkout {
    /// The repository, on its absolute git directory.
    pub store: GitStore,
    /// The top of the working tree.
    pub top: PathBuf,
    /// The commit `HEAD` names, or `None` when it names none.
    pub head: Option<RevId>,
}

impl Checkout {
    /// Run git `args` in the work tree: the store's neutral command with `GIT_WORK_TREE` set to
    /// [`Checkout::top`], run in it, on the index file `index` when given, and with `input` on
    /// its standard input. The output is returned whatever the exit status, which the caller
    /// judges.
    pub(crate) fn worktree_output<I, S>(
        &self,
        args: I,
        index: Option<&Path>,
        input: &[u8],
    ) -> Result<Output, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<S> = args.into_iter().collect();
        let name = args
            .first()
            .map(|arg| arg.as_ref().to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut command = self.store.command(&args);
        command
            .env("GIT_WORK_TREE", &self.top)
            .current_dir(&self.top);
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        self.store.output_with_input(command, &name, input)
    }

    /// Run `git check-ignore -v -z --non-matching --no-index --stdin` in the work tree, with the
    /// NUL-terminated paths `input`, as [`Checkout::worktree_output`] runs a command but without
    /// literal pathspecs, which `check-ignore` refuses for every path: the neutral command is
    /// rebuilt without `--literal-pathspecs` and with `GIT_LITERAL_PATHSPECS` removed.
    /// `check-ignore` accepts no pathspec magic, so a path it would read as magic fails the
    /// command. The output is returned whatever the exit status.
    pub(crate) fn check_ignore(&self, input: &[u8]) -> Result<Output, GitError> {
        let neutral = self.store.command([
            "check-ignore",
            "-v",
            "-z",
            "--non-matching",
            "--no-index",
            "--stdin",
        ]);
        let mut command = Command::new(neutral.get_program());
        command.args(
            neutral
                .get_args()
                .filter(|arg| *arg != OsStr::new("--literal-pathspecs")),
        );
        for (name, value) in neutral.get_envs() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command
            .env_remove("GIT_LITERAL_PATHSPECS")
            .env("GIT_WORK_TREE", &self.top)
            .current_dir(&self.top)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.store.output_with_input(command, "check-ignore", input)
    }
}

/// The store of `repo` under the runner directory: `<runner>/repos/<repo>.git`.
pub fn store_path(runner_dir: &Path, repo: &RepoKey) -> PathBuf {
    runner_dir
        .join(crate::exec::store::REPOS_DIR)
        .join(format!("{repo}.git"))
}

/// The ref that holds the head of job `job` on repository `repo`:
/// `refs/mintswarm/jobs/<repo>/<job>/head`.
///
/// Both must be valid git ref components, or the name is refused with [`GitError::RefName`].
pub fn job_head_ref(repo: &RepoKey, job: &JobId) -> Result<String, GitError> {
    let name = format!("refs/mintswarm/jobs/{repo}/{}/head", job.0);
    if ref_component(repo.as_str()) && ref_component(&job.0) {
        Ok(name)
    } else {
        Err(GitError::RefName(name))
    }
}

/// Whether `part` is one component git accepts in a ref name.
fn ref_component(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && !part.ends_with('.')
        && !part.ends_with(".lock")
        && !part.contains("..")
        && !part.contains("@{")
        && part != "@"
        && !part.bytes().any(|byte| {
            byte.is_ascii_control()
                || matches!(
                    byte,
                    b' ' | b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\' | b'/'
                )
        })
}

impl GitStore {
    /// Create an empty store at `path`, which must not exist, and open it.
    pub fn create(path: &Path, git: &ProbeResult) -> Result<GitStore, GitError> {
        check_version(git)?;
        let path = absolute(path)?;
        let io = |context: &str| {
            let context = format!("{context} {}", path.display());
            move |source| GitError::Io { context, source }
        };
        if let Some(parent) = path.parent() {
            DirBuilder::new()
                .recursive(true)
                .mode(STORE_MODE)
                .create(parent)
                .map_err(io("cannot create the parent of"))?;
        }
        DirBuilder::new()
            .mode(STORE_MODE)
            .create(&path)
            .map_err(io("cannot create the store"))?;
        // The umask may have narrowed the mode, never widened it; set it exactly.
        std::fs::set_permissions(&path, Permissions::from_mode(STORE_MODE))
            .map_err(io("cannot set the mode of"))?;
        GitStore::unchecked(path.clone()).git(["init", "--bare", "--quiet", "--template="])?;
        std::fs::set_permissions(&path, Permissions::from_mode(STORE_MODE))
            .map_err(io("cannot set the mode of"))?;
        GitStore::open(&path, git)
    }

    /// Open the store at `path`, refusing it unless it is fit to be trusted.
    pub fn open(path: &Path, git: &ProbeResult) -> Result<GitStore, GitError> {
        let warnings = check_version(git)?;
        for warning in &warnings {
            tracing::warn!(store = %path.display(), "{warning}");
        }
        let path = absolute(path)?;
        let meta = std::fs::symlink_metadata(&path).map_err(|source| GitError::Io {
            context: format!("cannot read {}", path.display()),
            source,
        })?;
        if !meta.is_dir() {
            return Err(GitError::NotBare(path));
        }
        let mode = meta.permissions().mode() & 0o7777;
        if mode != STORE_MODE {
            return Err(GitError::Mode { path, mode });
        }
        let mut store = GitStore::unchecked(path);
        store.check_shape()?;
        store.set_format()?;
        store.warnings = warnings;
        Ok(store)
    }

    /// Open the repository whose working tree holds `dir`, which is not trusted: none of
    /// [`GitStore::open`]'s checks are made. Its own attributes file, `info/attributes` in the
    /// git directory, is checked at each `diff` instead, which fails with
    /// [`GitError::Attributes`] while that file is not empty. A directory outside any working
    /// tree is [`GitError::NotInRepository`].
    pub fn open_checkout(dir: &Path) -> Result<Checkout, GitError> {
        let probe = GitStore::unchecked(PathBuf::new());
        // Discovered as git discovers it from `cwd`, never from a `GIT_DIR` of the environment.
        let discover = |cwd: &Path, args: &[&str]| {
            let mut command = probe.command(args);
            command.env_remove("GIT_DIR").current_dir(cwd);
            probe.output(command, "rev-parse")
        };
        let output = discover(dir, &["rev-parse", "--show-toplevel"])?;
        let top = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
        if !output.status.success() || top.is_empty() {
            return Err(GitError::NotInRepository(dir.to_owned()));
        }
        let top = PathBuf::from(OsStr::from_bytes(top));
        let path_of = |args: &[&str]| -> Result<PathBuf, GitError> {
            let out = success("rev-parse", discover(&top, args)?)?;
            let path = Path::new(OsStr::from_bytes(out.strip_suffix(b"\n").unwrap_or(&out)));
            Ok(top.join(path))
        };
        let git_dir = path_of(&["rev-parse", "--absolute-git-dir"])?;
        let attributes = path_of(&["rev-parse", "--git-path", "info/attributes"])?;
        let mut store = GitStore::unchecked(git_dir);
        store.set_format()?;
        store.attributes = Some(attributes);
        let output = store.output(
            store.command(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
            "rev-parse",
        )?;
        let head = match output.status.code() {
            Some(0) => Some(RevId(id_text(
                &store,
                output.stdout.trim_ascii_end(),
                "rev-parse",
            )?)),
            _ => None,
        };
        Ok(Checkout { store, top, head })
    }

    /// The first setting that makes the repository whose working tree holds `dir` a partial
    /// clone, read from its config before any command reads an object, so that no missing
    /// object is fetched lazily. The repository is discovered as [`GitStore::open_checkout`]
    /// discovers it; a directory outside any working tree is [`GitError::NotInRepository`].
    pub(crate) fn checkout_promisor_key(dir: &Path) -> Result<Option<String>, GitError> {
        let probe = GitStore::unchecked(PathBuf::new());
        let discover = |args: &[&str], name: &str| {
            let mut command = probe.command(args);
            command.env_remove("GIT_DIR").current_dir(dir);
            probe.output(command, name)
        };
        let top = discover(&["rev-parse", "--show-toplevel"], "rev-parse")?;
        if !top.status.success() || top.stdout.trim_ascii_end().is_empty() {
            return Err(GitError::NotInRepository(dir.to_owned()));
        }
        let out = success("config", discover(&["config", "--list", "-z"], "config")?)?;
        Ok(first_promisor_key(&out))
    }

    /// Add a detached worktree of the commit `rev` at `path`, which must not exist yet, with the
    /// neutral command: hooks off, and no `GIT_WORK_TREE`, `GIT_INDEX_FILE` or `GIT_PREFIX` from
    /// the environment. Unlike the store's other commands it has no `GIT_ATTR_SOURCE`, so the
    /// commit's `.gitattributes` apply to the checkout, with the filters (smudge and process),
    /// eol conversions and encodings the repository configures, as a plain checkout gives.
    pub fn add_detached_worktree(&self, path: &Path, rev: &RevId) -> Result<(), GitError> {
        let mut command = self.command([
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("--detach"),
            OsStr::new("--quiet"),
            path.as_os_str(),
            OsStr::new(rev.0.as_str()),
        ]);
        command.env_remove("GIT_ATTR_SOURCE");
        success("worktree", self.output(command, "worktree")?).map(drop)
    }

    /// Remove the worktree at `path` with `git worktree remove --force --force`, whatever it
    /// holds and even when it is locked.
    pub fn remove_worktree(&self, path: &Path) -> Result<(), GitError> {
        let command = self.command([
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
            OsStr::new("--force"),
            path.as_os_str(),
        ]);
        success("worktree", self.output(command, "worktree")?).map(drop)
    }

    /// The repository's object format, `sha1` or `sha256`.
    pub fn object_format(&self) -> &'static str {
        if self.id_len == 64 { "sha256" } else { "sha1" }
    }

    /// Read the object format, and set the empty tree as the attribute source.
    fn set_format(&mut self) -> Result<(), GitError> {
        self.id_len = match self.line(["rev-parse", "--show-object-format"])?.as_str() {
            "sha1" => 40,
            "sha256" => 64,
            other => {
                return Err(GitError::Parse {
                    command: "rev-parse".to_owned(),
                    detail: format!("unknown object format `{other}`"),
                });
            }
        };
        // The empty tree: no `.gitattributes` from any tree applies.
        self.attr_source = Some(self.line(["hash-object", "-t", "tree", "--stdin"])?);
        Ok(())
    }

    /// A store at `path` before any check.
    fn unchecked(path: PathBuf) -> GitStore {
        GitStore {
            path,
            program: PathBuf::from("git"),
            attr_source: None,
            id_len: 40,
            warnings: Vec::new(),
            allow_file: false,
            attributes: None,
            retry: RetryPolicy::default(),
            host: GitHostSettings::default(),
        }
    }

    /// Refuse a store that is not bare, is shallow or partial, or has alternates or attributes.
    fn check_shape(&self) -> Result<(), GitError> {
        let path = || self.path.clone();
        let bare = self.output(
            self.command(["rev-parse", "--is-bare-repository"]),
            "rev-parse",
        )?;
        if !bare.status.success() || bare.stdout != b"true\n" {
            return Err(GitError::NotBare(path()));
        }
        if self.line(["rev-parse", "--is-shallow-repository"])? != "false" {
            return Err(GitError::Shallow(path()));
        }
        if let Some(key) = self.promisor_key()? {
            return Err(GitError::Partial { path: path(), key });
        }
        if non_empty(&self.path.join("objects/info/alternates"))? {
            return Err(GitError::Alternates(path()));
        }
        if non_empty(&self.path.join("info/attributes"))? {
            return Err(GitError::Attributes(path()));
        }
        Ok(())
    }

    /// The first setting that makes the store a partial clone, as `landing/floor.py` reads them.
    pub(super) fn promisor_key(&self) -> Result<Option<String>, GitError> {
        Ok(first_promisor_key(&self.git(["config", "--list", "-z"])?))
    }

    /// The first line of a git command's output, which must succeed.
    fn line<const N: usize>(&self, args: [&str; N]) -> Result<String, GitError> {
        let out = self.git(args)?;
        Ok(String::from_utf8_lossy(&out).trim_end().to_owned())
    }

    /// Set how `fetch` retries a transient failure; [`RetryPolicy::default`] until set.
    ///
    /// A network failure gets the policy's `attempts`; an unrecognised failure, or a fetch
    /// stopped by a signal, gets at most two. The policy's `total` bounds only the waits: a
    /// wait that would end after it is not started, and a running fetch is never cut off. A
    /// fetch that gives up on an unrecognised failure logs a warning, and its
    /// [`GitError::FetchExhausted`] carries a redacted record for the caller to keep in the
    /// runner's store.
    pub fn set_retry_policy(&mut self, policy: RetryPolicy) {
        self.retry = policy;
    }

    /// Set the git host the credential helper answers for and the root trusted for it;
    /// [`GitHostSettings::default`], `github.com` with git's default CA bundle, until set.
    pub fn set_git_host(&mut self, settings: GitHostSettings) {
        self.host = settings;
    }

    /// The git host the credential helper answers for and the root trusted for it.
    pub(crate) fn git_host(&self) -> &GitHostSettings {
        &self.host
    }

    /// Allow `file://` remotes: the tests' remote, and the job repository a [`super::FreshStore`]
    /// fetches from.
    pub(crate) fn allow_file_remote(&mut self) {
        self.allow_file = true;
    }

    /// Run `program` in place of git.
    #[cfg(test)]
    pub(crate) fn set_program(&mut self, program: &Path) {
        self.program = program.to_owned();
    }
}

/// The first key of `git config --list -z` output that makes a repository a partial clone, as
/// `landing/floor.py` reads them: `extensions.partialclone`, a true `remote.<name>.promisor` or
/// any `remote.<name>.partialclonefilter`. Git gives section and key names in lower case, so
/// every spelling matches.
fn first_promisor_key(out: &[u8]) -> Option<String> {
    for entry in out.split(|&byte| byte == 0) {
        let entry = String::from_utf8_lossy(entry);
        let (key, value) = match entry.split_once('\n') {
            Some((key, value)) => (key, Some(value)),
            None => (entry.as_ref(), None),
        };
        let remote = |suffix: &str| key.starts_with("remote.") && key.ends_with(suffix);
        let truthy =
            value.is_none_or(|value| !FALSE_WORDS.contains(&value.to_lowercase().as_str()));
        if key == "extensions.partialclone"
            || (remote(".promisor") && truthy)
            || remote(".partialclonefilter")
        {
            return Some(key.to_owned());
        }
    }
    None
}

/// Check a `tool.git` probe result against [`GIT_REQUIREMENT`]; the warnings to give.
fn check_version(git: &ProbeResult) -> Result<Vec<String>, GitError> {
    let refuse = |found: String| GitError::Version {
        requirement: GIT_REQUIREMENT.to_owned(),
        found,
    };
    if git.namespace.to_string() != GIT_PROBE {
        return Err(refuse(format!("(a `{}` probe result)", git.namespace)));
    }
    let requirement =
        VersionRequirement::parse(GIT_REQUIREMENT).map_err(|error| refuse(error.to_string()))?;
    match requirement.check(&git.value) {
        Check::Satisfied => Ok(Vec::new()),
        Check::Unsatisfied => Err(refuse(match &git.value {
            ProbeValue::Known {
                version: Some(version),
                ..
            } => version.clone(),
            _ => "of unknown version".to_owned(),
        })),
        Check::Unknown => Ok(vec![format!(
            "the git version is unknown; the store needs git {GIT_REQUIREMENT}"
        )]),
    }
}

/// Whether a file exists with content; anything but a regular file counts as content.
pub(super) fn non_empty(path: &Path) -> Result<bool, GitError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(!meta.is_file() || meta.len() > 0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(GitError::Io {
            context: format!("cannot read {}", path.display()),
            source,
        }),
    }
}

/// `path` made absolute against the working directory, without resolving links.
fn absolute(path: &Path) -> Result<PathBuf, GitError> {
    std::path::absolute(path).map_err(|source| GitError::Io {
        context: format!("cannot make {} absolute", path.display()),
        source,
    })
}
