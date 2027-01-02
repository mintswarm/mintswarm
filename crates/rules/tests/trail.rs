//! `mintswarm_rules::trail`: each record form of the GitHub trail read as its reading, on texts
//! taken from the real forms (the approval-record and package fixtures, the rendered shape of the
//! pull request package and the shadow records, and the records on #412 and #540), the helpers,
//! the factory branch rule, and the facts the trail builds, with the live writers' ids and the
//! write rule that makes a second run build nothing.

#![cfg(test)]

use mintswarm_domain::facts::catalogue::{
    ActorKind, Band, DecisionKind, DecisionVerdict, DecisionWhere, Harness, InterventionKind,
    InvokeAgent, Judge, LinkKind, LinkOp, Model, Pr, PrAuthor, ProvenanceKind, ProvenanceSource,
    Run, RunOutcome, Stage, StageResult, SteerKind, SteerVia, Tokens, Trigger,
};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanConcerns, SpanFact, kinds};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{Comment, IssueType, Login, PullDetail, Review};
use mintswarm_domain::trail::{LinkEvent, LinkEventKind, LinkedIssue};
use mintswarm_domain::vcs::BranchName;
use mintswarm_rules::branch::factory_issue;
use mintswarm_rules::command::PackageKind;
use mintswarm_rules::decision_facts::{self, ACTOR_UNKNOWN, DecisionInput, provenance};
use mintswarm_rules::trail::forms::{
    Decider, Reading, RecordDecision, Score, ShadowScore, classify, regression_lines,
    reverted_commits, reverted_pull,
};
use mintswarm_rules::trail::{
    Built, Context, IssueTrail, PullTrail, Seen, THRESHOLD_FROM_CONFIG, issue_facts, pull_facts,
    reverted,
};

const PLAN_PACKAGE: &str = include_str!("fixtures/packages/plan.md");
const DECOMPOSITION_PACKAGE: &str = include_str!("fixtures/packages/decomposition.md");
const BARE_PACKAGE: &str = include_str!("fixtures/approval-record/package.md");
const RECORD: &str = include_str!("fixtures/approval-record/record.md");
const JUDGED_PLAN: &str = include_str!("fixtures/approval-record/judged-plan.md");

const BEE: &str = "widgets-bee[bot]";
const KEEPER: &str = "widgets-keeper[bot]";
const MAINTAINER: &str = "zmij";
const ISSUE: &str = "https://github.com/acme/widgets/issues/7";
const PULL: &str = "https://github.com/acme/widgets/pull/70";
const SECOND: u64 = 1_000_000_000;

/// The pull request package as `.mintswarm/pipelines/templates/packages/pr.md` renders it, with
/// `confidence` the Confidence paragraph.
fn pr_package(leading: &str, confidence: &str) -> String {
    format!(
        "{leading}## Approval package: pull request\n\n**Please approve this PR or request \
         changes.**\n\n{confidence}\n\n**What the change does**\n\n- One thing.\n\n\
         [Read the review](https://github.com/acme/widgets/issues/7/artifacts/5)\n"
    )
}

const PR_SCORE: &str = "**Confidence: Needs review, 64 of 100.** The tests cover it.\n\n\
                        **Hard triggers:** protected_paths\n\n- **Doubt 1:** One doubt.";

/// A plan approval's shadow record as `render::comment` renders its rows.
const PLAN_SHADOW: &str = "### Shadow record: plan approval\n\nMode `shadow`: this plan goes to \
                           the maintainer.\n\n- **Plan:** `plan.md`, sha256 `ab`; footprint: 3 \
                           files\n- **Confidence:** `Likely safe · 84` (min_confidence 80), \
                           `Every criterion has a test.`\n- **Hard triggers:** none\n\
                           - **Maintainer decision:** pending\n";

/// A landing's shadow record, with a trigger the maintainer must see.
const LANDING_SHADOW: &str = "### Shadow record: landing\n\n- **Floor:** clean, 9 of 9 rules\n\
                              - **Confidence:** `Needs review · 64` · requires the maintainer: \
                              `protected_paths` (min_confidence 80), `A protected path.`\n\
                              - **Hard triggers:** `not-revertible`, `weakens-safeguard`\n";

/// #412's decision record of its design approval.
const DESIGN_DECISION: &str = "<!-- mintswarm: steer -->\n## Maintainer decision, 2026-11-26\n\n\
                               Design draft 1 **approved** by zmij on the tracker \
                               (https://github.com/acme/widgets/issues/7#issuecomment-349), with \
                               assumptions Q1–Q6 confirmed. Decomposition follows.";

/// #540's Q&A record.
const QA: &str = "<!-- mintswarm: steer -->\n**Q&A record**\n\n**Question**\n\n> Which \
                  steer-marked comments become interventions?\n\n**Answer**\n\n> Classify by \
                  record form (recommended).\n";

/// #412's session answer.
const SESSION: &str = "<!-- mintswarm: steer -->\nMaintainer answer recorded from the session on \
                       2026-11-26, to analysis q1: **log records.**";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn comment(id: u64, author: &str, body: &str, at: &str) -> Comment {
    Comment {
        id,
        author: login(author),
        author_is_bot: author.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: at.to_owned(),
        updated_at: at.to_owned(),
        url: format!("{ISSUE}#issuecomment-{id}"),
    }
}

fn pull_comment(id: u64, author: &str, body: &str, at: &str) -> Comment {
    Comment {
        url: format!("{PULL}#issuecomment-{id}"),
        ..comment(id, author, body, at)
    }
}

fn trusted() -> Vec<Login> {
    vec![login(MAINTAINER)]
}

fn bots() -> Vec<Login> {
    vec![login(BEE), login(KEEPER)]
}

fn read(author: &str, body: &str) -> Reading {
    classify(
        &comment(1, author, body, "2026-12-08T10:00:00Z"),
        &trusted(),
        &bots(),
    )
}

fn score(band: Band, value: u32, threshold: Option<u32>, triggers: &[&str]) -> Score {
    Score {
        band,
        value,
        threshold,
        hard_triggers: triggers.iter().map(|t| (*t).to_owned()).collect(),
    }
}

#[test]
fn an_approval_package_is_its_kind_with_its_score() {
    assert_eq!(
        read(BEE, PLAN_PACKAGE),
        Reading::Package {
            kind: PackageKind::Plan,
            url: format!("{ISSUE}#issuecomment-1"),
            score: Some(score(Band::LikelySafe, 84, None, &["not-revertible"])),
        }
    );
    assert!(matches!(
        read(BEE, DECOMPOSITION_PACKAGE),
        Reading::Package { kind: PackageKind::Decomposition, score: Some(score), .. }
            if score == self::score(Band::LikelySafe, 84, None, &["weakens-safeguard"])
    ));
    assert!(matches!(
        read(BEE, BARE_PACKAGE),
        Reading::Package {
            kind: PackageKind::Plan,
            score: None,
            ..
        }
    ));
}

#[test]
fn a_pull_request_package_is_a_landing_package_whatever_markers_lead_it() {
    let scored = Some(score(Band::NeedsReview, 64, None, &["protected_paths"]));
    let url = format!("{ISSUE}#issuecomment-1");
    for leading in [
        "",
        "<!-- mintswarm: steer -->\n",
        "<!-- mintswarm: steer -->\n<!-- mintswarm: pr approval package -->\n\n",
    ] {
        assert_eq!(
            read(BEE, &pr_package(leading, PR_SCORE)),
            Reading::LandingPackage {
                url: url.clone(),
                score: scored.clone(),
            },
            "{leading:?}"
        );
    }
    for unscored in [
        "**Confidence:** no landing assessment ran.",
        "**Confidence:** none, as the landing assessment is not usable.",
    ] {
        assert_eq!(
            read(BEE, &pr_package("<!-- mintswarm: steer -->\n", unscored)),
            Reading::LandingPackage {
                url: url.clone(),
                score: None,
            }
        );
    }
    // The heading after a line of prose is a quote of it, not a package: a steer.
    assert_eq!(
        read(
            BEE,
            &pr_package("<!-- mintswarm: steer -->\nThe package read:\n", PR_SCORE)
        ),
        Reading::Steer {
            via: SteerVia::Marker
        }
    );
}

#[test]
fn a_shadow_record_is_its_judges_score_with_its_own_threshold() {
    assert_eq!(
        read(BEE, PLAN_SHADOW),
        Reading::Score(ShadowScore {
            judge: Judge::Plan,
            score: score(Band::LikelySafe, 84, Some(80), &[]),
        })
    );
    assert_eq!(
        read(BEE, LANDING_SHADOW),
        Reading::Score(ShadowScore {
            judge: Judge::Landing,
            score: score(
                Band::NeedsReview,
                64,
                Some(80),
                &["not-revertible", "weakens-safeguard"]
            ),
        })
    );
    let unusable = "### Shadow record: landing\n\n- **Confidence:** unusable (min_confidence 80)\n";
    assert_eq!(read(BEE, unusable), Reading::Skip);
}

#[test]
fn an_approval_record_answers_its_command_or_is_its_own_decision() {
    assert_eq!(read(BEE, RECORD), Reading::AnswersCommand(71));
    let by_hand = RECORD.replace("<!-- mintswarm: answer 71 -->\n", "");
    assert_eq!(
        read(BEE, &by_hand),
        Reading::Decision(RecordDecision {
            kind: DecisionKind::PlanApproval,
            verdict: DecisionVerdict::Approved,
            place: DecisionWhere::Github,
            at: "2026-12-08T10:00:00Z".to_owned(),
            by: Some(Decider {
                kind: ActorKind::Human,
                login: "maintainer".to_owned(),
            }),
            answers: None,
        })
    );
    assert_eq!(
        read(BEE, JUDGED_PLAN),
        Reading::Decision(RecordDecision {
            kind: DecisionKind::PlanApproval,
            verdict: DecisionVerdict::Approved,
            place: DecisionWhere::Github,
            at: "2026-12-08T11:00:00Z".to_owned(),
            by: Some(Decider {
                kind: ActorKind::Delegated,
                login: "mintswarm-dev-keeper[bot]".to_owned(),
            }),
            answers: None,
        })
    );
    let broken = by_hand.replace("\"policy\":null", "\"policy\":7");
    assert_eq!(read(BEE, &broken), Reading::Skip);
}

#[test]
fn a_steer_approval_is_skipped() {
    let body = "<!-- mintswarm: steer approval -->\nApproved by the maintainer in GitHub (review).";
    assert_eq!(read(BEE, body), Reading::Skip);
}

#[test]
fn a_maintainer_decision_names_its_kind_verdict_actor_and_the_command_it_answers() {
    assert_eq!(
        read(BEE, DESIGN_DECISION),
        Reading::Decision(RecordDecision {
            kind: DecisionKind::DesignApproval,
            verdict: DecisionVerdict::Approved,
            place: DecisionWhere::Github,
            at: "2026-12-08T10:00:00Z".to_owned(),
            by: Some(Decider {
                kind: ActorKind::Human,
                login: MAINTAINER.to_owned(),
            }),
            answers: Some(349),
        })
    );
    let unsigned = "<!-- mintswarm: steer -->\n## Maintainer decision, 2026-11-20\n\nThe \
                    decomposition is **rejected**: split it again.";
    assert_eq!(
        read(BEE, unsigned),
        Reading::Decision(RecordDecision {
            kind: DecisionKind::DecompositionApproval,
            verdict: DecisionVerdict::Rejected,
            place: DecisionWhere::Github,
            at: "2026-12-08T10:00:00Z".to_owned(),
            by: None,
            answers: None,
        })
    );
}

#[test]
fn a_qa_record_and_a_session_answer_are_question_rounds_by_an_unknown_actor() {
    for body in [QA, SESSION] {
        assert_eq!(
            read(BEE, body),
            Reading::Decision(RecordDecision {
                kind: DecisionKind::QuestionRound,
                verdict: DecisionVerdict::Answered,
                place: DecisionWhere::Session,
                at: "2026-12-08T10:00:00Z".to_owned(),
                by: None,
                answers: None,
            })
        );
    }
}

#[test]
fn a_trusted_authors_command_is_a_command_and_help_is_skipped() {
    for (body, verdict) in [
        ("approve", DecisionVerdict::Approved),
        (
            "changes\n\nRename the flag.",
            DecisionVerdict::ChangesRequested,
        ),
        ("Reject", DecisionVerdict::Rejected),
    ] {
        assert_eq!(read(MAINTAINER, body), Reading::Command { verdict });
    }
    assert_eq!(read(MAINTAINER, "help"), Reading::Skip);
    // A quoted approve is no command: the comment is a steer.
    assert_eq!(
        read(MAINTAINER, "> approve\n\nNot yet."),
        Reading::Steer {
            via: SteerVia::Account
        }
    );
    // Nobody else's approve counts.
    assert_eq!(read("stranger", "approve"), Reading::Neither);
}

#[test]
fn another_record_is_skipped_and_the_rest_are_steers_or_neither() {
    let direct = "<!-- mintswarm: steer -->\n<!-- mintswarm: direct request -->\nPlan: one step.";
    assert_eq!(read(BEE, direct), Reading::Skip);
    assert_eq!(
        read(BEE, "<!-- mintswarm: steer -->\nAlso rename the flag."),
        Reading::Steer {
            via: SteerVia::Marker
        }
    );
    assert_eq!(
        read(MAINTAINER, "Please rename the flag."),
        Reading::Steer {
            via: SteerVia::Account
        }
    );
    assert_eq!(
        read(BEE, "<!-- mintswarm: note -->\nA note."),
        Reading::Neither
    );
    // A marker inside a line does not count.
    assert_eq!(
        read(BEE, "See <!-- mintswarm: steer --> here."),
        Reading::Neither
    );
    // A bot that is not one of mintswarm's is nobody.
    assert_eq!(
        read(
            "other[bot]",
            "<!-- mintswarm: steer -->\nAlso rename the flag."
        ),
        Reading::Neither
    );
}

#[test]
fn regression_lines_start_a_line_in_any_case() {
    let text = "Regression of #12\n  regression OF #13: the flag\nA Regression of #14\n\
                Regression of #0\nregression of 15";
    assert_eq!(regression_lines(text), [12, 13]);
}

#[test]
fn revert_commits_and_revert_pulls_name_what_they_revert() {
    let sha = "e43e381d99a47856ad891fa360725f2028c6501f";
    let message = format!("Revert \"feat: x\"\n\nThis reverts commit {sha}.\n");
    assert_eq!(reverted_commits(&message), [sha]);
    assert!(reverted_commits("This reverts commit abc.").is_empty());
    assert!(reverted_commits(&format!("It said This reverts commit {sha}")).is_empty());
    assert_eq!(
        reverted_pull(
            "Revert \"feat: x (#2754)\"",
            "Reverts acme/widgets#2754",
            "acme/widgets"
        ),
        Some(2754)
    );
    assert_eq!(
        reverted_pull("feat: x", "Reverts acme/widgets#2754", "acme/widgets"),
        None
    );
    assert_eq!(
        reverted_pull("Revert \"x\"", "Reverts other/repo#2754", "acme/widgets"),
        None
    );
}

#[test]
fn factory_branches_name_their_issue_and_no_other_branch_does() {
    let issue = |name: &str| factory_issue(&BranchName(name.to_owned()));
    assert_eq!(issue("mintswarm/12-thing"), Some(IssueNumber(12)));
    assert_eq!(
        issue("mintswarm/2724-memory-rules"),
        Some(IssueNumber(2724))
    );
    for none in [
        "mintswarm/12",
        "mintswarm/12-",
        "mintswarm/-thing",
        "mintswarm/x1-thing",
        "feat/12-thing",
        "mintswarm-glossary/deadline-job",
    ] {
        assert_eq!(issue(none), None, "{none}");
    }
}

// The facts.

fn item() -> Item {
    Item::new(
        "github.com/acme/widgets#7".parse().unwrap(),
        IssueType::Implementation,
        vec!["runner".to_owned()],
    )
}

fn context<'a>(trusted: &'a [Login], bots: &'a [Login], keeper: &'a Login) -> Context<'a> {
    Context {
        trusted,
        bots,
        keeper: Some(keeper),
        plan_threshold: Some(75),
        landing_threshold: Some(80),
    }
}

/// A stage run of `stage` ending at `end`.
fn run(stage: Stage, id: &str, end: &str) -> Fact {
    let end = mintswarm_rules::trail::nanos(end).unwrap();
    Fact::StageRun(SpanFact {
        item: item(),
        start: end - 60 * SECOND,
        end,
        concerns: SpanConcerns {
            local: vec![id.to_owned()],
            parent: None,
        },
        links: Vec::new(),
        attributes: kinds::StageRun {
            provenance: provenance(ProvenanceSource::Session, Vec::new()),
            run: Run {
                stage,
                harness: Harness::Claude,
                effort: None,
                round: 1,
                id: id.to_owned(),
                trigger: Trigger::Pipeline,
            },
            model: Model {
                provider: "anthropic".to_owned(),
                request_model: "claude-opus-5-5".to_owned(),
            },
            tokens: Tokens::default(),
            result: StageResult::default(),
            operation: InvokeAgent::InvokeAgent,
            agent: "msw-x".to_owned(),
            queued_at: None,
            outcome: RunOutcome::Unknown,
        },
    })
}

fn issue_trail<'a>(
    item: &'a Item,
    comments: &'a [Comment],
    links: &'a [LinkEvent],
) -> IssueTrail<'a> {
    IssueTrail {
        item,
        body: "The thing.\n\nRegression of #3\n",
        created_at: "2026-12-01T09:00:00Z",
        comments,
        links,
    }
}

fn of_kind(built: &Built, pick: impl Fn(&Fact) -> bool) -> Vec<&Fact> {
    built.facts.iter().filter(|fact| pick(fact)).collect()
}

fn taken(fact: &Fact) -> &LogFact<kinds::DecisionTaken> {
    match fact {
        Fact::DecisionTaken(log) => log,
        other => panic!("not a decision: {other:?}"),
    }
}

#[test]
fn a_command_decision_has_the_plane_decisions_id() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let comments = [
        comment(10, BEE, PLAN_PACKAGE, "2026-12-08T09:00:00Z"),
        comment(11, MAINTAINER, "approve", "2026-12-08T10:00:00Z"),
    ];
    let built = issue_facts(
        &context(&trusted, &bots, &keeper),
        &issue_trail(&item, &comments, &[]),
        &[],
    );
    let decisions = of_kind(&built, |f| matches!(f, Fact::DecisionTaken(_)));
    assert_eq!(decisions.len(), 1);
    let package = format!("{ISSUE}#issuecomment-10");
    let plane = decision_facts::decision(
        &[],
        &DecisionInput {
            kind: DecisionKind::PlanApproval,
            stages: &[Stage::Plan],
            url: Some(format!("{ISSUE}#issuecomment-11")),
            place: DecisionWhere::Github,
            request_url: Some(&package),
            time: mintswarm_rules::trail::nanos("2026-12-08T10:00:00Z").unwrap(),
            actor_kind: ActorKind::Human,
            actor: MAINTAINER.to_owned(),
            verdict: DecisionVerdict::Approved,
            source: ProvenanceSource::Plane,
            item: Some(&item),
        },
    )
    .unwrap();
    assert_eq!(decisions[0].fact_id(), plane[0].fact_id());
    let log = taken(decisions[0]);
    assert_eq!(
        log.attributes.provenance.kind,
        ProvenanceKind::Reconstructed
    );
    assert_eq!(log.attributes.provenance.source, ProvenanceSource::Github);
    assert_eq!(log.attributes.actor.id.as_deref(), Some(MAINTAINER));
    // The package's score has no judge run, so it is skipped with its reason.
    assert_eq!(built.skipped.len(), 1, "{:?}", built.skipped);
    assert!(
        of_kind(&built, |f| matches!(f, Fact::Intervention(_))).is_empty(),
        "a package, a command and its record are no interventions"
    );
}

#[test]
fn a_command_with_no_package_before_it_is_skipped_with_a_reason() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let comments = [comment(11, MAINTAINER, "approve", "2026-12-08T10:00:00Z")];
    let built = issue_facts(
        &context(&trusted, &bots, &keeper),
        &issue_trail(&item, &comments, &[]),
        &[],
    );
    assert!(of_kind(&built, |f| matches!(f, Fact::DecisionTaken(_))).is_empty());
    assert_eq!(built.skipped[0].0, format!("{ISSUE}#issuecomment-11"));
}

#[test]
fn records_steers_and_qa_records_give_decisions_and_interventions_by_their_form() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let design_command = comment(349, MAINTAINER, "approve", "2026-12-08T09:30:00Z");
    let comments = [
        comment(
            300,
            BEE,
            &format!("{}\n{}", PackageKind::Design.marker(), "Design sha256: ab"),
            "2026-12-08T09:00:00Z",
        ),
        design_command,
        comment(350, BEE, DESIGN_DECISION, "2026-12-08T09:31:00Z"),
        comment(351, BEE, RECORD, "2026-12-08T09:32:00Z"),
        comment(352, BEE, QA, "2026-12-08T09:40:00Z"),
        comment(
            353,
            BEE,
            "<!-- mintswarm: steer -->\nAlso rename the flag.",
            "2026-12-08T09:50:00Z",
        ),
        comment(
            354,
            MAINTAINER,
            "Please keep the old name too.",
            "2026-12-08T09:55:00Z",
        ),
        comment(
            355,
            BEE,
            "<!-- mintswarm: steer approval -->\nApproved.",
            "2026-12-08T09:56:00Z",
        ),
    ];
    let built = issue_facts(
        &context(&trusted, &bots, &keeper),
        &issue_trail(&item, &comments, &[]),
        &[],
    );
    let decisions: Vec<&LogFact<kinds::DecisionTaken>> =
        of_kind(&built, |f| matches!(f, Fact::DecisionTaken(_)))
            .into_iter()
            .map(taken)
            .collect();
    // The design command's decision, and the Q&A record's; the maintainer decision answers the
    // command and the approval record answers a command, so neither adds one.
    let kinds: Vec<DecisionKind> = decisions
        .iter()
        .map(|d| d.attributes.decision.kind)
        .collect();
    assert_eq!(
        kinds,
        [DecisionKind::DesignApproval, DecisionKind::QuestionRound]
    );
    let round = decisions[1];
    assert_eq!(round.attributes.actor.kind, ActorKind::Human);
    assert_eq!(round.attributes.actor.id, None);
    assert_eq!(round.attributes.decision.place, DecisionWhere::Session);
    assert!(
        round
            .attributes
            .provenance
            .gaps
            .as_ref()
            .unwrap()
            .contains(&ACTOR_UNKNOWN.to_owned())
    );
    let steers: Vec<&Fact> = of_kind(&built, |f| matches!(f, Fact::Intervention(_)));
    assert_eq!(steers.len(), 2);
    let Fact::Intervention(relayed) = steers[0] else {
        unreachable!()
    };
    assert_eq!(relayed.attributes.kind, InterventionKind::Steer);
    assert_eq!(relayed.attributes.steer_kind, Some(SteerKind::IssueComment));
    assert_eq!(relayed.attributes.steer_via, Some(SteerVia::Marker));
    assert_eq!(relayed.attributes.actor.id, None);
    assert_eq!(relayed.concerns, None);
    let Fact::Intervention(own) = steers[1] else {
        unreachable!()
    };
    assert_eq!(own.attributes.steer_via, Some(SteerVia::Account));
    assert_eq!(own.attributes.actor.id.as_deref(), Some(MAINTAINER));
    assert_eq!(
        own.attributes.url.as_deref(),
        Some(format!("{ISSUE}#issuecomment-354").as_str())
    );
}

#[test]
fn a_maintainer_decision_that_links_no_command_is_its_own_decision() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let comments = [comment(350, BEE, DESIGN_DECISION, "2026-12-08T09:31:00Z")];
    let built = issue_facts(
        &context(&trusted, &bots, &keeper),
        &issue_trail(&item, &comments, &[]),
        &[],
    );
    let decisions = of_kind(&built, |f| matches!(f, Fact::DecisionTaken(_)));
    assert_eq!(decisions.len(), 1);
    let log = taken(decisions[0]);
    assert_eq!(log.attributes.decision.kind, DecisionKind::DesignApproval);
    assert_eq!(log.attributes.actor.id.as_deref(), Some(MAINTAINER));
}

#[test]
fn scores_go_on_the_judge_run_that_ended_before_them() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let facts = [
        run(Stage::Assess, "assess-1", "2026-12-08T08:00:00Z"),
        run(Stage::Assess, "assess-2", "2026-12-08T08:30:00Z"),
        run(Stage::Assess, "assess-3", "2026-12-08T11:00:00Z"),
    ];
    let comments = [
        comment(10, BEE, PLAN_SHADOW, "2026-12-08T09:00:00Z"),
        comment(11, BEE, PLAN_PACKAGE, "2026-12-08T09:01:00Z"),
        comment(12, BEE, DECOMPOSITION_PACKAGE, "2026-12-08T09:02:00Z"),
    ];
    let built = issue_facts(
        &context(&trusted, &bots, &keeper),
        &issue_trail(&item, &comments, &[]),
        &facts,
    );
    let scores: Vec<&Fact> = of_kind(&built, |f| matches!(f, Fact::ConfidenceScored(_)));
    // The shadow record and the plan package score the same run: one fact id.
    assert_eq!(scores.len(), 2);
    assert_eq!(scores[0].fact_id(), scores[1].fact_id());
    let Fact::ConfidenceScored(shadow) = scores[0] else {
        unreachable!()
    };
    assert_eq!(shadow.concerns.as_ref().unwrap().local, ["assess-2"]);
    assert_eq!(
        (shadow.attributes.value, shadow.attributes.threshold),
        (0.84, 0.8)
    );
    assert_eq!(shadow.attributes.provenance.gaps, None);
    let Fact::ConfidenceScored(package) = scores[1] else {
        unreachable!()
    };
    assert_eq!(package.attributes.threshold, 0.75);
    assert_eq!(
        package.attributes.provenance.gaps,
        Some(vec![THRESHOLD_FROM_CONFIG.to_owned()])
    );
    assert_eq!(
        built.skipped,
        [(
            format!("{ISSUE}#issuecomment-12"),
            "the decomposition approval has no min_confidence in the config".to_owned()
        )]
    );
}

#[test]
fn link_events_give_link_changed_on_the_side_holding_the_link() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let other = |number| LinkedIssue {
        repository: "acme/widgets".to_owned(),
        number: IssueNumber(number),
    };
    let links = [
        LinkEvent {
            kind: LinkEventKind::SubIssueAdded,
            other: other(8),
            at: "2026-12-08T00:36:54Z".to_owned(),
            actor: None,
        },
        LinkEvent {
            kind: LinkEventKind::SubIssueRemoved,
            other: other(8),
            at: "2026-12-08T00:37:41Z".to_owned(),
            actor: None,
        },
        LinkEvent {
            kind: LinkEventKind::BlockedByAdded,
            other: other(9),
            at: "2026-12-08T00:38:00Z".to_owned(),
            actor: None,
        },
    ];
    let built = issue_facts(
        &context(&trusted, &bots, &keeper),
        &issue_trail(&item, &[], &links),
        &[],
    );
    let changed: Vec<(LinkKind, u64, LinkOp)> = built
        .facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::LinkChanged(log) => Some((
                log.attributes.linked.kind,
                log.attributes.target.number(),
                log.attributes.op,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        changed,
        [
            (LinkKind::SubIssue, 8, LinkOp::Added),
            (LinkKind::SubIssue, 8, LinkOp::Removed),
            (LinkKind::BlockedBy, 9, LinkOp::Added),
        ]
    );
}

#[test]
fn a_regression_line_links_the_issue_it_names() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let comments = [
        comment(20, MAINTAINER, "Regression of #5", "2026-12-08T10:00:00Z"),
        comment(21, "stranger", "Regression of #6", "2026-12-08T10:00:00Z"),
    ];
    let built = issue_facts(
        &context(&trusted, &bots, &keeper),
        &issue_trail(&item, &comments, &[]),
        &[],
    );
    let regressed: Vec<u64> = built
        .facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::RegressionLinked(log) => Some(log.attributes.of.number()),
            _ => None,
        })
        .collect();
    assert_eq!(regressed, [3, 5]);
}

fn pull(branch: &str, merged_at: Option<&str>) -> PullDetail {
    PullDetail {
        number: PrNumber(70),
        url: PULL.to_owned(),
        title: "feat: x".to_owned(),
        state: "closed".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName(branch.to_owned()),
        head: RevId("a".repeat(40)),
        head_repo: Some("acme/widgets".to_owned()),
        labels: Vec::new(),
        mergeable: None,
        mergeable_state: None,
        merged: merged_at.is_some(),
        merge_commit: None,
        changed_files: 1,
        author: Some(login(BEE)),
        body: "Closes #7".to_owned(),
        created_at: "2026-12-08T08:00:00Z".to_owned(),
        merged_at: merged_at.map(str::to_owned),
        merged_by: None,
        updated_at: None,
        closed_at: None,
    }
}

fn review(id: u64, author: &str, state: &str, at: &str) -> Review {
    Review {
        id,
        author: login(author),
        state: state.to_owned(),
        submitted_at: Some(at.to_owned()),
        commit: None,
        url: format!("{PULL}#pullrequestreview-{id}"),
        author_is_bot: author.ends_with("[bot]"),
        body: String::new(),
    }
}

#[test]
fn a_merged_factory_pull_gives_opened_merged_and_one_landing_decision() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let detail = pull("mintswarm/7-thing", Some("2026-12-08T12:00:00Z"));
    let reviews = [
        review(1, MAINTAINER, "APPROVED", "2026-12-08T10:00:00Z"),
        review(2, MAINTAINER, "COMMENTED", "2026-12-08T10:30:00Z"),
        review(3, KEEPER, "APPROVED", "2026-12-08T11:00:00Z"),
        review(4, KEEPER, "COMMENTED", "2026-12-08T11:01:00Z"),
        review(5, MAINTAINER, "CHANGES_REQUESTED", "2026-12-08T09:00:00Z"),
    ];
    let facts = [run(Stage::Landing, "landing-1", "2026-12-08T09:30:00Z")];
    let comments = [pull_comment(
        40,
        BEE,
        &pr_package("<!-- mintswarm: steer -->\n", PR_SCORE),
        "2026-12-08T09:45:00Z",
    )];
    let built = pull_facts(
        &context(&trusted, &bots, &keeper),
        &PullTrail {
            item: &item,
            pull: &detail,
            reviews: &reviews,
            comments: &comments,
        },
        &facts,
    );
    let merged = Fact::PrMerged(LogFact {
        item: item.clone(),
        time: mintswarm_rules::trail::nanos("2026-12-08T12:00:00Z").unwrap(),
        concerns: None,
        attributes: kinds::PrMerged {
            provenance: provenance(ProvenanceSource::Plane, Vec::new()),
            pr: Pr {
                number: 70,
                authored_by: PrAuthor::Factory,
            },
        },
    });
    let backfilled = of_kind(&built, |f| matches!(f, Fact::PrMerged(_)));
    assert_eq!(backfilled.len(), 1);
    assert_eq!(backfilled[0].fact_id(), merged.fact_id());
    assert_eq!(of_kind(&built, |f| matches!(f, Fact::PrOpened(_))).len(), 1);
    let decisions = of_kind(&built, |f| matches!(f, Fact::DecisionTaken(_)));
    assert_eq!(decisions.len(), 1, "one landing decision");
    let landing = taken(decisions[0]);
    assert_eq!(
        landing.attributes.decision.url.as_deref(),
        Some(format!("{PULL}#pullrequestreview-3").as_str())
    );
    assert_eq!(
        landing.attributes.decision.kind,
        DecisionKind::LandingApproval
    );
    assert_eq!(landing.attributes.actor.kind, ActorKind::Delegated);
    assert_eq!(landing.attributes.actor.id.as_deref(), Some(KEEPER));
    // It follows the package's landing score, which went on the landing run.
    let scores = of_kind(&built, |f| matches!(f, Fact::ConfidenceScored(_)));
    assert_eq!(scores.len(), 1);
    assert_eq!(landing.attributes.confidence_fact, scores[0].fact_id());
    let Fact::ConfidenceScored(score) = scores[0] else {
        unreachable!()
    };
    assert_eq!(score.attributes.judge, Judge::Landing);
    assert_eq!(score.attributes.threshold, 0.8);
    assert_eq!(
        score.attributes.provenance.gaps,
        Some(vec![THRESHOLD_FROM_CONFIG.to_owned()])
    );
    // The person's two reviews that comment or ask for changes; the keeper's is no person's, and
    // the package is no steer.
    let reviews: Vec<&Fact> = of_kind(&built, |f| matches!(f, Fact::Intervention(_)));
    assert_eq!(reviews.len(), 2);
    assert!(reviews.iter().all(|fact| matches!(
        fact,
        Fact::Intervention(log) if log.attributes.kind == InterventionKind::HumanReview
            && log.attributes.actor.id.as_deref() == Some(MAINTAINER)
    )));
}

#[test]
fn a_persons_approval_is_human_and_an_unmerged_pull_has_no_landing_decision() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let reviews = [review(1, MAINTAINER, "APPROVED", "2026-12-08T10:00:00Z")];
    let trail = |detail| {
        pull_facts(
            &context(&trusted, &bots, &keeper),
            &PullTrail {
                item: &item,
                pull: detail,
                reviews: &reviews,
                comments: &[],
            },
            &[],
        )
    };
    let merged = pull("mintswarm/7-thing", Some("2026-12-08T12:00:00Z"));
    let built = trail(&merged);
    let decisions = of_kind(&built, |f| matches!(f, Fact::DecisionTaken(_)));
    assert_eq!(taken(decisions[0]).attributes.actor.kind, ActorKind::Human);
    let open = pull("mintswarm/7-thing", None);
    let built = trail(&open);
    assert!(of_kind(&built, |f| matches!(f, Fact::DecisionTaken(_))).is_empty());
    assert!(of_kind(&built, |f| matches!(f, Fact::PrMerged(_))).is_empty());
    assert_eq!(of_kind(&built, |f| matches!(f, Fact::PrOpened(_))).len(), 1);
    let other = pull("feat/7-thing", Some("2026-12-08T12:00:00Z"));
    assert_eq!(trail(&other), Built::default());
}

#[test]
fn a_revert_is_keyed_on_its_reverting_pull() {
    let item = item();
    let one = reverted(&item, 70, 80, 5 * SECOND);
    let other = reverted(&item, 70, 80, 9 * SECOND);
    assert_eq!(one.fact_id(), other.fact_id());
    assert_ne!(one.fact_id(), reverted(&item, 70, 81, 5 * SECOND).fact_id());
    let Fact::PrReverted(log) = one else {
        unreachable!()
    };
    assert_eq!(
        (log.attributes.pr.number, log.attributes.revert_pr),
        (70, 80)
    );
}

#[test]
fn a_second_run_fed_the_first_runs_output_builds_nothing() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let links = [
        LinkEvent {
            kind: LinkEventKind::SubIssueAdded,
            other: LinkedIssue {
                repository: "acme/widgets".to_owned(),
                number: IssueNumber(8),
            },
            at: "2026-12-08T00:36:54Z".to_owned(),
            actor: None,
        },
        LinkEvent {
            kind: LinkEventKind::SubIssueRemoved,
            other: LinkedIssue {
                repository: "acme/widgets".to_owned(),
                number: IssueNumber(8),
            },
            at: "2026-12-08T00:37:41Z".to_owned(),
            actor: None,
        },
    ];
    let comments = [
        comment(10, BEE, PLAN_PACKAGE, "2026-12-08T09:00:00Z"),
        comment(11, MAINTAINER, "approve", "2026-12-08T10:00:00Z"),
        comment(12, MAINTAINER, "Also this.", "2026-12-08T10:05:00Z"),
    ];
    let journal = [run(Stage::Assess, "assess-1", "2026-12-08T08:00:00Z")];
    let context = context(&trusted, &bots, &keeper);
    let first = issue_facts(&context, &issue_trail(&item, &comments, &links), &journal);
    let mut seen = Seen::new(&journal);
    let written = seen.admit_all(first.facts.clone());
    assert_eq!(written, first.facts);
    let mut after: Vec<Fact> = journal.to_vec();
    after.extend(written);
    let second = issue_facts(&context, &issue_trail(&item, &comments, &links), &after);
    assert!(Seen::new(&after).admit_all(second.facts).is_empty());
}

#[test]
fn a_live_link_at_another_time_and_a_live_decision_of_the_url_are_not_written_again() {
    let (trusted, bots, keeper) = (trusted(), bots(), login(KEEPER));
    let item = item();
    let comments = [
        comment(10, BEE, BARE_PACKAGE, "2026-12-08T09:00:00Z"),
        comment(11, MAINTAINER, "approve", "2026-12-08T10:00:00Z"),
    ];
    let links = [LinkEvent {
        kind: LinkEventKind::SubIssueAdded,
        other: LinkedIssue {
            repository: "acme/widgets".to_owned(),
            number: IssueNumber(8),
        },
        at: "2026-12-08T00:36:54Z".to_owned(),
        actor: None,
    }];
    let context = context(&trusted, &bots, &keeper);
    let built = issue_facts(&context, &issue_trail(&item, &comments, &links), &[]);
    // The live copies: the link at the tool's clock, and the decision on another run.
    let live: Vec<Fact> = built
        .facts
        .iter()
        .map(|fact| match fact {
            Fact::LinkChanged(log) => {
                let mut log = log.clone();
                log.time += 3_600 * SECOND;
                log.attributes.provenance = provenance(ProvenanceSource::Tool, Vec::new());
                Fact::LinkChanged(log)
            }
            Fact::DecisionTaken(log) => {
                let mut log = log.clone();
                log.concerns = Some(decision_facts::placeholder(Stage::Review));
                Fact::DecisionTaken(log)
            }
            other => other.clone(),
        })
        .collect();
    assert_ne!(live[1].fact_id(), built.facts[1].fact_id());
    let kept = Seen::new(&live).admit_all(built.facts);
    assert!(
        kept.iter()
            .all(|fact| !matches!(fact, Fact::LinkChanged(_) | Fact::DecisionTaken(_))),
        "{kept:?}"
    );
}
