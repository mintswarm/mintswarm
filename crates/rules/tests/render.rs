//! The plan-approval bodies: the confinement of model text by `span` (`check_span`), the TL;DR
//! check, and the TL;DR comment, shadow record and approval package of session jobs, against the
//! bodies the session posted (`tests/fixtures/plan_session.jsonl`), and the readers of a package's
//! links and `judged_decision`, also on packages of the session's templates. The session plans are held in the frontmatter form, so a
//! package's `Plan sha256:` line names their digest, not the one the session posted.

use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::records::{Decision, DecisionRecord, FloorRecord, LayerStatus, Mode};
use mintswarm_rules::command::bindings;
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::plan_floor::footprint;
use mintswarm_rules::render::approval::{
    Artifacts, Assessed, HUMAN_MODE_LINE, Package, TldrError, approval_package, decision_link,
    judged_decision, shadow_record, shadow_record_link, tldr, tldr_comment,
};
use mintswarm_rules::render::comment::{comment, package_rows, shadow_comment};
use mintswarm_rules::render::{SPAN_LIMIT, SPAN_MARK, is_removed, span};
use serde_json::Value;

/// The repository the session jobs ran in.
const REPO: &str = "mintswarm/mintswarm";

fn fixture(name: &str) -> Vec<Value> {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    fs::read_to_string(path)
        .expect("the fixture")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a fixture line is JSON"))
        .collect()
}

fn text<'v>(value: &'v Value, key: &str) -> &'v str {
    value[key].as_str().expect("a string")
}

#[test]
fn check_span() {
    assert_eq!((SPAN_LIMIT, SPAN_MARK), (600, " … (truncated)"));
    let under = "a".repeat(SPAN_LIMIT - 1);
    assert_eq!(span(&under), format!("`{under}`"));
    let at = "b".repeat(SPAN_LIMIT);
    assert_eq!(span(&at), format!("`{at}`"));
    assert_eq!(span(&format!("  \n{at}\n  ")), format!("`{at}`"));
    let over = format!("{}d", "c".repeat(SPAN_LIMIT));
    assert_eq!(
        span(&over),
        format!("`{}{SPAN_MARK}`", "c".repeat(SPAN_LIMIT))
    );
    let spaced = format!("{} fff", "e".repeat(SPAN_LIMIT - 1));
    assert_eq!(
        span(&spaced),
        format!("`{}{SPAN_MARK}`", "e".repeat(SPAN_LIMIT - 1))
    );
    let hostile = format!("{}tail", "`a`\r\nb\u{2028}c\u{200b}d\u{202e} ".repeat(100));
    let out = span(&hostile);
    assert!(!out.contains('\n') && !out.contains('\r'));
    assert_eq!(out.matches('`').count(), 2);
    assert!(out.starts_with('`') && out.ends_with(&format!("{SPAN_MARK}`")));
    assert!(out.chars().count() <= SPAN_LIMIT + SPAN_MARK.chars().count() + 2);
    assert!(!out.chars().any(is_removed));
    assert_eq!(span(" \n "), "`(empty)`");
}

/// The shadow record and approval package of a session job.
fn session_bodies(job: &Value) -> (String, String) {
    let urls = &job["urls"];
    let url = |key: &str| urls[key].as_str().expect("a URL");
    let record: DecisionRecord =
        serde_json::from_str(text(job, "decision")).expect("a decision record");
    let floor: FloorRecord = serde_json::from_str(text(job, "floor")).expect("a floor record");
    let plan = text(job, "plan");
    let footprint = footprint::read(plan).ok();
    let packages = package_rows(None, footprint.as_ref());
    let comment = shadow_comment(&record, REPO, footprint.as_ref(), &packages);
    let shadow = shadow_record(
        &comment,
        &Artifacts {
            plan: url("plan"),
            assessment: url("assessment"),
            decision: url("decision"),
        },
    );
    let package = approval_package(&Package {
        plan: plan.as_bytes(),
        tldr_url: url("tldr"),
        plan_url: url("plan"),
        note: text(job, "note"),
        size: &[],
        packages: &[],
        assessed: Some(Assessed {
            floor: &floor,
            decision: &record,
            assessment_url: Some(url("assessment")),
            decision_url: url("decision"),
            shadow_url: Some(url("shadow")),
        }),
        commands: None,
        bindings: &[],
    });
    (shadow, package)
}

#[test]
fn session_bodies_match_the_posted_ones() {
    let jobs = fixture("plan_session.jsonl");
    assert_eq!(jobs.len(), 3);
    for job in &jobs {
        let issue = &job["issue"];
        let plan = text(job, "plan");
        let tldr_body = tldr_comment(plan, job["urls"]["plan"].as_str().expect("a URL"));
        assert_eq!(
            tldr_body,
            text(job, "tldr_comment"),
            "#{issue} TL;DR comment"
        );
        let (shadow, package) = session_bodies(job);
        assert_eq!(shadow, text(job, "shadow_record"), "#{issue} shadow record");
        let (marker, rest) = package.split_once('\n').expect("a marker line");
        let (digest, rest) = rest.split_once('\n').expect("a digest line");
        assert_eq!(
            digest,
            format!("Plan sha256: {}", sha256_hex(plan.as_bytes())),
            "#{issue} digest line"
        );
        let posted = text(job, "approval_package");
        let (posted_marker, posted_rest) = posted.split_once('\n').expect("a marker line");
        let (_, posted_rest) = posted_rest.split_once('\n').expect("a digest line");
        assert_eq!(
            (marker, rest),
            (posted_marker, posted_rest),
            "#{issue} approval package"
        );
    }
}

#[test]
fn the_package_lists_the_authority_triggers() {
    let job = &fixture("plan_session.jsonl")[0];
    let urls = &job["urls"];
    let url = |key: &str| urls[key].as_str().expect("a URL");
    let mut record: DecisionRecord =
        serde_json::from_str(text(job, "decision")).expect("a decision record");
    let floor: FloorRecord = serde_json::from_str(text(job, "floor")).expect("a floor record");
    let confidence_row = |record: &DecisionRecord| -> String {
        let package = approval_package(&Package {
            plan: text(job, "plan").as_bytes(),
            tldr_url: url("tldr"),
            plan_url: url("plan"),
            note: text(job, "note"),
            size: &[],
            packages: &[],
            assessed: Some(Assessed {
                floor: &floor,
                decision: record,
                assessment_url: Some(url("assessment")),
                decision_url: url("decision"),
                shadow_url: Some(url("shadow")),
            }),
            commands: None,
            bindings: &[],
        });
        package
            .lines()
            .find(|line| line.starts_with("- **Confidence: "))
            .expect("a Confidence row")
            .to_owned()
    };
    assert!(record.layers.judgement.hard_triggers.is_empty());
    let plain = confidence_row(&record);
    assert!(!plain.contains("requires the maintainer"), "{plain}");
    record.layers.judgement.hard_triggers = vec![
        "criterion-not-met".to_owned(),
        "weakens-safeguard".to_owned(),
        "credentials".to_owned(),
    ];
    let listed = confidence_row(&record);
    let (band, rest) = plain.split_once("** (").expect("the band closes the bold");
    assert_eq!(
        listed,
        format!("{band}** · requires the maintainer: `weakens-safeguard`, `credentials` ({rest}")
    );
}

#[test]
fn shadow_records_match_without_their_url_line() {
    for job in fixture("plan_session.jsonl") {
        let posted = text(&job, "shadow_record");
        let (shadow, _) = session_bodies(&job);
        let comment = shadow
            .strip_suffix('\n')
            .and_then(|s| s.rsplit_once('\n'))
            .map(|(head, _)| head)
            .expect("an Artifacts line");
        let posted_comment = posted
            .strip_suffix('\n')
            .and_then(|s| s.rsplit_once('\n'))
            .map(|(head, _)| head)
            .expect("a URL line");
        assert_eq!(comment, posted_comment, "#{}", job["issue"]);
    }
}

#[test]
fn session_decision_records_read_back_byte_for_byte() {
    for job in fixture("plan_session.jsonl") {
        let original = text(&job, "decision");
        let record: DecisionRecord = serde_json::from_str(original).expect("a decision record");
        let tree = json::to_json(&record).expect("serialisable");
        assert_eq!(
            json::to_file_text(&tree, Style::DISK),
            original,
            "#{}",
            job["issue"]
        );
    }
}

const PLAN_HEAD: &str = "# Plan: a change\n\nAdds a thing; size S.\n\n";

fn plan_with(tldr_lines: &str) -> String {
    format!("{PLAN_HEAD}## TL;DR\n{tldr_lines}## Approach\nSteps.\n")
}

const GOOD: &str = "- Changes: `crates/x`.\n- Approach: one line.\n\n- Left out: nothing.\n- Maintainer: approval only.\n";

#[test]
fn a_usable_tldr_is_posted_unchanged() {
    let plan = plan_with(GOOD);
    assert_eq!(
        tldr(&plan),
        Ok(vec![
            "- Changes: `crates/x`.",
            "- Approach: one line.",
            "- Left out: nothing.",
            "- Maintainer: approval only.",
        ])
    );
    let spans = "- Changes: `#12`, `a@b`, `<x>`, `[a](b)` and `GH-3`.\n- b\n- c\n";
    assert!(tldr(&plan_with(spans)).is_ok());
}

/// The frontmatter that opens a saved plan.
const FRONTMATTER: &str =
    "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n---\n";

#[test]
fn the_tldr_follows_a_leading_frontmatter() {
    let plain = plan_with(GOOD);
    let fronted = format!("{FRONTMATTER}{plain}");
    assert_eq!(tldr(&fronted), tldr(&plain));
    assert!(tldr(&fronted).is_ok());
    // a frontmatter that is never closed is not skipped
    let unclosed = format!("---\nstatus: complete\n{plain}");
    assert_eq!(tldr(&unclosed), Err(TldrError::NotAfterSummary));
}

#[test]
fn the_envelope_is_read_from_the_frontmatter() {
    let envelope = "{\"confidence\": 60, \"band\": \"needs-review\", \"hard_triggers\": [], \
                    \"reason\": \"the decisive reason\", \"doubts\": []}";
    let fronted = format!(
        "{}# Landing: x\n\nThe judgement.\n",
        FRONTMATTER.replace("plan", "landing").replace(
            "reason: \"\"\n",
            &format!("reason: \"\"\nenvelope: {envelope}\n")
        )
    );
    let read = mintswarm_rules::landing_judgement::judgement(fronted.as_bytes());
    assert!(read.problems.is_empty(), "{:?}", read.problems);
    assert_eq!(read.status, LayerStatus::Usable);
    assert_eq!(read.confidence, Some(60));
    assert_eq!(read.reasons, ["the decisive reason"]);

    // the same envelope fenced in the prose is not read
    let fenced = format!(
        "{}# Landing: x\n\n```json\n{envelope}\n```\n",
        FRONTMATTER
            .replace("plan", "landing")
            .replace("complete", "failed")
    );
    let read = mintswarm_rules::landing_judgement::judgement(fenced.as_bytes());
    assert_eq!(read.status, LayerStatus::Unusable);
    assert_eq!(read.problems, ["the landing document has no envelope"]);
}

#[test]
fn every_tldr_condition_rejects() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let cases: Vec<(String, TldrError)> = vec![
        (
            format!("{PLAN_HEAD}## Approach\n## TL;DR\n{GOOD}"),
            TldrError::NotAfterSummary,
        ),
        (
            format!("# Plan: a change\n\nAdds a thing.\nMore prose.\n\n## TL;DR\n{GOOD}"),
            TldrError::NotAfterSummary,
        ),
        (
            format!("{PLAN_HEAD}No headings.\n"),
            TldrError::NotAfterSummary,
        ),
        (plan_with("- a\n- b\n"), TldrError::Count),
        (
            plan_with("- a\n- b\n- c\n- d\n- e\n- f\n- g\n"),
            TldrError::Count,
        ),
        (plan_with("- a\n  continued\n- c\n"), TldrError::NotABullet),
        (plan_with("- a\n  - nested\n- c\n"), TldrError::NotABullet),
        (plan_with("- a `b\n- b\n- c\n"), TldrError::UnpairedBacktick),
        (
            plan_with("- see `https://x.invalid`\n- b\n- c\n"),
            TldrError::Url,
        ),
        (
            plan_with("- see www.example.invalid\n- b\n- c\n"),
            TldrError::Url,
        ),
        (plan_with("- ask @someone\n- b\n- c\n"), TldrError::Markup),
        (plan_with("- a <b> tag\n- b\n- c\n"), TldrError::Markup),
        (plan_with("- a -> b\n- b\n- c\n"), TldrError::Markup),
        (plan_with("- [a](b)\n- b\n- c\n"), TldrError::Markup),
        (plan_with("- fixes #12\n- b\n- c\n"), TldrError::Reference),
        (
            plan_with("- fixes owner/repo#12\n- b\n- c\n"),
            TldrError::Reference,
        ),
        (plan_with("- fixes GH-12\n- b\n- c\n"), TldrError::Reference),
        (
            plan_with(&format!("- at {sha}\n- b\n- c\n")),
            TldrError::Sha,
        ),
    ];
    for (plan, expected) in cases {
        assert_eq!(tldr(&plan), Err(expected), "{plan:?}");
        let comment = tldr_comment(&plan, "https://example.invalid/plan");
        assert_eq!(
            comment,
            "### Plan TL;DR\n\nThe plan has no usable TL;DR.\n\nFull plan: \
             https://example.invalid/plan\n"
        );
    }
}

#[test]
fn shadow_packages_read_back_their_links_and_judged_decision() {
    for job in fixture("plan_session.jsonl") {
        let posted = text(&job, "approval_package");
        let record: DecisionRecord =
            serde_json::from_str(text(&job, "decision")).expect("a decision record");
        assert_eq!(record.mode, Mode::Shadow);
        assert_eq!(
            shadow_record_link(posted),
            Some(job["urls"]["shadow"].as_str().expect("a URL")),
            "#{}",
            job["issue"]
        );
        assert_eq!(
            decision_link(posted),
            Some(job["urls"]["decision"].as_str().expect("a URL"))
        );
        // The line has no `judged_decision` span: the two agree.
        assert_eq!(record.judged_decision, record.decision);
        assert_eq!(judged_decision(posted), Some(record.decision));
    }
}

/// The first session job's package, rendered in `mode` with `decision` and `judged`, with no
/// shadow record.
fn package_in(mode: Mode, decision: Decision, judged: Decision) -> String {
    let job = &fixture("plan_session.jsonl")[0];
    let mut record: DecisionRecord =
        serde_json::from_str(text(job, "decision")).expect("a decision record");
    record.mode = mode;
    record.decision = decision;
    record.judged_decision = judged;
    let floor: FloorRecord = serde_json::from_str(text(job, "floor")).expect("a floor record");
    approval_package(&Package {
        plan: text(job, "plan").as_bytes(),
        tldr_url: "https://example.test/tldr",
        plan_url: "https://example.test/plan",
        note: text(job, "note"),
        size: &[],
        packages: &[],
        assessed: Some(Assessed {
            floor: &floor,
            decision: &record,
            assessment_url: Some("https://example.test/assessment"),
            decision_url: "https://example.test/issues/7/artifacts/5",
            shadow_url: None,
        }),
        commands: None,
        bindings: &[],
    })
}

#[test]
fn a_judged_package_has_no_shadow_record_link() {
    let body = package_in(Mode::Judged, Decision::Auto, Decision::Auto);
    assert_eq!(shadow_record_link(&body), None);
    assert_eq!(
        decision_link(&body),
        Some("https://example.test/issues/7/artifacts/5")
    );
    assert_eq!(judged_decision(&body), Some(Decision::Auto));
}

#[test]
fn a_shadow_package_reads_its_differing_judged_decision() {
    let body = package_in(Mode::Shadow, Decision::Human, Decision::Auto);
    assert!(body.contains("`judged_decision` **auto**"), "{body}");
    assert_eq!(judged_decision(&body), Some(Decision::Auto));
    assert_eq!(
        decision_link(&body),
        Some("https://example.test/issues/7/artifacts/5")
    );
    assert_eq!(shadow_record_link(&body), None);
}

#[test]
fn a_body_that_is_no_package_reads_as_none() {
    for body in [
        "",
        "Looks right.",
        "- **Mode `shadow`:** decision **maybe** ([decision](https://example.test/d)).",
        "- **Mode `shadow`:** decision **human** (no link).",
    ] {
        assert_eq!(shadow_record_link(body), None, "{body:?}");
        assert_eq!(decision_link(body), None, "{body:?}");
        assert_eq!(judged_decision(body), None, "{body:?}");
    }
}

/// The first session job's record, under `dangerously-auto`: a `not-run` judgement, as the
/// decision writes it, and `auto` on both decisions.
fn dangerously_auto_record() -> DecisionRecord {
    let job = &fixture("plan_session.jsonl")[0];
    let mut record: DecisionRecord =
        serde_json::from_str(text(job, "decision")).expect("a decision record");
    record.mode = Mode::DangerouslyAuto;
    record.decision = Decision::Auto;
    record.judged_decision = Decision::Auto;
    let judgement = &mut record.layers.judgement;
    judgement.status = LayerStatus::NotRun;
    judgement.path = String::new();
    judgement.sha256 = None;
    judgement.artefact = None;
    judgement.harness = String::new();
    judgement.model = String::new();
    judgement.as_configured = false;
    judgement.confidence = None;
    judgement.band = None;
    judgement.doubts = Vec::new();
    judgement.reasons = Vec::new();
    record
}

#[test]
fn a_human_package_has_no_floor_confidence_or_decision() {
    let job = &fixture("plan_session.jsonl")[0];
    let rows = ["- **Package:** `left-pad` in `web/package.json`: no screen record".to_owned()];
    let body = approval_package(&Package {
        plan: text(job, "plan").as_bytes(),
        tldr_url: "https://example.test/tldr",
        plan_url: "https://example.test/plan",
        note: text(job, "note"),
        size: &["- **Size:** S"],
        packages: &rows,
        assessed: None,
        commands: None,
        bindings: &[],
    });
    let lines: Vec<&str> = body.lines().collect();
    assert!(lines.contains(&HUMAN_MODE_LINE), "{body}");
    assert!(lines.contains(&rows[0].as_str()), "{body}");
    assert!(lines.contains(&"- **Size:** S"), "{body}");
    assert!(!body.contains("- **Floor:"), "{body}");
    assert!(!body.contains("- **Confidence"), "{body}");
    assert_eq!(decision_link(&body), None);
    assert_eq!(judged_decision(&body), None);
    assert_eq!(shadow_record_link(&body), None);
}

#[test]
fn a_dangerously_auto_package_states_the_mode_and_the_judgement_not_run() {
    let job = &fixture("plan_session.jsonl")[0];
    let record = dangerously_auto_record();
    let floor: FloorRecord = serde_json::from_str(text(job, "floor")).expect("a floor record");
    let body = approval_package(&Package {
        plan: text(job, "plan").as_bytes(),
        tldr_url: "https://example.test/tldr",
        plan_url: "https://example.test/plan",
        note: text(job, "note"),
        size: &[],
        packages: &[],
        assessed: Some(Assessed {
            floor: &floor,
            decision: &record,
            assessment_url: None,
            decision_url: "https://example.test/issues/7/artifacts/5",
            shadow_url: None,
        }),
        commands: None,
        bindings: &[],
    });
    let lines: Vec<&str> = body.lines().collect();
    assert!(
        lines.contains(&"- **Confidence: not run** (mode `dangerously-auto`)"),
        "{body}"
    );
    assert!(
        lines.contains(
            &"- **Mode `dangerously-auto`:** decision **auto** \
              ([decision](https://example.test/issues/7/artifacts/5))."
        ),
        "{body}"
    );
    assert!(!body.contains("Plan assessment"), "{body}");
    assert_eq!(judged_decision(&body), Some(Decision::Auto));
}

#[test]
fn a_dangerously_auto_comment_says_no_assessment_ran() {
    let record = dangerously_auto_record();
    let body = comment(&record, REPO, &[], &[]);
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines[0], "### Plan approved without a human");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("- **Mode:** `dangerously-auto`, base commit `")),
        "{body}"
    );
    assert!(
        lines.contains(
            &"- **Assessment:** not run: mode `dangerously-auto` approves on a clean floor alone."
        ),
        "{body}"
    );
    assert!(!body.contains("- **Confidence:**"), "{body}");
    assert!(!body.contains("- **Hard triggers:**"), "{body}");
}

/// The first session job's record under `judged`, decided `auto`, its assessment published as
/// artefact `number`.
fn judged_auto_record(number: u64) -> DecisionRecord {
    let job = &fixture("plan_session.jsonl")[0];
    let mut record: DecisionRecord =
        serde_json::from_str(text(job, "decision")).expect("a decision record");
    record.mode = Mode::Judged;
    record.decision = Decision::Auto;
    record.judged_decision = Decision::Auto;
    record.layers.judgement.artefact = Some(number);
    record
}

#[test]
fn an_auto_comment_links_the_assessment_artefact_by_its_number() {
    let record = judged_auto_record(9);
    let body = comment(&record, "octo/widgets", &[], &[]);
    let row = body
        .lines()
        .find(|line| line.starts_with("- **Assessment:** "))
        .expect("an Assessment row");
    assert_eq!(
        row,
        "- **Assessment:** `https://github.com/octo/widgets/issues/181/artifacts/9`, judged by \
         `claude` with `sonnet`",
        "{body}"
    );
}

#[test]
fn a_shadow_comment_links_the_assessment_artefact_by_its_number() {
    let mut record = judged_auto_record(12);
    record.mode = Mode::Shadow;
    record.decision = Decision::Human;
    let body = shadow_comment(&record, "octo/widgets", None, &[]);
    let row = body
        .lines()
        .find(|line| line.starts_with("- **Assess:** "))
        .expect("an Assess row");
    assert!(
        row.ends_with("; artifact `https://github.com/octo/widgets/issues/181/artifacts/12`"),
        "{row}"
    );
}

#[test]
fn a_not_run_judgement_renders_no_assessment_link() {
    let record = dangerously_auto_record();
    let body = comment(&record, REPO, &[], &[]);
    assert!(!body.contains("/artifacts/"), "{body}");
}

/// The plan package in `tests/fixtures/packages/plan.md`, which the session's scripts render from the
/// template `.mintswarm/pipelines/templates/packages/plan.md`: the plane's readers find their lines
/// in it. The skills self-test holds a fresh render to the same lines.
#[test]
fn the_readers_take_the_templated_package() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/packages/plan.md");
    let package = fs::read_to_string(path).expect("the fixture");
    let digest = package
        .lines()
        .nth(1)
        .and_then(|line| line.strip_prefix("Plan sha256: "))
        .expect("a digest line");
    let entries = bindings(&package).expect("a binding list");
    let read: Vec<_> = entries
        .iter()
        .map(|entry| (entry.kind, entry.number))
        .collect();
    assert_eq!(
        read,
        [
            (ArtefactKind::Plan, 2),
            (ArtefactKind::Analysis, 1),
            (ArtefactKind::Decision, 3)
        ]
    );
    assert_eq!(entries[0].sha256, digest);
    assert_eq!(judged_decision(&package), Some(Decision::Human));
    assert_eq!(
        shadow_record_link(&package),
        Some("https://github.com/o/r/issues/7#issuecomment-69")
    );
}

/// The packages of which no decision ran, rendered as the one above: of a design, of a decomposition,
/// and of a plan under the approval mode `human`. Their binding lists read, and they hold no Mode line.
#[test]
fn the_readers_take_the_packages_without_a_decision() {
    for (name, kind, label) in [
        ("design", ArtefactKind::Design, "Design"),
        (
            "decomposition",
            ArtefactKind::Decomposition,
            "Decomposition",
        ),
        ("plan-human", ArtefactKind::Plan, "Plan"),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/packages")
            .join(format!("{name}.md"));
        let package = fs::read_to_string(path).expect("the fixture");
        let digest = package
            .lines()
            .nth(1)
            .and_then(|line| line.strip_prefix(&format!("{label} sha256: ")))
            .expect("a digest line");
        let entries = bindings(&package).expect("a binding list");
        let read: Vec<_> = entries
            .iter()
            .map(|entry| (entry.kind, entry.number))
            .collect();
        assert_eq!(read, [(kind, 2), (ArtefactKind::Analysis, 1)], "{name}");
        assert_eq!(entries[0].sha256, digest, "{name}");
        assert_eq!(judged_decision(&package), None, "{name}");
        assert_eq!(shadow_record_link(&package), None, "{name}");
    }
}
