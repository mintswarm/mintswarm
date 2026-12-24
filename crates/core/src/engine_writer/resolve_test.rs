//! The resolver without a database: which documents it opens, the order of its writes, and the
//! live jobs of a rewind chain that a deletion keeps. Beside it, the check that no production
//! file outside the module names the writer.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_config::parse_yaml;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::{
    Deletion, DeletionReason, Frame, FrameState, LiveJob, LiveWork, Owner, Plan, RunState,
};
use mintswarm_domain::ids::{FrameId, JobId, ResourceId, RunId};
use mintswarm_domain::pipeline::load::{
    CallPlace, CompiledProgram, DocumentSet, LoadContext, LoadInput, PlaceChain, PlaceStep, compile,
};
use mintswarm_domain::pipeline::{CallPath, Name};
use uuid::Uuid;

use super::convert::RevisionIds;
use super::load::Loaded;
use super::resolve::{Context, Finished, Refusal, Write, document, resolve};
use crate::blob::{BlobStore, MemoryBlobs};
use crate::queue::ItemJobs;
use crate::runs::DocumentFacts;

/// The head of every test program: its version and its agents, `editor` the one that declares
/// `edit`.
const HEAD: &str = "version: 1\nagents:\n  coder: {}\n  editor: { capabilities: [edit] }\nartefacts:\n  plan: { frontmatter: { builtin: plan_data } }\n";

/// The program `definitions` compiles to, after [`HEAD`], with `approve` and `approve_pr` as
/// tracker actions.
pub(super) fn program(definitions: &str) -> CompiledProgram {
    let text = format!("{HEAD}{definitions}");
    let path = "pipelines/p.yaml".to_owned();
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![(
                path.clone(),
                parse_yaml(&text).expect("the program is YAML"),
            )],
            listing: [(path.clone(), sha256_hex(path.as_bytes()))].into(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    };
    compile(
        input,
        &LoadContext::default().with_tracker_actions(["approve", "approve_pr"]),
    )
    .unwrap_or_else(|errors| panic!("the program compiles: {errors:#?}"))
}

/// One agent call.
const ONE: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
"#;

fn name(text: &str) -> Name {
    Name::parse(text).expect("a name")
}

fn uuid() -> String {
    Uuid::now_v7().hyphenated().to_string()
}

#[tokio::test]
async fn only_the_three_data_kinds_are_opened() {
    let program = program(ONE);
    let blobs = MemoryBlobs::new();
    let missing = "0".repeat(64);
    for kind in ["plan", "address", "analysis", "handoff"] {
        let read = document(&program, &name(kind), &missing, &blobs)
            .await
            .expect("the blob store answers");
        assert!(
            matches!(read, Ok(DocumentFacts::None | DocumentFacts::Kind(_))),
            "a {kind} document is never opened: {read:?}"
        );
    }
    let refused = document(&program, &name("review_result"), &missing, &blobs)
        .await
        .expect("the blob store answers");
    assert!(matches!(refused, Err(Refusal::Document(_))), "{refused:?}");
    let text = b"findings: [".to_vec();
    let sha = sha256_hex(&text);
    blobs.put(&sha, &text).await.expect("the blob is stored");
    let unreadable = document(&program, &name("review_result"), &sha, &blobs)
        .await
        .expect("the blob store answers");
    assert!(
        matches!(unreadable, Err(Refusal::Document(_))),
        "{unreadable:?}"
    );
}

/// A loaded run with a root frame of `p` and the live `jobs`.
fn loaded(jobs: Vec<LiveJob>) -> Loaded {
    Loaded {
        state: RunState {
            run: RunId(uuid()),
            closing: None,
            frames: vec![Frame {
                id: FrameId(uuid()),
                path: CallPath(vec![name("p")]),
                entered_by: None,
                state: FrameState::entered(),
            }],
            revisions: Vec::new(),
            resources: Vec::new(),
            results: Vec::new(),
            jobs,
            previous: None,
        },
        opening: None,
        ids: RevisionIds::default(),
        jobs: HashMap::new(),
        item: ItemJobs {
            jobs: Vec::new(),
            edges: Vec::new(),
            prepare: None,
            release: None,
        },
    }
}

/// A live call job at `site`, in a rewind chain when `rewind` holds.
fn call(id: &str, frame: &FrameId, site: &str, rewind: bool) -> LiveJob {
    let steps = if rewind {
        vec![PlaceStep {
            chain: PlaceChain::Rewind { run: 1 },
            index: 0,
        }]
    } else {
        Vec::new()
    };
    LiveJob {
        id: JobId(id.to_owned()),
        leased: false,
        work: LiveWork::Call {
            frame: frame.clone(),
            place: CallPlace {
                pass: 1,
                site: name(site),
                steps,
            },
            late: false,
            assessment: false,
            timeouts: Vec::new(),
            timed_out: false,
        },
        cause: None,
        blocks: Vec::new(),
    }
}

/// The writes `plan` resolves to against `loaded`.
async fn writes(plan: &Plan, loaded: &Loaded) -> Vec<Write> {
    let program = program(ONE);
    let project = mintswarm_domain::ids::ProjectId("p".to_owned());
    let issue = mintswarm_domain::ids::IssueNumber(7);
    let context = Context {
        program: &program,
        loaded,
        finished: &Finished::default(),
        bases: None,
        item: (&project, &issue),
        admitted: true,
    };
    resolve(plan, &context, &MemoryBlobs::new())
        .await
        .expect("the plan resolves")
        .expect("nothing is refused")
}

#[tokio::test]
async fn moves_are_written_before_deletions() {
    let loaded = loaded(Vec::new());
    let plan = Plan {
        moved: vec![(ResourceId(uuid()), Owner::WorkItem)],
        deletions: vec![Deletion {
            job: JobId("5".to_owned()),
            reason: DeletionReason::Withdrawn,
        }],
        ..Plan::default()
    };
    let writes = writes(&plan, &loaded).await;
    let at = |found: fn(&Write) -> bool| writes.iter().position(found).expect("the write");
    let moved = at(|write| matches!(write, Write::Move { .. }));
    let deleted = at(|write| matches!(write, Write::Delete { .. }));
    let guard = at(|write| matches!(write, Write::Guard));
    let ended = at(|write| matches!(write, Write::End { .. }));
    assert!(
        ended < moved && moved < deleted && deleted < guard,
        "{writes:#?}"
    );
    assert!(
        matches!(writes.last(), Some(Write::Grants)),
        "the grants are last"
    );
}

#[tokio::test]
async fn a_rewind_chains_human_call_is_kept_from_a_deletion() {
    let mut state = loaded(Vec::new());
    let root = state.state.frames[0].id.clone();
    state.state.jobs = vec![
        call("1", &root, "a", true),
        call("2", &root, "a", false),
        call("3", &root, "a", true),
    ];
    let plan = Plan {
        deletions: vec![
            Deletion {
                job: JobId("2".to_owned()),
                reason: DeletionReason::Withdrawn,
            },
            Deletion {
                job: JobId("3".to_owned()),
                reason: DeletionReason::Withdrawn,
            },
        ],
        ..Plan::default()
    };
    let writes = writes(&plan, &state).await;
    let Some(Write::Delete { jobs, keep, .. }) = writes
        .iter()
        .find(|write| matches!(write, Write::Delete { .. }))
    else {
        panic!("no deletion: {writes:#?}");
    };
    assert_eq!(jobs, &[JobId("2".to_owned()), JobId("3".to_owned())]);
    assert_eq!(
        keep,
        &[JobId("1".to_owned())],
        "a rewind chain's job the plan does not name is kept"
    );
}

/// Every `.rs` file under `dir`, recursively.
fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The writer is `pub(crate)`, so only this crate's sources can name it.
#[test]
fn no_production_file_outside_the_module_names_the_writer() {
    // gate-inputs: none
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let module = src.join("engine_writer");
    let mut files = Vec::new();
    sources(&src, &mut files);
    assert!(
        files.len() > 50,
        "the crate's sources are found: {}",
        files.len()
    );
    let named: Vec<&PathBuf> = files
        .iter()
        .filter(|file| !file.starts_with(&module))
        .filter(|file| **file != src.join("engine_writer.rs"))
        .filter(|file| **file != src.join("lib.rs"))
        .filter(|file| {
            !file
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("_test.rs"))
        })
        .filter(|file| fs::read_to_string(file).is_ok_and(|text| text.contains("engine_writer")))
        .collect();
    assert!(
        named.is_empty(),
        "production files name the writer: {named:?}"
    );
}

#[tokio::test]
async fn deadline_and_withdrawn_go_in_calls_of_their_own() {
    use mintswarm_domain::interaction::Extent;

    let loaded = loaded(Vec::new());
    let plan = Plan {
        deletions: vec![
            Deletion {
                job: JobId("5".to_owned()),
                reason: DeletionReason::Withdrawn,
            },
            Deletion {
                job: JobId("6".to_owned()),
                reason: DeletionReason::Deadline,
            },
            Deletion {
                job: JobId("7".to_owned()),
                reason: DeletionReason::Withdrawn,
            },
        ],
        ..Plan::default()
    };
    let writes = writes(&plan, &loaded).await;
    let deletions: Vec<_> = writes
        .iter()
        .filter_map(|write| match write {
            Write::Delete { rule, jobs, .. } => Some((rule, jobs)),
            _ => None,
        })
        .collect();
    assert_eq!(deletions.len(), 2, "one call per reason: {writes:#?}");
    let (deadline, late) = (&deletions[0], &deletions[1]);
    assert_eq!(deadline.0.ending, DeletionReason::Deadline);
    assert_eq!(deadline.1, &vec![JobId("6".to_owned())]);
    assert_eq!(late.0.ending, DeletionReason::Withdrawn);
    assert_eq!(late.1, &vec![JobId("5".to_owned()), JobId("7".to_owned())]);
    for (rule, _) in &deletions {
        assert_eq!(
            rule.extent,
            Extent::Run,
            "a run's deletion leaves what outlives it"
        );
        assert!(!rule.reason.trim().is_empty(), "each rule has its reason");
    }
}

#[tokio::test]
async fn an_index_out_of_range_is_refused() {
    use mintswarm_domain::engine::{Closing, EdgeEnd, EdgeReason, JobRef, NewEdge, RunEnding};

    let loaded = loaded(Vec::new());
    let program = program(ONE);
    let project = mintswarm_domain::ids::ProjectId("p".to_owned());
    let issue = mintswarm_domain::ids::IssueNumber(7);
    let context = Context {
        program: &program,
        loaded: &loaded,
        finished: &Finished::default(),
        bases: None,
        item: (&project, &issue),
        admitted: true,
    };
    let edge = Plan {
        edges: vec![NewEdge {
            blocked: EdgeEnd::Job(JobRef::New(3)),
            blocker: EdgeEnd::Release,
            reason: EdgeReason::Pipeline,
        }],
        ..Plan::default()
    };
    let heir = Plan {
        closing: Some(Closing {
            ending: RunEnding::Failed,
            heir: Some(Owner::Interaction(JobRef::New(0))),
            worktree_lost: false,
        }),
        ..Plan::default()
    };
    for (what, plan) in [("an edge", edge), ("an heir", heir)] {
        let refused = resolve(&plan, &context, &MemoryBlobs::new()).await;
        assert!(
            matches!(refused, Err(super::WriterError::Step(_))),
            "{what}: {refused:?}"
        );
    }
}

#[tokio::test]
async fn a_close_comes_before_the_pins_and_the_grants() {
    use mintswarm_domain::engine::RunEnding;

    let loaded = loaded(Vec::new());
    let plan = Plan {
        closed: Some(RunEnding::Rematched),
        clear_pins: true,
        clear_home: true,
        ..Plan::default()
    };
    let writes = writes(&plan, &loaded).await;
    let at = |found: fn(&Write) -> bool| writes.iter().position(found).expect("the write");
    let guard = at(|write| matches!(write, Write::Guard));
    let close = at(|write| {
        matches!(
            write,
            Write::Close {
                clear_home: true,
                ..
            }
        )
    });
    let pins = at(|write| matches!(write, Write::ClearPins));
    let grants = at(|write| matches!(write, Write::Grants));
    assert!(
        guard < close && close < pins && pins < grants,
        "{writes:#?}"
    );
    assert_eq!(grants, writes.len() - 1, "the grants are last");
    assert!(
        !writes.iter().any(|write| matches!(write, Write::ClearHome)),
        "the close clears the home itself"
    );
}
