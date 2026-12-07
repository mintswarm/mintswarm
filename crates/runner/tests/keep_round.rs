//! `mintswarm-runner tool keep-round`, called in-process with a fixed clock on temporary git
//! repositories, SHA-1 and SHA-256; the built binary only for the form check and for the check
//! that no dogfood script runs. Each repository is made here, with its own `HOME` and no system or
//! global git config, git-ignores `.mintswarm/job/` and `build/`, and holds a tracked symbolic
//! link, so every kept gates round checks an unchanged one. The expected layouts, bytes and modes
//! are stated by the tests themselves. Failures are checked by exit class and the tool's own
//! wording only.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_runner::tool::keep_round;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The clock every in-process run is given: `2023-11-14T22:13:20Z`.
const NOW: u64 = 1_700_000_000;
/// `kept_at` at [`NOW`].
const KEPT_AT: &str = "2023-11-14T22:13:20Z";

const GATES_JSON: &str = "{\"gates\": []}\n";
const GATES_JSON_SHA256: &str = "9f954e7bec70ec55b9c68f8fb5ddf3e339e17e37e666c6ebc0cb6b6afb9f8596";
const CTRF: &str = "{\"results\": {}}\n";
const CTRF_SHA256: &str = "a4c7439eb0e9bfe9b49d4900b8839fdecbdd93c8e3b8a4eaed670b8dd32286d6";
const GATES_MD: &str = "# Gates\n";
const GATES_MD_SHA256: &str = "098438676861b7ed8d86d843a49641334505eba1d47c8e2d86fdc3b681d4df19";
const REVIEW: &str = "# Review round 1: clean\n";
const REVIEW_SHA256: &str = "b43c0f2ced16b0ebfe19609cf4f7fc4e1b024ff0c82f8ffc2273378f7267e890";
const ADDRESS: &str = "# Address round 1: answered\n";
const ADDRESS_SHA256: &str = "901ceab6a5e0ce266029b1d8ae7855a6e1bde22aa40ecbbb9b40e70ca2404511";

const INPUT: &str = ".mintswarm/job/inputs/gates.json";
const OUT_CTRF: &str = ".mintswarm/job/outputs/gates.ctrf.json";
const OUT_MD: &str = ".mintswarm/job/outputs/gates.md";
const OUT_REVIEW: &str = ".mintswarm/job/outputs/review.md";
const OUT_ADDRESS: &str = ".mintswarm/job/outputs/address.md";
const OUT_TRIAGE: &str = ".mintswarm/job/outputs/merge-triage.md";
/// A clean merge triage of round 3, its title after its frontmatter.
const TRIAGE: &str = "---\nstatus: complete\nartefact: merge_triage\nquestions: []\nreason: \"\"\n\
                      verdict: clean\npoints: []\n---\n\
                      # Merge triage round 3: clean\n";

/// What a run gave.
#[derive(Debug)]
struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Runs git with no system or global config and `HOME` at `home`, in `dir`.
fn git_in(dir: &Path, home: &Path, args: &[&OsStr]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", home)
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .expect("git runs")
}

/// A repository with a job directory, and a place for kept rounds outside it.
struct Fixture {
    repo: TempDir,
    home: TempDir,
    outside: TempDir,
}

impl Fixture {
    /// A SHA-1 repository holding the standard files.
    fn new() -> Fixture {
        Fixture::with_format("sha1")
    }

    /// A repository in object format `format`, holding `.gitignore`, `a.txt`, an executable
    /// `run.sh` and the symbolic link `link` to `a.txt`, committed.
    fn with_format(format: &str) -> Fixture {
        let fixture = Fixture {
            repo: TempDir::new().expect("a repository"),
            home: TempDir::new().expect("a home"),
            outside: TempDir::new().expect("a place outside"),
        };
        fixture.git(&["init", "-q", &format!("--object-format={format}")]);
        fixture.write(".gitignore", ".mintswarm/job/\nbuild/\n");
        fixture.write("a.txt", "hi\n");
        fixture.write("run.sh", "#!/bin/sh\n");
        fixture.chmod("run.sh", 0o755);
        symlink("a.txt", fixture.path().join("link")).expect("the link");
        fixture.git(&["add", "-A"]);
        fixture.commit("initial");
        fixture
    }

    fn path(&self) -> &Path {
        self.repo.path()
    }

    /// Where rounds are kept: missing until a round is kept.
    fn rounds(&self) -> PathBuf {
        self.outside.path().join("rounds")
    }

    fn git_os(&self, args: &[&OsStr]) -> Output {
        git_in(self.path(), self.home.path(), args)
    }

    /// Runs git, which must succeed, and returns its trimmed stdout.
    fn git(&self, args: &[&str]) -> String {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let output = self.git_os(&args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn commit(&self, message: &str) -> String {
        self.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ]);
        self.head()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// `git status --porcelain` as the repository's own config makes it.
    fn status(&self) -> String {
        self.git(&["status", "--porcelain"])
    }

    fn write(&self, rel: &str, text: &str) {
        self.write_bytes(rel.as_bytes(), text.as_bytes());
    }

    fn write_bytes(&self, rel: &[u8], data: &[u8]) {
        let path = self.path().join(OsStr::from_bytes(rel));
        fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
        fs::write(path, data).expect("the file");
    }

    fn chmod(&self, rel: &str, mode: u32) {
        fs::set_permissions(self.path().join(rel), fs::Permissions::from_mode(mode))
            .expect("the mode");
    }

    /// Sets a job file's modification time to `secs` after [`NOW`], negative for before.
    fn touch(&self, rel: &str, secs: i64) {
        let at = if secs >= 0 {
            UNIX_EPOCH + Duration::from_secs(NOW + secs.unsigned_abs())
        } else {
            UNIX_EPOCH + Duration::from_secs(NOW - secs.unsigned_abs())
        };
        File::options()
            .write(true)
            .open(self.path().join(rel))
            .expect("the file")
            .set_modified(at)
            .expect("the time");
    }

    /// The gates input at [`NOW`], and the CTRF report and gates document after it.
    fn gates_job(&self) {
        self.write(INPUT, GATES_JSON);
        self.touch(INPUT, 0);
        self.write(OUT_CTRF, CTRF);
        self.touch(OUT_CTRF, 10);
        self.write(OUT_MD, GATES_MD);
        self.touch(OUT_MD, 10);
    }

    /// The review document of round 1, and the address document when `address`.
    fn review_job(&self, address: bool) {
        self.write(OUT_REVIEW, REVIEW);
        if address {
            self.write(OUT_ADDRESS, ADDRESS);
        }
    }

    /// The tool in-process, in the repository, at [`NOW`].
    fn run(&self, args: &[OsString]) -> Ran {
        run_in(self.path(), args)
    }

    /// `kind N --head HEAD --rounds <rounds>` and `extra`.
    fn keep(&self, kind: &str, n: &str, extra: &[&str]) -> Ran {
        self.run(&self.args(kind, n, extra))
    }

    fn args(&self, kind: &str, n: &str, extra: &[&str]) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            kind.into(),
            n.into(),
            "--head".into(),
            self.head().into(),
            "--rounds".into(),
            self.rounds().into(),
        ];
        args.extend(extra.iter().map(OsString::from));
        args
    }

    /// A gates round 1 at HEAD, which must be refused with exit 2, keeping nothing.
    fn refused_gates(&self, why: &str) -> Ran {
        let ran = self.keep("gates", "1", &[]);
        assert_eq!(ran.code, 2, "{why}: {ran:?}");
        assert!(!self.rounds().exists(), "{why}: DIR was created");
        ran
    }
}

/// The tool in-process in `cwd` at [`NOW`].
fn run_in(cwd: &Path, args: &[OsString]) -> Ran {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let outcome = keep_round::run_at(
        args,
        cwd,
        UNIX_EPOCH + Duration::from_secs(NOW),
        &mut stdout,
        &mut stderr,
    );
    Ran {
        code: i32::from(mintswarm_rules::exit::code(&outcome)),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// The names in `dir`, sorted.
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("the directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("the path")
        .permissions()
        .mode()
        & 0o7777
}

/// The exact `round.json` of a kept round.
fn round_json(kind: &str, round: u32, head: &str, files: &[(&str, &str)]) -> String {
    let files: Vec<String> = files
        .iter()
        .map(|(name, sha256)| {
            format!("    {{\n      \"name\": \"{name}\",\n      \"sha256\": \"{sha256}\"\n    }}")
        })
        .collect();
    format!(
        "{{\n  \"tool\": \"mintswarm-keep-round\",\n  \"version\": 2,\n  \"kind\": \"{kind}\",\n  \
         \"round\": {round},\n  \"head\": \"{head}\",\n  \"kept_at\": \"{KEPT_AT}\",\n  \
         \"files\": [\n{}\n  ]\n}}\n",
        files.join(",\n")
    )
}

/// Asserts the kept round at `dir`: exactly `files` and `round.json`, each file's bytes, the
/// modes, and `round.json`'s exact bytes.
fn assert_kept(fixture: &Fixture, kind: &str, round: u32, files: &[(&str, &str, &str)]) {
    let rounds = fixture.rounds();
    let dir = rounds.join(format!("{kind}-{round}"));
    let mut expected: Vec<String> = files
        .iter()
        .map(|(name, _, _)| (*name).to_owned())
        .collect();
    expected.push("round.json".to_owned());
    expected.sort();
    assert_eq!(listing(&dir), expected);
    assert_eq!(listing(&rounds), vec![format!("{kind}-{round}")]);
    for (name, content, _) in files {
        assert_eq!(
            fs::read_to_string(dir.join(name)).expect("a file"),
            *content
        );
        assert_eq!(mode(&dir.join(name)), 0o444, "{name}");
    }
    assert_eq!(mode(&dir.join("round.json")), 0o444);
    assert_eq!(mode(&dir), 0o755);
    assert_eq!(mode(&rounds), 0o700);
    let digests: Vec<(&str, &str)> = files.iter().map(|(name, _, sha)| (*name, *sha)).collect();
    assert_eq!(
        fs::read_to_string(dir.join("round.json")).expect("round.json"),
        round_json(kind, round, &fixture.head(), &digests)
    );
}

/// The standard gates round's kept files: name, content and sha256, sorted by name.
const GATES_KEPT: [(&str, &str, &str); 3] = [
    ("gates.ctrf.json", CTRF, CTRF_SHA256),
    ("gates.input.json", GATES_JSON, GATES_JSON_SHA256),
    ("gates.md", GATES_MD, GATES_MD_SHA256),
];

// ----- forms -----

#[test]
fn accepted_forms_keep() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.review_job(true);
    let head = fixture.head();
    let rounds = fixture.rounds();
    let ran = fixture.run(&[
        "gates".into(),
        "1".into(),
        "--rounds".into(),
        rounds.clone().into(),
        "--head".into(),
        head.clone().into(),
    ]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        ran.stdout,
        format!(
            "kept {} at {head}: gates.ctrf.json, gates.input.json, gates.md\n",
            rounds.join("gates-1").display()
        )
    );
    let ran = fixture.keep("review", "1", &[]);
    assert_eq!(ran.code, 0, "{ran:?}");
    let ran = fixture.run(&[
        "review".into(),
        "2".into(),
        "--no-address".into(),
        "--rounds".into(),
        rounds.clone().into(),
        "--head".into(),
        head.clone().into(),
    ]);
    // the review document is titled for round 1
    assert_eq!(ran.code, 2, "{ran:?}");
    fixture.write(OUT_REVIEW, "# Review round 2: clean\n");
    let ran = fixture.run(&[
        "review".into(),
        "2".into(),
        "--no-address".into(),
        "--rounds".into(),
        rounds.clone().into(),
        "--head".into(),
        head.clone().into(),
    ]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(listing(&rounds), ["gates-1", "review-1", "review-2"]);
    assert_eq!(
        listing(&rounds.join("review-2")),
        ["review.md", "round.json"]
    );

    // a --rounds path that is not UTF-8, where the file system takes such names
    let probe = fixture
        .outside
        .path()
        .join(OsStr::from_bytes(b"probe-\xff"));
    if fs::create_dir(&probe).is_ok() {
        let odd = fixture
            .outside
            .path()
            .join(OsStr::from_bytes(b"kept-\xff"))
            .join("rounds");
        let mut args = os(&["gates", "2", "--head", &head, "--rounds"]);
        args.push(odd.clone().into());
        let ran = fixture.run(&args);
        assert_eq!(ran.code, 0, "{ran:?}");
        assert!(odd.join("gates-2/round.json").is_file());
    }
}

#[test]
fn other_forms_exit_2() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.review_job(true);
    let head = fixture.head();
    let rounds = fixture.rounds();
    let rounds = rounds.to_str().expect("a UTF-8 temporary path");
    let cases: &[&[&str]] = &[
        &[],
        &["gates"],
        &["build", "1", "--head", &head, "--rounds", rounds],
        &["gates", "0", "--head", &head, "--rounds", rounds],
        &["gates", "01", "--head", &head, "--rounds", rounds],
        &["gates", "x", "--head", &head, "--rounds", rounds],
        &["gates", "4294967296", "--head", &head, "--rounds", rounds],
        &["gates", "1", "--head", &head, "--rounds", rounds, "--force"],
        &[
            "gates", "1", "--head", &head, "--head", &head, "--rounds", rounds,
        ],
        &[
            "review",
            "1",
            "--head",
            &head,
            "--rounds",
            rounds,
            "--no-address",
            "--no-address",
        ],
        &[
            "gates",
            "1",
            "--head",
            &head,
            "--rounds",
            rounds,
            "--no-address",
        ],
        &["gates", "1", "--rounds", rounds, "--head"],
        &["gates", "1", "--rounds", rounds],
        &["gates", "1", "--head", &head],
        &["gates", "1", "--head", &head, "--rounds", rounds, "extra"],
        &["gates", "--head", &head, "--rounds", rounds],
    ];
    for case in cases {
        let ran = fixture.run(&os(case));
        assert_eq!(ran.code, 2, "{case:?}: {ran:?}");
        assert!(ran.stderr.starts_with("keep-round: "), "{case:?}: {ran:?}");
        assert!(ran.stdout.is_empty(), "{case:?}");
        assert!(!fixture.rounds().exists(), "{case:?}: DIR was created");
    }
    // a non-UTF-8 kind, N or option name is a form mismatch
    for bad in [b"gates\xff".as_slice(), b"1\xff", b"--head\xff"] {
        let mut args = os(&["gates", "1", "--head", &head, "--rounds", rounds]);
        let at = match bad.first() {
            Some(b'g') => 0,
            Some(b'1') => 1,
            _ => 2,
        };
        args[at] = OsStr::from_bytes(bad).to_owned();
        let ran = fixture.run(&args);
        assert_eq!(ran.code, 2, "{ran:?}");
    }
    assert!(!fixture.rounds().exists());
}

#[test]
fn binary_without_operands_exits_2() {
    let dir = TempDir::new().expect("a directory");
    let output = Command::new(BIN)
        .args(["tool", "keep-round", "--worktree", "."])
        .current_dir(dir.path())
        .output()
        .expect("the binary runs");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("usage: mintswarm-runner tool keep-round --worktree DIR")
    );
}

// ----- kept layouts -----

#[test]
fn gates_round_keeps_input_report_and_document() {
    for format in ["sha1", "sha256"] {
        let fixture = Fixture::with_format(format);
        fixture.gates_job();
        let ran = fixture.keep("gates", "1", &[]);
        assert_eq!(ran.code, 0, "{format}: {ran:?}");
        assert!(ran.stderr.is_empty(), "{format}: {ran:?}");
        assert_kept(&fixture, "gates", 1, &GATES_KEPT);
    }
}

#[test]
fn gates_round_without_outputs_keeps_only_the_input_and_warns() {
    let fixture = Fixture::new();
    fixture.write(INPUT, GATES_JSON);
    let ran = fixture.keep("gates", "3", &[]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        ran.stderr,
        "keep-round: warning: neither gates.ctrf.json nor gates.md exists; keeping a gates round \
         with only its input\n"
    );
    assert_kept(
        &fixture,
        "gates",
        3,
        &[("gates.input.json", GATES_JSON, GATES_JSON_SHA256)],
    );
}

#[test]
fn review_round_keeps_review_and_address() {
    let fixture = Fixture::with_format("sha256");
    fixture.review_job(true);
    let ran = fixture.keep("review", "1", &[]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_kept(
        &fixture,
        "review",
        1,
        &[
            ("address.md", ADDRESS, ADDRESS_SHA256),
            ("review.md", REVIEW, REVIEW_SHA256),
        ],
    );
}

#[test]
fn review_round_no_address_ignores_address() {
    let fixture = Fixture::new();
    fixture.review_job(false);
    fixture.write(OUT_ADDRESS, "# Address round 7: another round\n");
    let ran = fixture.keep("review", "1", &["--no-address"]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_kept(
        &fixture,
        "review",
        1,
        &[("review.md", REVIEW, REVIEW_SHA256)],
    );
}

#[test]
fn review_round_titles_may_follow_a_frontmatter() {
    let review = "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\n\
                  findings: []\n---\n\
                  # Review round 1: clean\n";
    let address = "---\nstatus: complete\nartefact: address\nquestions: []\nreason: \"\"\n\
                   responses: []\n---\n\
                   # Address round 1: answered\n";
    let fixture = Fixture::new();
    fixture.write(OUT_REVIEW, review);
    fixture.write(OUT_ADDRESS, address);
    let ran = fixture.keep("review", "1", &[]);
    assert_eq!(ran.code, 0, "{ran:?}");
    let review_sha = mintswarm_rules::binding::digest(review.as_bytes());
    let address_sha = mintswarm_rules::binding::digest(address.as_bytes());
    assert_kept(
        &fixture,
        "review",
        1,
        &[
            ("address.md", address, &address_sha),
            ("review.md", review, &review_sha),
        ],
    );

    // the title is the first line after the frontmatter, never a later one
    let fixture = Fixture::new();
    fixture.write(
        OUT_REVIEW,
        "---\nartefact: review\n---\n# Review round 2: clean\n# Review round 1: clean\n",
    );
    assert_eq!(fixture.keep("review", "1", &[]).code, 2);
    // an unclosed frontmatter is no frontmatter, so line 1 is the title
    fixture.write(OUT_REVIEW, "---\n# Review round 1: clean\n");
    assert_eq!(fixture.keep("review", "1", &[]).code, 2);
}

#[test]
fn no_address_ignores_a_symlinked_address() {
    let fixture = Fixture::new();
    fixture.review_job(false);
    symlink("review.md", fixture.path().join(OUT_ADDRESS)).expect("the link");
    let ran = fixture.keep("review", "1", &["--no-address"]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_kept(
        &fixture,
        "review",
        1,
        &[("review.md", REVIEW, REVIEW_SHA256)],
    );
}

#[test]
fn merge_triage_round_keeps_only_the_triage() {
    for extra in [&["--merge-triage"][..], &["--merge-triage", "--no-address"]] {
        let fixture = Fixture::new();
        fixture.write(OUT_TRIAGE, TRIAGE);
        // a review and an address document left from an earlier round are not kept
        fixture.review_job(true);
        let ran = fixture.keep("review", "3", extra);
        assert_eq!(ran.code, 0, "{extra:?}: {ran:?}");
        let sha = mintswarm_rules::binding::digest(TRIAGE.as_bytes());
        assert_kept(&fixture, "review", 3, &[("merge-triage.md", TRIAGE, &sha)]);
    }
}

#[test]
fn merge_triage_round_with_a_wrong_title_or_no_document_exits_2() {
    let fixture = Fixture::new();
    fixture.review_job(true);
    let ran = fixture.keep("review", "1", &["--merge-triage"]);
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("merge-triage.md is missing"), "{ran:?}");
    fixture.write(OUT_TRIAGE, TRIAGE);
    let ran = fixture.keep("review", "1", &["--merge-triage"]);
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("# Merge triage round 1:"), "{ran:?}");
    fixture.write(OUT_TRIAGE, "# Review round 1: clean\n");
    assert_eq!(fixture.keep("review", "1", &["--merge-triage"]).code, 2);
    assert!(!fixture.rounds().exists());
}

#[test]
fn merge_triage_is_refused_for_a_gates_round_or_twice() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.write(OUT_TRIAGE, TRIAGE);
    for (kind, extra) in [
        ("gates", &["--merge-triage"][..]),
        ("review", &["--merge-triage", "--merge-triage"]),
    ] {
        let ran = fixture.keep(kind, "3", extra);
        assert_eq!(ran.code, 2, "{kind} {extra:?}: {ran:?}");
        assert!(ran.stderr.contains("usage:"), "{ran:?}");
    }
    assert!(!fixture.rounds().exists());
}

// ----- staleness and job files -----

#[test]
fn stale_gates_outputs_are_refused_writing_nothing() {
    for stale in [OUT_CTRF, OUT_MD] {
        let fixture = Fixture::new();
        fixture.gates_job();
        fixture.touch(stale, -1);
        let ran = fixture.refused_gates(stale);
        assert!(ran.stderr.contains("stale"), "{ran:?}");

        // with DIR already there, nothing is added to it
        fs::create_dir(fixture.rounds()).expect("DIR");
        let ran = fixture.keep("gates", "1", &[]);
        assert_eq!(ran.code, 2, "{ran:?}");
        assert!(listing(&fixture.rounds()).is_empty(), "{stale}");
    }
}

#[test]
fn missing_gates_json_exits_2() {
    let fixture = Fixture::new();
    fixture.write(OUT_MD, GATES_MD);
    let ran = fixture.refused_gates("no gates.json");
    assert!(ran.stderr.contains("gates.json is missing"), "{ran:?}");
}

#[test]
fn wrong_titles_exit_2() {
    let fixture = Fixture::new();
    fixture.write(OUT_REVIEW, "# Review round 2: clean\n");
    assert_eq!(fixture.keep("review", "1", &[]).code, 2);
    fixture.write(OUT_REVIEW, "\u{feff}# Review round 1: clean\n");
    assert_eq!(fixture.keep("review", "1", &[]).code, 2);
    fixture.write_bytes(OUT_REVIEW.as_bytes(), b"# Review round 1: \xff\n");
    assert_eq!(fixture.keep("review", "1", &[]).code, 2);
    fixture.review_job(false);
    fixture.write(OUT_ADDRESS, "# Address round 2: answered\n");
    let ran = fixture.keep("review", "1", &[]);
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("--no-address"), "{ran:?}");
    fs::remove_file(fixture.path().join(OUT_REVIEW)).expect("removed");
    assert_eq!(fixture.keep("review", "1", &[]).code, 2);
    assert!(!fixture.rounds().exists());
}

#[test]
fn symlinked_job_files_exit_2() {
    for (kind, linked) in [
        ("gates", INPUT),
        ("gates", OUT_MD),
        ("review", OUT_REVIEW),
        ("review", OUT_ADDRESS),
    ] {
        let fixture = Fixture::new();
        fixture.gates_job();
        fixture.review_job(true);
        let target = fixture.outside.path().join("target");
        fs::copy(fixture.path().join(linked), &target).expect("the copy");
        fs::remove_file(fixture.path().join(linked)).expect("removed");
        symlink(&target, fixture.path().join(linked)).expect("the link");
        let ran = fixture.keep(kind, "1", &[]);
        assert_eq!(ran.code, 2, "{linked}: {ran:?}");
        assert!(ran.stderr.contains("symbolic link"), "{linked}: {ran:?}");
        assert!(!fixture.rounds().exists());
    }
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.path().join(OUT_REVIEW)).expect("a directory");
    let ran = fixture.keep("review", "1", &[]);
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("not a regular file"), "{ran:?}");
}

// ----- already kept and the head -----

#[test]
fn already_kept_exits_1_changing_nothing() {
    let fixture = Fixture::new();
    fixture.gates_job();
    assert_eq!(fixture.keep("gates", "1", &[]).code, 0);
    let before = fs::read(fixture.rounds().join("gates-1/round.json")).expect("round.json");
    fixture.write(OUT_MD, "# Gates, again\n");
    fixture.touch(OUT_MD, 20);
    let ran = fixture.keep("gates", "1", &[]);
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.contains("already exists"), "{ran:?}");
    assert_eq!(
        fs::read(fixture.rounds().join("gates-1/round.json")).expect("round.json"),
        before
    );
    assert_eq!(
        fs::read_to_string(fixture.rounds().join("gates-1/gates.md")).expect("gates.md"),
        GATES_MD
    );
    assert_eq!(listing(&fixture.rounds()), ["gates-1"]);

    // a dangling symbolic link at the final name counts too
    symlink("missing", fixture.rounds().join("gates-2")).expect("the link");
    let ran = fixture.keep("gates", "2", &[]);
    assert_eq!(ran.code, 1, "{ran:?}");
    assert_eq!(listing(&fixture.rounds()), ["gates-1", "gates-2"]);
}

#[test]
fn review_head_not_an_ancestor_exits_2() {
    let fixture = Fixture::new();
    fixture.review_job(false);
    let tree = fixture.git(&["rev-parse", "HEAD^{tree}"]);
    let other = fixture.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit-tree",
        "-m",
        "unrelated",
        &tree,
    ]);
    let ran = fixture.run(&os(&[
        "review",
        "1",
        "--head",
        &other,
        "--rounds",
        fixture.rounds().to_str().expect("UTF-8"),
    ]));
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("ancestor"), "{ran:?}");
    assert!(!fixture.rounds().exists());

    // an ancestor is accepted
    let first = fixture.head();
    fixture.commit("second");
    let ran = fixture.run(&os(&[
        "review",
        "1",
        "--head",
        &first,
        "--rounds",
        fixture.rounds().to_str().expect("UTF-8"),
    ]));
    assert_eq!(ran.code, 0, "{ran:?}");
}

#[test]
fn gates_head_not_head_exits_2() {
    let fixture = Fixture::new();
    fixture.gates_job();
    let first = fixture.head();
    fixture.commit("second");
    let ran = fixture.run(&os(&[
        "gates",
        "1",
        "--head",
        &first,
        "--rounds",
        fixture.rounds().to_str().expect("UTF-8"),
    ]));
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("is not HEAD"), "{ran:?}");
    assert!(!fixture.rounds().exists());
}

#[test]
fn head_not_full_or_not_a_commit_exits_2() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.review_job(false);
    let head = fixture.head();
    let tree = fixture.git(&["rev-parse", "HEAD^{tree}"]);
    let rounds = fixture.rounds();
    let rounds = rounds.to_str().expect("UTF-8");
    for bad in [
        head[..12].to_owned(),
        head.to_uppercase(),
        "HEAD".to_owned(),
        tree,
        "0123456789abcdef0123456789abcdef01234567".to_owned(),
    ] {
        for kind in ["gates", "review"] {
            let ran = fixture.run(&os(&[kind, "1", "--head", &bad, "--rounds", rounds]));
            assert_eq!(ran.code, 2, "{kind} {bad}: {ran:?}");
        }
    }
    assert!(!fixture.rounds().exists());
}

// ----- the worktree check: bypasses a plain git status hides -----

#[test]
fn skip_worktree_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.git(&["update-index", "--skip-worktree", "a.txt"]);
    fixture.write("a.txt", "changed\n");
    assert_eq!(fixture.status(), "", "hidden from git status");
    let ran = fixture.refused_gates("skip-worktree");
    assert!(ran.stderr.contains("skip-worktree"), "{ran:?}");
}

#[test]
fn assume_unchanged_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.git(&["update-index", "--assume-unchanged", "a.txt"]);
    fixture.write("a.txt", "changed\n");
    assert_eq!(fixture.status(), "", "hidden from git status");
    let ran = fixture.refused_gates("assume-unchanged");
    assert!(ran.stderr.contains("a.txt"), "{ran:?}");
}

#[test]
fn info_exclude_does_not_hide_an_untracked_file() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.write(".git/info/exclude", "extra.txt\n");
    fixture.write("extra.txt", "extra\n");
    assert_eq!(fixture.status(), "", "hidden from git status");
    let ran = fixture.refused_gates("info/exclude");
    assert!(ran.stderr.contains("extra.txt"), "{ran:?}");
}

#[test]
fn core_excludes_file_does_not_hide_an_untracked_file() {
    let fixture = Fixture::new();
    fixture.gates_job();
    let excludes = fixture.outside.path().join("excludes");
    fs::write(&excludes, "extra.txt\n").expect("the excludes");
    fixture.git(&[
        "config",
        "core.excludesFile",
        excludes.to_str().expect("UTF-8"),
    ]);
    fixture.write("extra.txt", "extra\n");
    assert_eq!(fixture.status(), "", "hidden from git status");
    let ran = fixture.refused_gates("core.excludesFile");
    assert!(ran.stderr.contains("extra.txt"), "{ran:?}");
}

#[test]
fn self_hiding_gitignore_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.write("sub/.gitignore", "*\n");
    fixture.write("sub/hidden.txt", "hidden\n");
    assert_eq!(fixture.status(), "", "hidden from git status");
    let ran = fixture.refused_gates("self-hiding .gitignore");
    assert!(ran.stderr.contains("sub/.gitignore"), "{ran:?}");
}

#[test]
fn self_hiding_gitignore_in_another_case_is_refused() {
    let fixture = Fixture::new();
    if !case_insensitive(fixture.outside.path()) {
        return;
    }
    fixture.gates_job();
    fixture.write("sub/.GITIGNORE", "*\n");
    fixture.write("sub/hidden.txt", "hidden\n");
    assert_eq!(fixture.status(), "", "hidden from git status");
    let ran = fixture.refused_gates("self-hiding .GITIGNORE");
    assert!(ran.stderr.contains("sub/hidden.txt"), "{ran:?}");
}

#[test]
fn staged_but_uncommitted_file_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.write("new.txt", "new\n");
    fixture.git(&["add", "new.txt"]);
    let diff = fixture.git_os(&[OsStr::new("diff"), OsStr::new("--quiet")]);
    assert!(diff.status.success(), "hidden from git diff");
    let ran = fixture.refused_gates("staged file");
    assert!(ran.stderr.contains("new.txt"), "{ran:?}");
}

#[test]
fn same_size_change_with_restored_mtime_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.git(&["config", "core.checkStat", "minimal"]);
    fixture.git(&["config", "core.trustctime", "false"]);
    let old = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let file = fixture.path().join("a.txt");
    File::options()
        .write(true)
        .open(&file)
        .expect("a.txt")
        .set_modified(old)
        .expect("the time");
    fixture.git(&["update-index", "--refresh"]);
    fs::write(&file, "ho\n").expect("the change");
    File::options()
        .write(true)
        .open(&file)
        .expect("a.txt")
        .set_modified(old)
        .expect("the time");
    assert_eq!(fixture.status(), "", "hidden from git status");
    let ran = fixture.refused_gates("same-size change");
    assert!(ran.stderr.contains("a.txt"), "{ran:?}");
}

// ----- the worktree check: bypasses a status on a fresh index from HEAD hides -----

/// `git status --porcelain` on a fresh index read from HEAD, in a temporary file.
fn fresh_status(fixture: &Fixture) -> String {
    let scratch = TempDir::new().expect("a scratch directory");
    let index = scratch.path().join("index");
    let run = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(fixture.path())
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", fixture.home.path())
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    run(&["read-tree", "HEAD"]);
    run(&["status", "--porcelain"])
}

/// A clean filter that writes `marker` and gives HEAD's `a.txt`.
fn clean_filter(fixture: &Fixture, marker: &Path) {
    let script = fixture.outside.path().join("filter.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\ntouch '{}'\ncat >/dev/null\nprintf 'hi\\n'\n",
            marker.display()
        ),
    )
    .expect("the filter");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("the mode");
    fixture.git(&[
        "config",
        "filter.same.clean",
        script.to_str().expect("UTF-8"),
    ]);
}

#[test]
fn clean_filter_through_info_attributes_is_refused_and_never_runs() {
    let fixture = Fixture::new();
    fixture.gates_job();
    let markers = TempDir::new().expect("a marker place");
    let marker = markers.path().join("filtered");
    clean_filter(&fixture, &marker);
    fixture.write(".git/info/attributes", "a.txt filter=same\n");
    fixture.write("a.txt", "changed\n");
    assert_eq!(fresh_status(&fixture), "", "hidden from a fresh index");
    assert!(marker.exists(), "the filter ran for git status");
    fs::remove_file(&marker).expect("removed");
    let ran = fixture.refused_gates("clean filter, info/attributes");
    assert!(ran.stderr.contains("a.txt"), "{ran:?}");
    assert!(!marker.exists(), "the tool ran the filter");
}

#[test]
fn clean_filter_through_core_attributes_file_is_refused_and_never_runs() {
    let fixture = Fixture::new();
    fixture.gates_job();
    let markers = TempDir::new().expect("a marker place");
    let marker = markers.path().join("filtered");
    clean_filter(&fixture, &marker);
    let attributes = fixture.outside.path().join("attributes");
    fs::write(&attributes, "a.txt filter=same\n").expect("the attributes");
    fixture.git(&[
        "config",
        "core.attributesFile",
        attributes.to_str().expect("UTF-8"),
    ]);
    fixture.write("a.txt", "changed\n");
    assert_eq!(fresh_status(&fixture), "", "hidden from a fresh index");
    assert!(marker.exists(), "the filter ran for git status");
    fs::remove_file(&marker).expect("removed");
    fixture.refused_gates("clean filter, core.attributesFile");
    assert!(!marker.exists(), "the tool ran the filter");
}

#[test]
fn autocrlf_with_crlf_content_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.git(&["config", "core.autocrlf", "true"]);
    fixture.write("a.txt", "hi\r\n");
    assert_eq!(fresh_status(&fixture), "", "hidden from a fresh index");
    fixture.refused_gates("autocrlf");
}

#[test]
fn file_mode_false_with_an_added_executable_bit_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.git(&["config", "core.fileMode", "false"]);
    fixture.chmod("a.txt", 0o755);
    assert_eq!(fresh_status(&fixture), "", "hidden from a fresh index");
    fixture.refused_gates("core.fileMode=false");
}

#[test]
fn retargeted_symlink_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fs::remove_file(fixture.path().join("link")).expect("removed");
    symlink("run.sh", fixture.path().join("link")).expect("the link");
    let ran = fixture.refused_gates("retargeted link");
    assert!(ran.stderr.contains("link"), "{ran:?}");
}

#[test]
fn symlink_replaced_by_a_file_holding_its_target_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.git(&["config", "core.symlinks", "false"]);
    fs::remove_file(fixture.path().join("link")).expect("removed");
    fixture.write("link", "a.txt");
    assert_eq!(fresh_status(&fixture), "", "hidden from a fresh index");
    fixture.refused_gates("link replaced by a file");
}

/// Whether the temporary file system ignores case.
fn case_insensitive(dir: &Path) -> bool {
    fs::write(dir.join("CaseProbe"), "").expect("the probe");
    dir.join("caseprobe").exists()
}

#[test]
fn case_only_rename_is_refused() {
    for ignore_case in ["true", "false"] {
        let fixture = Fixture::new();
        fixture.gates_job();
        fixture.git(&["config", "core.ignoreCase", ignore_case]);
        fs::rename(fixture.path().join("a.txt"), fixture.path().join("A.txt")).expect("renamed");
        if ignore_case == "true" && case_insensitive(fixture.outside.path()) {
            assert_eq!(fresh_status(&fixture), "", "hidden from a fresh index");
        }
        fixture.refused_gates("case-only rename");
    }
}

// ----- the worktree check: plain differences, gitlinks, names, ignored paths -----

/// A change made to a fixture's worktree.
type Change = fn(&Fixture);

#[test]
fn plain_differences_are_refused() {
    let changes: [(&str, Change); 4] = [
        ("modified content", |f| f.write("a.txt", "changed\n")),
        ("mode change", |f| f.chmod("run.sh", 0o644)),
        ("untracked file", |f| f.write("extra.txt", "extra\n")),
        ("removed file", |f| {
            fs::remove_file(f.path().join("a.txt")).expect("removed")
        }),
    ];
    for (what, change) in changes {
        let fixture = Fixture::new();
        fixture.gates_job();
        change(&fixture);
        fixture.refused_gates(what);
    }
}

#[test]
fn head_with_a_gitlink_is_refused() {
    let fixture = Fixture::new();
    fixture.gates_job();
    let head = fixture.head();
    fixture.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{head},sub"),
    ]);
    fixture.commit("a gitlink");
    let ran = fixture.refused_gates("gitlink");
    assert!(ran.stderr.contains("submodules"), "{ran:?}");
}

#[test]
fn undone_bypasses_keep_the_round() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.git(&["update-index", "--skip-worktree", "a.txt"]);
    fixture.git(&["update-index", "--no-skip-worktree", "a.txt"]);
    fixture.git(&["update-index", "--assume-unchanged", "a.txt"]);
    fixture.git(&["update-index", "--no-assume-unchanged", "a.txt"]);
    fixture.write(".git/info/exclude", "extra.txt\n");
    fixture.git(&["config", "core.autocrlf", "true"]);
    fixture.git(&["config", "core.fileMode", "false"]);
    fixture.git(&["config", "core.checkStat", "minimal"]);
    let ran = fixture.keep("gates", "1", &[]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_kept(&fixture, "gates", 1, &GATES_KEPT);
}

#[test]
fn unusual_names_are_read_as_bytes() {
    for (name, twin) in [(b"\"q\"/y".as_slice(), b"q/y".as_slice()), (b"x\r", b"x")] {
        let fixture = Fixture::new();
        fixture.write_bytes(name, b"same\n");
        fixture.write_bytes(twin, b"same\n");
        fixture.git(&["add", "-A"]);
        fixture.commit("unusual names");
        fixture.gates_job();
        let ran = fixture.keep("gates", "1", &[]);
        assert_eq!(ran.code, 0, "{name:?}: {ran:?}");

        fixture.write_bytes(name, b"other\n");
        let ran = fixture.keep("gates", "2", &[]);
        assert_eq!(ran.code, 2, "{name:?}: {ran:?}");
        assert_eq!(listing(&fixture.rounds()), ["gates-1"]);
    }
}

#[test]
fn job_dir_and_head_ignored_files_pass() {
    let fixture = Fixture::new();
    fixture.gates_job();
    fixture.write(".mintswarm/job/inputs/issue.md", "# Issue\n");
    fixture.write(".mintswarm/job/.gitignore", "*\n");
    fixture.write("build/output/out.o", "object\n");
    // an untracked .gitignore that the tracked one ignores may hide paths
    fixture.write("build/.gitignore", "*\n");
    let ran = fixture.keep("gates", "1", &[]);
    assert_eq!(ran.code, 0, "{ran:?}");
}

// ----- where rounds are kept -----

#[test]
fn rounds_location_is_refused_in_the_wrong_place() {
    let fixture = Fixture::new();
    fixture.review_job(false);
    let head = fixture.head();
    let outside = fixture.outside.path();
    let target = outside.join("target");
    fs::create_dir(&target).expect("a target");
    symlink(&target, outside.join("link")).expect("the link");
    let repo_name = fixture.path().file_name().expect("a name").to_owned();
    symlink(fixture.path().join("missing"), outside.join("dangling")).expect("the dangling link");
    let mut dotdot = outside.join("..");
    dotdot.push(&repo_name);
    dotdot.push("kept");
    let mut trailing = outside.join("link").into_os_string();
    trailing.push("/");
    let cases: Vec<(&str, OsString)> = vec![
        ("relative", "rounds".into()),
        ("symlink", outside.join("link").into()),
        ("symlink with a trailing /", trailing),
        (
            "inside the worktree",
            fixture.path().join("sub/kept").into(),
        ),
        ("the worktree itself", fixture.path().into()),
        ("a .. spelling", dotdot.into()),
        (
            "under a dangling link into the worktree",
            outside.join("dangling/kept").into(),
        ),
    ];
    for (what, rounds) in cases {
        let mut args = os(&["review", "1", "--head", &head, "--rounds"]);
        args.push(rounds);
        let ran = fixture.run(&args);
        assert_eq!(ran.code, 2, "{what}: {ran:?}");
        assert!(ran.stderr.contains("--rounds"), "{what}: {ran:?}");
        assert!(!fixture.path().join("sub").exists(), "{what}");
        assert!(listing(&target).is_empty(), "{what}");
    }

    // a case variant of the worktree, where the file system ignores case
    if case_insensitive(outside) {
        let upper = fixture
            .path()
            .with_file_name(repo_name.to_string_lossy().to_uppercase())
            .join("kept");
        let mut args = os(&["review", "1", "--head", &head, "--rounds"]);
        args.push(upper.into());
        let ran = fixture.run(&args);
        assert_eq!(ran.code, 2, "case variant: {ran:?}");
        assert!(!fixture.path().join("kept").exists());
    }
}

#[test]
fn rounds_inside_the_main_checkout_from_a_linked_worktree_exits_2() {
    let fixture = Fixture::new();
    let linked = fixture.outside.path().join("linked");
    fixture.git(&["worktree", "add", "-q", linked.to_str().expect("UTF-8")]);
    let head = fixture.head();
    let rounds = fixture.path().join("kept");
    let mut args = os(&["review", "1", "--head", &head, "--rounds"]);
    args.push(rounds.clone().into());
    let ran = run_in(&linked, &args);
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("the main checkout"), "{ran:?}");
    assert!(!rounds.exists());
}

// ----- partial clones -----

#[test]
fn partial_clone_is_refused_before_reading() {
    let origin = Fixture::new();
    origin.git(&["config", "uploadpack.allowFilter", "true"]);
    let markers = TempDir::new().expect("a marker place");
    let marker = markers.path().join("fetched");
    let upload = markers.path().join("upload-pack.sh");
    fs::write(
        &upload,
        format!(
            "#!/bin/sh\ntouch '{}'\nexec git-upload-pack \"$@\"\n",
            marker.display()
        ),
    )
    .expect("the script");
    fs::set_permissions(&upload, fs::Permissions::from_mode(0o755)).expect("the mode");

    let home = TempDir::new().expect("a home");
    let parent = TempDir::new().expect("a parent");
    let clone = parent.path().join("clone");
    let url = format!("file://{}", origin.path().display());
    let out = git_in(
        parent.path(),
        home.path(),
        &[
            OsStr::new("clone"),
            OsStr::new("-q"),
            OsStr::new("--no-checkout"),
            OsStr::new("--filter=tree:0"),
            OsStr::new(&url),
            clone.as_os_str(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let git = |args: &[&str]| {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        git_in(&clone, home.path(), &args)
    };
    assert!(
        git(&[
            "config",
            "remote.origin.uploadpack",
            upload.to_str().expect("UTF-8")
        ])
        .status
        .success()
    );
    // a plain read of the tree fetches, running the promisor's command
    let _ = git(&["ls-tree", "-r", "HEAD"]);
    assert!(marker.exists(), "the fixture's lazy fetch did not run");
    fs::remove_file(&marker).expect("removed");

    let head = origin.head();
    let rounds = markers.path().join("rounds");
    let keep = |kind: &str| {
        let mut args = os(&[kind, "1", "--head", &head, "--rounds"]);
        args.push(rounds.clone().into());
        run_in(&clone, &args)
    };
    for kind in ["gates", "review"] {
        let ran = keep(kind);
        assert_eq!(ran.code, 2, "{kind}: {ran:?}");
        assert!(ran.stderr.contains("partial clone"), "{kind}: {ran:?}");
    }
    let unset = |key: &str| {
        let _ = git(&["config", "--unset-all", key]);
    };
    // each key alone
    unset("extensions.partialClone");
    unset("remote.origin.partialCloneFilter");
    for (key, value) in [
        ("remote.origin.promisor", "true"),
        ("remote.origin.partialCloneFilter", "tree:0"),
        ("Extensions.PartialClone", "origin"),
    ] {
        unset("remote.origin.promisor");
        unset("remote.origin.partialCloneFilter");
        unset("extensions.partialClone");
        assert!(git(&["config", key, value]).status.success());
        let ran = keep("review");
        assert_eq!(ran.code, 2, "{key}: {ran:?}");
        assert!(ran.stderr.contains("partial clone"), "{key}: {ran:?}");
    }
    assert!(!marker.exists(), "the tool fetched");
    assert!(!rounds.exists());
}

// ----- no dogfood script -----

#[test]
fn no_dogfood_script_runs() {
    let fixture = Fixture::new();
    let markers = TempDir::new().expect("a marker place");
    let script_marker = markers.path().join("script");
    let python_marker = markers.path().join("python");
    fixture.write(
        ".mintswarm/dogfood/landing/keep-round.py",
        &format!("#!/bin/sh\ntouch '{}'\n", script_marker.display()),
    );
    fixture.chmod(".mintswarm/dogfood/landing/keep-round.py", 0o755);
    fixture.git(&["add", "-A"]);
    fixture.commit("a dogfood script");
    let stubs = TempDir::new().expect("a stub place");
    for name in ["python3", "python"] {
        let stub = stubs.path().join(name);
        fs::write(
            &stub,
            format!("#!/bin/sh\ntouch '{}'\n", python_marker.display()),
        )
        .expect("the stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("the mode");
    }
    let mut path = stubs.path().as_os_str().to_owned();
    if let Some(rest) = std::env::var_os("PATH") {
        path.push(":");
        path.push(rest);
    }
    fixture.gates_job();
    fixture.review_job(false);
    for (kind, extra) in [("gates", vec![]), ("review", vec!["--no-address"])] {
        let output = Command::new(BIN)
            .arg("tool")
            .arg("keep-round")
            .args(["--worktree", "."])
            .args(fixture.args(kind, "1", &extra))
            .current_dir(fixture.path())
            .env("PATH", &path)
            .env("HOME", fixture.home.path())
            .output()
            .expect("the binary runs");
        assert_eq!(
            output.status.code(),
            Some(0),
            "{kind}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(listing(&fixture.rounds()), ["gates-1", "review-1"]);
    assert!(!script_marker.exists(), "the dogfood script ran");
    assert!(!python_marker.exists(), "Python ran");
}

#[test]
fn kept_time_comes_from_the_clock_given() {
    let fixture = Fixture::new();
    fixture.review_job(false);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(951_782_400);
    let outcome = keep_round::run_at(
        &fixture.args("review", "1", &[]),
        fixture.path(),
        at,
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(mintswarm_rules::exit::code(&outcome), 0);
    let record =
        fs::read_to_string(fixture.rounds().join("review-1/round.json")).expect("round.json");
    assert!(
        record.contains("\"kept_at\": \"2000-02-29T00:00:00Z\""),
        "{record}"
    );
}
