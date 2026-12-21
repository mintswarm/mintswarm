//! The landing facts on in-memory pages and rounds: one or more tests per `assemble` case class of
//! `facts-selftest.py` (`assemble_tests`, `runner_state_tests`, `review_requests_tests` and the
//! short rounds), the edge cases of the review frontmatter's `findings`, of a kept address
//! document and of a merge triage kept as a review round, the argument rules and the
//! listing rule. The pages are the saved fixtures under `tests/fixtures/landing_facts/responses/`,
//! which `test_fixtures::LANDING_PAGES` exports to other crates; the rounds are built here.

use std::collections::BTreeMap;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{
    Band, BaseRef, Check, CheckSource, FactsRecord, GateVerdict, Json, ReviewVerdict, RuleResult,
    Steer, SteerKind, SteerVia, Verdict,
};
use mintswarm_domain::tracker::Login;
use mintswarm_rules::binding::digest;
use mintswarm_rules::json;
use mintswarm_rules::landing_facts::{
    Args, Entry, Inputs, KeptRounds, PERMISSIONS, Refusal, Responses, RoundEntry, assemble,
    facts_text, summary,
};
use mintswarm_rules::landing_floor::{self, Bundle, Item};
use serde_json::{Value, json};

/// The saved pages, the same files `test_fixtures::LANDING_PAGES` exports.
const PAGES: &[(&str, &str)] = &[
    (
        "request.json",
        include_str!("fixtures/landing_facts/responses/request.json"),
    ),
    (
        "pull.1.json",
        include_str!("fixtures/landing_facts/responses/pull.1.json"),
    ),
    (
        "check-runs.1.json",
        include_str!("fixtures/landing_facts/responses/check-runs.1.json"),
    ),
    (
        "status.1.json",
        include_str!("fixtures/landing_facts/responses/status.1.json"),
    ),
    (
        "pr-comments.1.json",
        include_str!("fixtures/landing_facts/responses/pr-comments.1.json"),
    ),
    (
        "reviews.1.json",
        include_str!("fixtures/landing_facts/responses/reviews.1.json"),
    ),
    (
        "review-comments.1.json",
        include_str!("fixtures/landing_facts/responses/review-comments.1.json"),
    ),
    (
        "issue-comments.1.json",
        include_str!("fixtures/landing_facts/responses/issue-comments.1.json"),
    ),
    (
        "issue-comments.2.json",
        include_str!("fixtures/landing_facts/responses/issue-comments.2.json"),
    ),
];

/// The head the pages name.
const HEAD: &str = "1111111111111111111111111111111111111111";
const BASE: &str = "2222222222222222222222222222222222222222";
const KEEPER: &str = "acme-keeper[bot]";
/// The keeper App's slug, as `tracker.actions.merge.apps` lists it.
const KEEPER_APP: &str = "acme-keeper";
/// The keeper check `tracker.actions.merge.required_checks` lists.
const REQUIRED: &str = "mintswarm/cla";
const APPROVED_AT: &str = "2026-11-22T12:00:00Z";
const APPROVAL_URL: &str = "https://github.com/mintswarm/mintswarm/pull/52#issuecomment-9001";
const ROUNDS: &str = "/state/rounds";
const PULL_URL: &str = "https://github.com/mintswarm/mintswarm/pull/52";
const ISSUE_URL: &str = "https://github.com/mintswarm/mintswarm/issues/47";

// --- builders ------------------------------------------------------------------------------------

fn responses() -> Responses {
    Responses {
        dir: "responses".to_owned(),
        entries: PAGES
            .iter()
            .map(|(name, text)| ((*name).to_owned(), Entry::Bytes(text.as_bytes().to_vec())))
            .collect(),
    }
}

/// The pages with `name` replaced by `value`, written compact.
fn with_page(name: &str, value: &Value) -> Responses {
    let mut pages = responses();
    pages.entries.insert(
        name.to_owned(),
        Entry::Bytes(serde_json::to_vec(value).expect("a JSON value serialises")),
    );
    pages
}

/// A page of the fixtures, parsed.
fn page(name: &str) -> Value {
    let text = PAGES
        .iter()
        .find(|(n, _)| *n == name)
        .expect("a saved page")
        .1;
    serde_json::from_str(text).expect("a saved page is JSON")
}

/// The arguments `facts-selftest.py`'s `assemble()` gives, with `replace` applied (a `None`
/// value leaves the option out) and `extra` appended.
fn argv(replace: &[(&str, Option<&str>)], extra: &[&str]) -> Vec<String> {
    let mut args: Vec<(&str, Option<&str>)> = vec![
        ("--responses", Some("responses")),
        ("--pr", Some("52")),
        ("--issue", Some("47")),
        ("--head", Some("HEAD")),
        ("--base", Some("HEAD~1")),
        ("--approver", Some("zmij")),
        ("--approved-at", Some(APPROVED_AT)),
        ("--approval-url", Some(APPROVAL_URL)),
        ("--rounds", Some(ROUNDS)),
    ];
    for (name, value) in replace {
        match args.iter_mut().find(|(n, _)| n == name) {
            Some(entry) => entry.1 = *value,
            None => args.push((name, *value)),
        }
    }
    let mut out = Vec::new();
    for (name, value) in args {
        if let Some(value) = value {
            out.push(name.to_owned());
            out.push(value.to_owned());
        }
    }
    out.extend(extra.iter().map(|s| (*s).to_owned()));
    out
}

fn args(replace: &[(&str, Option<&str>)], extra: &[&str]) -> Result<Args, String> {
    Args::parse(&argv(replace, extra)).map_err(|e| e.message().to_owned())
}

/// A report as `facts-selftest.py`'s `ctrf()` writes it.
fn ctrf(statuses: &[(&str, &str)]) -> Vec<u8> {
    let tests: Vec<Value> = statuses
        .iter()
        .map(|(name, status)| {
            let mut test = json!({"name": name, "status": status, "duration": 5});
            if *status == "failed" {
                test["message"] = json!("exit code 1");
            }
            test
        })
        .collect();
    let passed = statuses.iter().filter(|(_, s)| *s == "passed").count();
    let skipped = statuses.iter().filter(|(_, s)| *s == "skipped").count();
    let report = json!({
        "reportFormat": "CTRF",
        "specVersion": "0.3.0",
        "results": {
            "tool": {"name": "mintswarm-gates"},
            "summary": {
                "tests": tests.len(),
                "passed": passed,
                "failed": tests.len() - passed - skipped,
                "skipped": skipped,
                "pending": 0,
                "other": 0,
            },
            "tests": tests,
        },
    });
    serde_json::to_vec_pretty(&report).expect("a report serialises")
}

/// A gates input as `facts-selftest.py`'s `gates_input_text()` writes it.
fn gates_input(names: &[&str]) -> Vec<u8> {
    let gates: Vec<Value> = names
        .iter()
        .map(|name| json!({"name": name, "command": "true"}))
        .collect();
    (json!({ "gates": gates }).to_string() + "\n").into_bytes()
}

/// A round's `round.json` as `keep-round` writes it, over `files` sorted by name.
fn round_json(kind: &str, number: u32, head: &str, files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut listed: Vec<Value> = files
        .iter()
        .map(|(name, bytes)| json!({"name": name, "sha256": digest(bytes)}))
        .collect();
    listed.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let text = format!(
        "{{\"tool\": \"mintswarm-keep-round\", \"version\": 2, \"kind\": \"{kind}\", \"round\": \
         {number}, \"head\": \"{head}\", \"kept_at\": \"2026-11-22T13:00:00Z\", \"files\": {}}}\n",
        serde_json::to_string(&listed).expect("the files serialise")
    );
    text.into_bytes()
}

/// A kept round's directory entry, `round.json` included.
fn kept(kind: &str, number: u32, head: &str, files: &[(&str, Vec<u8>)]) -> (String, RoundEntry) {
    let mut entries: BTreeMap<String, Entry> = files
        .iter()
        .map(|(name, bytes)| ((*name).to_owned(), Entry::Bytes(bytes.clone())))
        .collect();
    entries.insert(
        "round.json".to_owned(),
        Entry::Bytes(round_json(kind, number, head, files)),
    );
    (format!("{kind}-{number}"), RoundEntry::Dir(entries))
}

const TWO: [&str; 2] = ["whitespace", "agents-drift"];
const GATE_ROUNDS: [[(&str, &str); 2]; 3] = [
    [("whitespace", "failed"), ("agents-drift", "passed")],
    [("whitespace", "passed"), ("agents-drift", "failed")],
    [("whitespace", "passed"), ("agents-drift", "passed")],
];

const REVIEW_1: &str = "---
status: complete
artefact: review
reason: \"\"
findings:
  - { id: F1, severity: major, location: \"a.py:1\", claim: \"a claim: with a colon\", evidence: A test., suggested_fix: Fix it. }
  - { id: F2, severity: minor, location: b.py, claim: Stale., evidence: The text., suggested_fix: Update it. }
  - { id: F3, severity: \"minor\", location: c.py, claim: Stale., evidence: The text., suggested_fix: Update it. }
  - { id: F4, severity: nit, location: d.py, claim: A typo., evidence: The word., suggested_fix: Spell it. }
---
# Review round 1: Keep rounds

Changes required: 1 major, 2 minor, 1 nit.

## Findings

### F1

The claim needs a longer note.

A quoted template is not the verdict:

```markdown
## Verdict
pass
```

## Verdict

changes_required
";

const ADDRESS_1: &str = "---
status: complete
artefact: address
reason: \"\"
responses:
  - { finding: F1, response: fixed, commit: abc1234, detail: Fixed. }
  - { finding: F2, response: fixed, detail: Fixed. }
  - { finding: F3, response: disputed, detail: It holds. }
  - { finding: F4, response: left, detail: Below the setting. }
---
# Address round 1: Keep rounds

2 fixed, 1 disputed, 1 left.
";

const REVIEW_2: &str = "---
status: complete
artefact: review
reason: \"\"
findings: []
---
# Review round 2: Keep rounds

Pass, no findings.

## Verdict
pass
";

fn gate(
    number: u32,
    head: &str,
    statuses: &[(&str, &str)],
    names: &[&str],
) -> (String, RoundEntry) {
    kept(
        "gates",
        number,
        head,
        &[
            ("gates.ctrf.json", ctrf(statuses)),
            ("gates.input.json", gates_input(names)),
            ("gates.md", b"# Gates\n".to_vec()),
        ],
    )
}

fn review(number: u32, head: &str, text: &str) -> (String, RoundEntry) {
    kept(
        "review",
        number,
        head,
        &[("review.md", text.as_bytes().to_vec())],
    )
}

/// The kept rounds of `facts-selftest.py`'s baseline: three gate rounds and two review rounds.
fn baseline_rounds() -> KeptRounds {
    let mut entries: BTreeMap<String, RoundEntry> = GATE_ROUNDS
        .iter()
        .zip(1..)
        .map(|(statuses, number)| gate(number, HEAD, statuses, &TWO))
        .collect();
    entries.extend([
        kept(
            "review",
            1,
            HEAD,
            &[
                ("address.md", ADDRESS_1.as_bytes().to_vec()),
                ("review.md", REVIEW_1.as_bytes().to_vec()),
            ],
        ),
        review(2, HEAD, REVIEW_2),
    ]);
    KeptRounds {
        dir: ROUNDS.to_owned(),
        entries,
    }
}

fn only(entries: Vec<(String, RoundEntry)>) -> KeptRounds {
    KeptRounds {
        dir: ROUNDS.to_owned(),
        entries: entries.into_iter().collect(),
    }
}

/// What [`assemble`] reads, each part replaceable.
struct Case {
    args: Args,
    head: &'static str,
    responses: Responses,
    rounds: KeptRounds,
    decision: Option<Vec<u8>>,
    kickoff_floor: Option<Vec<u8>>,
    assessment: Option<Vec<u8>>,
    keeper: Option<&'static str>,
    keeper_apps: Vec<String>,
    required_checks: Vec<String>,
    trusted_authors: Vec<Login>,
}

impl Case {
    fn new() -> Case {
        Case {
            args: args(&[], &[]).expect("the baseline arguments parse"),
            head: HEAD,
            responses: responses(),
            rounds: baseline_rounds(),
            decision: None,
            kickoff_floor: None,
            assessment: None,
            keeper: Some(KEEPER),
            keeper_apps: vec![KEEPER_APP.to_owned()],
            required_checks: vec![REQUIRED.to_owned()],
            trusted_authors: Vec::new(),
        }
    }

    fn run(&self) -> Result<FactsRecord, Refusal> {
        assemble(&Inputs {
            args: &self.args,
            head: self.head,
            base: BASE,
            responses: &self.responses,
            rounds: &self.rounds,
            decision: self.decision.as_deref(),
            kickoff_floor: self.kickoff_floor.as_deref(),
            assessment: self.assessment.as_deref(),
            keeper: self.keeper,
            keeper_apps: &self.keeper_apps,
            required_checks: &self.required_checks,
            trusted_authors: &self.trusted_authors,
        })
    }

    #[track_caller]
    fn facts(&self) -> FactsRecord {
        match self.run() {
            Ok(facts) => facts,
            Err(refusal) => panic!("expected facts, got {refusal:?}"),
        }
    }

    /// The refusal's message, which must contain `fragment`.
    #[track_caller]
    fn refused(&self, fragment: &str) -> String {
        match self.run() {
            Err(Refusal::Unusable(unusable)) => {
                let message = unusable.message().to_owned();
                assert!(message.contains(fragment), "{message:?} lacks {fragment:?}");
                message
            }
            other => panic!("expected unusable input, got {other:?}"),
        }
    }
}

fn steer(
    kind: SteerKind,
    author: &str,
    time: &str,
    url: String,
    via: SteerVia,
    edited_at: Option<&str>,
) -> Steer {
    Steer {
        kind,
        author: author.to_owned(),
        time: format!("2026-11-22T{time}Z"),
        edited_at: edited_at.map(|t| format!("2026-11-22T{t}Z")),
        url,
        via,
        body: None,
        trusted: false,
        path: None,
        line: None,
        diff_hunk: None,
        state: None,
    }
}

/// `steers` without their text, trust and place, which the tests on those check.
fn bare(steers: Vec<Steer>) -> Vec<Steer> {
    steers
        .into_iter()
        .map(|s| Steer {
            body: None,
            trusted: false,
            path: None,
            line: None,
            diff_hunk: None,
            state: None,
            ..s
        })
        .collect()
}

/// `facts-selftest.py`'s `EXPECTED_STEERS`.
fn expected_steers() -> Vec<Steer> {
    use SteerKind::{IssueComment, PrComment, Review, ReviewComment};
    use SteerVia::{Account, Marker};
    vec![
        steer(
            IssueComment,
            "erin",
            "11:30:00",
            format!("{ISSUE_URL}#issuecomment-1203"),
            Account,
            Some("12:50:00"),
        ),
        steer(
            IssueComment,
            KEEPER,
            "12:10:00",
            format!("{ISSUE_URL}#issuecomment-1101"),
            Marker,
            None,
        ),
        steer(
            PrComment,
            "alice",
            "12:20:00",
            format!("{PULL_URL}#issuecomment-2001"),
            Account,
            Some("12:25:00"),
        ),
        steer(
            PrComment,
            KEEPER,
            "12:40:00",
            format!("{PULL_URL}#issuecomment-2003"),
            Marker,
            None,
        ),
        steer(
            IssueComment,
            KEEPER,
            "13:00:00",
            format!("{ISSUE_URL}#issuecomment-1202"),
            Marker,
            None,
        ),
        steer(
            Review,
            "bob",
            "14:00:00",
            format!("{PULL_URL}#pullrequestreview-3001"),
            Account,
            None,
        ),
        steer(
            ReviewComment,
            "dave",
            "15:00:00",
            format!("{PULL_URL}#discussion_r4001"),
            Account,
            None,
        ),
        steer(
            ReviewComment,
            "ghost",
            "15:30:00",
            format!("{PULL_URL}#discussion_r4002"),
            Account,
            None,
        ),
        steer(
            ReviewComment,
            "frank",
            "15:50:00",
            format!("{PULL_URL}#discussion_r9001"),
            Account,
            None,
        ),
    ]
}

fn check(name: &str, conclusion: Option<&str>, source: CheckSource, app: Option<&str>) -> Check {
    Check {
        name: name.to_owned(),
        conclusion: conclusion.map(str::to_owned),
        source,
        app: app.map(str::to_owned),
    }
}

// --- basics --------------------------------------------------------------------------------------

#[test]
fn facts_keys_are_in_the_records_order() {
    let text = facts_text(&Case::new().facts()).unwrap();
    let Json::Object(entries) = json::read(&text).unwrap() else {
        panic!("the facts are an object");
    };
    let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "tool",
            "version",
            "pr",
            "issue",
            "head",
            "base",
            "fetched_at",
            "checks",
            "gate_rounds",
            "review_rounds",
            "steers",
            "review_requests",
            "approval"
        ]
    );
    assert!(text.ends_with("}\n") && text.starts_with("{\n  \"tool\""));
    let back: FactsRecord = serde_json::from_str(&text).unwrap();
    assert_eq!(back, Case::new().facts());
}

#[test]
fn facts_name_the_tool_version_pr_and_issue() {
    let facts = Case::new().facts();
    assert_eq!(
        (
            facts.tool.as_str(),
            facts.version,
            facts.pr.0,
            facts.issue.0
        ),
        ("mintswarm-landing-facts", 3, 52, 47)
    );
}

#[test]
fn facts_hold_the_resolved_head_and_base() {
    let facts = Case::new().facts();
    assert_eq!((facts.head.0.as_str(), facts.base.0.as_str()), (HEAD, BASE));
}

#[test]
fn fetched_at_is_the_requests() {
    assert_eq!(Case::new().facts().fetched_at, "2026-11-22T16:00:00Z");
}

#[test]
fn summary_counts_each_part() {
    let facts = Case::new().facts();
    assert_eq!(
        summary(&facts, "facts.json"),
        "facts: 4 checks, 3 gate rounds, 2 review rounds, 9 steers, 0 pending review requests \
         in facts.json"
    );
}

// --- checks --------------------------------------------------------------------------------------

#[test]
fn checks_are_the_latest_run_per_app_and_name_and_the_statuses_sorted() {
    assert_eq!(
        Case::new().facts().checks,
        [
            check("build", Some("success"), CheckSource::CheckRun, Some("ci")),
            check(
                "build",
                Some("failure"),
                CheckSource::CheckRun,
                Some("other-ci")
            ),
            check("lint", None, CheckSource::CheckRun, Some("ci")),
            check("ci/legacy", Some("success"), CheckSource::Status, None),
        ]
    );
}

#[test]
fn no_checks_give_an_empty_list() {
    let mut case = Case::new();
    case.responses = with_page(
        "check-runs.1.json",
        &json!({"total_count": 0, "check_runs": []}),
    );
    case.responses.entries.insert(
        "status.1.json".to_owned(),
        Entry::Bytes(br#"{"state":"pending","total_count":0,"statuses":[]}"#.to_vec()),
    );
    assert_eq!(case.facts().checks, []);
}

#[test]
fn a_check_run_without_an_integer_id_is_refused() {
    let mut runs = page("check-runs.1.json");
    runs["check_runs"][0]["id"] = json!(true);
    let mut case = Case::new();
    case.responses = with_page("check-runs.1.json", &runs);
    case.refused("has no integer id");
}

/// The saved check runs with `extra` appended, each `(id, name, conclusion, app slug)`.
fn with_runs(extra: &[(u64, &str, &str, &str)]) -> Responses {
    let mut runs = page("check-runs.1.json");
    let list = runs["check_runs"]
        .as_array_mut()
        .expect("the saved check runs are a list");
    for (index, (id, name, conclusion, slug)) in extra.iter().enumerate() {
        list.push(json!({
            "id": id,
            "name": name,
            "status": "completed",
            "conclusion": conclusion,
            "app": {"id": 100 + index, "slug": slug},
        }));
    }
    runs["total_count"] = json!(list.len());
    with_page("check-runs.1.json", &runs)
}

/// The landing floor's `checks` result on `facts`, read as the floor reads the facts file.
fn checks_rule(facts: &FactsRecord) -> RuleResult {
    let text = facts_text(facts).expect("the facts serialise");
    let read = landing_floor::facts::read(
        text.as_bytes(),
        &RevId(BASE.to_owned()),
        &RevId(HEAD.to_owned()),
    )
    .expect("the floor reads the facts");
    let bundle = Bundle {
        config: Item::new(".mintswarm/config.yaml", Vec::new()),
        plan: Item::new("plan.md", Vec::new()),
        facts: Item::new("facts.json", text.into_bytes()),
        components: Vec::new(),
        base: BaseRef {
            reference: "master".into(),
            commit: RevId(BASE.into()),
        },
        head: BaseRef {
            reference: "HEAD".into(),
            commit: RevId(HEAD.into()),
        },
        merge_base: RevId(BASE.into()),
        diff: Vec::new(),
        added: Vec::new(),
        probes: BTreeMap::new(),
        contents: BTreeMap::new(),
        base_root: Vec::new(),
        base_github: BTreeMap::new(),
    };
    landing_floor::rules::facts(&read, &bundle)
        .into_iter()
        .find(|result| result.rule == "checks")
        .expect("the checks rule is evaluated")
}

/// The baseline checks: the saved pages' runs and status.
fn baseline_checks() -> Vec<Check> {
    Case::new().facts().checks
}

#[test]
fn keeper_runs_outside_the_required_list_are_left_out() {
    let mut case = Case::new();
    case.responses = with_runs(&[
        (20, "mintswarm/landing", "action_required", KEEPER_APP),
        (21, "mintswarm/review", "failure", KEEPER_APP),
    ]);
    let facts = case.facts();
    assert_eq!(facts.checks, baseline_checks());
    let rule = checks_rule(&facts);
    assert!(
        rule.reasons
            .iter()
            .all(|reason| !reason.contains("mintswarm/landing")
                && !reason.contains("mintswarm/review")),
        "{:?}",
        rule.reasons
    );
}

#[test]
fn a_listed_keeper_run_stays_and_the_checks_rule_fires() {
    let mut case = Case::new();
    case.responses = with_runs(&[(20, REQUIRED, "action_required", KEEPER_APP)]);
    let facts = case.facts();
    assert!(facts.checks.contains(&check(
        REQUIRED,
        Some("action_required"),
        CheckSource::CheckRun,
        Some(KEEPER_APP)
    )));
    let rule = checks_rule(&facts);
    assert_eq!(rule.result, Verdict::Hit);
    assert!(
        rule.reasons.iter().any(|reason| reason.contains(REQUIRED)),
        "{:?}",
        rule.reasons
    );
}

#[test]
fn runs_by_other_apps_stay_whatever_their_name() {
    let mut case = Case::new();
    case.responses = with_runs(&[(20, "mintswarm/landing", "action_required", "ci")]);
    case.responses.entries.insert(
        "status.1.json".to_owned(),
        Entry::Bytes(
            br#"{"state":"failure","total_count":1,"statuses":[{"context":"mintswarm/review","state":"failure"}]}"#
                .to_vec(),
        ),
    );
    let checks = case.facts().checks;
    assert!(checks.contains(&check(
        "mintswarm/landing",
        Some("action_required"),
        CheckSource::CheckRun,
        Some("ci")
    )));
    assert!(checks.contains(&check(
        "mintswarm/review",
        Some("failure"),
        CheckSource::Status,
        None
    )));

    let mut case = Case::new();
    case.keeper_apps = Vec::new();
    case.responses = with_runs(&[(20, "mintswarm/landing", "action_required", KEEPER_APP)]);
    assert!(case.facts().checks.contains(&check(
        "mintswarm/landing",
        Some("action_required"),
        CheckSource::CheckRun,
        Some(KEEPER_APP)
    )));
}

// --- rounds --------------------------------------------------------------------------------------

#[test]
fn three_gate_rounds_with_their_verdicts_failed_tests_and_reasons() {
    let facts = Case::new().facts();
    let got: Vec<_> = facts
        .gate_rounds
        .iter()
        .map(|g| {
            (
                g.round,
                g.commit.0.as_str(),
                g.current,
                g.verdict,
                g.failed_tests.clone(),
                g.reason.clone(),
            )
        })
        .collect();
    let failed = |name: &str| vec![Some(name.to_owned())];
    let reason = Some("summary.passed is 1 of 2".to_owned());
    assert_eq!(
        got,
        [
            (
                1,
                HEAD,
                true,
                GateVerdict::Failed,
                failed("whitespace"),
                reason.clone()
            ),
            (
                2,
                HEAD,
                true,
                GateVerdict::Failed,
                failed("agents-drift"),
                reason
            ),
            (3, HEAD, true, GateVerdict::Passed, vec![], None),
        ]
    );
    let names: Vec<&str> = facts.gate_rounds[0]
        .files
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(names, ["gates.ctrf.json", "gates.input.json", "gates.md"]);
    assert_eq!(
        facts.gate_rounds[0].files[0].sha256,
        digest(&ctrf(&GATE_ROUNDS[0]))
    );
}

#[test]
fn two_review_rounds_with_their_verdicts_and_counts() {
    let facts = Case::new().facts();
    let got: Vec<_> = facts
        .review_rounds
        .iter()
        .map(|r| {
            let f = r.findings;
            (
                r.round,
                r.current,
                r.verdict,
                [f.blocker, f.major, f.minor, f.nit],
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (1, true, ReviewVerdict::ChangesRequired, [0, 1, 2, 1]),
            (2, true, ReviewVerdict::Pass, [0, 0, 0, 0]),
        ]
    );
    let names: Vec<&str> = facts.review_rounds[0]
        .files
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(names, ["address.md", "review.md"]);
    let text = facts_text(&facts).unwrap();
    assert!(text.contains(
        "\"findings\": {\n        \"blocker\": 0,\n        \"major\": 1,\n        \"minor\": 2,\n        \"nit\": 1\n      }"
    ));
}

#[test]
fn rounds_kept_at_another_commit_are_not_current_and_keep_their_verdict() {
    let mut case = Case::new();
    case.rounds = only(vec![
        gate(1, BASE, &GATE_ROUNDS[2], &TWO),
        gate(2, HEAD, &GATE_ROUNDS[2], &TWO),
        review(1, BASE, &REVIEW_2.replace("round 2", "round 1")),
    ]);
    let facts = case.facts();
    let gates: Vec<_> = facts
        .gate_rounds
        .iter()
        .map(|g| (g.round, g.commit.0.as_str(), g.current, g.verdict))
        .collect();
    assert_eq!(
        gates,
        [
            (1, BASE, false, GateVerdict::Passed),
            (2, HEAD, true, GateVerdict::Passed)
        ]
    );
    let reviews: Vec<_> = facts
        .review_rounds
        .iter()
        .map(|r| (r.round, r.commit.0.as_str(), r.current, r.verdict))
        .collect();
    assert_eq!(reviews, [(1, BASE, false, ReviewVerdict::Pass)]);
}

#[test]
fn no_gate_round_is_usable_and_gives_an_empty_list() {
    let mut case = Case::new();
    case.rounds
        .entries
        .retain(|name, _| !name.starts_with("gates-"));
    let facts = case.facts();
    assert_eq!(facts.gate_rounds, []);
    assert_eq!(facts.review_rounds.len(), 2);
}

#[test]
fn no_rounds_at_all_and_dot_entries_are_usable() {
    let mut case = Case::new();
    case.rounds = only(vec![(".tmp-gates-1-x".to_owned(), RoundEntry::NotDir)]);
    let facts = case.facts();
    assert_eq!((facts.gate_rounds.len(), facts.review_rounds.len()), (0, 0));
}

/// A short round: the input's gates, the report's statuses and the reason, `None` for a pass.
type ShortRound = (
    &'static [&'static str],
    &'static [(&'static str, &'static str)],
    Option<&'static str>,
);

/// `facts-selftest.py`'s `SHORT_ROUNDS`, each kept as its own gates round, with the verdict and
/// reason `run-gates.py --verdict` gives.
#[test]
fn every_short_report_has_run_gates_verdict() {
    let cases: [ShortRound; 6] = [
        (
            &TWO,
            &[("whitespace", "passed")],
            Some("summary.tests is 1, the input has 2 gates"),
        ),
        (
            &TWO,
            &[("agents-drift", "passed"), ("whitespace", "passed")],
            Some(
                "results.tests names ['agents-drift', 'whitespace'], the input has \
                 ['whitespace', 'agents-drift']",
            ),
        ),
        (
            &[],
            &[("whitespace", "passed")],
            Some("unusable gates.input.json: no gates defined"),
        ),
        (&TWO, &GATE_ROUNDS[2], None),
        (
            &TWO,
            &[("whitespace", "passed"), ("agents-drift", "skipped")],
            None,
        ),
        (
            &TWO,
            &[("whitespace", "skipped"), ("agents-drift", "skipped")],
            Some("summary.passed is 0: no gate ran"),
        ),
    ];
    let mut case = Case::new();
    case.rounds = only(
        cases
            .iter()
            .zip(1..)
            .map(|((names, statuses, _), number)| gate(number, HEAD, statuses, names))
            .collect(),
    );
    let facts = case.facts();
    assert_eq!(facts.gate_rounds.len(), cases.len());
    for (round, (_, _, want)) in facts.gate_rounds.iter().zip(cases) {
        let verdict = if want.is_none() {
            GateVerdict::Passed
        } else {
            GateVerdict::Failed
        };
        assert_eq!(
            (round.verdict, round.reason.as_deref()),
            (verdict, want),
            "round {}",
            round.round
        );
    }
}

#[test]
fn a_gates_round_without_a_report_was_not_kept() {
    let mut case = Case::new();
    case.rounds = only(vec![kept(
        "gates",
        1,
        HEAD,
        &[("gates.input.json", gates_input(&TWO))],
    )]);
    let round = &case.facts().gate_rounds[0];
    assert_eq!(round.verdict, GateVerdict::Failed);
    assert_eq!(
        round.reason.as_deref(),
        Some("no report: gates.ctrf.json was not kept")
    );
    assert_eq!(round.failed_tests, []);
}

// --- steers --------------------------------------------------------------------------------------

#[test]
fn steers_are_people_and_the_marked_keeper_and_not_the_bee_or_other_bots() {
    assert_eq!(bare(Case::new().facts().steers), expected_steers());
}

#[test]
fn the_approval_excluded_by_id() {
    let mut case = Case::new();
    case.args = args(
        &[("--approval-url", None), ("--approval-id", Some("9001"))],
        &[],
    )
    .unwrap();
    let facts = case.facts();
    assert_eq!(bare(facts.steers), expected_steers());
    assert_eq!(facts.approval.approval_ref.as_deref(), Some("9001"));
}

#[test]
fn without_url_or_id_the_approval_comment_after_the_time_is_a_steer() {
    let mut case = Case::new();
    case.args = args(&[("--approval-url", None)], &[]).unwrap();
    let facts = case.facts();
    let mut want = expected_steers();
    want.push(steer(
        SteerKind::PrComment,
        "zmij",
        "12:00:01",
        APPROVAL_URL.to_owned(),
        SteerVia::Account,
        None,
    ));
    want.sort_by(|a, b| (&a.time, &a.url).cmp(&(&b.time, &b.url)));
    assert_eq!(bare(facts.steers), want);
    assert_eq!(facts.approval.approval_ref, None);
}

#[test]
fn a_marked_bot_item_needs_the_keepers_login() {
    let mut case = Case::new();
    case.keeper = None;
    assert_eq!(case.run(), Err(Refusal::NeedsKeeper));
}

#[test]
fn without_a_counted_marked_bot_item_the_keeper_is_not_needed() {
    let mut case = Case::new();
    for name in [
        "issue-comments.1.json",
        "issue-comments.2.json",
        "pr-comments.1.json",
    ] {
        let text = PAGES.iter().find(|(n, _)| *n == name).unwrap().1;
        let plain = text.replace("<!-- mintswarm: steer -->", "a steer");
        case.responses
            .entries
            .insert(name.to_owned(), Entry::Bytes(plain.into_bytes()));
    }
    case.keeper = None;
    let facts = case.facts();
    assert!(facts.steers.iter().all(|s| s.via == SteerVia::Account));
    assert_eq!(facts.steers.len(), 6);
}

#[test]
fn another_keeper_makes_no_marked_steer() {
    let mut case = Case::new();
    case.keeper = Some("other-keeper[bot]");
    let facts = case.facts();
    assert!(facts.steers.iter().all(|s| s.via == SteerVia::Account));
}

/// The entry of `page` whose `html_url` ends in `#<anchor>`.
fn item<'a>(page: &'a mut Value, anchor: &str) -> &'a mut Value {
    let end = format!("#{anchor}");
    page.as_array_mut()
        .expect("a listing")
        .iter_mut()
        .find(|item| {
            item["html_url"]
                .as_str()
                .is_some_and(|url| url.ends_with(&end))
        })
        .expect("the item is saved")
}

/// The facts' steer whose URL ends in `#<anchor>`.
fn steer_at(facts: &FactsRecord, anchor: &str) -> Steer {
    let end = format!("#{anchor}");
    facts
        .steers
        .iter()
        .find(|steer| steer.url.ends_with(&end))
        .expect("the steer is in the facts")
        .clone()
}

#[test]
fn each_kind_of_steer_carries_its_text_and_its_place() {
    let mut case = Case::new();
    let edits: [(&str, &str, Value); 5] = [
        (
            "pr-comments.1.json",
            "issuecomment-2001",
            json!({"body": "Rename it.\r\n\n> quoted"}),
        ),
        (
            "reviews.1.json",
            "pullrequestreview-3001",
            json!({"body": null, "state": "CHANGES_REQUESTED"}),
        ),
        (
            "review-comments.1.json",
            "discussion_r4001",
            json!({"body": "Not here.", "path": "a/b.rs", "line": 12, "original_line": 9,
                   "diff_hunk": "@@ -1 +1 @@\n-a\n+b"}),
        ),
        (
            "review-comments.1.json",
            "discussion_r4002",
            json!({"path": "a/c.rs", "line": null, "original_line": 7}),
        ),
        (
            "issue-comments.1.json",
            "issuecomment-1101",
            json!({"path": "no.rs", "line": 3, "state": "open", "diff_hunk": "@@"}),
        ),
    ];
    for (name, anchor, fields) in edits {
        let Some(Entry::Bytes(bytes)) = case.responses.entries.get(name) else {
            panic!("{name} is saved");
        };
        let mut page: Value = serde_json::from_slice(bytes).unwrap();
        let entry = item(&mut page, anchor);
        for (key, value) in fields.as_object().unwrap() {
            entry[key] = value.clone();
        }
        let bytes = serde_json::to_vec(&page).unwrap();
        case.responses
            .entries
            .insert(name.to_owned(), Entry::Bytes(bytes));
    }
    let facts = case.facts();
    let comment = steer_at(&facts, "issuecomment-2001");
    assert_eq!(comment.body.as_deref(), Some("Rename it.\r\n\n> quoted"));
    let review = steer_at(&facts, "pullrequestreview-3001");
    assert_eq!(
        (review.body.as_deref(), review.state.as_deref()),
        (Some(""), Some("CHANGES_REQUESTED"))
    );
    let inline = steer_at(&facts, "discussion_r4001");
    assert_eq!(
        (
            inline.body.as_deref(),
            inline.path.as_deref(),
            inline.line,
            inline.diff_hunk.as_deref()
        ),
        (
            Some("Not here."),
            Some("a/b.rs"),
            Some(12),
            Some("@@ -1 +1 @@\n-a\n+b")
        )
    );
    assert_eq!(steer_at(&facts, "discussion_r4002").line, Some(7));
    let marked = steer_at(&facts, "issuecomment-1101");
    assert!(marked.body.is_some_and(|body| body.contains("steer -->")));
    assert_eq!(
        (marked.path, marked.line, marked.diff_hunk, marked.state),
        (None, None, None, None),
        "a comment has no place"
    );
    let text = facts_text(&facts).unwrap();
    assert_eq!(serde_json::from_str::<FactsRecord>(&text).unwrap(), facts);
}

#[test]
fn a_steer_is_trusted_by_its_marker_its_author_or_write_access() {
    let name = "pr-comments.1.json";
    let trusted = |roles: Option<Value>, authors: &[&str]| {
        // the association GitHub gives decides nothing
        let mut page = page(name);
        item(&mut page, "issuecomment-2001")["author_association"] = json!("MEMBER");
        let mut case = Case::new();
        case.responses = with_page(name, &page);
        if let Some(roles) = roles {
            let bytes = roles.to_string().into_bytes();
            let entries = &mut case.responses.entries;
            entries.insert(PERMISSIONS.to_owned(), Entry::Bytes(bytes));
        }
        case.trusted_authors = authors.iter().map(|a| Login((*a).to_owned())).collect();
        let facts = case.facts();
        let marked = steer_at(&facts, "issuecomment-1101");
        assert!(marked.trusted, "the keeper's marked comment");
        steer_at(&facts, "issuecomment-2001").trusted
    };
    for role in ["admin", "maintain", "write"] {
        assert!(trusted(Some(json!({"alice": role})), &[]), "{role}");
    }
    for roles in [
        Some(json!({"alice": "triage"})),
        Some(json!({"alice": "read"})),
        Some(json!({"alice": "no_access"})),
        // not read, and nobody's read
        Some(json!({"bob": "admin"})),
        None,
    ] {
        assert!(!trusted(roles.clone(), &["bob"]), "{roles:?}");
        assert!(trusted(roles.clone(), &["bob", "ALICE"]), "{roles:?}");
    }
}

#[test]
fn saved_roles_that_do_not_read_are_refused() {
    for bytes in [&b"{"[..], b"[]", br#"{"alice": "owner"}"#] {
        let mut case = Case::new();
        let entries = &mut case.responses.entries;
        entries.insert(PERMISSIONS.to_owned(), Entry::Bytes(bytes.to_vec()));
        case.refused(PERMISSIONS);
    }
}

#[test]
fn a_steer_whose_body_is_no_text_is_refused() {
    let mut items = page("review-comments.1.json");
    items[0]["body"] = json!(4);
    let mut case = Case::new();
    case.responses = with_page("review-comments.1.json", &items);
    case.refused("an item body is not a string");
}

#[test]
fn an_untrusted_steer_writes_no_empty_key() {
    let text = facts_text(&Case::new().facts()).unwrap();
    for key in [
        "trusted\": false",
        "path\": null",
        "line\": null",
        "state\": null",
    ] {
        assert!(!text.contains(key), "{key}");
    }
}

#[test]
fn an_item_without_html_url_is_refused() {
    let mut items = page("review-comments.1.json");
    items[0].as_object_mut().unwrap().remove("html_url");
    let mut case = Case::new();
    case.responses = with_page("review-comments.1.json", &items);
    case.refused("an item of review-comments has no html_url");
}

#[test]
fn an_item_with_a_bad_time_is_refused() {
    let mut items = page("review-comments.1.json");
    items[0]["created_at"] = json!("yesterday");
    let mut case = Case::new();
    case.responses = with_page("review-comments.1.json", &items);
    case.refused("is not a UTC time");
}

// --- review requests -----------------------------------------------------------------------------

fn with_requested(requested: Option<Value>) -> Responses {
    let mut pull = page("pull.1.json");
    match requested {
        Some(value) => pull["requested_reviewers"] = value,
        None => {
            pull.as_object_mut()
                .expect("the pull is an object")
                .remove("requested_reviewers");
        }
    }
    with_page("pull.1.json", &pull)
}

#[test]
fn no_pending_review_request_gives_an_empty_list() {
    assert_eq!(Case::new().facts().review_requests, Vec::<String>::new());
}

#[test]
fn review_requests_are_the_re_requested_reviewers_sorted_and_deduplicated() {
    let cases = [
        (json!([{"login": "zmij", "type": "User"}]), vec![]),
        (json!([{"login": "bob"}]), vec![]),
        (
            json!([{"login": "zmij"}, {"login": "carol"}, {"login": "alice"}]),
            vec!["alice", "carol"],
        ),
        (
            json!([{"login": "carol"}, {"login": "carol"}]),
            vec!["carol"],
        ),
    ];
    for (requested, want) in cases {
        let mut case = Case::new();
        case.responses = with_requested(Some(requested.clone()));
        assert_eq!(case.facts().review_requests, want, "{requested}");
    }
}

#[test]
fn unreadable_requested_reviewers_are_refused() {
    for requested in [
        None,
        Some(json!({"login": "zmij"})),
        Some(json!([{"id": 1}])),
        Some(json!([{"login": 7}])),
        Some(json!(["zmij"])),
    ] {
        let mut case = Case::new();
        case.responses = with_requested(requested);
        case.refused("requested");
    }
}

// --- the approval --------------------------------------------------------------------------------

/// The assessment's envelope, a JSON object in its frontmatter.
const ENVELOPE: &str = "{\"confidence\": 88, \"band\": \"likely-safe\", \"hard_triggers\": [], \
                        \"reason\": \"y\", \"doubts\": [{\"statement\": \"s\", \"consequence\": \"c\", \
                        \"resolution\": \"r\"}]}";

fn assessment() -> Vec<u8> {
    format!(
        "---\nstatus: complete\nartefact: assessment\nquestions: []\nreason: \"\"\n\
         envelope: {ENVELOPE}\n---\n# Assessment: x\n\nThe judgement.\n"
    )
    .into_bytes()
}

#[test]
fn the_approval_alone_has_three_keys() {
    let facts = Case::new().facts();
    let approval = facts.approval;
    assert_eq!(
        (
            approval.approver.as_str(),
            approval.approved_at.as_str(),
            approval.approval_ref.as_deref()
        ),
        ("zmij", APPROVED_AT, Some(APPROVAL_URL))
    );
    assert!(approval.decision.is_none() && approval.kickoff_floor.is_none());
    assert!(approval.assessment.is_none());
}

#[test]
fn an_approval_with_decision_kickoff_floor_and_assessment() {
    let floor =
        b"{\"tool\": \"mintswarm-plan-floor\", \"version\": 1, \"verdict\": \"hit\", \"x\": 1.0}\n";
    let decision =
        b"{\"tool\": \"mintswarm-approval-decision\", \"version\": 1, \"decision\": \"auto\"}\n";
    let mut case = Case::new();
    case.args = args(
        &[("--approver", Some("acme-bee[bot]"))],
        &[
            "--kickoff-floor",
            "/tmp/floor.json",
            "--assessment",
            "/tmp/assessment.md",
            "--decision",
            "/tmp/decision.json",
        ],
    )
    .unwrap();
    case.kickoff_floor = Some(floor.to_vec());
    case.decision = Some(decision.to_vec());
    case.assessment = Some(assessment());
    let facts = case.facts();
    let approval = &facts.approval;
    assert_eq!(approval.approver, "acme-bee[bot]");
    let bound = approval.decision.as_ref().unwrap();
    assert_eq!(
        (bound.path.as_str(), bound.sha256.clone()),
        ("/tmp/decision.json", digest(decision))
    );
    let bound = approval.kickoff_floor.as_ref().unwrap();
    assert_eq!(bound.sha256, digest(floor));
    let assessed = approval.assessment.as_ref().unwrap();
    assert_eq!(
        (assessed.confidence, assessed.band, assessed.sha256.clone()),
        (Some(88), Some(Band::LikelySafe), digest(&assessment()))
    );
    // the records keep their keys in order and their numbers as written
    let text = facts_text(&facts).unwrap();
    let decision_at = text.find("\"decision\": {").unwrap();
    let floor_at = text.find("\"kickoff_floor\": {").unwrap();
    let assessment_at = text.find("\"assessment\": {").unwrap();
    assert!(decision_at < floor_at && floor_at < assessment_at);
    assert!(text.contains("\"verdict\": \"hit\",\n        \"x\": 1.0\n"));
}

#[test]
fn an_assessment_with_a_fenced_envelope_has_null_confidence_and_band() {
    let mut case = Case::new();
    case.args = args(&[], &["--assessment", "/tmp/a.md"]).unwrap();
    case.assessment = Some(
        format!("# Assessment: x\n\n88 confidence: y\n\n```json\n{ENVELOPE}\n```\n").into_bytes(),
    );
    let facts = case.facts();
    let assessed = facts.approval.assessment.unwrap();
    assert_eq!((assessed.confidence, assessed.band), (None, None));
    assert!(facts.approval.decision.is_none() && facts.approval.kickoff_floor.is_none());
}

#[test]
fn an_assessment_that_is_not_utf8_has_null_confidence_and_band() {
    let mut case = Case::new();
    case.args = args(&[], &["--assessment", "/tmp/a.md"]).unwrap();
    case.assessment = Some(b"\xff".to_vec());
    let assessed = case.facts().approval.assessment.unwrap();
    assert_eq!((assessed.confidence, assessed.band), (None, None));
}

#[test]
fn records_of_the_wrong_tool_are_refused() {
    let mut case = Case::new();
    case.args = args(&[], &["--kickoff-floor", "/tmp/a.md"]).unwrap();
    case.kickoff_floor = Some(assessment());
    case.refused("/tmp/a.md is not JSON");
    case.kickoff_floor = Some(b"{\"tool\": \"mintswarm-approval-decision\"}".to_vec());
    case.refused("is not a floor.py record (tool mintswarm-plan-floor)");
    let mut case = Case::new();
    case.args = args(&[], &["--decision", "/tmp/floor.json"]).unwrap();
    case.decision = Some(b"{\"tool\": \"mintswarm-plan-floor\"}".to_vec());
    case.refused("is not a decision.py record (tool mintswarm-approval-decision)");
}

// --- refusals ------------------------------------------------------------------------------------

#[test]
fn a_head_that_is_not_the_one_fetched_is_refused() {
    let mut case = Case::new();
    case.head = BASE;
    case.refused("request.json has head");
}

#[test]
fn a_pull_whose_head_is_not_the_head_is_refused() {
    let mut pull = page("pull.1.json");
    pull["head"]["sha"] = json!(BASE);
    let mut case = Case::new();
    case.responses = with_page("pull.1.json", &pull);
    case.refused("PR 52's head is");
}

#[test]
fn a_request_without_a_usable_fetched_at_is_refused() {
    let mut request = page("request.json");
    request["fetched_at"] = json!("yesterday");
    let mut case = Case::new();
    case.responses = with_page("request.json", &request);
    case.refused("request.json's fetched_at is not a UTC time");
}

#[test]
fn a_request_for_another_issue_is_refused() {
    let mut case = Case::new();
    case.args = args(&[("--issue", Some("48"))], &[]).unwrap();
    case.refused("request.json has issue 47, expected 48");
}

/// The baseline rounds with `name` replaced.
fn rounds_with(name: &str, entry: RoundEntry) -> KeptRounds {
    let mut rounds = baseline_rounds();
    rounds.entries.insert(name.to_owned(), entry);
    rounds
}

/// The entries of round `name` of the baseline.
fn round_entries(name: &str) -> BTreeMap<String, Entry> {
    match &baseline_rounds().entries[name] {
        RoundEntry::Dir(entries) => entries.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_gates_round_without_its_input_is_refused() {
    let mut case = Case::new();
    let (_, entry) = kept(
        "gates",
        2,
        HEAD,
        &[("gates.ctrf.json", ctrf(&GATE_ROUNDS[1]))],
    );
    case.rounds = rounds_with("gates-2", entry);
    case.refused("/state/rounds/gates-2 has no gates.input.json");
}

#[test]
fn a_tampered_kept_file_is_refused() {
    let mut entries = round_entries("gates-1");
    entries.insert(
        "gates.md".to_owned(),
        Entry::Bytes(b"all passed\n".to_vec()),
    );
    let mut case = Case::new();
    case.rounds = rounds_with("gates-1", RoundEntry::Dir(entries));
    case.refused("gates-1/gates.md does not match its sha256 in round.json");
}

#[test]
fn a_gap_in_round_numbers_is_refused() {
    let mut case = Case::new();
    case.rounds.entries.remove("gates-2");
    case.refused("the kept gates rounds are not numbered 1 to k: [1, 3]");
}

#[test]
fn a_version_1_round_json_is_refused() {
    let mut entries = round_entries("gates-1");
    let Entry::Bytes(record) = &entries["round.json"] else {
        unreachable!()
    };
    let text = String::from_utf8(record.clone())
        .unwrap()
        .replace("\"version\": 2", "\"version\": 1");
    entries.insert("round.json".to_owned(), Entry::Bytes(text.into_bytes()));
    let mut case = Case::new();
    case.rounds = rounds_with("gates-1", RoundEntry::Dir(entries));
    case.refused("is not keep-round's version 2 record of gates round 1");
}

#[test]
fn a_round_json_without_its_keys_in_order_is_refused() {
    let mut entries = round_entries("gates-1");
    entries.insert(
        "round.json".to_owned(),
        Entry::Bytes(b"{\"version\": 2, \"tool\": \"mintswarm-keep-round\"}".to_vec()),
    );
    let mut case = Case::new();
    case.rounds = rounds_with("gates-1", RoundEntry::Dir(entries));
    case.refused("round.json does not have the keys ['tool', 'version'");
}

#[test]
fn an_unreadable_review_verdict_is_refused() {
    let text = REVIEW_1.replace("\nchanges_required\n", "\nmaybe\n");
    let mut case = Case::new();
    let (_, entry) = review(1, HEAD, &text);
    case.rounds = rounds_with("review-1", entry);
    case.refused("the verdict 'maybe' is not pass or changes_required");
}

#[test]
fn a_file_not_listed_in_round_json_is_refused() {
    let mut entries = round_entries("gates-1");
    entries.insert("notes.txt".to_owned(), Entry::Bytes(b"extra\n".to_vec()));
    let mut case = Case::new();
    case.rounds = rounds_with("gates-1", RoundEntry::Dir(entries));
    case.refused("round.json lists ['gates.ctrf.json', 'gates.input.json', 'gates.md']");
}

#[test]
fn a_symbolic_link_in_a_round_is_refused() {
    let mut entries = round_entries("gates-1");
    entries.insert("gates.md".to_owned(), Entry::Symlink);
    let mut case = Case::new();
    case.rounds = rounds_with("gates-1", RoundEntry::Dir(entries));
    case.refused("gates-1/gates.md is a symbolic link");
}

#[test]
fn an_entry_that_is_not_a_kept_round_is_refused() {
    for (name, entry) in [
        ("notes", RoundEntry::Dir(BTreeMap::new())),
        ("gates-0", RoundEntry::Dir(BTreeMap::new())),
        ("gates-4", RoundEntry::NotDir),
    ] {
        let mut case = Case::new();
        case.rounds = rounds_with(name, entry);
        case.refused("is not a kept round");
    }
}

#[test]
fn a_review_round_with_the_wrong_title_is_refused() {
    let mut case = Case::new();
    let (_, entry) = review(2, HEAD, REVIEW_1);
    case.rounds = rounds_with("review-2", entry);
    case.refused("review-2/review.md is not titled '# Review round 2:'");
}

#[test]
fn a_review_round_without_frontmatter_is_refused() {
    let bare = REVIEW_2
        .split_once("---\n# Review")
        .map(|(_, rest)| format!("# Review{rest}"))
        .expect("the sample has a frontmatter");
    let mut case = Case::new();
    let (_, entry) = review(2, HEAD, &bare);
    case.rounds = rounds_with("review-2", entry);
    case.refused("review-2/review.md: the document does not open with a --- line");
}

// --- the findings in the frontmatter -------------------------------------------------------------

/// A review round 1 whose frontmatter `findings` key is `findings`, a YAML value or nothing, and
/// whose prose is `prose`, with verdict `pass`.
fn review_with(findings: Option<&str>, prose: &str) -> String {
    let key = findings.map_or_else(String::new, |value| format!("findings: {value}\n"));
    format!(
        "---\nstatus: complete\nartefact: review\nreason: \"\"\n{key}---\n\
         # Review round 1: x\n\n## Findings\n\n{prose}\n## Verdict\n\npass\n"
    )
}

fn findings_case(findings: Option<&str>) -> Case {
    let mut case = Case::new();
    case.rounds = only(vec![review(1, HEAD, &review_with(findings, ""))]);
    case
}

fn counts(case: &Case) -> [u32; 4] {
    let f = case.facts().review_rounds[0].findings;
    [f.blocker, f.major, f.minor, f.nit]
}

/// A finding with `id` and `severity`, as a YAML flow mapping.
fn finding(id: &str, severity: &str) -> String {
    format!(
        "{{ id: {id}, severity: {severity}, location: a.rs, claim: A claim., evidence: A test., \
         suggested_fix: Fix it. }}"
    )
}

#[test]
fn an_empty_findings_list_counts_as_none() {
    assert_eq!(counts(&findings_case(Some("[]"))), [0; 4]);
}

#[test]
fn every_severity_is_counted() {
    let list = format!(
        "[{}, {}, {}, {}, {}]",
        finding("F1", "blocker"),
        finding("F2", "major"),
        finding("F3", "minor"),
        finding("F4", "minor"),
        finding("F5", "nit")
    );
    assert_eq!(counts(&findings_case(Some(&list))), [1, 1, 2, 1]);
}

#[test]
fn a_finding_with_an_unknown_severity_is_refused() {
    findings_case(Some(&format!("[{}]", finding("F1", "critical"))))
        .refused("review-1/review.md: the frontmatter does not read");
}

#[test]
fn an_absent_or_null_findings_list_is_refused() {
    for findings in [None, Some("null")] {
        findings_case(findings).refused("review-1/review.md: the frontmatter does not read");
    }
}

#[test]
fn a_review_document_of_another_kind_is_refused() {
    let text = review_with(Some("[]"), "")
        .replace("artefact: review", "artefact: address")
        .replace("findings: []", "responses: []");
    let mut case = Case::new();
    case.rounds = only(vec![review(1, HEAD, &text)]);
    case.refused("review-1/review.md is not a review document");
}

#[test]
fn a_fenced_findings_list_in_the_prose_is_not_counted() {
    let text = review_with(
        Some("[]"),
        &format!(
            "```yaml\nfindings:\n  - {}\n```\n",
            finding("F1", "blocker")
        ),
    );
    let mut case = Case::new();
    case.rounds = only(vec![review(1, HEAD, &text)]);
    assert_eq!(counts(&case), [0; 4]);
}

/// The baseline with review round 1's address document replaced by `address`.
fn with_address(address: &str) -> Case {
    let mut case = Case::new();
    case.rounds.entries.extend([kept(
        "review",
        1,
        HEAD,
        &[
            ("address.md", address.as_bytes().to_vec()),
            ("review.md", REVIEW_1.as_bytes().to_vec()),
        ],
    )]);
    case
}

#[test]
fn an_unreadable_or_other_address_document_is_refused() {
    with_address("# Address round 1: Keep rounds\n\n| F1 | fixed |\n")
        .refused("review-1/address.md: the document does not open with a --- line");
    with_address(&ADDRESS_1.replace("responses:", "verification:"))
        .refused("review-1/address.md: the frontmatter does not read");
    with_address(REVIEW_2).refused("review-1/address.md is not an address document");
}

#[test]
fn verdict_lines_inside_fences_do_not_count_and_crlf_is_read() {
    let text = review_with(Some("[]"), "").replace('\n', "\r\n");
    let mut case = Case::new();
    case.rounds = only(vec![review(1, HEAD, &text)]);
    assert_eq!(case.facts().review_rounds[0].verdict, ReviewVerdict::Pass);
    let two = format!("{}\n## Verdict\n\npass\n", review_with(Some("[]"), ""));
    let mut case = Case::new();
    case.rounds = only(vec![review(1, HEAD, &two)]);
    case.refused("has 2 '## Verdict' lines outside code fences, not one");
}

// --- merge triage rounds ---------------------------------------------------------------------------

/// A merge triage of round `number` with `verdict` and `points`, the YAML list of its points.
fn triage_text(number: u32, verdict: &str, points: &str) -> String {
    format!(
        "---\nstatus: complete\nartefact: merge_triage\nreason: \"\"\nverdict: {verdict}\n\
         points: {points}\n---\n# Merge triage round {number}: Keep rounds\n\nThe merge is {verdict}.\n"
    )
}

/// One investigate point.
const POINT: &str = "[{ id: P1, location: \"a.py:1\", concern: A side is lost. }]";

/// The baseline with a merge triage kept as review round 3 at `head`.
fn with_triage(head: &str, files: &[(&str, Vec<u8>)]) -> Case {
    let mut case = Case::new();
    case.rounds.entries.extend([kept("review", 3, head, files)]);
    case
}

#[test]
fn a_clean_triage_as_the_last_round_is_a_current_pass() {
    let text = triage_text(3, "clean", "[]");
    let facts = with_triage(HEAD, &[("merge-triage.md", text.into_bytes())]).facts();
    let last = facts.review_rounds.last().expect("a review round");
    let f = last.findings;
    assert_eq!(
        (last.round, last.current, last.verdict),
        (3, true, ReviewVerdict::Pass)
    );
    assert_eq!([f.blocker, f.major, f.minor, f.nit], [0, 0, 0, 0]);
    let names: Vec<&str> = last.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["merge-triage.md"]);
}

#[test]
fn an_investigate_triage_requires_changes() {
    let text = triage_text(3, "investigate", POINT);
    let facts = with_triage(BASE, &[("merge-triage.md", text.into_bytes())]).facts();
    let last = facts.review_rounds.last().expect("a review round");
    assert_eq!(
        (last.round, last.current, last.verdict),
        (3, false, ReviewVerdict::ChangesRequired)
    );
}

#[test]
fn a_round_holding_both_documents_is_refused() {
    with_triage(
        HEAD,
        &[
            (
                "merge-triage.md",
                triage_text(3, "clean", "[]").into_bytes(),
            ),
            (
                "review.md",
                REVIEW_2.replace("round 2", "round 3").into_bytes(),
            ),
        ],
    )
    .refused("/state/rounds/review-3 holds both review.md and merge-triage.md");
}

#[test]
fn an_address_beside_a_triage_is_refused() {
    with_triage(
        HEAD,
        &[
            ("address.md", ADDRESS_1.as_bytes().to_vec()),
            (
                "merge-triage.md",
                triage_text(3, "clean", "[]").into_bytes(),
            ),
        ],
    )
    .refused("/state/rounds/review-3 holds address.md beside merge-triage.md");
}

#[test]
fn a_round_without_either_document_is_refused() {
    with_triage(HEAD, &[("address.md", ADDRESS_1.as_bytes().to_vec())])
        .refused("/state/rounds/review-3 has no review.md or merge-triage.md");
}

#[test]
fn a_wrong_triage_title_or_kind_is_refused_naming_the_triage() {
    with_triage(
        HEAD,
        &[(
            "merge-triage.md",
            triage_text(2, "clean", "[]").into_bytes(),
        )],
    )
    .refused("review-3/merge-triage.md is not titled '# Merge triage round 3:'");
    with_triage(
        HEAD,
        &[(
            "merge-triage.md",
            REVIEW_2.replace("round 2", "round 3").into_bytes(),
        )],
    )
    .refused("review-3/merge-triage.md is not a merge triage document");
    with_triage(
        HEAD,
        &[(
            "merge-triage.md",
            triage_text(3, "clean", POINT).into_bytes(),
        )],
    )
    .refused("review-3/merge-triage.md: the frontmatter does not read");
}

// --- the arguments -------------------------------------------------------------------------------

#[test]
fn the_arguments_parse() {
    let parsed = args(&[], &["--approval-id", "9001"]).unwrap();
    assert_eq!((parsed.pr, parsed.issue), (52, 47));
    assert_eq!(
        (parsed.head.as_str(), parsed.base.as_str()),
        ("HEAD", "HEAD~1")
    );
    assert_eq!(parsed.approval_id.as_deref(), Some("9001"));
    assert_eq!(parsed.rounds, ROUNDS);
}

/// Replaced options, appended arguments and a fragment of the refusal.
type BadArguments = (
    &'static [(&'static str, Option<&'static str>)],
    &'static [&'static str],
    &'static str,
);

#[test]
fn bad_arguments_are_refused() {
    let cases: [BadArguments; 14] = [
        (&[], &["--bogus", "x"], "unknown argument '--bogus'"),
        (&[], &["--pr", "52"], "--pr is given twice"),
        (&[], &["--decision"], "--decision needs a value"),
        (&[("--base", None)], &[], "missing --base"),
        (&[("--rounds", None)], &[], "missing --rounds"),
        (
            &[("--pr", Some("0"))],
            &[],
            "--pr must be a positive integer, got '0'",
        ),
        (
            &[("--approved-at", Some("2026-11-22 12:00:00"))],
            &[],
            "is not a UTC time",
        ),
        (
            &[("--approved-at", Some("2026-02-30T12:00:00Z"))],
            &[],
            "is not a valid time",
        ),
        (
            &[("--approver", Some("zmij;rm"))],
            &[],
            "--approver is not a GitHub login",
        ),
        (
            &[("--approver", Some("zmij[bot]x"))],
            &[],
            "--approver is not a GitHub login",
        ),
        (
            &[("--approval-url", Some("http://x"))],
            &[],
            "is not an https URL",
        ),
        (
            &[("--approval-url", Some("https://x y"))],
            &[],
            "is not an https URL",
        ),
        (
            &[],
            &["--approval-id", "-1"],
            "--approval-id must be a positive integer",
        ),
        (
            &[("--base", Some("--all"))],
            &[],
            "--base must not start with '-'",
        ),
    ];
    for (replace, extra, fragment) in cases {
        let message = args(replace, extra).expect_err(fragment);
        assert!(message.contains(fragment), "{message:?} lacks {fragment:?}");
    }
    assert!(args(&[("--head", Some("-x"))], &[]).is_err());
}

// --- the listing rule ----------------------------------------------------------------------------

#[test]
fn a_page_that_is_not_json_is_refused() {
    let mut case = Case::new();
    case.responses
        .entries
        .insert("reviews.1.json".to_owned(), Entry::Bytes(b"{".to_vec()));
    case.refused("responses/reviews.1.json is not JSON");
}

#[test]
fn a_page_with_a_duplicate_key_is_refused() {
    let mut case = Case::new();
    case.responses.entries.insert(
        "request.json".to_owned(),
        Entry::Bytes(br#"{"pr": 52, "pr": 52}"#.to_vec()),
    );
    case.refused("request.json is not JSON");
}

#[test]
fn a_page_of_the_wrong_shape_is_refused() {
    let mut case = Case::new();
    case.responses = with_page("status.1.json", &json!([]));
    case.refused("status page 1 is not of the expected shape");
}

#[test]
fn a_missing_page_is_refused() {
    let mut case = Case::new();
    case.responses.entries.remove("pull.1.json");
    case.refused("responses/pull.1.json is missing");
    let mut case = Case::new();
    case.responses.entries.remove("reviews.1.json");
    case.refused("the pages of reviews are not numbered 1 to k: []");
}

#[test]
fn a_gap_in_page_numbers_is_refused() {
    let mut case = Case::new();
    let page = case
        .responses
        .entries
        .remove("issue-comments.2.json")
        .unwrap();
    case.responses
        .entries
        .insert("issue-comments.3.json".to_owned(), page);
    case.refused("the pages of issue-comments are not numbered 1 to k: [1, 3]");
}

#[test]
fn a_truncated_listing_is_refused() {
    let mut case = Case::new();
    case.responses.entries.remove("issue-comments.2.json");
    case.refused("issue-comments ends with a full page 1: the listing is truncated");
}

#[test]
fn a_short_page_that_is_not_the_last_is_refused() {
    let mut case = Case::new();
    let page = case.responses.entries["issue-comments.2.json"].clone();
    case.responses
        .entries
        .insert("issue-comments.1.json".to_owned(), page.clone());
    case.responses
        .entries
        .insert("issue-comments.2.json".to_owned(), page);
    case.refused("issue-comments page 1 has 5 items but is not the last");
}

#[test]
fn a_symbolic_link_or_unreadable_page_is_refused() {
    let mut case = Case::new();
    case.responses
        .entries
        .insert("pull.1.json".to_owned(), Entry::Symlink);
    case.refused("responses/pull.1.json is a symbolic link");
    case.responses.entries.insert(
        "pull.1.json".to_owned(),
        Entry::Unreadable("permission denied".to_owned()),
    );
    case.refused("cannot read responses/pull.1.json: permission denied");
}

// --- no I/O --------------------------------------------------------------------------------------

/// Whether `source` names `word` as a whole identifier.
fn names(source: &str, word: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    source.match_indices(word).any(|(at, _)| {
        let before = source[..at].chars().next_back();
        let after = source[at + word.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

#[test]
fn the_assembly_names_no_file_process_environment_or_network() {
    for (path, source) in [
        (
            "src/landing_facts.rs",
            include_str!("../src/landing_facts.rs"),
        ),
        (
            "src/landing_facts/rounds.rs",
            include_str!("../src/landing_facts/rounds.rs"),
        ),
    ] {
        for word in [
            "std::fs",
            "std::process",
            "std::env",
            "std::net",
            "File",
            "Command",
        ] {
            assert!(!names(source, word), "{path} names {word}");
        }
    }
}
