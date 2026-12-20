//! Setting a check run by name and head commit against a scripted local server answering with
//! recorded-shape replies: created the first time and updated in place on a second call, an
//! equal call writing nothing, an ambiguous create answered by the lookup, refusals as error
//! classes, checks before any request, and the token's permissions; the content's optional
//! fields, compared only when set, and annotations in batches of 50 that resume from the run's
//! count, a landed batch found by the probe never sent again; actions sent as given, an empty
//! list sent empty, a content with actions always written, too many or too long actions refused
//! before any request, and the action table within GitHub's limits. A conditional write replaces
//! only the content it expects, and looks the run up again before each resend of its update.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::RevId;
use mintswarm_github::{
    Annotation, AnnotationLevel, CHECK_RUN_ACTIONS, CheckRunAction, CheckRunContent, CheckRunError,
    CheckRunOutcome, CheckRunState, CheckRunWrite, CheckRunWrites, Clock, ContentLimiter,
    Exhausted, Failure, MAX_ACTION_DESCRIPTION_CHARS, MAX_ACTION_IDENTIFIER_CHARS,
    MAX_ACTION_LABEL_CHARS, MAX_CHECK_RUN_ACTIONS, MAX_SUMMARY_CHARS, Permissions, PullWriteError,
    RetryPolicy, Token,
};
use serde_json::Value;
use support::{Request, Responder};

const TOKEN: &str = "ghs_ch3cksT0kenV4lue";
const NONE: &str = include_str!("fixtures/cla/check-runs-none.json");
const OWN: &str = include_str!("fixtures/cla/check-runs-own.json");
const CREATED: &str = include_str!("fixtures/cla/check-run-created.json");
const UPDATED: &str = include_str!("fixtures/cla/check-run-updated.json");
const REFUSED: &str = include_str!("fixtures/writes/refused.json");
const HEAD: &str = "3333333333333333333333333333333333333333";
const NAME: &str = "mintswarm/cla";
const APP_ID: u64 = 4001;
const LOOKUP_PATH: &str = "/repos/acme/widgets/commits/3333333333333333333333333333333333333333/\
                           check-runs?check_name=mintswarm%2Fcla&app_id=4001&filter=latest";
const RUNS_PATH: &str = "/repos/acme/widgets/check-runs";
const PENDING_TITLE: &str = "Waiting for signatures";
const PENDING_SUMMARY: &str = "@ada has not signed the CLA yet.";
const DONE_TITLE: &str = "Every author has signed";
const DONE_SUMMARY: &str = "Every author has signed the CLA.";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> CheckRunWrites {
    client_with(responder, Arc::new(ContentLimiter::new(Clock::system())))
}

fn client_with(responder: &Responder, limiter: Arc<ContentLimiter>) -> CheckRunWrites {
    CheckRunWrites::new(&responder.base, "acme", "widgets", APP_ID, limiter)
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn head() -> RevId {
    RevId(HEAD.to_owned())
}

/// The JSON body of a request.
fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn count(requests: &[Request], method: &str) -> usize {
    requests.iter().filter(|r| r.method == method).count()
}

/// The keeper's run of the fixture, as a single run, with its `annotations_count` at `count`
/// and `edit` applied.
fn run(count: u64, edit: impl FnOnce(&mut Value)) -> Value {
    let listed: Value = serde_json::from_str(OWN).unwrap();
    let mut run = listed["check_runs"][0].clone();
    run["output"]["annotations_count"] = count.into();
    edit(&mut run);
    run
}

/// A lookup's reply listing `run`.
fn listed(run: &Value) -> String {
    serde_json::json!({ "total_count": 1, "check_runs": [run] }).to_string()
}

/// The run of the fixture as a write's reply, at `count` annotations.
fn reply_at(count: u64) -> String {
    run(count, |_| {}).to_string()
}

/// Annotation `index`, on line `index + 1`.
fn annotation(index: usize) -> Annotation {
    Annotation {
        path: String::from("src/lib.rs"),
        start_line: u32::try_from(index).unwrap() + 1,
        end_line: u32::try_from(index).unwrap() + 1,
        level: AnnotationLevel::Warning,
        title: Some(format!("Finding {index}")),
        message: format!("finding {index} applies here"),
    }
}

/// The pending content with `n` annotations.
fn annotated(n: usize) -> CheckRunContent {
    CheckRunContent {
        annotations: (0..n).map(annotation).collect(),
        ..CheckRunContent::new(PENDING_TITLE, PENDING_SUMMARY)
    }
}

async fn set_content(
    writes: &CheckRunWrites,
    content: &CheckRunContent,
) -> Result<CheckRunWrite, CheckRunError> {
    writes
        .set(&token(), NAME, &head(), CheckRunState::InProgress, content)
        .await
}

/// The messages of the annotations a write's body carries.
fn batch_of(request: &Request) -> Vec<String> {
    body(request)["output"]["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|annotation| annotation["message"].as_str().unwrap().to_owned())
        .collect()
}

/// The messages of annotations `start..end`.
fn messages(start: usize, end: usize) -> Vec<String> {
    (start..end).map(|i| annotation(i).message).collect()
}

/// The PATCHes among `requests`.
fn patches(requests: &[Request]) -> Vec<Request> {
    requests
        .iter()
        .filter(|r| r.method == "PATCH")
        .cloned()
        .collect()
}

async fn set_pending(writes: &CheckRunWrites) -> Result<CheckRunWrite, CheckRunError> {
    writes
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::InProgress,
            &CheckRunContent::new(PENDING_TITLE, PENDING_SUMMARY),
        )
        .await
}

/// The fixture's run as another writer left it: done, at `conclusion`, with `title` and
/// `summary`.
fn held(conclusion: &str, title: &str, summary: &str) -> String {
    listed(&run(0, |run| {
        run["status"] = "completed".into();
        run["conclusion"] = conclusion.into();
        run["output"]["title"] = title.into();
        run["output"]["summary"] = summary.into();
    }))
}

/// Replaces the pending content, which [`OWN`] lists, with the done one.
async fn replace_pending(writes: &CheckRunWrites) -> Result<CheckRunWrite, CheckRunError> {
    writes
        .replace(
            &token(),
            NAME,
            &head(),
            (
                CheckRunState::InProgress,
                &CheckRunContent::new(PENDING_TITLE, PENDING_SUMMARY),
            ),
            CheckRunState::Success,
            &CheckRunContent::new(DONE_TITLE, DONE_SUMMARY),
        )
        .await
}

/// What a write of the fixture's run did.
fn did(outcome: CheckRunOutcome) -> Result<CheckRunWrite, CheckRunError> {
    Ok(CheckRunWrite { id: 5001, outcome })
}

/// The methods of the requests GitHub saw, in order.
fn methods(responder: &Responder) -> Vec<String> {
    responder.requests().into_iter().map(|r| r.method).collect()
}

async fn set_done(writes: &CheckRunWrites) -> Result<CheckRunWrite, CheckRunError> {
    writes
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::Success,
            &CheckRunContent::new(DONE_TITLE, DONE_SUMMARY),
        )
        .await
}

#[test]
fn check_run_permissions_are_writing_checks() {
    assert_eq!(
        CheckRunWrites::permissions(),
        Permissions::write(["checks"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn creates_then_updates_the_same_run() {
    let responder = Responder::start().await;
    let writes = client(&responder);
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    let created = set_pending(&writes).await;
    assert_eq!(
        created,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Created,
        })
    );
    responder.reply(200, OWN);
    responder.reply(200, UPDATED);
    let updated = set_done(&writes).await;
    assert_eq!(
        updated,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Updated,
        })
    );

    let requests = responder.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(count(&requests, "POST"), 1);
    assert_eq!(count(&requests, "PATCH"), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", LOOKUP_PATH)
    );
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("POST", RUNS_PATH)
    );
    let create = body(&requests[1]);
    assert_eq!(create["name"], NAME);
    assert_eq!(create["head_sha"], HEAD);
    assert_eq!(create["status"], "in_progress");
    assert!(create.get("conclusion").is_none());
    assert_eq!(create["output"]["title"], PENDING_TITLE);
    assert_eq!(create["output"]["summary"], PENDING_SUMMARY);
    assert_eq!(requests[2].path, LOOKUP_PATH);
    assert_eq!(requests[3].path, format!("{RUNS_PATH}/5001"));
    let update = body(&requests[3]);
    assert_eq!(update["status"], "completed");
    assert_eq!(update["conclusion"], "success");
    assert_eq!(update["output"]["title"], DONE_TITLE);
    assert_eq!(update["output"]["summary"], DONE_SUMMARY);
    for request in &requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

#[tokio::test]
async fn equal_call_writes_nothing() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    let set = set_pending(&client(&responder)).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Unchanged,
        })
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
}

#[tokio::test]
async fn a_changed_summary_alone_is_updated() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    responder.reply(200, CREATED);
    let set = client(&responder)
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::InProgress,
            &CheckRunContent::new(
                PENDING_TITLE,
                "@ada and @charles have not signed the CLA yet.",
            ),
        )
        .await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    assert_eq!(count(&responder.requests(), "PATCH"), 1);
}

#[tokio::test]
async fn ambiguous_create_found_by_probe() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.drop_connection();
    responder.reply(200, OWN);
    let set = set_pending(&client(&responder)).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Created,
        })
    );
    let requests = responder.requests();
    assert_eq!(count(&requests, "POST"), 1);
    assert_eq!(requests[2].method, "GET");
    assert_eq!(requests[2].path, LOOKUP_PATH);
}

#[tokio::test]
async fn a_probe_that_finds_nothing_creates_again() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.drop_connection();
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    let set = set_pending(&client(&responder)).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Created));
    assert_eq!(count(&responder.requests(), "POST"), 2);
}

#[tokio::test]
async fn a_refused_write_is_refused() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.reply(403, REFUSED);
    let set = set_pending(&client(&responder)).await;
    assert!(
        matches!(
            set,
            Err(CheckRunError::Write(PullWriteError::Refused { .. }))
        ),
        "{set:?}"
    );
}

#[tokio::test]
async fn bad_head_or_long_summary_sends_nothing() {
    let responder = Responder::start().await;
    let writes = client(&responder);
    let short_head = writes
        .set(
            &token(),
            NAME,
            &RevId("3333333".to_owned()),
            CheckRunState::Neutral,
            &CheckRunContent::new(PENDING_TITLE, PENDING_SUMMARY),
        )
        .await;
    assert_eq!(
        short_head,
        Err(CheckRunError::Write(PullWriteError::InvalidRev))
    );
    let long = "é".repeat(MAX_SUMMARY_CHARS + 1);
    let too_long = writes
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::Failure,
            &CheckRunContent::new(PENDING_TITLE, long),
        )
        .await;
    assert_eq!(
        too_long,
        Err(CheckRunError::SummaryTooLong {
            chars: MAX_SUMMARY_CHARS + 1
        })
    );
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn each_state_sends_its_status_and_conclusion() {
    for (state, conclusion) in [
        (CheckRunState::Failure, "failure"),
        (CheckRunState::ActionRequired, "action_required"),
        (CheckRunState::Neutral, "neutral"),
        (CheckRunState::Skipped, "skipped"),
    ] {
        let responder = Responder::start().await;
        responder.reply(200, NONE);
        responder.reply(201, CREATED);
        let set = client(&responder)
            .set(
                &token(),
                NAME,
                &head(),
                state,
                &CheckRunContent::new(DONE_TITLE, DONE_SUMMARY),
            )
            .await;
        assert!(set.is_ok(), "{set:?}");
        let create = body(&responder.requests()[1]);
        assert_eq!(create["status"], "completed");
        assert_eq!(create["conclusion"], conclusion);
    }
}

#[tokio::test]
async fn an_equal_run_with_covered_annotations_sends_no_patch() {
    let responder = Responder::start().await;
    let held = run(3, |run| {
        run["output"]["text"] = "{\"round\":2}".into();
        run["external_id"] = "job-7".into();
        run["details_url"] = "https://example.test/jobs/7".into();
    });
    responder.reply(200, listed(&held));
    let content = CheckRunContent {
        text: Some(String::from("{\"round\":2}")),
        external_id: Some(String::from("job-7")),
        details_url: Some(String::from("https://example.test/jobs/7")),
        ..annotated(3)
    };
    let set = set_content(&client(&responder), &content).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Unchanged,
        })
    );
    let requests = responder.requests();
    assert_eq!(count(&requests, "PATCH"), 0);
    assert_eq!(count(&requests, "POST"), 0);

    // A differing text alone is a field PATCH, with no annotations.
    let responder = Responder::start().await;
    responder.reply(200, listed(&held));
    responder.reply(200, reply_at(3));
    let changed = CheckRunContent {
        text: Some(String::from("{\"round\":3}")),
        ..content
    };
    let set = set_content(&client(&responder), &changed).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    let patched = patches(&responder.requests());
    assert_eq!(patched.len(), 1);
    let update = body(&patched[0]);
    assert_eq!(update["output"]["text"], "{\"round\":3}");
    assert_eq!(update["external_id"], "job-7");
    assert!(update["output"].get("annotations").is_none());
}

#[tokio::test]
async fn unset_optional_fields_are_not_compared() {
    // The fixture's run holds the App's homepage as its details URL, an empty external id, and
    // here a text; a write that sets none of them leaves it alone.
    let responder = Responder::start().await;
    let held = run(0, |run| run["output"]["text"] = "an earlier text".into());
    responder.reply(200, listed(&held));
    let set = set_pending(&client(&responder)).await;
    assert_eq!(
        set.map(|write| write.outcome),
        Ok(CheckRunOutcome::Unchanged)
    );
    assert_eq!(responder.requests().len(), 1);

    // A write that sets them sends them.
    let responder = Responder::start().await;
    responder.reply(200, listed(&held));
    responder.reply(200, reply_at(0));
    let content = CheckRunContent {
        external_id: Some(String::from("job-7")),
        ..CheckRunContent::new(PENDING_TITLE, PENDING_SUMMARY)
    };
    let set = set_content(&client(&responder), &content).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    let update = body(&patches(&responder.requests())[0]);
    assert_eq!(update["external_id"], "job-7");
    assert!(update.get("details_url").is_none());
    assert!(update["output"].get("text").is_none());
}

#[tokio::test]
async fn a_hundred_and_twenty_annotations_go_in_three_batches() {
    let responder = Responder::start().await;
    responder.reply(200, listed(&run(0, |_| {})));
    responder.reply(200, reply_at(50));
    responder.reply(200, reply_at(100));
    responder.reply(200, reply_at(120));
    let content = annotated(120);
    let set = set_content(&client(&responder), &content).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Updated,
        })
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 4);
    let patched = patches(&requests);
    assert_eq!(patched.len(), 3);
    assert_eq!(batch_of(&patched[0]), messages(0, 50));
    assert_eq!(batch_of(&patched[1]), messages(50, 100));
    assert_eq!(batch_of(&patched[2]), messages(100, 120));
    for patch in &patched {
        let update = body(patch);
        assert_eq!(patch.path, format!("{RUNS_PATH}/5001"));
        assert_eq!(update["output"]["title"], PENDING_TITLE);
        assert_eq!(update["output"]["summary"], PENDING_SUMMARY);
        let first = &update["output"]["annotations"][0];
        assert_eq!(first["path"], "src/lib.rs");
        assert_eq!(first["annotation_level"], "warning");
        assert!(first["title"].is_string());
        assert!(first.get("level").is_none());
    }

    // The run at 120 is covered: a repeat sends no PATCH.
    let responder = Responder::start().await;
    responder.reply(200, listed(&run(120, |_| {})));
    let set = set_content(&client(&responder), &content).await;
    assert_eq!(
        set.map(|write| write.outcome),
        Ok(CheckRunOutcome::Unchanged)
    );
    assert_eq!(count(&responder.requests(), "PATCH"), 0);
}

#[tokio::test]
async fn a_landed_batch_found_by_the_probe_is_not_sent_again() {
    let responder = Responder::start().await;
    responder.reply(200, listed(&run(0, |_| {})));
    responder.drop_connection();
    responder.reply(200, listed(&run(50, |_| {})));
    responder.reply(200, reply_at(100));
    responder.reply(200, reply_at(120));
    let set = set_content(&client(&responder), &annotated(120)).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    let requests = responder.requests();
    let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["GET", "PATCH", "GET", "PATCH", "PATCH"]);
    assert_eq!(requests[2].path, LOOKUP_PATH);
    assert_eq!(batch_of(&requests[1]), messages(0, 50));
    assert_eq!(batch_of(&requests[3]), messages(50, 100));
    assert_eq!(batch_of(&requests[4]), messages(100, 120));

    // A probe that finds the batch not landed sends it again.
    let responder = Responder::start().await;
    responder.reply(200, listed(&run(0, |_| {})));
    responder.drop_connection();
    responder.reply(200, listed(&run(0, |_| {})));
    responder.reply(200, reply_at(20));
    let set = set_content(&client(&responder), &annotated(20)).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    let patched = patches(&responder.requests());
    assert_eq!(patched.len(), 2);
    assert_eq!(batch_of(&patched[1]), messages(0, 20));
}

#[tokio::test]
async fn an_interrupted_write_sends_only_the_remaining_batches() {
    let responder = Responder::start().await;
    responder.reply(200, listed(&run(50, |_| {})));
    responder.reply(200, reply_at(100));
    responder.reply(200, reply_at(120));
    let set = set_content(&client(&responder), &annotated(120)).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    let patched = patches(&responder.requests());
    assert_eq!(patched.len(), 2);
    assert_eq!(batch_of(&patched[0]), messages(50, 100));
    assert_eq!(batch_of(&patched[1]), messages(100, 120));
}

#[tokio::test]
async fn a_count_out_of_step_sets_the_fields_and_fails() {
    let out_of_step = Err(CheckRunError::AnnotationsOutOfStep {
        count: 30,
        annotations: 120,
    });
    // Differing fields are set first, with no annotations.
    let responder = Responder::start().await;
    responder.reply(
        200,
        listed(&run(30, |run| run["output"]["summary"] = "older".into())),
    );
    responder.reply(200, reply_at(30));
    let set = set_content(&client(&responder), &annotated(120)).await;
    assert_eq!(set, out_of_step);
    let patched = patches(&responder.requests());
    assert_eq!(patched.len(), 1);
    assert!(body(&patched[0])["output"].get("annotations").is_none());

    // Equal fields send nothing.
    let responder = Responder::start().await;
    responder.reply(200, listed(&run(30, |_| {})));
    let set = set_content(&client(&responder), &annotated(120)).await;
    assert_eq!(set, out_of_step);
    assert_eq!(responder.requests().len(), 1);

    // A batch reply that does not advance ends the write rather than send the batch again.
    let responder = Responder::start().await;
    responder.reply(200, listed(&run(0, |_| {})));
    responder.reply(200, reply_at(0));
    let set = set_content(&client(&responder), &annotated(60)).await;
    assert_eq!(
        set,
        Err(CheckRunError::AnnotationsOutOfStep {
            count: 0,
            annotations: 60,
        })
    );
    assert_eq!(count(&responder.requests(), "PATCH"), 1);
}

#[tokio::test]
async fn a_too_long_title_or_text_or_bad_annotation_sends_nothing() {
    let responder = Responder::start().await;
    let writes = client(&responder);
    let content = CheckRunContent {
        text: Some("é".repeat(MAX_SUMMARY_CHARS + 1)),
        ..annotated(1)
    };
    assert_eq!(
        set_content(&writes, &content).await,
        Err(CheckRunError::TextTooLong {
            chars: MAX_SUMMARY_CHARS + 1
        })
    );
    let at_limit = CheckRunContent {
        text: Some("é".repeat(MAX_SUMMARY_CHARS)),
        ..annotated(1)
    };
    assert_eq!(at_limit.check(), Ok(()));

    let long_title = CheckRunContent {
        title: "é".repeat(MAX_SUMMARY_CHARS + 1),
        ..annotated(1)
    };
    assert_eq!(
        set_content(&writes, &long_title).await,
        Err(CheckRunError::TitleTooLong {
            chars: MAX_SUMMARY_CHARS + 1
        })
    );

    let mut no_line = annotated(3);
    no_line.annotations[1].start_line = 0;
    assert_eq!(
        set_content(&writes, &no_line).await,
        Err(CheckRunError::InvalidAnnotation { index: 1 })
    );
    let mut backwards = annotated(3);
    backwards.annotations[2].start_line = 9;
    backwards.annotations[2].end_line = 8;
    assert_eq!(
        set_content(&writes, &backwards).await,
        Err(CheckRunError::InvalidAnnotation { index: 2 })
    );
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_new_run_carries_the_first_batch_on_the_create() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.reply(201, reply_at(50));
    responder.reply(200, reply_at(60));
    let content = CheckRunContent {
        text: Some(String::from("{}")),
        external_id: Some(String::from("job-7")),
        details_url: Some(String::from("https://example.test/jobs/7")),
        ..annotated(60)
    };
    let set = set_content(&client(&responder), &content).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Created,
        })
    );
    let requests = responder.requests();
    let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["GET", "POST", "PATCH"]);
    let create = body(&requests[1]);
    assert_eq!(create["name"], NAME);
    assert_eq!(create["output"]["text"], "{}");
    assert_eq!(create["external_id"], "job-7");
    assert_eq!(create["details_url"], "https://example.test/jobs/7");
    assert_eq!(batch_of(&requests[1]), messages(0, 50));
    assert_eq!(requests[2].path, format!("{RUNS_PATH}/5001"));
    assert_eq!(batch_of(&requests[2]), messages(50, 60));
    assert!(body(&requests[2]).get("name").is_none());
}

/// Twenty characters of forty bytes, so a count of bytes would find it too long.
const CHARS_20: &str = "éééééééééééééééééééé";
/// Twenty-one characters.
const CHARS_21: &str = "ééééééééééééééééééééé";
/// Forty characters.
const CHARS_40: &str = "éééééééééééééééééééééééééééééééééééééééé";
/// Forty-one characters.
const CHARS_41: &str = "ééééééééééééééééééééééééééééééééééééééééé";

/// The pending content with `actions`.
fn with_actions(actions: Vec<CheckRunAction>) -> CheckRunContent {
    CheckRunContent {
        actions: Some(actions),
        ..CheckRunContent::new(PENDING_TITLE, PENDING_SUMMARY)
    }
}

/// `actions` in GitHub's shape.
fn actions_json(actions: &[CheckRunAction]) -> Value {
    actions
        .iter()
        .map(|action| {
            serde_json::json!({
                "label": action.label,
                "description": action.description,
                "identifier": action.identifier,
            })
        })
        .collect()
}

#[tokio::test]
async fn actions_are_sent_on_create_and_update_and_absent_ones_are_not() {
    let both = vec![CheckRunAction::RERUN, CheckRunAction::ACCEPT];
    let responder = Responder::start().await;
    let writes = client(&responder);
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    let created = set_content(&writes, &with_actions(both.clone())).await;
    assert_eq!(
        created.map(|write| write.outcome),
        Ok(CheckRunOutcome::Created)
    );
    let one = vec![CheckRunAction::CONTINUE];
    responder.reply(
        200,
        listed(&run(0, |run| run["status"] = "completed".into())),
    );
    responder.reply(200, UPDATED);
    let updated = set_content(&writes, &with_actions(one.clone())).await;
    assert_eq!(
        updated.map(|write| write.outcome),
        Ok(CheckRunOutcome::Updated)
    );
    let requests = responder.requests();
    let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["GET", "POST", "GET", "PATCH"]);
    assert_eq!(body(&requests[1])["actions"], actions_json(&both));
    assert_eq!(body(&requests[3])["actions"], actions_json(&one));

    // A content without actions sends no actions key, on the create or on the PATCH.
    let responder = Responder::start().await;
    let writes = client(&responder);
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    responder.reply(200, OWN);
    responder.reply(200, UPDATED);
    assert!(set_pending(&writes).await.is_ok());
    assert!(set_done(&writes).await.is_ok());
    let requests = responder.requests();
    let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["GET", "POST", "GET", "PATCH"]);
    assert!(body(&requests[1]).get("actions").is_none());
    assert!(body(&requests[3]).get("actions").is_none());
}

#[tokio::test]
async fn an_empty_actions_list_is_sent_empty() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    responder.reply(200, UPDATED);
    let set = set_content(&client(&responder), &with_actions(Vec::new())).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    let patched = patches(&responder.requests());
    assert_eq!(patched.len(), 1);
    assert_eq!(body(&patched[0])["actions"], serde_json::json!([]));
}

#[tokio::test]
async fn a_run_matching_every_read_field_is_patched_when_actions_are_set() {
    let held = run(0, |run| {
        run["output"]["text"] = "{\"round\":2}".into();
        run["external_id"] = "job-7".into();
        run["details_url"] = "https://example.test/jobs/7".into();
    });
    let without = CheckRunContent {
        text: Some(String::from("{\"round\":2}")),
        external_id: Some(String::from("job-7")),
        details_url: Some(String::from("https://example.test/jobs/7")),
        ..CheckRunContent::new(PENDING_TITLE, PENDING_SUMMARY)
    };
    let with = CheckRunContent {
        actions: Some(vec![CheckRunAction::RERUN]),
        ..without.clone()
    };

    let responder = Responder::start().await;
    responder.reply(200, listed(&held));
    responder.reply(200, reply_at(0));
    let set = set_content(&client(&responder), &with).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Updated,
        })
    );
    let patched = patches(&responder.requests());
    assert_eq!(patched.len(), 1);
    assert_eq!(
        body(&patched[0])["actions"],
        actions_json(&[CheckRunAction::RERUN])
    );

    let responder = Responder::start().await;
    responder.reply(200, listed(&held));
    let set = set_content(&client(&responder), &without).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Unchanged,
        })
    );
    assert_eq!(count(&responder.requests(), "PATCH"), 0);
}

#[tokio::test]
async fn too_many_or_too_long_actions_send_nothing() {
    assert_eq!(CHARS_20.chars().count(), 20);
    assert_eq!(CHARS_21.chars().count(), 21);
    assert_eq!(CHARS_40.chars().count(), 40);
    assert_eq!(CHARS_41.chars().count(), 41);
    let responder = Responder::start().await;
    let writes = client(&responder);

    let four = with_actions(vec![CheckRunAction::RERUN; 4]);
    assert_eq!(
        set_content(&writes, &four).await,
        Err(CheckRunError::TooManyActions { count: 4 })
    );
    let long_identifier = CheckRunAction {
        identifier: CHARS_21,
        ..CheckRunAction::RERUN
    };
    assert_eq!(
        set_content(
            &writes,
            &with_actions(vec![CheckRunAction::ACCEPT, long_identifier])
        )
        .await,
        Err(CheckRunError::ActionIdentifierTooLong {
            index: 1,
            chars: 21
        })
    );
    let long_label = CheckRunAction {
        label: CHARS_21,
        ..CheckRunAction::RERUN
    };
    assert_eq!(
        set_content(&writes, &with_actions(vec![long_label])).await,
        Err(CheckRunError::ActionLabelTooLong {
            index: 0,
            chars: 21
        })
    );
    let long_description = CheckRunAction {
        description: CHARS_41,
        ..CheckRunAction::RERUN
    };
    assert_eq!(
        set_content(
            &writes,
            &with_actions(vec![
                CheckRunAction::RERUN,
                CheckRunAction::CONTINUE,
                long_description
            ])
        )
        .await,
        Err(CheckRunError::ActionDescriptionTooLong {
            index: 2,
            chars: 41
        })
    );
    assert!(responder.requests().is_empty());

    // Three actions with every field at its limit are written.
    let at_limit = CheckRunAction {
        identifier: CHARS_20,
        label: CHARS_20,
        description: CHARS_40,
    };
    let content = with_actions(vec![
        at_limit,
        CheckRunAction::RERUN,
        CheckRunAction::ACCEPT,
    ]);
    assert_eq!(content.check(), Ok(()));
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    let set = set_content(&writes, &content).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Created));
    assert_eq!(count(&responder.requests(), "POST"), 1);
}

#[test]
fn the_action_table_is_within_githubs_limits() {
    let identifiers: Vec<&str> = CHECK_RUN_ACTIONS.iter().map(|a| a.identifier).collect();
    assert_eq!(identifiers, ["rerun", "continue", "accept"]);
    assert!(CHECK_RUN_ACTIONS.len() <= MAX_CHECK_RUN_ACTIONS);
    for action in CHECK_RUN_ACTIONS {
        assert!(
            action.identifier.chars().count() <= MAX_ACTION_IDENTIFIER_CHARS,
            "{action:?}"
        );
        assert!(
            action.label.chars().count() <= MAX_ACTION_LABEL_CHARS,
            "{action:?}"
        );
        assert!(
            action.description.chars().count() <= MAX_ACTION_DESCRIPTION_CHARS,
            "{action:?}"
        );
    }
    assert_eq!(with_actions(CHECK_RUN_ACTIONS.to_vec()).check(), Ok(()));
}

#[tokio::test]
async fn a_long_pause_ends_every_write_of_a_run_unsent() {
    let pending = CheckRunContent::new(PENDING_TITLE.to_owned(), PENDING_SUMMARY);
    let cases = [
        // The create of a new run.
        (NONE.to_owned(), CheckRunState::Success, pending.clone()),
        // The update of the run the commit has.
        (
            listed(&run(0, |_| {})),
            CheckRunState::Success,
            pending.clone(),
        ),
        // A batch of annotations the run still lacks.
        (
            listed(&run(50, |_| {})),
            CheckRunState::Success,
            annotated(60),
        ),
    ];
    for (found, state, content) in cases {
        let responder = Responder::start().await;
        responder.reply(200, &found);
        let limiter = Arc::new(ContentLimiter::new(Clock::system()));
        // The pause another client of the tracker started.
        limiter.pause(Duration::from_secs(600));
        let client = client_with(&responder, limiter);
        let token = token();
        let head = head();
        let set = tokio::time::timeout(
            Duration::from_secs(5),
            client.set(&token, NAME, &head, state, &content),
        )
        .await
        .expect("the post waited for the limiter's pause");
        assert!(
            matches!(
                set,
                Err(CheckRunError::Write(PullWriteError::Exhausted(Exhausted {
                    attempts: 0,
                    last: Failure::RateLimited { wait: Some(_) },
                    ..
                })))
            ),
            "{set:?}"
        );
        let requests = responder.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(requests[0].method, "GET");
    }
}

#[tokio::test]
async fn a_replace_updates_only_the_expected_run() {
    let cases = [
        // The expected content, the wanted one, a foreign one in the wanted state, and the
        // expected texts in another state.
        (
            OWN.to_owned(),
            CheckRunOutcome::Updated,
            vec!["GET", "PATCH"],
        ),
        (
            held("success", DONE_TITLE, DONE_SUMMARY),
            CheckRunOutcome::Unchanged,
            vec!["GET"],
        ),
        (
            held("success", "Landing: yes", "Judged safe."),
            CheckRunOutcome::Left,
            vec!["GET"],
        ),
        (
            held("failure", PENDING_TITLE, PENDING_SUMMARY),
            CheckRunOutcome::Left,
            vec!["GET"],
        ),
    ];
    for (found, outcome, sent) in cases {
        let responder = Responder::start().await;
        responder.reply(200, found);
        responder.reply(200, UPDATED);
        let replaced = replace_pending(&client(&responder)).await;
        assert_eq!(replaced, did(outcome));
        assert_eq!(methods(&responder), sent, "{outcome:?}");
    }
}

#[tokio::test]
async fn a_replace_creates_the_run_when_there_is_none() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    let replaced = replace_pending(&client(&responder)).await;
    assert_eq!(replaced, did(CheckRunOutcome::Created));
    assert_eq!(methods(&responder), ["GET", "POST"]);
}

/// Scripts a rate limit that names `wait` seconds.
fn script_limit(responder: &Responder, wait: &str) {
    responder.reply_with(
        429,
        &[("retry-after", wait)],
        r#"{"message":"API rate limit exceeded"}"#,
    );
}

#[tokio::test]
async fn a_resend_leaves_a_run_someone_else_changed_during_the_wait() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    script_limit(&responder, "1");
    responder.reply(200, held("success", "Landing: yes", "Judged safe."));
    let replaced = replace_pending(&client(&responder)).await;
    assert_eq!(replaced, did(CheckRunOutcome::Left));
    // The one PATCH was answered before the look-up that ended the call.
    assert_eq!(methods(&responder), ["GET", "PATCH", "GET"]);
}

#[tokio::test]
async fn an_update_that_landed_without_its_reply_is_not_sent_again() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    responder.reply(502, r#"{"message":"Bad gateway"}"#);
    responder.reply(200, held("success", DONE_TITLE, DONE_SUMMARY));
    let replaced = replace_pending(&client(&responder)).await;
    assert_eq!(replaced, did(CheckRunOutcome::Unchanged));
    assert_eq!(methods(&responder), ["GET", "PATCH", "GET"]);
}

#[tokio::test]
async fn a_resend_goes_out_while_the_run_holds_the_expected_content() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    script_limit(&responder, "1");
    responder.reply(200, OWN);
    responder.reply(200, UPDATED);
    let replaced = replace_pending(&client(&responder)).await;
    assert_eq!(replaced, did(CheckRunOutcome::Updated));
    assert_eq!(methods(&responder), ["GET", "PATCH", "GET", "PATCH"]);
}

#[tokio::test]
async fn a_limited_look_up_before_a_resend_ends_the_replace_with_its_wait() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    responder.reply(502, r#"{"message":"Bad gateway"}"#);
    script_limit(&responder, "600");
    let replaced = replace_pending(&client(&responder)).await;
    assert!(
        matches!(
            &replaced,
            Err(CheckRunError::Write(PullWriteError::Exhausted(Exhausted {
                last: Failure::RateLimited { wait: Some(wait) },
                ..
            }))) if *wait == Duration::from_secs(600)
        ),
        "{replaced:?}"
    );
    assert_eq!(methods(&responder), ["GET", "PATCH", "GET"]);
}
