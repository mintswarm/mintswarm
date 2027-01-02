//! The memory store's clone against a fixture store and a seeded `FakePlane`: clone and refetch,
//! the token only in git's environment, reads at a revision with their skips, recall at a
//! revision and its log, the errors before facts, without a memory store and for a store branch
//! the remote lacks, and fetches that run one at a time, an abandoned one included.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use mintswarm_domain::memory::{Created, Provenance, Scope};
use mintswarm_rules::memory::write;

use super::{
    BOUND, BRANCH, Log, Source, TOKEN_TEXT, clone_in, connected, memory, plane, script, session,
};
use crate::memory::store::StoreCloneError;

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files
}

/// Whether `bytes` holds `needle`.
fn holds(bytes: &[u8], needle: &str) -> bool {
    bytes
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[tokio::test]
async fn fetch_clones_under_the_store_and_a_second_fetch_reads_the_new_commit() {
    let mut source = Source::new();
    source.add_memory(&memory("First", Scope::Project, "one"));
    let first = source.commit();
    let plane = plane(Some(source.url())).await;
    let session_log = Log::default();
    let session = connected(&plane, &session_log).await;
    let log = Log::default();
    let (_tmp, runner, clone) = clone_in(&log);

    let head = clone.fetch(&session).await.unwrap();
    assert_eq!(head, first);
    let store = runner.join("memory/store.git");
    assert!(store.join("HEAD").is_file(), "a bare repository");
    assert!(!store.join(".git").exists());
    let mode = std::fs::metadata(&store).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o700);
    assert_eq!(clone.read_at(&head).unwrap().len(), 1);

    let (path, _) = source.add_memory(&memory("Second", Scope::Project, "two"));
    let second = source.commit();
    let head = clone.head(&session).await.unwrap();
    assert_eq!(head, second);
    let read = clone.read_at(&head).unwrap();
    assert_eq!(read.len(), 2);
    assert!(read.iter().any(|stored| stored.path == path));
}

#[tokio::test]
async fn fetch_passes_the_token_only_through_the_environment() {
    let mut source = Source::new();
    source.add_memory(&memory("First", Scope::Project, "one"));
    let first = source.commit();
    let plane = plane(Some(source.url())).await;
    let session_log = Log::default();
    let session = connected(&plane, &session_log).await;
    let log = Log::default();
    let (tmp, runner, mut clone) = clone_in(&log);
    let calls = tmp.path().join("calls.log");
    let teed = tmp.path().join("git-output.log");
    let wrapper = tmp.path().join("git-wrapper");
    script(
        &wrapper,
        &format!(
            r#"{{ printf 'argv:'; printf ' %s' "$@"; printf '\n'; if [ -n "${{MSW_TOKEN+x}}" ]; then echo 'token: set'; else echo 'token: unset'; fi; }} >> '{calls}'
out=$(mktemp) err=$(mktemp)
git "$@" > "$out" 2> "$err"
status=$?
cat "$out"; cat "$err" >&2
cat "$out" "$err" >> '{teed}'
rm -f "$out" "$err"
exit $status"#,
            calls = calls.display(),
            teed = teed.display(),
        ),
    );
    clone.git_mut().set_program(&wrapper);

    assert_eq!(clone.fetch(&session).await.unwrap(), first);

    let calls = std::fs::read_to_string(&calls).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    let fetch_at = lines
        .iter()
        .position(|line| line.starts_with("argv:") && line.contains(" fetch "))
        .expect("git fetch ran");
    assert_eq!(lines[fetch_at + 1], "token: set");
    assert!(!calls.contains(TOKEN_TEXT), "a token on argv or in a URL");
    for file in files_under(&runner) {
        let bytes = std::fs::read(&file).unwrap();
        assert!(!holds(&bytes, TOKEN_TEXT), "a token in {}", file.display());
    }
    let teed = std::fs::read(&teed).unwrap_or_default();
    assert!(!holds(&teed, TOKEN_TEXT), "a token in git's output");
    assert!(!session_log.text().contains(TOKEN_TEXT));
    assert!(!log.text().contains(TOKEN_TEXT));
}

#[tokio::test]
async fn read_at_parses_memories_and_skips_bad_files() {
    let mut source = Source::new();
    let mut full = memory(
        "Run the runner's tests with nextest",
        Scope::Component("runner".to_owned()),
        "The body.\nSecond line.\n",
    );
    full.applies_when = Some("a stage runs the runner's tests".to_owned());
    full.paths = vec!["crates/runner/tests/memory.rs".to_owned()];
    full.evidence = Some("cargo test runs every test in one process".to_owned());
    full.provenance = Provenance::Job {
        job: "j-1".to_owned(),
        step: "implement".to_owned(),
        pin: "0123abc".to_owned(),
    };
    full.created = Created::parse("2026-12-01T09:30:00Z").unwrap();
    let (path, text) = source.add_memory(&full);
    source.add(
        "memories/project/broken.md",
        "100644",
        b"no front matter here\n",
    );
    let misplaced = write(&memory(
        "Misplaced",
        Scope::Component("runner".to_owned()),
        "body",
    ));
    source.add(
        "memories/project/misplaced.md",
        "100644",
        misplaced.as_bytes(),
    );
    let unknown = text.replacen("title:", "secret_marker_key: \"x\"\ntitle:", 1);
    source.add("memories/project/unknown.md", "100644", unknown.as_bytes());
    source.add("memories/project/link.md", "120000", path.as_bytes());
    source.add("memories/project/module", "160000", b"a submodule");
    source.add("README.md", "100644", b"not a memory\n");
    let head = source.commit();
    let plane = plane(Some(source.url())).await;
    let session = connected(&plane, &Log::default()).await;
    let log = Log::default();
    let (_tmp, _runner, clone) = clone_in(&log);
    assert_eq!(clone.fetch(&session).await.unwrap(), head);

    let read = clone.read_at(&head).unwrap();
    assert_eq!(read.len(), 1, "{read:?}");
    let stored = &read[0];
    assert_eq!(stored.memory, full);
    assert_eq!(stored.path, path);
    assert_eq!(stored.text, text);
    assert_eq!(
        stored.sha256,
        crate::corpus::stored::sha256_hex(&text),
        "the sha256 of the file's bytes"
    );
    assert_eq!(stored.sha256.len(), 64);

    let logged = log.text();
    let skips: Vec<&str> = logged
        .lines()
        .filter(|line| line.starts_with("mintswarm-runner: skipped memory "))
        .collect();
    assert_eq!(skips.len(), 5, "{logged}");
    assert!(
        skips
            .iter()
            .any(|line| line.contains("memories/project/broken.md"))
    );
    assert!(
        skips
            .iter()
            .any(|line| line.contains("memories/project/misplaced.md")
                && line.ends_with("path is not its scope's path"))
    );
    assert!(
        skips
            .iter()
            .any(|line| line.contains("memories/project/unknown.md")
                && line.ends_with("front matter has an unknown key"))
    );
    assert!(!logged.contains("secret_marker_key"), "{logged}");
    for other in ["memories/project/link.md", "memories/project/module"] {
        assert!(
            skips
                .iter()
                .any(|line| line.contains(other) && line.ends_with("not a regular file")),
            "{logged}"
        );
    }
}

#[tokio::test]
async fn recall_at_an_old_revision_does_not_see_later_memories() {
    let mut source = Source::new();
    let (one, _) = source.add_memory(&memory("One", Scope::Project, "use nextest"));
    let old = source.commit();
    let plane = plane(Some(source.url())).await;
    let session = connected(&plane, &Log::default()).await;
    let (_tmp, _runner, clone) = clone_in(&Log::default());
    assert_eq!(clone.fetch(&session).await.unwrap(), old);
    let (two, _) = source.add_memory(&memory("Two", Scope::Project, "nextest too"));
    let new = source.commit();
    assert_eq!(clone.fetch(&session).await.unwrap(), new);

    let at_old = clone.recall(&old, "nextest", &[], 10).unwrap();
    assert_eq!(
        at_old.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(),
        [one.as_str()]
    );
    let at_new = clone.recall(&new, "nextest", &[], 10).unwrap();
    let mut paths: Vec<&str> = at_new.iter().map(|s| s.path.as_str()).collect();
    paths.sort_unstable();
    let mut expected = [one.as_str(), two.as_str()];
    expected.sort_unstable();
    assert_eq!(paths, expected);
}

#[tokio::test]
async fn recall_logs_its_query_and_the_returned_hashes() {
    let mut source = Source::new();
    source.add_memory(&memory("Alpha", Scope::Project, "nextest runs"));
    source.add_memory(&memory("Beta", Scope::Project, "nextest again"));
    source.add_memory(&memory("Gamma", Scope::Project, "unrelated"));
    let head = source.commit();
    let plane = plane(Some(source.url())).await;
    let session = connected(&plane, &Log::default()).await;
    let log = Log::default();
    let (_tmp, _runner, clone) = clone_in(&log);
    assert_eq!(clone.fetch(&session).await.unwrap(), head);

    let all = clone.read_at(&head).unwrap();
    let found = clone
        .recall(&head, "nextest \"quoted\"\nnext line", &[], 10)
        .unwrap();
    assert_eq!(found.len(), 2);
    let logged = log.text();
    let recalls: Vec<&str> = logged
        .lines()
        .filter(|line| line.starts_with("mintswarm-runner: recall at "))
        .collect();
    assert_eq!(recalls.len(), 1, "{logged}");
    let line = recalls[0];
    assert!(line.contains(&head.0));
    assert!(
        line.contains(r#"query "nextest \"quoted\"\nnext line""#),
        "{line}"
    );
    for stored in &all {
        let returned = found.iter().any(|f| f.sha256 == stored.sha256);
        assert_eq!(line.contains(&stored.sha256), returned, "{line}");
    }
}

#[tokio::test]
async fn fetch_before_the_session_has_facts_is_not_connected() {
    let log = Log::default();
    let session = session("http://127.0.0.1:1", &log);
    let (_tmp, _runner, clone) = clone_in(&Log::default());
    let error = clone.fetch(&session).await.unwrap_err();
    assert!(matches!(error, StoreCloneError::NotConnected), "{error:?}");
}

#[tokio::test]
async fn fetch_without_a_memory_store_is_no_memory_store() {
    let plane = plane(None).await;
    let session = connected(&plane, &Log::default()).await;
    let (_tmp, _runner, clone) = clone_in(&Log::default());
    let error = clone.fetch(&session).await.unwrap_err();
    assert!(matches!(error, StoreCloneError::NoMemoryStore), "{error:?}");
}

#[tokio::test]
async fn fetch_of_a_branch_the_remote_lacks_names_the_branch() {
    // The source has no commit, so its store branch does not exist.
    let source = Source::new();
    let plane = plane(Some(source.url())).await;
    let session = connected(&plane, &Log::default()).await;
    let (_tmp, _runner, clone) = clone_in(&Log::default());
    let error = clone.fetch(&session).await.unwrap_err();
    let StoreCloneError::BranchMissing { branch, source } = &error else {
        panic!("not BranchMissing: {error:?}");
    };
    assert_eq!(branch, BRANCH);
    assert!(source.is_missing_remote_ref(), "{source:?}");
    assert!(
        error.to_string().contains(&format!("`{BRANCH}`")),
        "{error}"
    );
}

#[tokio::test]
async fn concurrent_fetches_both_return_the_head() {
    let mut source = Source::new();
    source.add_memory(&memory("First", Scope::Project, "one"));
    let head = source.commit();
    let plane = plane(Some(source.url())).await;
    let session = connected(&plane, &Log::default()).await;
    let (_tmp, _runner, clone) = clone_in(&Log::default());
    let (a, b) = tokio::time::timeout(BOUND, async {
        tokio::join!(clone.fetch(&session), clone.fetch(&session))
    })
    .await
    .expect("both fetches end within the bound");
    assert_eq!(a.unwrap(), head);
    assert_eq!(b.unwrap(), head);
}

#[tokio::test]
async fn an_abandoned_fetch_keeps_the_lock_until_git_ends() {
    let mut source = Source::new();
    source.add_memory(&memory("First", Scope::Project, "one"));
    let head = source.commit();
    let plane = plane(Some(source.url())).await;
    let session = connected(&plane, &Log::default()).await;
    let (tmp, _runner, mut clone) = clone_in(&Log::default());
    let order = tmp.path().join("order.log");
    let wrapper = tmp.path().join("git-wrapper");
    script(
        &wrapper,
        &format!(
            r#"sub=
skip=
for arg in "$@"; do
  if [ -n "$skip" ]; then skip=; continue; fi
  case "$arg" in
    -c) skip=1 ;;
    -*) ;;
    *) sub=$arg; break ;;
  esac
done
if [ "$sub" = fetch ]; then
  echo start >> '{order}'
  sleep 1
  echo end >> '{order}'
fi
exec git "$@""#,
            order = order.display(),
        ),
    );
    clone.git_mut().set_program(&wrapper);

    tokio::time::timeout(BOUND, async {
        let started = async {
            loop {
                let text = std::fs::read_to_string(&order).unwrap_or_default();
                if text.lines().any(|line| line == "start") {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = clone.fetch(&session) => panic!("the first fetch ended before it was dropped"),
            () = started => {}
        }
        assert_eq!(clone.fetch(&session).await.unwrap(), head);
    })
    .await
    .expect("the fetches end within the bound");

    let text = std::fs::read_to_string(&order).unwrap();
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        ["start", "end", "start", "end"]
    );
}
