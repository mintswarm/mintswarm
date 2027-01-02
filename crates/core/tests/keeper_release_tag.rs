//! The keeper's release tag against a fake host that records each call: a tag on a work-branch
//! commit is created with its name as the message and the keyed note cites the record, the tag
//! object and the commit; every refusal writes nothing; and a note that fails after the tag is
//! `NoteFailed` carrying the tag object.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::sync::Mutex;

use mintswarm_core::keeper::close_issue::Refusal as RecordRefusal;
use mintswarm_core::keeper::release_tag::{
    Ancestry, KEY, Outcome, Refusal, ReleaseTagHost, Request, TagError, tag_release,
};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::release::{ReleaseTag, TaggedCommit};
use mintswarm_domain::tracker::{Comment, CommentReads, Login, TrackerBase};
use mintswarm_domain::vcs::{BranchName, RepoPath};

const REPO: &str = "mintswarm/mintswarm";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const STEER: &str = "<!-- mintswarm: steer -->";
const NOTE: &str = "<!-- mintswarm: note -->";
const ISSUE: u64 = 2660;
const RECORD_ID: u64 = 9123;
const WORK: &str = "master";
const TAG: &str = "v0.1.0-rc.3";
const COMMIT: &str = "8f4a67b2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEAD: &str = "21efa767bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TAG_OBJECT: &str = "cccccccccccccccccccccccccccccccccccccccc";
const OTHER: &str = "dddddddddddddddddddddddddddddddddddddddd";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn record_url() -> String {
    format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-{RECORD_ID}")
}

fn manifest(version: &str) -> String {
    format!(
        "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"{version}\"\n"
    )
}

#[derive(Debug)]
struct FakeError(&'static str);

impl std::fmt::Display for FakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for FakeError {}

/// A call the host was asked to make.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    ReadComment,
    HasIssue,
    BranchHead,
    Ancestry,
    ReadText,
    ReadTag,
    CreateTag { commit: String, message: String },
    PostNote { issue: u64, body: String },
}

/// The host's world, and every call made on it.
struct Fake {
    record: Option<Comment>,
    issue: bool,
    tag: Option<TaggedCommit>,
    ancestry: Ancestry,
    manifest: Option<String>,
    note_fails: bool,
    calls: Mutex<Vec<Call>>,
}

impl Fake {
    /// A world where every check holds.
    fn new() -> Self {
        Self {
            record: Some(record(
                KEEPER,
                &format!("{STEER}\nTag rc.3.\n"),
                &record_url(),
            )),
            issue: true,
            tag: None,
            ancestry: Ancestry::Descends,
            manifest: Some(manifest("0.1.0-rc.3")),
            note_fails: false,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn log(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }

    fn wrote(&self) -> bool {
        self.calls()
            .iter()
            .any(|call| matches!(call, Call::CreateTag { .. } | Call::PostNote { .. }))
    }
}

fn record(author: &str, body: &str, url: &str) -> Comment {
    Comment {
        id: RECORD_ID,
        author: login(author),
        author_is_bot: author.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: "2027-01-01T10:00:00Z".to_owned(),
        updated_at: "2027-01-01T10:00:00Z".to_owned(),
        url: url.to_owned(),
    }
}

impl TrackerBase for Fake {
    type Error = FakeError;
}

impl CommentReads for Fake {
    async fn read_comment(&self, id: u64) -> Result<Option<Comment>, FakeError> {
        self.log(Call::ReadComment);
        Ok(self.record.clone().filter(|record| record.id == id))
    }
}

impl ReleaseTagHost for Fake {
    async fn has_issue(&self, issue: &IssueNumber) -> Result<bool, FakeError> {
        self.log(Call::HasIssue);
        Ok(self.issue && issue.0 == ISSUE)
    }

    async fn branch_head(&self, branch: &BranchName) -> Result<RevId, FakeError> {
        self.log(Call::BranchHead);
        assert_eq!(branch.0, WORK);
        Ok(RevId(HEAD.to_owned()))
    }

    async fn ancestry(&self, commit: &RevId, head: &RevId) -> Result<Ancestry, FakeError> {
        self.log(Call::Ancestry);
        assert_eq!((commit.0.as_str(), head.0.as_str()), (COMMIT, HEAD));
        Ok(self.ancestry)
    }

    async fn read_text_at(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<String>, FakeError> {
        self.log(Call::ReadText);
        assert_eq!(rev.0, COMMIT);
        assert_eq!(path.0, b"Cargo.toml");
        Ok(self.manifest.clone())
    }

    async fn read_tag(&self, tag: &ReleaseTag) -> Result<Option<TaggedCommit>, FakeError> {
        self.log(Call::ReadTag);
        assert_eq!(tag.name(), TAG);
        Ok(self.tag.clone())
    }

    async fn create_tag(
        &self,
        _tag: &ReleaseTag,
        commit: &RevId,
        message: &str,
    ) -> Result<RevId, FakeError> {
        self.log(Call::CreateTag {
            commit: commit.0.clone(),
            message: message.to_owned(),
        });
        Ok(RevId(TAG_OBJECT.to_owned()))
    }

    async fn post_note(&self, issue: &IssueNumber, body: &str) -> Result<Comment, FakeError> {
        self.log(Call::PostNote {
            issue: issue.0,
            body: body.to_owned(),
        });
        if self.note_fails {
            return Err(FakeError("the note was refused"));
        }
        Ok(Comment {
            id: 1,
            body: body.to_owned(),
            url: format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-1"),
            ..record(KEEPER, body, "")
        })
    }
}

async fn tag(fake: &Fake) -> Result<Outcome, TagError<FakeError>> {
    let tag = ReleaseTag::parse(TAG).unwrap();
    let url = record_url();
    let request = Request {
        tag: &tag,
        commit: &RevId(COMMIT.to_owned()),
        issue: &IssueNumber(ISSUE),
        repository: REPO,
        record_url: &url,
        record_id: RECORD_ID,
        work_branch: &BranchName(WORK.to_owned()),
        keeper: &login(KEEPER),
    };
    tag_release(fake, &request).await
}

#[tokio::test]
async fn a_tag_on_a_work_branch_commit_posts_the_keyed_note() {
    let fake = Fake::new();
    let outcome = tag(&fake).await.unwrap();
    assert_eq!(outcome.tag_object, RevId(TAG_OBJECT.to_owned()));
    let calls = fake.calls();
    assert_eq!(
        calls[..6],
        [
            Call::ReadComment,
            Call::HasIssue,
            Call::ReadTag,
            Call::BranchHead,
            Call::Ancestry,
            Call::ReadText,
        ]
    );
    assert_eq!(
        calls[6],
        Call::CreateTag {
            commit: COMMIT.to_owned(),
            message: TAG.to_owned(),
        }
    );
    let Call::PostNote { issue, body } = &calls[7] else {
        panic!("no note: {calls:?}");
    };
    assert_eq!(calls.len(), 8);
    assert_eq!(*issue, ISSUE);
    assert_eq!(outcome.comment.body, *body);
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines[0], NOTE);
    assert_eq!(lines[1], KEY);
    assert_eq!(
        lines[3],
        format!("Tagged {TAG} on {COMMIT} of {WORK}, as the annotated tag object {TAG_OBJECT}.")
    );
    assert_eq!(lines[5], format!("The request: {}", record_url()));
}

#[tokio::test]
async fn each_refusal_writes_nothing() {
    let mut cases: Vec<(&str, Fake, Refusal)> = Vec::new();
    let mut add = |name, change: &dyn Fn(&mut Fake), refusal| {
        let mut fake = Fake::new();
        change(&mut fake);
        cases.push((name, fake, refusal));
    };
    add(
        "no record",
        &|fake| fake.record = None,
        Refusal::Record(RecordRefusal::NoComment {
            repository: REPO.to_owned(),
            id: RECORD_ID,
        }),
    );
    add(
        "a record at another URL",
        &|fake| {
            fake.record = Some(record(KEEPER, STEER, "https://github.com/x/y/issues/1#c"));
        },
        Refusal::Record(RecordRefusal::OtherUrl {
            id: RECORD_ID,
            found: "https://github.com/x/y/issues/1#c".to_owned(),
            expected: record_url(),
        }),
    );
    add(
        "a record by another login",
        &|fake| fake.record = Some(record("someone", STEER, &record_url())),
        Refusal::Record(RecordRefusal::NotKeeper {
            url: record_url(),
            author: "someone".to_owned(),
            keeper: KEEPER.to_owned(),
        }),
    );
    add(
        "a record with no steer marker",
        &|fake| fake.record = Some(record(KEEPER, "Tag rc.3.\n", &record_url())),
        Refusal::Record(RecordRefusal::NoSteerMarker { url: record_url() }),
    );
    add(
        "no issue",
        &|fake| fake.issue = false,
        Refusal::NoIssue { issue: ISSUE },
    );
    add(
        "an existing annotated tag",
        &|fake| {
            fake.tag = Some(TaggedCommit {
                commit: RevId(OTHER.to_owned()),
                tag_object: Some(RevId(TAG_OBJECT.to_owned())),
            });
        },
        Refusal::TagExists {
            tag: TAG.to_owned(),
            commit: OTHER.to_owned(),
        },
    );
    add(
        "an existing lightweight tag on the asked commit",
        &|fake| {
            fake.tag = Some(TaggedCommit {
                commit: RevId(COMMIT.to_owned()),
                tag_object: None,
            });
        },
        Refusal::TagExists {
            tag: TAG.to_owned(),
            commit: COMMIT.to_owned(),
        },
    );
    add(
        "an unknown commit",
        &|fake| fake.ancestry = Ancestry::UnknownCommit,
        Refusal::UnknownCommit {
            commit: COMMIT.to_owned(),
        },
    );
    add(
        "a commit off the work branch, or with unrelated history",
        &|fake| fake.ancestry = Ancestry::DoesNotDescend,
        Refusal::NotOnWorkBranch {
            commit: COMMIT.to_owned(),
            work_branch: WORK.to_owned(),
        },
    );
    add(
        "no Cargo.toml",
        &|fake| fake.manifest = None,
        Refusal::NoManifest {
            commit: COMMIT.to_owned(),
        },
    );
    add(
        "no workspace version",
        &|fake| fake.manifest = Some("[package]\nname = \"x\"\n".to_owned()),
        Refusal::NoWorkspaceVersion {
            commit: COMMIT.to_owned(),
        },
    );
    add(
        "a mismatched version",
        &|fake| fake.manifest = Some(manifest("0.1.0-rc.2")),
        Refusal::VersionMismatch {
            tag: TAG.to_owned(),
            version: "0.1.0-rc.2".to_owned(),
            commit: COMMIT.to_owned(),
        },
    );
    for (name, fake, expected) in cases {
        match tag(&fake).await {
            Err(TagError::Refused(refusal)) => assert_eq!(refusal, expected, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
        assert!(!fake.wrote(), "{name}: {:?}", fake.calls());
    }
}

#[test]
fn an_existing_tag_refusal_names_the_commit() {
    let refusal = Refusal::TagExists {
        tag: TAG.to_owned(),
        commit: OTHER.to_owned(),
    };
    assert_eq!(
        refusal.to_string(),
        format!("the tag {TAG} already exists, on {OTHER}")
    );
}

#[tokio::test]
async fn a_failed_note_after_the_tag_carries_the_tag_object() {
    let fake = Fake {
        note_fails: true,
        ..Fake::new()
    };
    match tag(&fake).await {
        Err(TagError::NoteFailed { tag_object, .. }) => {
            assert_eq!(tag_object, RevId(TAG_OBJECT.to_owned()));
        }
        other => panic!("{other:?}"),
    }
}
