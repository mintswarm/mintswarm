//! The board against a scripted GitHub: its reconciles, its view and its events.
#![cfg(test)]

mod support;

use axum::http::StatusCode;
use serde_json::{Value, json};

use support::{
    Board, Capture, Issue, MARKER, MARKER_LOGIN, MINT, NOW, OPEN_LISTING, POLL_SECS, Pull,
    TITLE_CUT, World, comment_delivery, item, keys, kinds_of, labelled_config, numbers,
    repo_config, sorted, time,
};

const ITEM_KEYS: [&str; 11] = [
    "number",
    "short_title",
    "state",
    "components",
    "waiting_on_human",
    "parent",
    "blocked_by",
    "pr",
    "children",
    "legs",
    "updated_at",
];

const PR_KEYS: [&str; 6] = [
    "number",
    "state",
    "review_rounds",
    "merged_at",
    "checks",
    "conflicting",
];

#[tokio::test]
async fn starts_and_turns_ready() {
    let world = World::with(
        vec![
            Issue::new(1).state("queued"),
            Issue::new(2),
            Issue::new(3).unlabelled(),
            Issue::new(4).closed(NOW - 30 * 3600),
        ],
        Vec::new(),
    );
    let board = Board::ready(&world, None).await;
    let (status, _, _) = board.get("/healthz").await;
    assert_eq!(status, StatusCode::OK);
    let view = board.view().await;
    assert_eq!(view["version"], 1);
    assert_eq!(view["poll_secs"], POLL_SECS);
    assert_eq!(numbers(&view), [1, 2]);
    assert_eq!(view["events"], json!([]));
}

#[tokio::test]
async fn healthz_is_503_until_the_first_reconcile() {
    let world = World::with(vec![Issue::new(1)], Vec::new());
    let github = support::GitHub::start(&world).await;
    let held = github.hold(OPEN_LISTING);
    let clock = support::TestClock::new(NOW);
    let running = mintswarm_board::start(support::config(None), &github.base, clock.clock())
        .expect("the board starts");
    let board = Board {
        github,
        clock,
        running,
        secret: None,
    };
    held.arrived().await;
    assert_eq!(
        board.get("/healthz").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        board.get("/api/board").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    held.release();
    board.running.handle.settled().await;
    assert_eq!(board.get("/healthz").await.0, StatusCode::OK);
    assert_eq!(numbers(&board.view().await), [1]);
}

#[tokio::test]
async fn board_cache_control() {
    let board = Board::ready(&World::with(vec![Issue::new(1)], Vec::new()), None).await;
    let (status, headers, _) = board.get("/api/board").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "public, max-age=3");
    assert_eq!(headers["content-type"], "application/json");
}

#[tokio::test]
async fn item_fields_and_key_sets() {
    let mut one = Issue::new(1).state("implementing");
    one.short_title = Some("Board service".into());
    one.labels = vec!["component:docs".into(), "component:core".into()];
    one.person_assigned = true;
    one.parent = Some(2);
    one.blockers = vec![3];
    let world = World::with(
        vec![one, Issue::new(2), Issue::new(3).state("awaiting merge")],
        vec![
            Pull::new(10, "mintswarm/1-board").reviews(&["APPROVED", "COMMENTED", "PENDING"]),
            Pull::new(11, "feat/3-x").merged(NOW - 60),
        ],
    )
    .config(&repo_config(&[]));
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(
        keys(&view),
        sorted(&[
            "version",
            "generated_at",
            "poll_secs",
            "merged_prs",
            "open_prs",
            "items",
            "events"
        ])
    );
    assert_eq!(view["merged_prs"], 1);
    assert_eq!(view["open_prs"], 1);
    assert_eq!(view["generated_at"], time(NOW));
    for number in [1, 2, 3] {
        assert_eq!(keys(&item(&view, number)), sorted(&ITEM_KEYS));
    }

    let one = item(&view, 1);
    assert_eq!(
        one,
        json!({
            "number": 1,
            "short_title": "Board service",
            "state": "implementing",
            "components": ["core", "docs"],
            "waiting_on_human": true,
            "parent": 2,
            "blocked_by": [3],
            "pr": {"number": 10, "state": "open", "review_rounds": 2, "merged_at": null,
                   "checks": {"total": 0, "completed": 0, "failed": 0}, "conflicting": false},
            "children": null,
            "legs": null,
            "updated_at": time(NOW),
        })
    );
    assert_eq!(keys(&one["pr"]), sorted(&PR_KEYS));

    let two = item(&view, 2);
    assert_eq!(
        two,
        json!({
            "number": 2,
            "short_title": TITLE_CUT,
            "state": null,
            "components": [],
            "waiting_on_human": false,
            "parent": null,
            "blocked_by": [],
            "pr": null,
            "children": null,
            "legs": 0,
            "updated_at": time(NOW),
        })
    );

    let three = item(&view, 3);
    assert_eq!(
        three["pr"],
        json!({"number": 11, "state": "merged", "review_rounds": 0,
               "merged_at": time(NOW - 60), "checks": null, "conflicting": false})
    );
    assert_eq!(keys(&three["pr"]), sorted(&PR_KEYS));
}

#[tokio::test]
async fn every_event_kind_from_fixtures() {
    let mut blocked = Issue::new(4).state("blocked");
    blocked.blockers = vec![5];
    let mut world = World::with(
        vec![
            Issue::new(1).state("queued"),
            Issue::new(2).state("implementing"),
            Issue::new(3).state("in review"),
            blocked,
            Issue::new(5).unlabelled(),
            Issue::new(6).state("queued"),
            Issue::new(7).unlabelled(),
        ],
        Vec::new(),
    );
    let board = Board::ready(&world, None).await;
    assert_eq!(board.view().await["events"], json!([]));

    world.issue(1).state = Some("planning".into());
    world.pulls.push(
        Pull::new(20, "mintswarm/2-x")
            .merged(NOW + 50)
            .reviews(&["APPROVED"]),
    );
    *world.issue(3) = Issue::new(3).state("in review").closed(NOW + 50);
    *world.issue(5) = Issue::new(5).unlabelled().closed(NOW + 50);
    world.issue(6).blockers = vec![7];
    board.reconcile(&world, NOW + 60).await;

    let view = board.view().await;
    let mut seen = kinds_of(&view);
    seen.sort();
    assert_eq!(
        seen,
        [
            ("blocked".to_owned(), 6),
            ("closed".to_owned(), 3),
            ("merged".to_owned(), 2),
            ("pr_opened".to_owned(), 2),
            ("review_round".to_owned(), 2),
            ("state_changed".to_owned(), 1),
            ("unblocked".to_owned(), 4),
        ]
    );
    let common = ["id", "at", "kind", "item"];
    for event in view["events"].as_array().unwrap() {
        let extra: &[&str] = match event["kind"].as_str().unwrap() {
            "state_changed" => &["from", "to"],
            "review_round" => &["round", "outcome"],
            _ => &[],
        };
        let expected = sorted(&[&common[..], extra].concat());
        assert_eq!(keys(event), expected, "{event}");
        assert_eq!(event["at"], time(NOW + 60));
    }
    let event = |kind: &str| {
        view["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["kind"] == kind)
            .unwrap()
            .clone()
    };
    assert_eq!(event("state_changed")["from"], "queued");
    assert_eq!(event("state_changed")["to"], "planning");
    assert_eq!(event("review_round")["round"], 1);
    assert_eq!(event("review_round")["outcome"], "approved");
}

#[tokio::test]
async fn marker_never_reaches_a_response() {
    let mut one = Issue::new(1).state("queued");
    one.person_assigned = true;
    one.parent = Some(2);
    one.blockers = vec![3];
    let world = World::with(
        vec![one, Issue::new(2), Issue::new(3).unlabelled()],
        vec![Pull::new(10, "feat/1-x").reviews(&["APPROVED", "COMMENTED"])],
    );
    let board = Board::ready(&world, Some("s3cret")).await;
    let (status, reply) = board.deliver("issue_comment", &comment_delivery(1)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    board.running.handle.settled().await;

    let mut bodies = vec![reply];
    for path in ["/api/board", "/healthz"] {
        let (status, _, body) = board.get(path).await;
        assert_eq!(status, StatusCode::OK);
        bodies.push(body);
    }
    let view = board.view().await;
    assert_eq!(item(&view, 1)["short_title"], TITLE_CUT);
    assert_eq!(item(&view, 1)["pr"]["review_rounds"], 2);
    for body in bodies {
        let text = String::from_utf8(body).unwrap();
        for marker in [MARKER, MARKER_LOGIN, "MARKER"] {
            assert!(!text.contains(marker), "{text}");
        }
    }
}

#[tokio::test]
async fn only_gets_except_the_token_mint() {
    let mut one = Issue::new(1).state("queued");
    one.parent = Some(2);
    one.blockers = vec![2];
    let world = World::with(
        vec![one, Issue::new(2)],
        vec![Pull::new(10, "feat/1-x").reviews(&["APPROVED"])],
    );
    let board = Board::ready(&world, Some("s3cret")).await;
    board
        .deliver_settled("issues", &support::issues_delivery("edited", 1))
        .await;
    board.reconcile(&world, NOW + 10).await;

    let requests = board.github.requests();
    let mints: Vec<_> = requests
        .iter()
        .filter(|request| request.line() == format!("POST {MINT}"))
        .collect();
    assert!(!mints.is_empty());
    // The read-only reader mints exactly its read set.
    for mint in mints {
        let body: Value = serde_json::from_str(&mint.body).expect("the mint body is JSON");
        assert_eq!(
            body["permissions"],
            serde_json::json!({
                "contents": "read",
                "issues": "read",
                "pull_requests": "read",
                "metadata": "read",
            })
        );
    }
    assert!(
        requests
            .iter()
            .all(|request| !request.path.starts_with("/orgs/"))
    );
    for request in &requests {
        assert!(
            request.method == "GET" || request.line() == format!("POST {MINT}"),
            "{request:?}"
        );
    }
}

#[tokio::test]
async fn legs_across_reconciles() {
    let mut world = World::with(
        vec![
            Issue::new(1).state("queued"),
            Issue::new(2).state("blocked"),
            Issue::new(3).state("implementing"),
        ],
        Vec::new(),
    );
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    let mut legs = vec![item(&view, 1)["legs"].clone()];
    assert_eq!(item(&view, 2)["legs"], 0);
    assert_eq!(item(&view, 3)["legs"], Value::Null);

    for (step, state) in [
        "awaiting approval",
        "implementing",
        "escalated",
        "awaiting merge",
    ]
    .into_iter()
    .enumerate()
    {
        world.issue(1).state = Some(state.into());
        world.issue(3).state = Some(state.into());
        board.reconcile(&world, NOW + step as u64 + 1).await;
        let view = board.view().await;
        legs.push(item(&view, 1)["legs"].clone());
        assert_eq!(item(&view, 3)["legs"], Value::Null);
    }
    assert_eq!(legs, [json!(0), json!(1), json!(1), json!(2), json!(3)]);
}

#[tokio::test]
async fn review_rounds_from_reviews() {
    let world = World::with(
        vec![Issue::new(1), Issue::new(2)],
        vec![
            Pull::new(10, "feat/1-x"),
            Pull::new(11, "mintswarm/2-y").reviews(&["COMMENTED", "PENDING", "APPROVED"]),
        ],
    );
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(item(&view, 1)["pr"]["review_rounds"], 0);
    assert_eq!(item(&view, 2)["pr"]["review_rounds"], 2);
}

#[tokio::test]
async fn blocked_and_unblocked() {
    let mut world = World::with(
        vec![
            Issue::new(1).state("queued"),
            Issue::new(2).unlabelled(),
            Issue::new(3).unlabelled(),
        ],
        Vec::new(),
    );
    let board = Board::ready(&world, None).await;
    let mut steps = Vec::new();
    for (step, blockers) in [vec![2], vec![3], vec![]].into_iter().enumerate() {
        world.issue(1).blockers = blockers;
        board.reconcile(&world, NOW + step as u64 + 1).await;
        let view = board.view().await;
        steps.push((kinds_of(&view), item(&view, 1)["blocked_by"].clone()));
    }
    let blocked = vec![("blocked".to_owned(), 1)];
    let both = vec![("blocked".to_owned(), 1), ("unblocked".to_owned(), 1)];
    assert_eq!(
        steps,
        [
            (blocked.clone(), json!([2])),
            (blocked, json!([3])),
            (both, json!([])),
        ]
    );
}

#[tokio::test]
async fn closed_in_the_last_day() {
    let world = World::with(
        vec![
            Issue::new(1),
            Issue::new(2).closed(NOW - 23 * 3600),
            Issue::new(3).closed(NOW - 25 * 3600),
        ],
        vec![
            Pull::new(20, "feat/2-recent").closed(NOW - 23 * 3600),
            Pull::new(21, "feat/1-old").closed(NOW - 25 * 3600),
        ],
    );
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(numbers(&view), [1, 2]);
    assert_eq!(item(&view, 1)["pr"], Value::Null);
    assert_eq!(item(&view, 2)["pr"]["number"], 20);
    assert_eq!(item(&view, 2)["pr"]["state"], "closed");

    let since = board
        .github
        .requests()
        .into_iter()
        .find(|request| request.query.starts_with("state=all&since="))
        .unwrap();
    let hour = time((NOW - 86_400) / 3600 * 3600);
    assert!(
        since.query.contains(&hour) || since.query.contains(&hour.replace(':', "%3A")),
        "{since:?}"
    );
}

#[tokio::test]
async fn generated_at_follows_changes_and_polls() {
    let mut world = World::with(vec![Issue::new(1).state("queued")], Vec::new());
    let board = Board::ready(&world, Some("s3cret")).await;
    assert_eq!(board.view().await["generated_at"], time(NOW));

    world.issue(1).state = Some("planning".into());
    board.reconcile(&world, NOW + 100).await;
    assert_eq!(board.view().await["generated_at"], time(NOW + 100));

    board.reconcile(&world, NOW + 200).await;
    // A full re-read asks for a poll to follow it; let that run at the same time too.
    board.running.handle.settled().await;
    let view = board.view().await;
    assert_eq!(view["generated_at"], time(NOW + 200));
    assert_eq!(view["events"].as_array().unwrap().len(), 1);

    // A delivery whose re-read finds nothing new leaves it.
    board.clock.set(NOW + 250);
    board
        .deliver_settled("issues", &support::issues_delivery("edited", 1))
        .await;
    assert_eq!(board.view().await["generated_at"], time(NOW + 200));

    world.issue(1).state = Some("awaiting approval".into());
    board.github.set_world(&world);
    board.clock.set(NOW + 300);
    board
        .deliver_settled("issues", &support::issues_delivery("edited", 1))
        .await;
    assert_eq!(board.view().await["generated_at"], time(NOW + 300));
}

fn walk(value: &Value, path: &str, times: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                assert!(
                    key.starts_with(|c: char| c.is_ascii_lowercase())
                        && key
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                    "{path}.{key}"
                );
                if ["generated_at", "updated_at", "merged_at", "at"].contains(&key.as_str())
                    && let Value::String(text) = value
                {
                    times.push(text.clone());
                }
                walk(value, &format!("{path}.{key}"), times);
            }
        }
        Value::Array(items) => {
            for (at, value) in items.iter().enumerate() {
                walk(value, &format!("{path}[{at}]"), times);
            }
        }
        _ => {}
    }
}

fn is_utc(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(at, c)| match at {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

#[tokio::test]
async fn response_keys_nulls_and_times() {
    let mut world = World::with(
        vec![Issue::new(1).state("queued"), Issue::new(2)],
        vec![Pull::new(10, "feat/1-x").reviews(&["APPROVED"])],
    );
    let board = Board::ready(&world, None).await;
    world.issue(1).state = None;
    *world.pull(10) = Pull::new(10, "feat/1-x")
        .reviews(&["APPROVED", "COMMENTED"])
        .merged(NOW + 5);
    board.reconcile(&world, NOW + 10).await;

    let view = board.view().await;
    let mut times = Vec::new();
    walk(&view, "", &mut times);
    assert!(times.len() >= 5, "{times:?}");
    for text in &times {
        assert!(is_utc(text), "{text}");
    }
    let two = item(&view, 2);
    for key in ["state", "parent", "pr"] {
        assert_eq!(two.get(key), Some(&Value::Null), "{key}");
    }
    assert_eq!(two["short_title"], TITLE_CUT);
    let changed = view["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "state_changed")
        .unwrap();
    assert_eq!(changed.get("to"), Some(&Value::Null));
}

#[tokio::test]
async fn components_are_read_through_the_mapping() {
    let mut mixed = Issue::new(1);
    mixed.labels = ["svc:station", "bug", "core", "component:core", "svc:gone"]
        .map(String::from)
        .into();
    let mut bare = Issue::new(2);
    bare.labels = vec!["station".into(), "mintswarm".into()];
    let config = labelled_config(
        &[],
        "    source: labels\n    label: \"{name}\"\n    labels:\n      station: \"svc:station\"\n",
        &["core", "station"],
    );
    let world = World::with(vec![mixed, bare], Vec::new()).config(&config);
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(item(&view, 1)["components"], json!(["core", "station"]));
    assert_eq!(item(&view, 2)["components"], json!([]));

    let unconfigured = World::with(world.issues.clone(), Vec::new());
    let view = Board::ready(&unconfigured, None).await.view().await;
    assert_eq!(
        item(&view, 1)["components"],
        json!([]),
        "no config names none"
    );
}

#[tokio::test]
async fn short_title_allowlist_and_declared_components() {
    let mut good = Issue::new(1);
    good.short_title = Some("Board service".into());
    good.labels = vec!["component:core".into()];
    let mut messy = Issue::new(2);
    messy.short_title = Some("  Börd:  service <b>and a long tail</b>".into());
    messy.labels = vec!["component:bad name!".into(), "component:gone".into()];
    let mut blank = Issue::new(3);
    blank.short_title = Some(" ¿¡ ".into());
    let unnamed = Issue::new(4);
    let board = Board::ready(
        &World::with(vec![good, messy, blank, unnamed], Vec::new()).config(&repo_config(&[])),
        None,
    )
    .await;
    let view = board.view().await;
    assert_eq!(item(&view, 1)["short_title"], "Board service");
    assert_eq!(item(&view, 1)["components"], json!(["core"]));
    assert_eq!(item(&view, 2)["short_title"], "B rd service b and a lon");
    assert_eq!(item(&view, 2)["components"], json!([]));
    assert_eq!(item(&view, 3)["short_title"], TITLE_CUT);
    assert_eq!(item(&view, 4)["short_title"], TITLE_CUT);
}

#[tokio::test]
async fn events_ring_and_stable_ids() {
    let mut world = World::with(
        (1..=6).map(|n| Issue::new(n).state("queued")).collect(),
        Vec::new(),
    );
    let board = Board::ready(&world, None).await;
    for round in 1..=10 {
        let state = if round % 2 == 1 { "planning" } else { "queued" };
        for n in 1..=6 {
            world.issue(n).state = Some(state.into());
        }
        board.reconcile(&world, NOW + round).await;
    }
    let first = board.view().await;
    let second = board.view().await;
    let ids = |view: &Value| {
        view["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let expected = (11..=60).map(|n| format!("{NOW}-{n}")).collect::<Vec<_>>();
    assert_eq!(ids(&first), expected);
    assert_eq!(ids(&second), expected);
    let events = first["events"].as_array().unwrap();
    assert_eq!(events[0]["at"], time(NOW + 2));
    assert_eq!(events[49]["at"], time(NOW + 10));
}

#[tokio::test]
async fn fields_are_read_by_name_without_the_organisation_catalogue() {
    let mut one = Issue::new(1).state("implementing");
    one.short_title = Some("Board service".into());
    let world = World::with(vec![one], Vec::new());
    let github = support::GitHub::start(&world).await;
    // The board's App cannot list the organisation's issue fields.
    for key in ["GET /orgs/octo/issue-fields", "GET /orgs/octo/issue_fields"] {
        github.set_route(key, 403, json!({"message": "Resource not accessible"}));
    }
    let clock = support::TestClock::new(NOW);
    let running = mintswarm_board::start(support::config(None), &github.base, clock.clock())
        .expect("the board starts");
    let board = Board {
        github,
        clock,
        running,
        secret: None,
    };
    board.running.handle.settled().await;
    board.reconcile(&world, NOW + 10).await;

    let view = board.view().await;
    assert_eq!(item(&view, 1)["state"], "implementing");
    assert_eq!(item(&view, 1)["short_title"], "Board service");
    let requests = board.github.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.path == "/repos/octo/board/issues/1/issue-field-values")
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.path.starts_with("/orgs/")),
        "{requests:?}"
    );
}

#[tokio::test]
async fn checks_are_counted_and_announced() {
    let mut world = World::with(
        vec![Issue::new(1).state("in review")],
        vec![Pull::new(10, "mintswarm/1-x").runs(&["success", "skipped", "success"], 2)],
    );
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(
        item(&view, 1)["pr"]["checks"],
        json!({"total": 5, "completed": 3, "failed": 0})
    );

    *world.pull(10) = Pull::new(10, "mintswarm/1-x").runs(&["success"; 5], 0);
    board.reconcile(&world, NOW + 60).await;
    board.running.handle.settled().await;
    let view = board.view().await;
    assert_eq!(
        item(&view, 1)["pr"]["checks"],
        json!({"total": 5, "completed": 5, "failed": 0})
    );
    let passed = view["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "checks_passed")
        .expect("a checks_passed event");
    assert_eq!(
        (passed["item"].as_u64(), passed["total"].as_u64()),
        (Some(1), Some(5))
    );

    *world.pull(10) = Pull::new(10, "mintswarm/1-x").runs(&["success", "failure", "timed_out"], 1);
    board.reconcile(&world, NOW + 120).await;
    board.running.handle.settled().await;
    let view = board.view().await;
    assert_eq!(
        item(&view, 1)["pr"]["checks"],
        json!({"total": 4, "completed": 3, "failed": 2})
    );
    let failed = view["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "checks_failed")
        .expect("a checks_failed event");
    assert_eq!(
        (failed["failed"].as_u64(), failed["total"].as_u64()),
        (Some(2), Some(4))
    );
}

/// Whether `view` holds an event of `kind`.
fn has_event(view: &Value, kind: &str) -> bool {
    view["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["kind"] == kind)
}

/// A pull request for item 1 with one CI success and a failed keeper `name`.
fn keeper_failure(name: &str) -> World {
    World::with(
        vec![Issue::new(1).state("in review")],
        vec![
            Pull::new(10, "mintswarm/1-x")
                .runs(&["success"], 0)
                .keeper_run(name, "completed", Some("failure")),
        ],
    )
}

#[tokio::test]
async fn a_keeper_review_outside_the_required_list_is_not_checks_failed() {
    let world = keeper_failure("mintswarm/review").config(&repo_config(&["mintswarm/cla"]));
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(
        item(&view, 1)["pr"]["checks"],
        json!({"total": 1, "completed": 1, "failed": 0})
    );
    assert!(!has_event(&view, "checks_failed"), "{view}");
}

#[tokio::test]
async fn a_required_keeper_cla_failure_is_checks_failed() {
    let mut world = World::with(
        vec![Issue::new(1).state("in review")],
        vec![Pull::new(10, "mintswarm/1-x").runs(&["success"], 1)],
    )
    .config(&repo_config(&["mintswarm/cla"]));
    let board = Board::ready(&world, None).await;
    *world.pull(10) = Pull::new(10, "mintswarm/1-x")
        .runs(&["success"], 0)
        .keeper_run("mintswarm/cla", "completed", Some("failure"));
    board.reconcile(&world, NOW + 60).await;
    board.running.handle.settled().await;
    let view = board.view().await;
    assert_eq!(
        item(&view, 1)["pr"]["checks"],
        json!({"total": 2, "completed": 2, "failed": 1})
    );
    assert!(has_event(&view, "checks_failed"), "{view}");
}

#[tokio::test]
async fn an_absent_config_skips_nothing() {
    let world = keeper_failure("mintswarm/review");
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(
        item(&view, 1)["pr"]["checks"],
        json!({"total": 2, "completed": 2, "failed": 1})
    );
}

#[tokio::test]
async fn a_config_that_does_not_load_keeps_the_last_lists() {
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.clone());
    let mut world = keeper_failure("mintswarm/review").config(&repo_config(&["mintswarm/cla"]));
    world.issue(1).labels = vec!["component:core".into()];
    let board = Board::ready(&world, None).await;
    assert_eq!(item(&board.view().await, 1)["components"], json!(["core"]));
    // Other tests running at once may have cached the warning's interest without this
    // subscriber.
    tracing::callsite::rebuild_interest_cache();
    let broken = world.clone().config("tracker: [not, a, mapping");
    board.reconcile(&broken, NOW + 60).await;
    board.running.handle.settled().await;
    let view = board.view().await;
    assert_eq!(
        item(&view, 1)["pr"]["checks"],
        json!({"total": 1, "completed": 1, "failed": 0})
    );
    assert_eq!(item(&view, 1)["components"], json!(["core"]));
    let lines = capture.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("class=\"config_invalid\"")
                || line.contains("class=config_invalid")),
        "{lines:#?}"
    );
}

#[tokio::test]
async fn children_and_conflicts_are_shown() {
    let mut parent = Issue::new(1).state("implementing");
    parent.children = (7, 3);
    let mut conflicting = Pull::new(10, "mintswarm/2-x");
    conflicting.mergeable = Some(false);
    let world = World::with(
        vec![
            parent,
            Issue::new(2).state("in review"),
            Issue::new(3).state("in review"),
        ],
        vec![conflicting, Pull::new(11, "mintswarm/3-x")],
    );
    let board = Board::ready(&world, None).await;
    let view = board.view().await;
    assert_eq!(item(&view, 1)["children"], json!({"total": 7, "done": 3}));
    assert_eq!(item(&view, 2)["children"], Value::Null);
    assert_eq!(item(&view, 2)["pr"]["conflicting"], json!(true));
    assert_eq!(item(&view, 3)["pr"]["conflicting"], json!(false));

    // Mergeability changes with the base, not the pull request: a quiet poll reads it again.
    let mut world = world;
    world.pull(10).mergeable = Some(true);
    board.reconcile(&world, NOW + 60).await;
    board.running.handle.settled().await;
    let view = board.view().await;
    assert_eq!(item(&view, 2)["pr"]["conflicting"], json!(false));
}
