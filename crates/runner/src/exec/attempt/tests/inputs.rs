//! The job inputs: written fresh for each attempt, recorded as the manifest, and a change by the
//! harness reported as a warning; the write's refusals and the changes it reports.

use std::time::Duration;

use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use tempfile::TempDir;

use super::{World, issue_input, replies, spec, valid_reply, warnings};
use crate::exec::attempt::inputs::sha256_hex;
use crate::exec::attempt::{
    Change, InputError, InputFile, InputSet, SupervisorSettings, changes, inputs_dir,
};

const ORIGINAL: &str = "the issue as fetched\n";

#[tokio::test]
async fn a_changed_input_is_a_warning_and_the_next_attempt_gets_fresh_copies() {
    let world = World::new();
    let settings = SupervisorSettings::default();
    let overwrite = format!(
        "printf 'edited\\n' > .mintswarm/job/inputs/issue.md\n{}",
        replies(&valid_reply())
    );
    let first = world.adapter(&overwrite, "");
    let report = world
        .run(
            &first,
            &spec("a-1", issue_input(ORIGINAL), Duration::from_secs(30)),
            &settings,
        )
        .await;
    assert_eq!(report.outcome, AttemptOutcomeKind::Succeeded, "{report:?}");
    assert_eq!(report.changes, [Change::Changed("issue.md".to_owned())]);
    let warned = warnings(&world.events("a-1"));
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(
        warned[0].contains(".mintswarm/job/inputs/issue.md"),
        "{}",
        warned[0]
    );
    let rows = world.store.lock().unwrap().inputs("job-1", "a-1").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "issue.md");
    assert_eq!(rows[0].sha256, sha256_hex(ORIGINAL.as_bytes()));
    assert_eq!(rows[0].source, "tracker");

    let copy = format!(
        "cat .mintswarm/job/inputs/issue.md > \"$FAKE_DIR/seen\"\n{}",
        replies(&valid_reply())
    );
    let second = world.adapter(&copy, "");
    let report = world
        .run(
            &second,
            &spec("a-2", issue_input(ORIGINAL), Duration::from_secs(30)),
            &settings,
        )
        .await;
    assert_eq!(report.outcome, AttemptOutcomeKind::Succeeded, "{report:?}");
    assert_eq!(
        std::fs::read_to_string(world.fake_dir.join("seen")).unwrap(),
        ORIGINAL
    );
    assert!(warnings(&world.events("a-2")).is_empty());
}

fn file(path: &str) -> InputFile {
    InputFile {
        path: path.to_owned(),
        bytes: b"x".to_vec(),
        source: "test".to_owned(),
    }
}

#[test]
fn input_paths_must_be_plain_and_relative() {
    for refused in [
        "",
        "/etc/passwd",
        "../x",
        "a/../b",
        "./a",
        "a/./b",
        "a/.",
        "a//b",
        "a/",
    ] {
        assert!(
            matches!(InputSet::new([file(refused)]), Err(InputError::Path(_))),
            "{refused:?}"
        );
    }
    assert!(matches!(
        InputSet::new([file("a"), file("a")]),
        Err(InputError::Twice(_))
    ));
    assert!(matches!(
        InputSet::new([file("a"), file("a/b")]),
        Err(InputError::Twice(_))
    ));
    InputSet::new([file("a.md"), file("artefacts/plan.md")]).unwrap();
}

#[test]
fn a_symlinked_mintswarm_directory_is_refused_and_nothing_is_written() {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path().join("tree");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, tree.join(".mintswarm")).unwrap();
    let set = InputSet::new([file("issue.md")]).unwrap();
    assert!(matches!(set.write_fresh(&tree), Err(InputError::Unsafe(_))));
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

    let tree = tmp.path().join("tree-2");
    std::fs::create_dir_all(tree.join(".mintswarm")).unwrap();
    std::fs::write(tree.join(".mintswarm/job"), b"a file").unwrap();
    assert!(matches!(set.write_fresh(&tree), Err(InputError::Unsafe(_))));
}

#[test]
fn a_fresh_write_replaces_what_was_there_and_changes_lists_removed_and_added() {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path();
    let set = InputSet::new([file("issue.md"), file("artefacts/plan.md")]).unwrap();
    let manifest = set.write_fresh(tree).unwrap();
    assert!(changes(tree, &manifest).is_empty());
    let dir = inputs_dir(tree);
    std::fs::remove_file(dir.join("artefacts/plan.md")).unwrap();
    std::fs::write(dir.join("extra.md"), b"new").unwrap();
    assert_eq!(
        changes(tree, &manifest),
        [
            Change::Removed("artefacts/plan.md".to_owned()),
            Change::Added("extra.md".to_owned()),
        ]
    );
    let again = set.write_fresh(tree).unwrap();
    assert_eq!(again, manifest);
    assert!(changes(tree, &again).is_empty());
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(dir.join("issue.md"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o644);
}
