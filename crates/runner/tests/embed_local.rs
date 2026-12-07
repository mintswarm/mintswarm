//! `LocalEmbedder` on the real bge-small-en-v1.5 files: the pin comes from this crate's
//! `tests/fixtures/bge-small-en-v1.5.tsv`, and the files from `MINTSWARM_EMBED_DIR`'s
//! `models/`, which `cargo xtask model-fetch` fills once per checkout. The test never downloads,
//! and it fails, rather than skips, when the files are absent. The same files open through a
//! runner directory's `runner.yaml` key `embedding_model_dir`.
//!
//! `msw-tracker` runs through the built binary on a corpus the real model embedded, under OS
//! network isolation: on Linux a new network namespace, made with passwordless `sudo` and
//! dropped straight back to the test's user, or else with `unshare --user --map-root-user --net`;
//! on macOS `sandbox-exec` with every network operation denied. A wrapper counts only when a
//! connection to a listener the test holds on loopback fails under it. A host that cannot
//! isolate fails the test; it never skips.

use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};

use mintswarm_domain::corpus::{Document, DocumentKey, Fields, ItemState, ItemType, Marks, Part};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use mintswarm_runner::corpus::apply::{Change, ItemRecord};
use mintswarm_runner::corpus::embed::local::{LocalEmbedder, MODEL_NAME, ModelPin, PinnedFile};
use mintswarm_runner::corpus::embed::model_dir::{self, ModelDirError};
use mintswarm_runner::corpus::embed::{EmbedError, Embedder, ModelId};
use mintswarm_runner::corpus::store::{CorpusWriter, SourceKind};
use mintswarm_runner::corpus::trackers::SyncedTracker;

/// The pin the fixture records.
fn pin() -> ModelPin {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bge-small-en-v1.5.tsv");
    let text = fs::read_to_string(&path).expect("the pins fixture is readable");
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("file\turl\tsha256"));
    let files = lines
        .map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            assert_eq!(columns.len(), 3, "{line}");
            PinnedFile {
                name: columns[0].to_owned(),
                sha256: columns[2].to_owned(),
            }
        })
        .collect();
    ModelPin {
        name: "bge-small-en-v1.5".to_owned(),
        files,
    }
}

fn norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|&v| f64::from(v) * f64::from(v))
        .sum::<f64>()
        .sqrt()
}

#[test]
fn bge_small_embeds_unit_vectors_and_names_its_model() {
    let dir = Path::new(env!("MINTSWARM_EMBED_DIR"));
    let pin = pin();
    let mut embedder = match LocalEmbedder::open(dir, &pin) {
        Ok(embedder) => embedder,
        Err(EmbedError::MissingFile { path }) => panic!(
            "{path} is missing: run `cargo xtask model-fetch --pins \
             crates/runner/tests/fixtures/bge-small-en-v1.5.tsv --dir build` once in this checkout"
        ),
        Err(error) => panic!("cannot open the model: {error}"),
    };
    assert_eq!(embedder.dims(), 384);

    let text = "The runner embeds corpus chunks locally.";
    let query = embedder.embed_query(text).unwrap();
    let documents = embedder
        .embed_documents(&[text, "Gates run on every pull request."])
        .unwrap();
    assert_eq!(documents.len(), 2);
    for vector in std::iter::once(&query).chain(&documents) {
        assert_eq!(vector.len(), 384);
        assert!((norm(vector) - 1.0).abs() < 1e-5, "norm {}", norm(vector));
    }
    assert_ne!(query, documents[0], "the query prefix changes the vector");
    assert!(embedder.embed_documents(&[]).unwrap().is_empty());

    let model_file = dir.join("models/bge-small-en-v1.5/model.onnx");
    let model = embedder.model();
    assert_eq!(model.name, "bge-small-en-v1.5");
    assert_eq!(model.sha256, sha256_hex(&fs::read(model_file).unwrap()));
}

/// What to run when the model files are absent from this checkout.
const FETCH: &str = "run `cargo xtask model-fetch --pins \
                     crates/runner/tests/fixtures/bge-small-en-v1.5.tsv --dir build` once in this \
                     checkout";

#[test]
fn a_runner_yaml_key_opens_the_model_and_names_it() {
    let models = Path::new(env!("MINTSWARM_EMBED_DIR"))
        .join("models")
        .join(MODEL_NAME);
    let models = std::path::absolute(&models).unwrap();
    let pinned = pin();
    let expected = ModelId {
        name: MODEL_NAME.to_owned(),
        sha256: pinned
            .files
            .iter()
            .find(|file| file.name == "model.onnx")
            .expect("the pin lists model.onnx")
            .sha256
            .clone(),
    };

    let runner = tempfile::tempdir().unwrap();
    fs::create_dir(runner.path().join("models")).unwrap();
    std::os::unix::fs::symlink(&models, runner.path().join("models").join(MODEL_NAME)).unwrap();
    let relative = format!("embedding_model_dir: models/{MODEL_NAME}\n");
    let absolute = format!("embedding_model_dir: '{}'\n", models.display());
    for config in [relative, absolute] {
        fs::write(runner.path().join("runner.yaml"), &config).unwrap();
        let mut embedder = match model_dir::open(runner.path()) {
            Ok(embedder) => embedder,
            Err(ModelDirError::Open {
                source: EmbedError::MissingFile { path },
                ..
            }) => panic!("{path} is missing: {FETCH}"),
            Err(error) => panic!("cannot open the model with {config:?}: {error}"),
        };
        assert_eq!(embedder.model(), &expected, "{config:?}");
        let vectors = embedder
            .embed_documents(&["The runner reads its model from runner.yaml."])
            .unwrap();
        assert_eq!(vectors.len(), 1);
        assert_eq!(vectors[0].len(), 384);
        assert!(
            (norm(&vectors[0]) - 1.0).abs() < 1e-5,
            "norm {}",
            norm(&vectors[0])
        );
    }
}

/// The command prefixes that may run a program without network on this host, in the order
/// they are tried.
fn wrappers() -> Vec<Vec<String>> {
    let owned = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    if cfg!(target_os = "linux") {
        // Hosted CI runners (Ubuntu 24.04) refuse unprivileged user namespaces through AppArmor,
        // so `unshare --user` fails there; they do allow passwordless sudo. sudo makes only the
        // network namespace, and `setpriv` drops straight back to the invoking user and groups
        // before the program runs, so what it writes stays owned by the test's user.
        let id = |flag: &str| {
            let output = Command::new("id").arg(flag).output().expect("`id` runs");
            assert!(output.status.success(), "id {flag}: {}", ran(&output));
            String::from_utf8(output.stdout)
                .expect("`id` prints UTF-8")
                .trim()
                .to_owned()
        };
        let (uid, gid) = (id("-u"), id("-g"));
        vec![
            owned(&[
                "sudo",
                "-n",
                "unshare",
                "--net",
                "--",
                "setpriv",
                &format!("--reuid={uid}"),
                &format!("--regid={gid}"),
                "--init-groups",
            ]),
            owned(&["unshare", "--user", "--map-root-user", "--net", "--"]),
        ]
    } else if cfg!(target_os = "macos") {
        vec![owned(&[
            "sandbox-exec",
            "-p",
            "(version 1)(allow default)(deny network*)",
        ])]
    } else {
        panic!("no network isolation is known for this host");
    }
}

/// `program` with `args` under `wrapper`.
fn isolated(wrapper: &[String], program: &str, args: &[&str]) -> Command {
    let mut command = Command::new(&wrapper[0]);
    command.args(&wrapper[1..]).arg(program).args(args);
    command
}

/// The first wrapper under which a program runs and cannot reach a listener on loopback; a
/// panic listing every attempt when none does.
fn isolation() -> Vec<String> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener binds");
    let port = listener
        .local_addr()
        .expect("the listener has an address")
        .port();
    let connect = format!("exec 3<>/dev/tcp/127.0.0.1/{port}");
    // the probe is meaningful: without isolation it connects
    let open = Command::new("bash")
        .args(["-c", &connect])
        .output()
        .expect("bash runs");
    assert!(
        open.status.success(),
        "the probe cannot connect without isolation: {}",
        ran(&open)
    );
    let mut tried = Vec::new();
    for wrapper in wrappers() {
        let runs = isolated(&wrapper, "true", &[])
            .output()
            .expect("the isolation wrapper starts");
        if !runs.status.success() {
            tried.push(format!("{}: cannot run: {}", wrapper.join(" "), ran(&runs)));
            continue;
        }
        let probe = isolated(&wrapper, "bash", &["-c", &connect])
            .output()
            .expect("the isolation wrapper starts");
        if probe.status.success() {
            tried.push(format!("{}: still connects", wrapper.join(" ")));
            continue;
        }
        return wrapper;
    }
    panic!(
        "this host cannot run a process without network:\n{}",
        tried.join("\n")
    );
}

fn ran(output: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn msw_tracker_needs_no_network() {
    let wrapper = isolation();

    let models = Path::new(env!("MINTSWARM_EMBED_DIR"))
        .join("models")
        .join(MODEL_NAME);
    let models = std::path::absolute(&models).unwrap();
    let runner = tempfile::tempdir().unwrap();
    fs::write(
        runner.path().join("runner.yaml"),
        format!("embedding_model_dir: '{}'\n", models.display()),
    )
    .unwrap();
    let mut embedder = match model_dir::open(runner.path()) {
        Ok(embedder) => embedder,
        Err(ModelDirError::Open {
            source: EmbedError::MissingFile { path },
            ..
        }) => panic!("{path} is missing: {FETCH}"),
        Err(error) => panic!("cannot open the model: {error}"),
    };

    let tracker = TrackerKey::new("widgets").unwrap();
    let fields = Fields {
        title: "Offline corpus search".to_owned(),
        item_type: Some(ItemType::Implementation),
        state: ItemState::Open,
        labels: Vec::new(),
        milestone: None,
        role: TrackerRole::Tracking,
    };
    let mut writer = CorpusWriter::open(runner.path(), SourceKind::GitHub).unwrap();
    writer
        .apply(
            &Change::Item {
                seq: 1,
                item: ItemRecord {
                    tracker_key: tracker.clone(),
                    number: IssueNumber(1),
                    fields: fields.clone(),
                    url: "https://github.com/acme/widgets/issues/1".to_owned(),
                    author_trusted: true,
                    edges: Vec::new(),
                },
            },
            &mut embedder,
        )
        .unwrap();
    writer
        .apply(
            &Change::Upsert {
                seq: 2,
                document: Document {
                    key: DocumentKey {
                        tracker_key: tracker.clone(),
                        number: IssueNumber(1),
                        part: Part::Item,
                    },
                    text: format!(
                        "{}\n\nThe runner searches its local corpus without any network.",
                        fields.title
                    ),
                    fields,
                    marks: Marks::default(),
                },
                comment: None,
            },
            &mut embedder,
        )
        .unwrap();
    writer
        .finish_pass(
            &[SyncedTracker {
                tracker_key: tracker,
                locator: "acme/widgets".to_owned(),
                role: TrackerRole::Tracking,
                since: None,
            }],
            &[],
            None,
        )
        .unwrap();
    drop(writer);

    let worktree = tempfile::tempdir().unwrap();
    let job = worktree.path().join(".mintswarm/job");
    fs::create_dir_all(job.join("inputs")).unwrap();
    fs::write(
        job.join("inputs/attempt.json"),
        serde_json::json!({"stage": "plan", "round": 1}).to_string(),
    )
    .unwrap();

    // from neither the work directory nor the worktree
    let elsewhere = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let mut argv = vec![
            "--work-dir",
            runner.path().to_str().unwrap(),
            "tool",
            "tracker",
            "--worktree",
            worktree.path().to_str().unwrap(),
        ];
        argv.extend_from_slice(args);
        isolated(&wrapper, env!("CARGO_BIN_EXE_mintswarm-runner"), &argv)
            .current_dir(elsewhere.path())
            .output()
            .expect("the runner runs isolated")
    };
    let search = run(&["search", "local corpus network"]);
    assert_eq!(search.status.code(), Some(0), "{}", ran(&search));
    let stdout = String::from_utf8_lossy(&search.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("| 1 | widgets | 1 |")),
        "{}",
        ran(&search)
    );
    let view = run(&["view", "1"]);
    assert_eq!(view.status.code(), Some(0), "{}", ran(&view));
    assert!(
        String::from_utf8_lossy(&view.stdout)
            .contains("The runner searches its local corpus without any network."),
        "{}",
        ran(&view)
    );
    let log = fs::read_to_string(job.join("records/tracker-plan-r1.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2);
}
