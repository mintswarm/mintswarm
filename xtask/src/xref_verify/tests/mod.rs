//! The whole `xref-verify` run against an in-memory GitHub and a clock that advances on sleep.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value, json};

use super::github::{Clock, Method, Response, Transport};
use super::*;

const UPSTREAM: &str = "up/scratch";
const FORK: &str = "me/scratch";
const FORK_URL: &str = "https://github.example/me/scratch";
const TAG: &str = "42-1";

#[derive(Default)]
struct FakeClock {
    now: Cell<Duration>,
    sleeps: RefCell<Vec<Duration>>,
}

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        self.now.get()
    }

    fn sleep(&self, duration: Duration) {
        self.sleeps.borrow_mut().push(duration);
        self.now.set(self.now.get() + duration);
    }
}

/// When a referenced target's event appears, after the first timeline read, by its surface and
/// probe: `None` never.
type Policy = Box<dyn Fn(Surface, Probe) -> Option<Duration>>;

struct Issue {
    title: String,
    body: String,
    open: bool,
    comments: Vec<String>,
}

#[derive(Default)]
struct State {
    issues: HashMap<(String, u64), Issue>,
    next_number: HashMap<String, u64>,
    pulls: HashMap<u64, (String, String, bool)>,
    refs: HashMap<String, String>,
    commit_messages: Vec<String>,
    next_object: u64,
    requests: Vec<(Method, String, Option<Value>)>,
    throttled: usize,
    first_read: Option<Duration>,
}

struct Fake {
    clock: Rc<FakeClock>,
    repos: HashMap<String, Value>,
    policy: Policy,
    /// Requests answered with a status: the method and the path's prefix.
    failures: Vec<(Method, String, u16)>,
    /// How many `POST`s are refused with a `retry-after` before they succeed.
    throttle: usize,
    /// How the next timeline reads fail, in order: with a status, or `None` for a transport
    /// error.
    glitches: RefCell<Vec<Option<u16>>>,
    state: RefCell<State>,
}

fn repo(full_name: &str, private: bool, fork: bool, issues: bool, parent: Option<&str>) -> Value {
    let mut repo = json!({
        "full_name": full_name,
        "private": private,
        "fork": fork,
        "has_issues": issues,
        "html_url": format!("https://github.example/{full_name}"),
        "default_branch": "main",
    });
    if let Some(parent) = parent {
        repo["parent"] = json!({"full_name": parent});
    }
    repo
}

fn reply(status: u16, body: Value) -> Response {
    Response {
        status,
        headers: Vec::new(),
        body,
    }
}

impl Fake {
    fn new(clock: &Rc<FakeClock>, policy: Policy) -> Self {
        let mut repos = HashMap::new();
        repos.insert(
            UPSTREAM.to_owned(),
            repo(UPSTREAM, false, false, true, None),
        );
        repos.insert(
            FORK.to_owned(),
            repo(FORK, false, true, true, Some(UPSTREAM)),
        );
        let mut state = State::default();
        state.refs.insert("main".to_owned(), "base".to_owned());
        Fake {
            clock: Rc::clone(clock),
            repos,
            policy,
            failures: Vec::new(),
            throttle: 0,
            glitches: RefCell::new(Vec::new()),
            state: RefCell::new(state),
        }
    }

    fn writes(&self) -> Vec<(Method, String, Value)> {
        self.state
            .borrow()
            .requests
            .iter()
            .filter(|(method, _, _)| *method != Method::Get)
            .map(|(method, path, body)| {
                (*method, path.clone(), body.clone().unwrap_or(Value::Null))
            })
            .collect()
    }

    /// Every text a write put on the fork: titles, bodies, comments and commit messages.
    fn fork_texts(&self) -> Vec<String> {
        let state = self.state.borrow();
        let mut texts = Vec::new();
        for ((repo, _), issue) in &state.issues {
            if repo == FORK {
                texts.push(issue.title.clone());
                texts.push(issue.body.clone());
                texts.extend(issue.comments.iter().cloned());
            }
        }
        for (title, body, _) in state.pulls.values() {
            texts.push(title.clone());
            texts.push(body.clone());
        }
        texts.extend(state.commit_messages.iter().cloned());
        texts
    }

    /// Whether any fork text names the upstream issue `number`, by reference or URL.
    fn mentioned(&self, number: u64) -> bool {
        let reference = format!("{UPSTREAM}#{number}");
        let url = format!("https://github.example/{UPSTREAM}/issues/{number}");
        self.fork_texts()
            .iter()
            .any(|text| names(text, &reference) || names(text, &url))
    }

    fn timeline(&self, number: u64) -> Response {
        let (surface, probe) = {
            let state = self.state.borrow();
            let Some(issue) = state.issues.get(&(UPSTREAM.to_owned(), number)) else {
                return reply(404, json!({"message": "Not Found"}));
            };
            cell_of(&issue.title)
        };
        let now = self.clock.now();
        let start = *self.state.borrow_mut().first_read.get_or_insert(now);
        let mut events = vec![
            json!({"event": "labeled"}),
            json!({"event": "referenced", "commit_id": null}),
        ];
        if self.mentioned(number)
            && (self.policy)(surface, probe).is_some_and(|at| now >= start + at)
        {
            events.push(if surface == Surface::CommitMessage {
                json!({"event": "referenced", "commit_id": "c0ffee"})
            } else {
                json!({"event": "cross-referenced",
                       "source": {"issue": {"repository": {"full_name": FORK}}}})
            });
        }
        reply(200, Value::Array(events))
    }

    fn route(&self, method: Method, path: &str, body: Option<&Value>) -> Response {
        let field = |key: &str| {
            body.and_then(|b| b.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let ["repos", owner, name, rest @ ..] = segments.as_slice() else {
            return reply(404, json!({"message": "Not Found"}));
        };
        let full = format!("{owner}/{name}");
        let mut state = self.state.borrow_mut();
        let next = |state: &mut State| {
            let counter = state.next_number.entry(full.clone()).or_insert(0);
            *counter += 1;
            *counter
        };
        match (method, rest) {
            (Method::Get, []) => match self.repos.get(&full) {
                Some(repo) => reply(200, repo.clone()),
                None => reply(404, json!({"message": "Not Found"})),
            },
            (Method::Post, ["issues"]) => {
                let number = next(&mut state);
                state.issues.insert(
                    (full.clone(), number),
                    Issue {
                        title: field("title"),
                        body: field("body"),
                        open: true,
                        comments: Vec::new(),
                    },
                );
                reply(
                    201,
                    json!({"number": number,
                           "html_url": format!("https://github.example/{full}/issues/{number}")}),
                )
            }
            (Method::Patch, ["issues", number]) => {
                let number: u64 = number.parse().unwrap();
                match state.issues.get_mut(&(full, number)) {
                    Some(issue) => {
                        issue.open = field("state") != "closed";
                        reply(200, json!({}))
                    }
                    None => reply(404, json!({"message": "Not Found"})),
                }
            }
            (Method::Post, ["issues", number, "comments"]) => {
                let number: u64 = number.parse().unwrap();
                let comment = field("body");
                match state.issues.get_mut(&(full, number)) {
                    Some(issue) => {
                        issue.comments.push(comment);
                        reply(201, json!({}))
                    }
                    None => reply(404, json!({"message": "Not Found"})),
                }
            }
            (Method::Get, ["issues", number, timeline]) if timeline.starts_with("timeline?") => {
                assert_eq!(*timeline, "timeline?per_page=100");
                assert_eq!(full, UPSTREAM);
                let number: u64 = number.parse().unwrap();
                drop(state);
                self.timeline(number)
            }
            (Method::Get, ["git", "ref", "heads", branch @ ..]) => {
                match state.refs.get(&branch.join("/")) {
                    Some(sha) => reply(200, json!({"object": {"sha": sha}})),
                    None => reply(404, json!({"message": "Not Found"})),
                }
            }
            (Method::Get, ["git", "commits", sha]) => reply(
                200,
                json!({"sha": sha, "tree": {"sha": format!("tree-of-{sha}")}}),
            ),
            (Method::Post, ["git", "trees"]) => {
                assert!(body.is_some_and(|b| b["base_tree"].is_string()));
                state.next_object += 1;
                reply(201, json!({"sha": format!("tree-{}", state.next_object)}))
            }
            (Method::Post, ["git", "commits"]) => {
                state.commit_messages.push(field("message"));
                state.next_object += 1;
                reply(201, json!({"sha": format!("commit-{}", state.next_object)}))
            }
            (Method::Post, ["git", "refs"]) => {
                let name = field("ref");
                let branch = name.strip_prefix("refs/heads/").unwrap().to_owned();
                state.refs.insert(branch, field("sha"));
                reply(201, json!({}))
            }
            (Method::Delete, ["git", "refs", "heads", branch @ ..]) => {
                match state.refs.remove(&branch.join("/")) {
                    Some(_) => reply(204, Value::Null),
                    None => reply(422, json!({"message": "Reference does not exist"})),
                }
            }
            (Method::Post, ["pulls"]) => {
                let number = next(&mut state);
                assert!(state.refs.contains_key(&field("head")));
                assert_eq!(field("base"), "main");
                state
                    .pulls
                    .insert(number, (field("title"), field("body"), true));
                reply(
                    201,
                    json!({"number": number,
                           "html_url": format!("https://github.example/{full}/pull/{number}")}),
                )
            }
            (Method::Patch, ["pulls", number]) => {
                let number: u64 = number.parse().unwrap();
                match state.pulls.get_mut(&number) {
                    Some(pull) => {
                        pull.2 = field("state") != "closed";
                        reply(200, json!({}))
                    }
                    None => reply(404, json!({"message": "Not Found"})),
                }
            }
            _ => reply(404, json!({"message": "Not Found"})),
        }
    }
}

impl Transport for Fake {
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response, String> {
        {
            let mut state = self.state.borrow_mut();
            state
                .requests
                .push((method, path.to_owned(), body.cloned()));
            if method == Method::Post && state.throttled < self.throttle {
                state.throttled += 1;
                return Ok(Response {
                    status: 403,
                    headers: vec![("retry-after".to_owned(), "7".to_owned())],
                    body: json!({"message": "secondary rate limit"}),
                });
            }
        }
        if path.contains("/timeline") {
            let mut glitches = self.glitches.borrow_mut();
            if !glitches.is_empty() {
                return match glitches.remove(0) {
                    Some(status) => Ok(reply(status, json!({"message": "unavailable"}))),
                    None => Err(format!("GET {path}: connection reset")),
                };
            }
        }
        for (failing, prefix, status) in &self.failures {
            if *failing == method && path.starts_with(prefix.as_str()) {
                return Ok(reply(*status, json!({"message": "refused"})));
            }
        }
        Ok(self.route(method, path, body))
    }
}

/// Whether `text` holds `reference` not followed by another digit.
fn names(text: &str, reference: &str) -> bool {
    text.match_indices(reference).any(|(at, _)| {
        !text[at + reference.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// The surface and probe a target's title names.
fn cell_of(title: &str) -> (Surface, Probe) {
    let (_, cell) = title.split_once(" target: ").unwrap();
    let (surface, probe) = cell.split_once(' ').unwrap();
    (
        *Surface::ALL.iter().find(|s| s.name() == surface).unwrap(),
        *Probe::ALL.iter().find(|p| p.name() == probe).unwrap(),
    )
}

struct Run {
    clock: Rc<FakeClock>,
    fake: Fake,
    _dir: tempfile::TempDir,
    options: Options,
}

impl Run {
    fn new(policy: Policy) -> Self {
        let clock = Rc::new(FakeClock::default());
        let fake = Fake::new(&clock, policy);
        let dir = tempfile::tempdir().unwrap();
        let options = Options {
            api: "https://api.example".into(),
            upstream: UPSTREAM.into(),
            fork: FORK.into(),
            run_tag: TAG.into(),
            wait: 600,
            report: dir.path().join("out/report.json"),
            summary: dir.path().join("summary.md"),
        };
        Run {
            clock,
            fake,
            _dir: dir,
            options,
        }
    }

    fn go(&self) -> Result<Verdict, String> {
        run(&self.options, &self.fake, self.clock.as_ref())
    }

    fn report(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.options.report).unwrap()).unwrap()
    }

    fn summary(&self) -> String {
        std::fs::read_to_string(&self.options.summary).unwrap()
    }
}

fn result_of(report: &Value, surface: Surface, probe: Probe) -> String {
    let entry = report["surfaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["surface"] == surface.name())
        .unwrap();
    let cell = match probe {
        Probe::Control => &entry["control"],
        Probe::Form(form) => entry["cells"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["form"] == form.name())
            .unwrap(),
    };
    cell["result"].as_str().unwrap().to_owned()
}

fn observed(report: &Value, surface: Surface) -> bool {
    report["surfaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["surface"] == surface.name())
        .unwrap()["observed"]
        .as_bool()
        .unwrap()
}

#[test]
fn every_cell_linked_is_conclusive() {
    let run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    assert_eq!(run.go(), Ok(Verdict::Conclusive));
    let report = run.report();
    assert_eq!(report["verdict"], "conclusive");
    for surface in Surface::ALL {
        assert!(observed(&report, surface));
        for probe in Probe::ALL {
            assert_eq!(result_of(&report, surface, probe), "linked");
        }
    }
}

#[test]
fn code_spans_unlinked_raw_linked() {
    let run = Run::new(Box::new(|_, probe| {
        (probe == Probe::Control).then_some(Duration::ZERO)
    }));
    assert_eq!(run.go(), Ok(Verdict::Conclusive));
    let report = run.report();
    for surface in Surface::ALL {
        assert!(observed(&report, surface));
        assert_eq!(result_of(&report, surface, Probe::Control), "linked");
        for form in Form::ALL {
            assert_eq!(
                result_of(&report, surface, Probe::Form(form)),
                "not_linked",
                "{} {}",
                surface.name(),
                form.name()
            );
        }
    }
}

#[test]
fn missing_control_makes_surface_and_run_inconclusive() {
    let run = Run::new(Box::new(|surface, probe| {
        (surface != Surface::PrTitle || probe != Probe::Control).then_some(Duration::ZERO)
    }));
    assert_eq!(run.go(), Ok(Verdict::Inconclusive));
    let report = run.report();
    assert_eq!(report["verdict"], "inconclusive");
    for surface in Surface::ALL {
        assert_eq!(observed(&report, surface), surface != Surface::PrTitle);
    }
    assert_eq!(
        result_of(&report, Surface::PrTitle, Probe::Form(Form::Plain)),
        "linked"
    );
}

#[test]
fn no_events_is_inconclusive() {
    let run = Run::new(Box::new(|_, _| None));
    assert_eq!(run.go(), Ok(Verdict::Inconclusive));
    let report = run.report();
    assert_eq!(report["verdict"], "inconclusive");
    for surface in Surface::ALL {
        assert!(!observed(&report, surface));
        for probe in Probe::ALL {
            assert_eq!(result_of(&report, surface, probe), "not_linked");
        }
    }
    assert!(run.summary().contains("Verdict: **inconclusive**."));
}

#[test]
fn commit_referenced_event_counts_as_linked() {
    let run = Run::new(Box::new(|surface, probe| {
        (surface == Surface::CommitMessage && probe == Probe::Control).then_some(Duration::ZERO)
    }));
    assert_eq!(run.go(), Ok(Verdict::Inconclusive));
    let report = run.report();
    assert!(observed(&report, Surface::CommitMessage));
    assert!(!observed(&report, Surface::IssueBody));
    assert!(linked(&[
        json!({"event": "referenced", "commit_id": "abc"})
    ]));
    assert!(!linked(&[
        json!({"event": "referenced", "commit_id": null}),
        json!({"event": "referenced"}),
        json!({"event": "mentioned"}),
    ]));
}

#[test]
fn report_covers_every_form_on_every_surface() {
    let run = Run::new(Box::new(|_, probe| {
        (probe == Probe::Control).then_some(Duration::ZERO)
    }));
    run.go().unwrap();
    let report = run.report();
    let surfaces = report["surfaces"].as_array().unwrap();
    let names: Vec<&str> = surfaces
        .iter()
        .map(|s| s["surface"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "issue_body",
            "comment",
            "pr_title",
            "pr_body",
            "commit_message"
        ]
    );
    let mut targets = Vec::new();
    for surface in surfaces {
        let forms: Vec<&str> = surface["cells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["form"].as_str().unwrap())
            .collect();
        assert_eq!(
            forms,
            ["plain_span", "url_span", "link_text_span", "task_list_span"]
        );
        targets.extend(
            surface["cells"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["target"].as_u64().unwrap()),
        );
        targets.push(surface["control"]["target"].as_u64().unwrap());
    }
    targets.sort_unstable();
    targets.dedup();
    assert_eq!(targets.len(), 25, "every cell has its own target");

    let summary = run.summary();
    for surface in Surface::ALL {
        assert!(summary.contains(&format!("| {} |", surface.name())));
    }
    for form in Form::ALL {
        assert!(summary.contains(form.name()));
    }

    // Each write holds the exact text of its own target.
    let state = run.fake.state.borrow();
    let target_of = |surface: Surface, probe: Probe| -> u64 {
        let entry = surfaces
            .iter()
            .find(|s| s["surface"] == surface.name())
            .unwrap();
        match probe {
            Probe::Control => entry["control"]["target"].as_u64().unwrap(),
            Probe::Form(form) => entry["cells"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["form"] == form.name())
                .unwrap()["target"]
                .as_u64()
                .unwrap(),
        }
    };
    let expected = |surface: Surface, probe: Probe| {
        let number = target_of(surface, probe);
        let url = format!("https://github.example/{UPSTREAM}/issues/{number}");
        probe_text(probe, UPSTREAM, number, &url, FORK_URL)
    };
    assert_eq!(
        expected(Surface::IssueBody, Probe::Form(Form::LinkText)),
        format!(
            "[`{UPSTREAM}#{}`]({FORK_URL})",
            target_of(Surface::IssueBody, Probe::Form(Form::LinkText))
        )
    );
    for probe in Probe::ALL {
        let issue_body = state
            .issues
            .iter()
            .find(|((repo, _), issue)| {
                repo == FORK
                    && issue.title
                        == format!("xref-verify {TAG} carrier: issue_body {}", probe.name())
            })
            .map(|(_, issue)| issue.body.clone())
            .unwrap();
        assert!(
            issue_body.contains(&format!("\n{}\n", expected(Surface::IssueBody, probe))),
            "issue body {}: {issue_body}",
            probe.name()
        );

        let comment_text = format!("\n{}\n", expected(Surface::Comment, probe));
        let carrier = state
            .issues
            .iter()
            .find(|((repo, _), issue)| {
                repo == FORK && issue.title == format!("xref-verify {TAG} carrier: comment")
            })
            .map(|(_, issue)| issue)
            .unwrap();
        assert_eq!(
            carrier
                .comments
                .iter()
                .filter(|c| c.contains(&comment_text))
                .count(),
            1,
            "comment {}",
            probe.name()
        );

        let title = expected(Surface::PrTitle, probe);
        let body = format!("\n{}\n", expected(Surface::PrBody, probe));
        assert!(
            state
                .pulls
                .values()
                .any(|(t, b, _)| *t == title && b.contains(&body)),
            "pull request {}",
            probe.name()
        );

        let message = format!("\n\n{}\n", expected(Surface::CommitMessage, probe));
        assert!(
            state
                .commit_messages
                .iter()
                .any(|m| m.ends_with(&message) && m.starts_with("xref-verify ")),
            "commit {}",
            probe.name()
        );
    }
    assert_eq!(state.pulls.len(), 5);
    assert_eq!(state.commit_messages.len(), 10);
    assert_eq!(
        expected(Surface::PrTitle, Probe::Form(Form::TaskList)),
        format!(
            "- [ ] `{UPSTREAM}#{}`",
            target_of(Surface::PrTitle, Probe::Form(Form::TaskList))
        )
    );
}

#[test]
fn poll_stops_at_deadline_and_when_all_linked() {
    // Every event appears at 40 s: the poll reads at 0, 15, 30 and 45 s, then stops.
    let run = Run::new(Box::new(|_, _| Some(Duration::from_secs(40))));
    assert_eq!(run.go(), Ok(Verdict::Conclusive));
    let sleeps = run.clock.sleeps.borrow().clone();
    let polls: Vec<Duration> = sleeps
        .iter()
        .copied()
        .filter(|d| *d == POLL_INTERVAL)
        .collect();
    assert_eq!(polls.len(), 3, "linked at the fourth read");

    // Nothing ever appears: the poll sleeps up to the deadline and no further.
    let mut run = Run::new(Box::new(|_, _| None));
    run.options.wait = 100;
    assert_eq!(run.go(), Ok(Verdict::Inconclusive));
    let sleeps = run.clock.sleeps.borrow().clone();
    let poll_sleeps: Vec<Duration> = sleeps
        .iter()
        .copied()
        .filter(|d| *d > github::WRITE_GAP)
        .collect();
    assert_eq!(
        poll_sleeps.iter().sum::<Duration>(),
        Duration::from_secs(100)
    );
    assert_eq!(poll_sleeps.last(), Some(&Duration::from_secs(10)));
    let timeline_reads = run
        .fake
        .state
        .borrow()
        .requests
        .iter()
        .filter(|(_, path, _)| path.contains("/timeline"))
        .count();
    assert_eq!(timeline_reads, 25 * 8, "reads at 0, 15, …, 90 and 100 s");
}

#[test]
fn cleanup_closes_and_deletes_everything_created() {
    let run = Run::new(Box::new(|_, probe| {
        (probe == Probe::Control).then_some(Duration::ZERO)
    }));
    run.go().unwrap();
    let state = run.fake.state.borrow();
    let upstream = state.issues.keys().filter(|(r, _)| r == UPSTREAM).count();
    let fork = state.issues.keys().filter(|(r, _)| r == FORK).count();
    assert_eq!(upstream, 25);
    assert_eq!(fork, 6);
    assert!(state.issues.values().all(|issue| !issue.open));
    assert!(state.pulls.values().all(|(_, _, open)| !open));
    let branches: Vec<&String> = state.refs.keys().collect();
    assert_eq!(branches, [&"main".to_owned()]);
    let deletes = run
        .fake
        .writes()
        .iter()
        .filter(|(method, _, _)| *method == Method::Delete)
        .count();
    assert_eq!(deletes, 6);
    assert_eq!(run.report()["cleanup_failures"], json!([]));
}

#[test]
fn cleanup_runs_after_an_error() {
    let mut run = Run::new(Box::new(|_, _| None));
    run.fake
        .failures
        .push((Method::Post, format!("/repos/{FORK}/pulls"), 422));
    let error = run.go().unwrap_err();
    assert!(error.contains("pulls"), "{error}");
    let state = run.fake.state.borrow();
    assert!(state.issues.values().all(|issue| !issue.open));
    assert_eq!(state.refs.len(), 1, "the created branch is deleted");
    assert!(!run.options.report.exists());
}

#[test]
fn cleanup_failure_is_reported() {
    let mut run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    run.fake.failures.push((
        Method::Delete,
        format!("/repos/{FORK}/git/refs/heads/xref-verify/{TAG}/commits"),
        422,
    ));
    assert_eq!(run.go(), Ok(Verdict::Conclusive));
    let failures = run.report()["cleanup_failures"].clone();
    let failures = failures.as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert!(failures[0].as_str().unwrap().contains("commits"));
    assert!(run.summary().contains("Cleanup failures:"));
    assert!(run.fake.state.borrow().issues.values().all(|i| !i.open));
}

#[test]
fn precondition_failure_writes_nothing() {
    let cases: [(&str, Value); 4] = [
        (
            "fork without issues",
            repo(FORK, false, true, false, Some(UPSTREAM)),
        ),
        (
            "wrong parent",
            repo(FORK, false, true, true, Some("other/scratch")),
        ),
        ("not a fork", repo(FORK, false, false, true, None)),
        ("private fork", repo(FORK, true, true, true, Some(UPSTREAM))),
    ];
    for (case, fork) in cases {
        let mut run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
        run.fake.repos.insert(FORK.to_owned(), fork);
        assert!(run.go().is_err(), "{case}");
        assert!(run.fake.writes().is_empty(), "{case}");
    }
    let mut run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    run.fake
        .repos
        .insert(UPSTREAM.to_owned(), repo(UPSTREAM, true, false, true, None));
    let error = run.go().unwrap_err();
    assert!(error.contains("public"), "{error}");
    assert!(run.fake.writes().is_empty());
    assert!(!run.options.report.exists());
}

#[test]
fn secondary_limit_retries_bounded() {
    // Two refusals, then success: the run goes on.
    let mut run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    run.fake.throttle = 2;
    assert_eq!(run.go(), Ok(Verdict::Conclusive));
    let waits = run
        .clock
        .sleeps
        .borrow()
        .iter()
        .filter(|d| **d == Duration::from_secs(7))
        .count();
    assert_eq!(waits, 2);

    // Refused every time: three retries, then the run fails without writing anything.
    let mut run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    run.fake.throttle = usize::MAX;
    let error = run.go().unwrap_err();
    assert!(error.contains("rate-limited"), "{error}");
    let posts = run
        .fake
        .state
        .borrow()
        .requests
        .iter()
        .filter(|(method, _, _)| *method == Method::Post)
        .count();
    assert_eq!(posts, 1 + github::RETRIES);
}

#[test]
fn writes_are_paced() {
    let run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    run.go().unwrap();
    let gaps = run
        .clock
        .sleeps
        .borrow()
        .iter()
        .filter(|d| **d == github::WRITE_GAP)
        .count();
    let writes = run.fake.writes();
    assert!(writes.iter().any(|(method, _, _)| *method == Method::Patch));
    assert!(
        writes
            .iter()
            .any(|(method, _, _)| *method == Method::Delete)
    );
    // Every write after the first, cleanup's closes and deletes included, waits its gap: the
    // poll ends at once, so no other sleep separates them.
    assert_eq!(gaps, writes.len() - 1);
}

#[test]
fn transient_read_failures_retry_bounded() {
    // Three failed reads of one timeline, then success: the run reaches its report.
    let run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    *run.fake.glitches.borrow_mut() = vec![Some(502), None, Some(503)];
    assert_eq!(run.go(), Ok(Verdict::Conclusive));
    let waits = run
        .clock
        .sleeps
        .borrow()
        .iter()
        .filter(|d| **d == github::TRANSIENT_WAIT)
        .count();
    assert_eq!(waits, 3);
    assert_eq!(run.report()["verdict"], "conclusive");

    // Four in a row: the retries run out and the run fails, after cleanup.
    let run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    *run.fake.glitches.borrow_mut() = vec![Some(502), None, Some(502), None];
    let error = run.go().unwrap_err();
    assert!(error.contains("after 3 retries"), "{error}");
    assert!(run.fake.state.borrow().issues.values().all(|i| !i.open));

    // A write is never retried on a 5xx.
    let mut run = Run::new(Box::new(|_, _| Some(Duration::ZERO)));
    run.fake
        .failures
        .push((Method::Post, format!("/repos/{UPSTREAM}/issues"), 502));
    assert!(run.go().is_err());
    let posts = run
        .fake
        .writes()
        .iter()
        .filter(|(method, _, _)| *method == Method::Post)
        .count();
    assert_eq!(posts, 1);
}

#[test]
fn token_comes_only_from_its_own_variable() {
    let others = |name: &str| {
        ["GH_TOKEN", "GITHUB_TOKEN", "MSW_TOKEN"]
            .contains(&name)
            .then(|| "other".to_owned())
    };
    assert!(token(&others).is_err());
    let empty = |name: &str| (name == TOKEN_VARIABLE).then(String::new);
    assert!(token(&empty).is_err());
    let own = |name: &str| (name == TOKEN_VARIABLE).then(|| "scoped".to_owned());
    assert_eq!(token(&own), Ok("scoped".to_owned()));
}

#[test]
fn json_and_summary_shapes() {
    let run = Run::new(Box::new(|surface, probe| {
        (probe == Probe::Control || surface == Surface::Comment).then_some(Duration::ZERO)
    }));
    assert!(!run.options.report.parent().unwrap().exists());
    std::fs::write(&run.options.summary, "earlier\n").unwrap();
    run.go().unwrap();
    assert!(run.options.report.parent().unwrap().is_dir());

    let text = std::fs::read_to_string(&run.options.report).unwrap();
    let keys = [
        "\"upstream\"",
        "\"fork\"",
        "\"run_tag\"",
        "\"verdict\"",
        "\"surfaces\"",
        "\"cleanup_failures\"",
    ];
    let at: Vec<usize> = keys.iter().map(|k| text.find(k).unwrap()).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "keys in order");
    let report = run.report();
    assert_eq!(report["upstream"], UPSTREAM);
    assert_eq!(report["fork"], FORK);
    assert_eq!(report["run_tag"], TAG);
    assert_eq!(report["verdict"], "conclusive");
    let comment = &report["surfaces"][1];
    assert_eq!(comment["surface"], "comment");
    assert_eq!(comment["observed"], true);
    assert_eq!(comment["control"]["result"], "linked");
    assert!(comment["control"]["target"].is_u64());
    assert_eq!(comment["cells"][0]["form"], "plain_span");
    assert_eq!(comment["cells"][0]["result"], "linked");
    assert!(comment["cells"][0]["target"].is_u64());
    assert_eq!(report["surfaces"][0]["cells"][2]["result"], "not_linked");
    assert_eq!(report["cleanup_failures"], json!([]));

    let summary = run.summary();
    assert!(summary.starts_with("earlier\n## xref-verify 42-1\n"));
    assert!(summary.contains(
        "| Surface | plain_span | url_span | link_text_span | task_list_span | control | observed |\n\
         | --- | --- | --- | --- | --- | --- | --- |\n"
    ));
    assert!(summary.contains("| comment | linked | linked | linked | linked | linked | yes |\n"));
    assert!(summary.contains(
        "| issue_body | not linked | not linked | not linked | not linked | linked | yes |\n"
    ));
    assert!(summary.contains("Verdict: **conclusive**."));
}
