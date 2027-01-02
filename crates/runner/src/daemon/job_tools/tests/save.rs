//! `SaveMemory` against a fixture store, a seeded `FakePlane` and a scripted GitHub responder:
//! the branch from the store's head, the pushed file and its front matter, recall after a merge,
//! the credential requests a save makes, refusals that make nothing, the failures after the
//! push, concurrent saves, a dropped save's hold on the runner directory, and where tokens never
//! go. Each test asserts only on the credential requests its save call added, since binding and
//! recall make fetch requests of their own.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_config::load_runner_config;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::memory::{Created, Provenance, Scope};
use mintswarm_github::GITHUB_API;
use mintswarm_github::test_fixtures::responder::Request as GithubRequest;
use mintswarm_proto::fakes::plane::{CredentialAnswer, CredentialLogEntry, Intention};
use mintswarm_proto::runner::local::v1::job_tools_service_server::JobToolsService;
use mintswarm_proto::runner::local::v1::{
    ComponentScope, MemoryRefusalReason, MemoryScope, ProjectScope, RecallRequest,
    SaveMemoryRequest, StageScope, memory_scope, save_memory_response,
};
use mintswarm_proto::runner::v1::{credential_request, credential_target};
use mintswarm_rules::memory::{parse, path_for, scope_path_matches, slug_from_title};
use sha2::{Digest as _, Sha256};
use tonic::{Code, Request, Status};

use super::{Fixture, PR_REPOSITORY, Setup, one_memory, with_binding};
use crate::memory::save::hash_hex;
use crate::memory::save::{self, BRANCH_PREFIX, NewMemory, PullRequestHost, SaveHook};
use crate::memory::tests::{BOUND, BRANCH, Source, TOKEN_TEXT, memory, script};

/// A memory of `scope` to save, titled `title`.
fn request(title: &str, scope: memory_scope::Scope) -> SaveMemoryRequest {
    SaveMemoryRequest {
        title: title.to_owned(),
        applies_when: "a stage saves a memory".to_owned(),
        body: "Save one memory per lesson.\n".to_owned(),
        scope: Some(MemoryScope { scope: Some(scope) }),
        paths: vec!["crates/runner/src/memory/save.rs".to_owned()],
        evidence: Some("the save tests".to_owned()),
    }
}

/// A project memory to save, titled `title`.
fn project(title: &str) -> SaveMemoryRequest {
    request(title, memory_scope::Scope::Project(ProjectScope {}))
}

/// Scripts the responder for one pull request opened: no open one found, then the new one.
fn script_opened(fixture: &Fixture, number: u64) {
    fixture.github.reply(200, "[]");
    fixture.github.reply(
        201,
        format!(r#"{{"number": {number}, "html_url": "https://github.com/{PR_REPOSITORY}/pull/{number}"}}"#),
    );
}

/// Saves `request` on `fixture`, bound to `job` and `step` when given.
async fn save(
    fixture: &Fixture,
    request: SaveMemoryRequest,
    binding: Option<(&str, &str)>,
) -> Result<save_memory_response::Outcome, Status> {
    let request = match binding {
        Some((job, step)) => with_binding(request, Some(job.as_bytes()), Some(step.as_bytes())),
        None => Request::new(request),
    };
    let response = tokio::time::timeout(BOUND, fixture.tools.save_memory(request))
        .await
        .expect("the save ends within the bound")?;
    Ok(response
        .into_inner()
        .outcome
        .expect("an answer has an outcome"))
}

/// The accepted path of `outcome`.
fn accepted(outcome: save_memory_response::Outcome) -> String {
    match outcome {
        save_memory_response::Outcome::Accepted(accepted) => accepted.path,
        save_memory_response::Outcome::Refused(refused) => panic!("refused: {refused:?}"),
        save_memory_response::Outcome::Dropped(dropped) => panic!("dropped: {dropped:?}"),
    }
}

/// The credential requests the plane logged after the first `before`.
fn added(fixture: &Fixture, before: usize) -> Vec<CredentialLogEntry> {
    fixture.plane.credential_requests().split_off(before)
}

/// The intention of a logged request.
fn intention(entry: &CredentialLogEntry) -> Intention {
    match entry.request.binding {
        Some(credential_request::Binding::Push(_)) => Intention::Push,
        Some(credential_request::Binding::OpenPullRequest(_)) => Intention::OpenPullRequest,
        _ => Intention::Fetch,
    }
}

/// The token minted for a logged request.
fn minted(entry: &CredentialLogEntry) -> String {
    match &entry.answer {
        Some(CredentialAnswer::Minted { token, .. }) => token.clone(),
        other => panic!("no token minted: {other:?}"),
    }
}

/// The source's branches other than the store branch.
fn memory_branches(source: &Source) -> Vec<String> {
    source
        .branches()
        .into_iter()
        .filter(|branch| branch != BRANCH)
        .collect()
}

/// The local `refs/heads/mintswarm-memory-change/` refs of the runner's clone.
fn local_memory_refs(fixture: &Fixture) -> String {
    let output = fixture.clone.git().raw_git([
        "for-each-ref",
        "--format=%(refname)",
        "refs/heads/mintswarm-memory-change/",
    ]);
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

/// The `POST` pull request requests the responder got.
fn pr_posts(requests: &[GithubRequest]) -> Vec<&GithubRequest> {
    requests
        .iter()
        .filter(|request| request.method == "POST" && request.path.ends_with("/pulls"))
        .collect()
}

/// The pushed commit of `branch`, its parent and its only changed file, read from the source.
fn pushed(source: &Source, branch: &str) -> (String, String, String) {
    let commit = source.git(&["rev-parse", &format!("refs/heads/{branch}")], b"");
    let parent = source.git(&["rev-parse", &format!("{commit}^")], b"");
    let files = source.git(
        &["diff-tree", "--no-commit-id", "--name-only", "-r", &commit],
        b"",
    );
    let files: Vec<&str> = files.lines().collect();
    assert_eq!(files.len(), 1, "{files:?}");
    (commit, parent, files[0].to_owned())
}

#[tokio::test]
async fn an_accepted_save_pushes_one_branch_from_the_store_head_and_opens_one_pr() {
    for bound in [true, false] {
        let mut source = one_memory();
        let fixture = Fixture::new(Some(&source)).await;
        let pin = if bound {
            fixture.bind("j-1", "implement").await
        } else {
            let found = fixture
                .tools
                .recall(Request::new(RecallRequest {
                    query: "alpha".to_owned(),
                    scopes: Vec::new(),
                    limit: 0,
                }))
                .await
                .unwrap();
            assert_eq!(found.into_inner().matches.len(), 1);
            source.head().unwrap().0
        };
        source.add_memory(&memory("Second", Scope::Project, "beta"));
        let head = source.commit();
        assert_ne!(head.0, pin);
        script_opened(&fixture, 7);

        let binding = bound.then_some(("j-1", "implement"));
        let path = accepted(
            save(&fixture, project("Save memories"), binding)
                .await
                .unwrap(),
        );

        let branches = memory_branches(&source);
        assert_eq!(branches.len(), 1, "{branches:?}");
        let branch = &branches[0];
        let (_, parent, file) = pushed(&source, branch);
        assert_eq!(file, path);
        let text = source.git(&["show", &format!("{branch}:{path}")], b"");
        let text = format!("{text}\n");
        assert!(
            branch.starts_with("mintswarm-memory-change/"),
            "the pushed branch {branch} is not a memory change branch"
        );
        assert_eq!(*branch, format!("{BRANCH_PREFIX}{}", hash_hex(&text)));
        assert_eq!(parent, head.0, "the base is the store's head, not the pin");

        let requests = fixture.github.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(requests[0].method, "GET");
        assert!(
            requests[0]
                .path
                .starts_with(&format!("/repos/{PR_REPOSITORY}/pulls?"))
        );
        let posts = pr_posts(&requests);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].path, format!("/repos/{PR_REPOSITORY}/pulls"));
        let body: serde_json::Value = serde_json::from_str(&posts[0].body).unwrap();
        assert_eq!(body["head"], branch.as_str());
        assert_eq!(body["base"], BRANCH);
        assert_eq!(body["draft"], false);
        assert_eq!(body["title"], "Save memories");
        assert!(body["body"].as_str().unwrap().contains(&path));
        assert!(local_memory_refs(&fixture).is_empty());
        assert!(fixture.log.text().contains("PR #7"));
    }
}

#[tokio::test]
async fn a_save_on_the_configured_host_opens_its_pr_on_the_configured_api() {
    let source = one_memory();
    let setup = Setup {
        tls: true,
        ..Setup::default()
    };
    let fixture = Fixture::with(Some(&source), setup).await;
    script_opened(&fixture, 9);

    let path = accepted(
        save(&fixture, project("Configured host"), None)
            .await
            .unwrap(),
    );

    let branches = memory_branches(&source);
    assert_eq!(branches.len(), 1, "{branches:?}");
    let (_, _, file) = pushed(&source, &branches[0]);
    assert_eq!(file, path);
    let requests = fixture.github.requests();
    let posts = pr_posts(&requests);
    assert_eq!(posts.len(), 1, "{requests:?}");
    assert_eq!(posts[0].path, format!("/repos/{PR_REPOSITORY}/pulls"));
    let body: serde_json::Value = serde_json::from_str(&posts[0].body).unwrap();
    assert_eq!(body["head"], branches[0].as_str());
}

#[test]
fn the_default_pr_host_is_github_api() {
    let config = load_runner_config("{}").unwrap();
    let host = PullRequestHost::from_config(&config);
    assert_eq!(host.api_base(), GITHUB_API);
    assert_eq!(host.git_host(), &GitHost::default());
}

#[tokio::test]
async fn a_bound_save_records_the_job_step_and_pin_and_an_unbound_one_session() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let pin = fixture.bind("j-1", "implement").await;

    for bound in [true, false] {
        script_opened(&fixture, 8);
        let before = memory_branches(&source);
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let title = if bound {
            "Bound lesson"
        } else {
            "Unbound lesson"
        };
        let binding = bound.then_some(("j-1", "implement"));
        let scope = memory_scope::Scope::Stage(StageScope {
            step: "implement".to_owned(),
        });
        let path = accepted(
            save(&fixture, request(title, scope), binding)
                .await
                .unwrap(),
        );
        let end = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let branch = memory_branches(&source)
            .into_iter()
            .find(|branch| !before.contains(branch))
            .expect("a new branch");
        let (_, _, file) = pushed(&source, &branch);
        assert_eq!(file, path);
        let text = format!(
            "{}\n",
            source.git(&["show", &format!("{branch}:{path}")], b"")
        );
        let scope = Scope::Stage("implement".to_owned());
        assert_eq!(
            path,
            path_for(
                &scope,
                &format!("{}-{}", slug_from_title(title), hash_hex(&text))
            )
        );
        assert!(scope_path_matches(&scope, &path));
        let saved = parse(&text).unwrap();
        let expected = if bound {
            Provenance::Job {
                job: "j-1".to_owned(),
                step: "implement".to_owned(),
                pin: pin.clone(),
            }
        } else {
            Provenance::Session
        };
        assert_eq!(saved.provenance, expected);
        let created_line = text
            .lines()
            .find_map(|line| line.strip_prefix("created: \""))
            .and_then(|rest| rest.strip_suffix('"'))
            .expect("a created line");
        let shape = created_line.len() == 20
            && created_line
                .as_bytes()
                .iter()
                .enumerate()
                .all(|(at, byte)| match at {
                    4 | 7 => *byte == b'-',
                    10 => *byte == b'T',
                    13 | 16 => *byte == b':',
                    19 => *byte == b'Z',
                    _ => byte.is_ascii_digit(),
                });
        assert!(shape, "{created_line}");
        let created = Created::parse(created_line).unwrap();
        assert_eq!(saved.created, created);
        assert!((start..=end).contains(&created.unix_seconds()));
    }
}

#[tokio::test]
async fn a_merged_memory_is_recalled_unbound_with_its_title_applies_when_and_scope() {
    let mut source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    script_opened(&fixture, 9);
    let scope = memory_scope::Scope::Component(ComponentScope {
        name: "runner".to_owned(),
    });
    let path = accepted(
        save(&fixture, request("Nextest everywhere", scope.clone()), None)
            .await
            .unwrap(),
    );
    let branches = memory_branches(&source);
    source.merge(&branches[0]);

    let found = fixture
        .tools
        .recall(Request::new(RecallRequest {
            query: "Nextest everywhere".to_owned(),
            scopes: Vec::new(),
            limit: 0,
        }))
        .await
        .unwrap()
        .into_inner()
        .matches;
    let found = found
        .into_iter()
        .find(|found| found.path == path)
        .expect("the merged memory is recalled");
    assert_eq!(found.title, "Nextest everywhere");
    assert_eq!(found.applies_when, "a stage saves a memory");
    assert_eq!(found.scope, Some(MemoryScope { scope: Some(scope) }));
}

#[tokio::test]
async fn the_push_request_carries_the_bundle_sha256_and_the_pr_uses_open_pull_request() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    script_opened(&fixture, 10);
    let before = fixture.plane.credential_requests().len();

    accepted(save(&fixture, project("Bundle hash"), None).await.unwrap());

    let entries = added(&fixture, before);
    let intentions: Vec<Intention> = entries.iter().map(intention).collect();
    assert_eq!(
        intentions,
        [
            Intention::Fetch,
            Intention::Push,
            Intention::OpenPullRequest
        ]
    );
    for entry in &entries {
        let place = entry.request.target.as_ref().and_then(|t| t.place.as_ref());
        assert!(
            matches!(place, Some(credential_target::Place::MemoryStore(_))),
            "{entry:?}"
        );
        assert!(entry.request.fence.is_none());
    }
    let Some(credential_request::Binding::Push(push)) = &entries[1].request.binding else {
        panic!("not a push");
    };
    let branch = memory_branches(&source).remove(0);
    let (commit, base, _) = pushed(&source, &branch);
    assert_eq!(push.branch, branch);
    assert_eq!(push.commit, commit);
    assert_eq!(push.expected_remote_head, None);
    let hash = &push.changes_bundle_sha256;
    assert_eq!(hash.len(), 64);
    assert!(
        hash.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "{hash}"
    );
    let Some(credential_request::Binding::OpenPullRequest(open)) = &entries[2].request.binding
    else {
        panic!("not an open pull request");
    };
    assert_eq!(open.head_branch, branch);
    assert_eq!(open.base_branch, BRANCH);
    assert_eq!(open.head_commit, commit);

    // The test's own bundle of base..commit under the same ref, with raw arguments.
    let git = fixture.clone.git();
    let refname = format!("refs/heads/{branch}");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("own.bundle");
    let exclude = format!("^{base}");
    for args in [
        vec!["update-ref", refname.as_str(), commit.as_str()],
        vec![
            "-c",
            "pack.threads=1",
            "bundle",
            "create",
            "--quiet",
            file.to_str().unwrap(),
            refname.as_str(),
            exclude.as_str(),
        ],
        vec!["update-ref", "-d", refname.as_str()],
    ] {
        let output = git.raw_git(&args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let own: String = Sha256::digest(std::fs::read(&file).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(*hash, own);

    let post = fixture.github.requests();
    let post = pr_posts(&post)[0].clone();
    let authorisation = post.header("authorization").unwrap_or_default().to_owned();
    assert!(
        authorisation.contains(&minted(&entries[2])),
        "{authorisation}"
    );
    assert!(
        !authorisation.contains(&minted(&entries[1])),
        "{authorisation}"
    );
}

#[tokio::test]
async fn a_refused_memory_makes_no_branch_push_or_pr() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    fixture.bind("j-1", "implement").await;
    let branches = source.branches();
    let token_shaped = format!("ghp_{}", "A".repeat(36));
    let cases = [
        (project(""), MemoryRefusalReason::Format, "title-empty"),
        (
            request(
                "Bad stage",
                memory_scope::Scope::Stage(StageScope {
                    step: "a/b".to_owned(),
                }),
            ),
            MemoryRefusalReason::Scope,
            "scope-name",
        ),
        (
            SaveMemoryRequest {
                body: format!("Use {token_shaped} here.\n"),
                ..project("Secret")
            },
            MemoryRefusalReason::Secret,
            "github-token",
        ),
    ];
    for (memory, reason, rule) in cases {
        for binding in [Some(("j-1", "implement")), None] {
            let before = fixture.plane.credential_requests().len();
            let outcome = save(&fixture, memory.clone(), binding).await.unwrap();
            let save_memory_response::Outcome::Refused(refused) = outcome else {
                panic!("accepted: {outcome:?}");
            };
            assert_eq!(refused.reason(), reason, "{rule}");
            assert!(refused.detail.contains(rule), "{}", refused.detail);
            assert!(added(&fixture, before).is_empty(), "{rule}");
            assert_eq!(source.branches(), branches);
            assert!(local_memory_refs(&fixture).is_empty());
            assert!(fixture.github.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn a_store_not_on_github_is_unavailable_before_any_credential_request() {
    let source = one_memory();
    let setup = Setup {
        github_api: true,
        ..Setup::default()
    };
    let fixture = Fixture::with(Some(&source), setup).await;
    let branches = source.branches();
    let before = fixture.plane.credential_requests().len();

    let error = save(&fixture, project("Nowhere"), None).await.unwrap_err();
    assert_eq!(error.code(), Code::Unavailable);
    assert!(
        error.message().contains("not on the configured git host"),
        "{error:?}"
    );
    assert!(added(&fixture, before).is_empty());
    assert_eq!(source.branches(), branches);
}

#[tokio::test]
async fn a_failed_pr_after_the_push_is_unavailable_naming_the_pushed_branch() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    fixture.github.reply(200, "[]");
    fixture
        .github
        .reply(422, r#"{"message": "Validation Failed"}"#);

    let error = save(&fixture, project("No PR"), None).await.unwrap_err();
    let branch = memory_branches(&source).remove(0);
    assert_eq!(error.code(), Code::Unavailable);
    assert!(error.message().contains(&branch), "{error:?}");
    assert!(
        error.message().contains("no pull request is open"),
        "{error:?}"
    );
    assert!(fixture.log.text().contains(&branch));
}

#[tokio::test]
async fn a_denied_open_pull_request_pushes_and_is_unavailable_naming_the_branch() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    fixture
        .plane
        .deny_intention(Some(Intention::OpenPullRequest));
    let before = fixture.plane.credential_requests().len();

    let error = save(&fixture, project("Denied PR"), None)
        .await
        .unwrap_err();
    let branch = memory_branches(&source).remove(0);
    assert_eq!(error.code(), Code::Unavailable);
    assert!(error.message().contains(&branch), "{error:?}");
    assert!(
        error.message().contains("no pull request is open"),
        "{error:?}"
    );
    let entries = added(&fixture, before);
    assert!(matches!(
        entries.last().and_then(|entry| entry.answer.as_ref()),
        Some(CredentialAnswer::Denied { .. })
    ));
    assert!(fixture.github.requests().is_empty());
}

#[tokio::test]
async fn concurrent_saves_push_their_own_branches_and_leave_no_local_ref() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    // The pull requests are denied, so the saves meet only at the store.
    fixture
        .plane
        .deny_intention(Some(Intention::OpenPullRequest));

    let (a, b) = tokio::join!(
        save(&fixture, project("First concurrent"), None),
        save(&fixture, project("Second concurrent"), None)
    );
    let branches = memory_branches(&source);
    assert_eq!(branches.len(), 2, "{branches:?}");
    let named: Vec<&String> = [a.unwrap_err(), b.unwrap_err()]
        .iter()
        .map(|error| {
            assert_eq!(error.code(), Code::Unavailable);
            branches
                .iter()
                .find(|branch| error.message().contains(branch.as_str()))
                .unwrap_or_else(|| panic!("{error:?} names no branch"))
        })
        .collect();
    assert_ne!(named[0], named[1], "each save names its own branch");
    for branch in &branches {
        let (_, parent, _) = pushed(&source, branch);
        assert_eq!(parent, source.head().unwrap().0);
    }
    assert!(local_memory_refs(&fixture).is_empty());
}

#[tokio::test]
async fn a_dropped_save_keeps_the_store_share_until_its_git_work_ends() {
    let source = one_memory();
    let fixture = Fixture::new(Some(&source)).await;
    let baseline = Arc::strong_count(&fixture.held);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    fixture.clone.set_save_hook(SaveHook {
        started: started_tx,
        release: release_rx,
    });

    {
        let saving = fixture
            .tools
            .save_memory(Request::new(project("Dropped save")));
        tokio::pin!(saving);
        let started = tokio::task::spawn_blocking(move || started_rx.recv_timeout(BOUND));
        tokio::select! {
            answer = &mut saving => panic!("the save ended while its task was held: {answer:?}"),
            started = started => started.unwrap().expect("the task starts within the bound"),
        }
    }
    assert!(
        Arc::strong_count(&fixture.held) > baseline,
        "the blocking task holds a share"
    );

    release_tx.send(()).unwrap();
    tokio::time::timeout(BOUND, async {
        while Arc::strong_count(&fixture.held) > baseline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the share is released within the bound");
}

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
async fn no_token_reaches_argv_urls_git_config_or_logs() {
    let source = one_memory();
    let wrapper_dir = tempfile::tempdir().unwrap();
    let calls = wrapper_dir.path().join("calls.log");
    let teed = wrapper_dir.path().join("git-output.log");
    let wrapper = wrapper_dir.path().join("git-wrapper");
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
    let setup = Setup {
        program: Some(&wrapper),
        ..Setup::default()
    };
    let fixture = Fixture::with(Some(&source), setup).await;
    let mut texts = Vec::new();

    // An accepted save, a failed pull request and a denied one.
    script_opened(&fixture, 11);
    let outcome = save(&fixture, project("Token sweep accepted"), None).await;
    texts.push(format!("{outcome:?}"));
    accepted(outcome.unwrap());
    fixture.github.reply(200, "[]");
    fixture
        .github
        .reply(422, r#"{"message": "Validation Failed"}"#);
    let failed = save(&fixture, project("Token sweep failed"), None).await;
    texts.push(format!("{failed:?}"));
    texts.push(failed.unwrap_err().message().to_owned());
    fixture
        .plane
        .deny_intention(Some(Intention::OpenPullRequest));
    let denied = save(&fixture, project("Token sweep denied"), None).await;
    texts.push(format!("{denied:?}"));
    texts.push(denied.unwrap_err().message().to_owned());
    texts.push(format!("{:?}", fixture.tools));
    let direct = save::save(
        &fixture.clone,
        &fixture.tools.session,
        &fixture.tools.host,
        &fixture.held,
        NewMemory {
            title: "Token sweep direct".to_owned(),
            applies_when: Some("a test saves directly".to_owned()),
            scope: Scope::Project,
            paths: Vec::new(),
            evidence: None,
            body: "Direct.\n".to_owned(),
        },
        Provenance::Session,
        SystemTime::now(),
    )
    .await;
    texts.push(format!("{direct:?}"));
    texts.push(direct.unwrap_err().to_string());

    let tokens: Vec<String> = fixture
        .plane
        .credential_requests()
        .iter()
        .filter_map(|entry| match &entry.answer {
            Some(CredentialAnswer::Minted { token, .. }) => Some(token.clone()),
            _ => None,
        })
        .collect();
    assert!(tokens.iter().all(|token| token.starts_with(TOKEN_TEXT)));
    assert!(tokens.len() >= 5, "{tokens:?}");

    let calls = std::fs::read_to_string(&calls).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    let push_at = lines
        .iter()
        .position(|line| line.starts_with("argv:") && line.contains(" push "))
        .expect("git push ran");
    assert_eq!(lines[push_at + 1], "token: set");
    assert!(!calls.contains(TOKEN_TEXT), "a token on argv or in a URL");
    let teed = std::fs::read(&teed).unwrap_or_default();
    assert!(!holds(&teed, TOKEN_TEXT), "a token in git's output");
    for dir in [
        fixture.runner.as_path(),
        Path::new(&source.url()["file://".len()..]),
    ] {
        for file in files_under(dir) {
            let bytes = std::fs::read(&file).unwrap();
            assert!(!holds(&bytes, TOKEN_TEXT), "a token in {}", file.display());
        }
    }
    assert!(!fixture.log.text().contains(TOKEN_TEXT));
    for request in fixture.github.requests() {
        assert!(!request.path.contains(TOKEN_TEXT), "{}", request.path);
    }
    for text in texts {
        assert!(!text.contains(TOKEN_TEXT), "{text}");
    }
}
