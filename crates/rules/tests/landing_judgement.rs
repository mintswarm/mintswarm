//! The landing judgement layer, read from the landing document's frontmatter envelope: the
//! landing sets, the unusable documents, the band boundaries,
//! the blocked rule, the judged decision and the agreement of the sets with the landing stage.
//!
//! `judged_decision` takes `min_confidence` as a `u64`, so the non-integer and boolean thresholds
//! `judgement.py` refuses at run time cannot be written; only out-of-range values are tested.

use mintswarm_domain::records::{Band, Decision, Doubt, LayerStatus, Verdict};
use mintswarm_domain::{ArtefactKind, SteerResult};
use mintswarm_rules::landing_judgement::{
    AUTHORITY_TRIGGERS, HARD_TRIGGERS, LandingJudgement, NOUN, RULES, STAGE, judged_decision,
    judgement, steer_verdicts,
};

/// A doubt as the envelope writes it.
const DOUBT: &str = r#"{"statement": "the stub is right", "consequence": "a wrong merge", "resolution": "read it"}"#;

/// The envelope's JSON for `confidence`, `band`, `triggers` and, when `doubt`, one doubt.
fn envelope(confidence: u32, band: &str, triggers: &[&str], doubt: bool) -> String {
    let triggers: Vec<String> = triggers.iter().map(|t| format!("\"{t}\"")).collect();
    let doubts = if doubt { DOUBT } else { "" };
    format!(
        "{{\"confidence\": {confidence}, \"band\": \"{band}\", \"hard_triggers\": [{}], \
         \"reason\": \"the decisive reason\", \"doubts\": [{doubts}]}}",
        triggers.join(", ")
    )
}

/// A landing document whose frontmatter has `status` and, when given, `envelope`, then a title
/// and `body`.
fn document(status: &str, envelope: Option<&str>, body: &str) -> String {
    let envelope = envelope.map_or(String::new(), |e| format!("envelope: {e}\n"));
    let reason = if status == "failed" {
        "an input is missing"
    } else {
        ""
    };
    format!(
        "---\nstatus: {status}\nartefact: landing\nquestions: []\nreason: \"{reason}\"\n\
         {envelope}---\n# Landing: x\n\n{body}\n"
    )
}

/// A complete landing document with `envelope` in its frontmatter.
fn landing(confidence: u32, band: &str, triggers: &[&str], doubt: bool) -> String {
    document(
        "complete",
        Some(&envelope(confidence, band, triggers, doubt)),
        "The judgement.",
    )
}

fn judge(text: &str) -> LandingJudgement {
    judgement(text.as_bytes())
}

fn assert_unusable(layer: &LandingJudgement, problem: &str) {
    assert_eq!(layer.status, LayerStatus::Unusable, "{problem}");
    assert_eq!(layer.problems, vec![problem.to_owned()]);
    assert!(problem.contains("landing document"), "{problem}");
    assert_eq!(layer.confidence, None, "{problem}");
    assert_eq!(layer.band, None, "{problem}");
    assert!(layer.hard_triggers.is_empty(), "{problem}");
    assert!(layer.doubts.is_empty(), "{problem}");
    assert!(layer.reasons.is_empty(), "{problem}");
}

fn assert_usable(layer: &LandingJudgement, confidence: u32, band: Band) {
    assert_eq!(layer.status, LayerStatus::Usable, "{:?}", layer.problems);
    assert!(layer.problems.is_empty());
    assert_eq!(layer.confidence, Some(confidence));
    assert_eq!(layer.band, Some(band));
    assert_eq!(layer.reasons, vec!["the decisive reason".to_owned()]);
}

#[test]
fn landing_sets() {
    assert_eq!(HARD_TRIGGERS.len(), 8);
    assert_eq!(AUTHORITY_TRIGGERS.len(), 3);
    for trigger in AUTHORITY_TRIGGERS {
        assert!(HARD_TRIGGERS.contains(&trigger), "{trigger}");
    }
    assert_eq!(NOUN, "landing document");
    assert_eq!(RULES.kind, ArtefactKind::Landing);
    assert_eq!(RULES.noun, NOUN);
    assert_eq!(RULES.hard, HARD_TRIGGERS);
    assert_eq!(RULES.authority, AUTHORITY_TRIGGERS);

    assert_unusable(
        &judge(&landing(0, "blocked", &["outside-scope"], false)),
        "the landing document's hard_triggers lists an unknown hard trigger identifier",
    );
    let layer = judge(&landing(0, "blocked", &["outside-footprint"], false));
    assert_usable(&layer, 0, Band::Blocked);
    assert_eq!(layer.hard_triggers, vec!["outside-footprint".to_owned()]);
}

#[test]
fn steer_verdicts_read_whenever_the_frontmatter_does() {
    let entry = "steer_verdicts: [{steer: \"https://x/1\", result: not_followed, evidence: No.}]\n";
    let with = |text: &str| text.replacen("---\n# Landing", &format!("{entry}---\n# Landing"), 1);
    let usable = with(&landing(96, "safe", &[], false));
    let unusable = with(&landing(96, "blocked", &[], false));
    assert_eq!(judge(&unusable).status, LayerStatus::Unusable);
    for text in [usable.as_str(), unusable.as_str()] {
        let verdicts = steer_verdicts(text.as_bytes());
        assert_eq!(verdicts.len(), 1);
        assert_eq!(verdicts[0].steer, "https://x/1");
        assert_eq!(verdicts[0].result, SteerResult::NotFollowed);
    }
    let unread = usable.replace("not_followed", "unfollowed");
    let assessment = usable.replace("artefact: landing", "artefact: assessment");
    for text in [
        unread.as_str(),
        assessment.as_str(),
        landing(96, "safe", &[], false).as_str(),
        "no frontmatter",
    ] {
        assert_eq!(steer_verdicts(text.as_bytes()), []);
    }
    assert_eq!(steer_verdicts(&[0xff]), []);
}

#[test]
fn unusable_documents() {
    let valid = envelope(95, "safe", &[], false);
    let not_usable = "the landing document's frontmatter is not usable";
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (
            format!("# Landing: x\n\n```json\n{valid}\n```\n").into_bytes(),
            not_usable,
        ),
        (
            document(
                "complete",
                Some(&valid.replace("\"safe\"", "\"likely_safe\"")),
                "",
            )
            .into_bytes(),
            not_usable,
        ),
        (
            document("complete", Some(&valid.replace("95", "\"95\"")), "").into_bytes(),
            not_usable,
        ),
        (
            document("complete", None, "The judgement.").into_bytes(),
            not_usable,
        ),
        (
            document("complete", Some(&valid.replace("}", ", \"extra\": 1}")), "").into_bytes(),
            not_usable,
        ),
        (
            document("failed", None, "The judgement.").into_bytes(),
            "the landing document has no envelope",
        ),
        (
            landing(95, "safe", &[], false)
                .replace("artefact: landing", "artefact: assessment")
                .into_bytes(),
            "the landing document's artefact is not landing",
        ),
        (
            document("complete", Some(&valid), "")
                .replace("# Landing: x\n", "Landing\n")
                .into_bytes(),
            "the landing document does not start with a '# ' title",
        ),
        (
            (landing(95, "safe", &[], false) + "Risk: low\n").into_bytes(),
            "the landing document has a line starting with 'Risk:'",
        ),
        (
            {
                let mut bytes = landing(95, "safe", &[], false).into_bytes();
                bytes.extend([0xff, 0xfe]);
                bytes
            },
            "the landing document is not UTF-8",
        ),
        (
            document("complete", Some(&valid.replace("95", "101")), "").into_bytes(),
            "the landing document's confidence is not an integer from 0 to 100",
        ),
        (
            document(
                "complete",
                Some(&valid.replace("the decisive reason", " ")),
                "The judgement.",
            )
            .into_bytes(),
            "the landing document's envelope gives no reason",
        ),
        (
            landing(
                0,
                "blocked",
                &["outside-footprint", "outside-footprint"],
                false,
            )
            .into_bytes(),
            "the landing document's hard_triggers repeats a trigger",
        ),
        (
            document(
                "complete",
                Some(&envelope(90, "likely-safe", &[], true).replace(
                    &format!("[{DOUBT}]"),
                    &format!("[{}]", [DOUBT; 11].join(", ")),
                )),
                "The judgement.",
            )
            .into_bytes(),
            "the landing document has more than 10 doubts",
        ),
        (
            document(
                "complete",
                Some(&envelope(90, "likely-safe", &[], true).replace("read it", "")),
                "The judgement.",
            )
            .into_bytes(),
            "a doubt has an empty statement, consequence or resolution",
        ),
    ];
    for (bytes, problem) in cases {
        let layer = judgement(&bytes);
        assert_eq!(layer.status, LayerStatus::Unusable, "{problem}");
        assert_eq!(layer.problems, vec![problem.to_owned()]);
        assert_eq!(layer.confidence, None, "{problem}");
        assert_eq!(layer.band, None, "{problem}");
        assert!(layer.hard_triggers.is_empty(), "{problem}");
        assert!(layer.doubts.is_empty(), "{problem}");
        assert!(layer.reasons.is_empty(), "{problem}");
    }
}

#[test]
fn absent_lists_read_as_empty() {
    let layer = judge(&document(
        "complete",
        Some(r#"{"confidence": 95, "band": "safe", "reason": "the decisive reason"}"#),
        "The judgement.",
    ));
    assert_usable(&layer, 95, Band::Safe);
    assert!(layer.hard_triggers.is_empty());
    assert!(layer.doubts.is_empty());
}

#[test]
fn band_boundaries() {
    let layer = judge(&landing(0, "blocked", &["criterion-not-met"], false));
    assert_usable(&layer, 0, Band::Blocked);
    assert_eq!(layer.hard_triggers, vec!["criterion-not-met".to_owned()]);

    let usable = [
        (1, "uncertain", Band::Uncertain, false),
        (49, "uncertain", Band::Uncertain, false),
        (50, "needs-review", Band::NeedsReview, false),
        (79, "needs-review", Band::NeedsReview, false),
        (80, "likely-safe", Band::LikelySafe, true),
        (94, "likely-safe", Band::LikelySafe, true),
        (95, "safe", Band::Safe, false),
        (100, "safe", Band::Safe, false),
    ];
    for (confidence, name, band, doubt) in usable {
        let layer = judge(&landing(confidence, name, &[], doubt));
        assert_usable(&layer, confidence, band);
        assert!(layer.hard_triggers.is_empty());
        let doubts = if doubt {
            vec![Doubt {
                statement: "the stub is right".to_owned(),
                consequence: "a wrong merge".to_owned(),
                resolution: "read it".to_owned(),
            }]
        } else {
            Vec::new()
        };
        assert_eq!(layer.doubts, doubts, "{confidence} {name}");
    }

    assert_unusable(
        &judge(&landing(50, "uncertain", &[], false)),
        "the landing document's confidence is outside its band's range",
    );
    assert_unusable(
        &judge(&landing(80, "likely-safe", &[], false)),
        "the landing document's band is likely-safe without a doubt",
    );
    assert_unusable(
        &judge(&landing(95, "safe", &[], true)),
        "the landing document's band is safe with a doubt",
    );
}

#[test]
fn blocked_exactly_with_an_unusable_trigger() {
    let layer = judge(&landing(100, "safe", &["credentials"], false));
    assert_usable(&layer, 100, Band::Safe);
    assert_eq!(layer.hard_triggers, vec!["credentials".to_owned()]);

    let layer = judge(&landing(0, "blocked", &["outside-footprint"], false));
    assert_usable(&layer, 0, Band::Blocked);

    let problem = "the landing document's band must be blocked exactly when hard_triggers lists \
                   an unusable trigger";
    assert_unusable(
        &judge(&landing(0, "blocked", &["not-revertible"], false)),
        problem,
    );
    assert_unusable(
        &judge(&landing(90, "likely-safe", &["process-not-passed"], true)),
        problem,
    );
}

#[test]
fn judged_decision_cases() {
    let clean = Some(Verdict::Clean);
    let at_95 = judge(&landing(95, "safe", &[], false));
    let at_94 = judge(&landing(94, "likely-safe", &[], true));
    let at_100 = judge(&landing(100, "safe", &[], false));

    assert_eq!(judged_decision(clean, &at_95, 95), Decision::Auto);
    assert_eq!(judged_decision(clean, &at_100, 90), Decision::Auto);

    let unusable = judge("not a landing document");
    assert_eq!(unusable.status, LayerStatus::Unusable);
    let authority = judge(&landing(100, "safe", &["weakens-safeguard"], false));
    let blocked = judge(&landing(0, "blocked", &["inconsistent-inputs"], false));
    assert_eq!(blocked.status, LayerStatus::Usable);

    let human = [
        ("absent floor", None, &at_100, 90),
        ("floor hit", Some(Verdict::Hit), &at_100, 90),
        ("unusable layer", clean, &unusable, 90),
        ("authority trigger", clean, &authority, 90),
        ("unusable trigger", clean, &blocked, 90),
        ("below the threshold", clean, &at_94, 95),
        ("min 89", clean, &at_100, 89),
        ("min 101", clean, &at_100, 101),
    ];
    for (case, floor, layer, min_confidence) in human {
        assert_eq!(
            judged_decision(floor, layer, min_confidence),
            Decision::Human,
            "{case}"
        );
    }
}

/// The identifier of a `- \`id\`: …` item, after `indent`.
fn item<'s>(line: &'s str, indent: &str) -> Option<&'s str> {
    let rest = line.strip_prefix(indent)?.strip_prefix("- `")?;
    let (id, after) = rest.split_once('`')?;
    after.starts_with(':').then_some(id)
}

/// Band 1's unusable trigger identifiers and the authority trigger identifiers in the "## Bands"
/// section of the landing stage `stage`, in order.
fn stage_triggers(stage: &str) -> (Vec<String>, Vec<String>) {
    let section: Vec<&str> = stage
        .lines()
        .skip_while(|line| *line != "## Bands")
        .take_while(|line| *line != "## Output")
        .collect();
    let unusable = section
        .iter()
        .skip_while(|line| !line.starts_with("1. `blocked`"))
        .skip(1)
        .take_while(|line| !line.starts_with("2. "))
        .filter_map(|line| item(line, "   "))
        .map(str::to_owned)
        .collect();
    let starts: Vec<usize> = (0..section.len())
        .filter(|&i| section[i] == "The authority triggers:")
        .collect();
    assert_eq!(starts.len(), 1, "one 'The authority triggers:' line");
    let authority = section[starts[0] + 1..]
        .iter()
        .skip_while(|line| line.is_empty())
        .map_while(|line| item(line, ""))
        .map(str::to_owned)
        .collect();
    (unusable, authority)
}

fn agrees(stage: &str) -> bool {
    let (unusable, authority) = stage_triggers(stage);
    let expected: Vec<&str> = HARD_TRIGGERS
        .iter()
        .copied()
        .filter(|t| !AUTHORITY_TRIGGERS.contains(t))
        .collect();
    unusable == expected && authority == AUTHORITY_TRIGGERS
}

#[test]
fn triggers_agree_with_the_landing_stage() {
    let (unusable, authority) = stage_triggers(STAGE);
    let expected: Vec<&str> = HARD_TRIGGERS
        .iter()
        .copied()
        .filter(|t| !AUTHORITY_TRIGGERS.contains(t))
        .collect();
    assert_eq!(unusable, expected);
    assert_eq!(authority, AUTHORITY_TRIGGERS);
    assert!(agrees(STAGE));

    let renamed_unusable = STAGE.replacen("   - `outside-footprint`:", "   - `outside-paths`:", 1);
    assert_ne!(renamed_unusable, STAGE);
    assert!(!agrees(&renamed_unusable));
    let renamed_authority = STAGE.replacen("- `credentials`:", "- `secrets`:", 1);
    assert_ne!(renamed_authority, STAGE);
    assert!(!agrees(&renamed_authority));
}
