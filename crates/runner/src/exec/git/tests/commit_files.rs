//! `commit_files`: a commit on a base with changed, added and deleted files, no ref moved.

use mintswarm_domain::vcs::{Identity, Vcs};

use super::{Fixture, path};
use crate::exec::git::FileChange;

#[test]
fn files_are_committed_on_the_base_without_moving_a_ref() {
    let fixture = Fixture::new();
    let store = fixture.fetched_store("commit-files");
    let before = store.list_tree(&fixture.main).unwrap();
    let deleted = before[0].path.clone();
    let who = Identity {
        name: "bee[bot]".to_owned(),
        email: "1+bee[bot]@users.noreply.github.com".to_owned(),
    };
    let changes = [
        FileChange {
            path: path(b".mintswarm/glossary.yaml"),
            content: Some(b"terms: []\n".to_vec()),
        },
        FileChange {
            path: deleted.clone(),
            content: None,
        },
    ];
    let commit = store
        .commit_files(&fixture.main, &changes, "docs: glossary\n", &who)
        .unwrap();
    assert_eq!(
        store
            .read_blob(&commit, &path(b".mintswarm/glossary.yaml"))
            .unwrap(),
        Some(b"terms: []\n".to_vec())
    );
    assert_eq!(store.read_blob(&commit, &deleted).unwrap(), None);
    let info = store.read_commit(&commit).unwrap();
    assert_eq!(info.parents, vec![fixture.main.clone()]);
    assert_eq!(info.author.name, "bee[bot]");
    assert_eq!(info.author.email, "1+bee[bot]@users.noreply.github.com");
    // Nothing else moved: the base still lists what it did.
    assert_eq!(store.list_tree(&fixture.main).unwrap(), before);
}
