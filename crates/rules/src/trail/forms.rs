//! The record forms of the GitHub trail: what one comment is, read by its form, as the maintainer's
//! answer on #540 sets it out. Packages, shadow records and approval records are scores or
//! decisions, Q&A records and session answers are question-round decisions, and only the other
//! steer-marked bot comments and trusted authors' comments are steers.
//!
//! [`classify`] tries the forms in this order, the first that matches winning. A bot comment counts
//! only when its author is one of the bots given, and a person's only when the author is trusted;
//! logins are compared ASCII case-insensitively, as GitHub treats them. Lines are split at LF, CRLF
//! becoming LF, and trimmed; a marker inside a line never counts.
//!
//! 1. **Approval package**: a bot comment whose first line is a [`PackageKind::marker`], with its
//!    `**Confidence: <band>, N of 100.**` score and `**Hard triggers:**` line when it has them.
//! 2. **Pull request approval package**: a bot comment whose first non-blank line after any
//!    leading `<!-- mintswarm: ... -->` marker lines is [`PR_PACKAGE_HEADING`], with its score as
//!    a plan package's; one that says no landing assessment ran, or that it is not usable, has
//!    none.
//! 3. **Shadow record**: a bot comment with a [`SHADOW_PLAN`] or [`SHADOW_LANDING`] heading line,
//!    scored from its `- **Confidence:** \`<band> · N\`… (min_confidence M)` and
//!    `- **Hard triggers:**` rows; one without a usable score is [`Reading::Skip`].
//! 4. **Approval record**: a bot comment [`record::read`] reads as a decision marker. One that
//!    answers a command comment is [`Reading::AnswersCommand`]; any other is a decision at its
//!    stable line's `at`, by its `by` as a `human` actor or, with a `policy`, as a `delegated`
//!    one, as the judged skills record it. A record posted before records carried the stable line
//!    is read by [`record::decided_by`]; one whose line does not read is [`Reading::Skip`].
//! 5. **Steer approval**: a bot comment with a [`STEER_APPROVAL`] line, [`Reading::Skip`]: the
//!    approving review gives that decision.
//! 6. **Maintainer decision**: a steer-marked bot comment with a heading line holding
//!    `Maintainer decision`: a decision of the kind its text names first (`design`, `plan` or
//!    `decomposition`) and the verdict its first bold `**approved**`, `**rejected**` or
//!    `**changes**` names, at the comment's time, by the login that `by` names after the verdict,
//!    else unknown, with the command comment of the issue it links as the one it answers.
//! 7. **Q&A record or session answer**: a steer-marked bot comment whose first non-blank line
//!    after its marker lines, without leading `#` and `*`, opens with [`QA_RECORD`] or
//!    [`SESSION_ANSWER`]: a `question_round` decision, verdict `answered`, decided in the
//!    `session`, at the comment's time, by an unknown actor.
//! 8. **Command**: a trusted author's comment that [`command::read`] reads as a full `approve`,
//!    `changes` or `reject`; a `help` is [`Reading::Skip`].
//! 9. **Other record**: a steer-marked bot comment with any other `<!-- mintswarm: ... -->` line,
//!    such as a direct-request record: [`Reading::Skip`].
//! 10. **Steer**: any other steer-marked bot comment, via `marker`, and any other trusted author's
//!     comment, via `account`.
//! 11. **Neither**: a note, and any other comment.
//!
//! The helpers read the trail's other forms: [`regression_lines`] the `Regression of #N` lines,
//! [`reverted_commits`] a revert commit's `This reverts commit <sha>` lines and
//! [`reverted_pull`] a revert pull request's `Reverts <repo>#M` line.

use mintswarm_domain::facts::catalogue::{
    ActorKind, Band, DecisionKind, DecisionVerdict, DecisionWhere, Judge, SteerVia,
};
use mintswarm_domain::tracker::{Comment, Login};

use crate::command::{self, Command, PackageKind};
use crate::plan_decision::envelope::BANDS;
use crate::render::decision::{self as record, Decided, Marker, Ruling};

/// The line that makes a bot comment a steer.
pub const STEER_MARKER: &str = "<!-- mintswarm: steer -->";

/// The line of a steer approval on a pull request.
pub const STEER_APPROVAL: &str = "<!-- mintswarm: steer approval -->";

/// The heading `.mintswarm/pipelines/templates/packages/pr.md` renders.
pub const PR_PACKAGE_HEADING: &str = "## Approval package: pull request";

/// The heading of a plan approval's shadow record.
pub const SHADOW_PLAN: &str = "### Shadow record: plan approval";

/// The heading of a landing's shadow record.
pub const SHADOW_LANDING: &str = "### Shadow record: landing";

/// What a Q&A record opens with.
pub const QA_RECORD: &str = "Q&A record";

/// What a session answer opens with.
pub const SESSION_ANSWER: &str = "Maintainer answer recorded from the session";

/// What a maintainer decision's heading holds.
const MAINTAINER_DECISION: &str = "Maintainer decision";

/// What opens a marker line.
const MARKER_OPEN: &str = "<!-- mintswarm: ";

/// What closes a marker line.
const MARKER_CLOSE: &str = " -->";

/// A judge's score as a record shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Score {
    /// The band.
    pub band: Band,
    /// The confidence, out of 100.
    pub value: u32,
    /// The threshold the record shows, out of 100; `None` for a package, which shows none.
    pub threshold: Option<u32>,
    /// The hard triggers, in the record's order.
    pub hard_triggers: Vec<String>,
}

/// A shadow record's score and its judge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowScore {
    /// `plan` for a plan approval, `landing` for a landing.
    pub judge: Judge,
    /// The score, with the record's own threshold.
    pub score: Score,
}

/// Who decided, as a record shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decider {
    /// `human` for a person, `delegated` for the keeper under a policy.
    pub kind: ActorKind,
    /// Their login.
    pub login: String,
}

/// A decision a record gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordDecision {
    /// The decision's kind.
    pub kind: DecisionKind,
    /// The verdict.
    pub verdict: DecisionVerdict,
    /// Where it was decided.
    pub place: DecisionWhere,
    /// When, as the record gives it: RFC 3339.
    pub at: String,
    /// Who decided; `None` when the record does not show it.
    pub by: Option<Decider>,
    /// The comment of the issue the record says it answers, by id: when that comment is a
    /// command, the command gives the decision and the record adds nothing.
    pub answers: Option<u64>,
}

/// What one comment is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    /// An approval package: the request that later commands answer, with its score.
    Package {
        /// What it asks to approve.
        kind: PackageKind,
        /// The comment's URL, the request URL of the decisions that answer it.
        url: String,
        /// Its score; `None` when it shows none.
        score: Option<Score>,
    },
    /// A pull request's approval package: a landing score, and no request any command answers.
    LandingPackage {
        /// The comment's URL.
        url: String,
        /// Its score; `None` when no landing assessment ran or it is not usable.
        score: Option<Score>,
    },
    /// A shadow record's score.
    Score(ShadowScore),
    /// A record of the decision the command comment with this id gives.
    AnswersCommand(u64),
    /// A decision the record itself gives.
    Decision(RecordDecision),
    /// An `approve`, `changes` or `reject` command.
    Command {
        /// `approved`, `changes_requested` or `rejected`.
        verdict: DecisionVerdict,
    },
    /// A steer, and why it counts as one.
    Steer {
        /// `marker` for a relayed steer, `account` for a trusted author's own comment.
        via: SteerVia,
    },
    /// A record that gives nothing here.
    Skip,
    /// No record and no steer.
    Neither,
}

/// Whether `login` is one of `logins`, ignoring ASCII case.
pub fn is_one_of(login: &Login, logins: &[Login]) -> bool {
    logins
        .iter()
        .any(|known| known.0.eq_ignore_ascii_case(&login.0))
}

/// The lines of `body`, CRLF as LF, each trimmed.
fn lines(body: &str) -> Vec<String> {
    body.replace("\r\n", "\n")
        .split('\n')
        .map(|line| line.trim().to_owned())
        .collect()
}

/// Whether a trimmed `line` is a marker line.
fn is_marker(line: &str) -> bool {
    line.starts_with(MARKER_OPEN) && line.ends_with(MARKER_CLOSE)
}

/// The first non-blank line after the leading marker lines and blank lines.
fn first_after_markers(lines: &[String]) -> Option<&str> {
    lines
        .iter()
        .map(String::as_str)
        .find(|line| !line.is_empty() && !is_marker(line))
}

/// What `comment` is, with the `trusted` authors and the `bots`, as the module doc describes.
pub fn classify(comment: &Comment, trusted: &[Login], bots: &[Login]) -> Reading {
    let lines = lines(&comment.body);
    if is_one_of(&comment.author, bots)
        && let Some(reading) = bot_form(comment, &lines)
    {
        return reading;
    }
    if is_one_of(&comment.author, trusted) {
        return match command::read(&comment.body) {
            Some(command::Reading::Command { command, .. }) => match command {
                Command::Approve => Reading::Command {
                    verdict: DecisionVerdict::Approved,
                },
                Command::Changes => Reading::Command {
                    verdict: DecisionVerdict::ChangesRequested,
                },
                Command::Reject => Reading::Command {
                    verdict: DecisionVerdict::Rejected,
                },
                Command::Help => Reading::Skip,
            },
            _ => Reading::Steer {
                via: SteerVia::Account,
            },
        };
    }
    Reading::Neither
}

/// The form of a bot comment, forms 1 to 7, 9 and the marker steer; `None` for none of them.
fn bot_form(comment: &Comment, lines: &[String]) -> Option<Reading> {
    let first = lines.first().map(String::as_str).unwrap_or_default();
    if let Some(kind) = PackageKind::ALL
        .into_iter()
        .find(|kind| kind.marker() == first)
    {
        return Some(Reading::Package {
            kind,
            url: comment.url.clone(),
            score: package_score(lines),
        });
    }
    if first_after_markers(lines) == Some(PR_PACKAGE_HEADING) {
        return Some(Reading::LandingPackage {
            url: comment.url.clone(),
            score: package_score(lines),
        });
    }
    for (heading, judge) in [(SHADOW_PLAN, Judge::Plan), (SHADOW_LANDING, Judge::Landing)] {
        if lines.iter().any(|line| line == heading) {
            return Some(match shadow_score(lines) {
                Some(score) => Reading::Score(ShadowScore { judge, score }),
                None => Reading::Skip,
            });
        }
    }
    if let Some(Marker::Decision {
        kind,
        ruling,
        answer,
    }) = record::read(&comment.body)
    {
        return Some(approval_record(&comment.body, kind, ruling, answer));
    }
    if lines.iter().any(|line| line == STEER_APPROVAL) {
        return Some(Reading::Skip);
    }
    if !lines.iter().any(|line| line == STEER_MARKER) {
        return None;
    }
    if let Some(decided) = maintainer_decision(comment, lines) {
        return Some(Reading::Decision(decided));
    }
    if let Some(opening) = first_after_markers(lines) {
        let opening = opening.trim_start_matches(['#', '*', ' ']);
        if opening.starts_with(QA_RECORD) || opening.starts_with(SESSION_ANSWER) {
            return Some(Reading::Decision(RecordDecision {
                kind: DecisionKind::QuestionRound,
                verdict: DecisionVerdict::Answered,
                place: DecisionWhere::Session,
                at: comment.created_at.clone(),
                by: None,
                answers: None,
            }));
        }
    }
    if lines
        .iter()
        .any(|line| is_marker(line) && line != STEER_MARKER)
    {
        return Some(Reading::Skip);
    }
    Some(Reading::Steer {
        via: SteerVia::Marker,
    })
}

/// The decision kind of a package kind.
pub fn decision_kind(kind: PackageKind) -> DecisionKind {
    match kind {
        PackageKind::Plan => DecisionKind::PlanApproval,
        PackageKind::Design => DecisionKind::DesignApproval,
        PackageKind::Decomposition => DecisionKind::DecompositionApproval,
    }
}

/// The verdict of a ruling.
fn verdict_of(ruling: Ruling) -> DecisionVerdict {
    match ruling {
        Ruling::Approved => DecisionVerdict::Approved,
        Ruling::ChangesRequested => DecisionVerdict::ChangesRequested,
        Ruling::Rejected => DecisionVerdict::Rejected,
    }
}

/// An approval record's reading, form 4.
fn approval_record(body: &str, kind: PackageKind, ruling: Ruling, answer: Option<u64>) -> Reading {
    if let Some(id) = answer {
        return Reading::AnswersCommand(id);
    }
    let by = match record::decision_line(body) {
        Decided::Read(line) => Some((
            Decider {
                kind: if line.policy.is_some() {
                    ActorKind::Delegated
                } else {
                    ActorKind::Human
                },
                login: line.by,
            },
            line.at,
        )),
        Decided::Unusable => None,
        Decided::Absent => record::decided_by(body).map(|(login, at)| {
            (
                Decider {
                    kind: ActorKind::Human,
                    login: login.0,
                },
                at,
            )
        }),
    };
    match by {
        Some((by, at)) => Reading::Decision(RecordDecision {
            kind: decision_kind(kind),
            verdict: verdict_of(ruling),
            place: DecisionWhere::Github,
            at,
            by: Some(by),
            answers: None,
        }),
        None => Reading::Skip,
    }
}

/// A maintainer decision's reading, form 6: `None` when the comment has no heading line holding
/// [`MAINTAINER_DECISION`] or names no kind or verdict.
fn maintainer_decision(comment: &Comment, lines: &[String]) -> Option<RecordDecision> {
    if !lines
        .iter()
        .any(|line| line.starts_with('#') && line.contains(MAINTAINER_DECISION))
    {
        return None;
    }
    let text = lines.join("\n");
    let lower = text.to_ascii_lowercase();
    let verdicts = [
        ("**approved**", DecisionVerdict::Approved),
        ("**rejected**", DecisionVerdict::Rejected),
        ("**changes**", DecisionVerdict::ChangesRequested),
    ];
    let (at, word, verdict) = verdicts
        .iter()
        .filter_map(|(word, verdict)| lower.find(word).map(|at| (at, *word, *verdict)))
        .min_by_key(|(at, _, _)| *at)?;
    let before = &lower[..at];
    let kind = [
        ("design", DecisionKind::DesignApproval),
        ("plan", DecisionKind::PlanApproval),
        ("decomposition", DecisionKind::DecompositionApproval),
    ]
    .into_iter()
    .filter_map(|(name, kind)| word_at(before, name).map(|at| (at, kind)))
    .min_by_key(|(at, _)| *at)?
    .1;
    let after = &text[at + word.len()..];
    let by = after
        .trim_start()
        .strip_prefix("by ")
        .and_then(|rest| {
            rest.split(|c: char| c.is_whitespace() || c == ',')
                .next()
                .map(|login| login.trim_matches('`'))
        })
        .filter(|login| !login.is_empty())
        .map(|login| Decider {
            kind: ActorKind::Human,
            login: login.to_owned(),
        });
    Some(RecordDecision {
        kind,
        verdict,
        place: DecisionWhere::Github,
        at: comment.created_at.clone(),
        by,
        answers: linked_comment(comment, &text),
    })
}

/// Where `word` first stands in `text` as a whole word.
fn word_at(text: &str, word: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    text.match_indices(word)
        .find(|(at, _)| {
            let before = at.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(at + word.len()).copied();
            !before.is_some_and(|b| b.is_ascii_alphanumeric())
                && !after.is_some_and(|b| b.is_ascii_alphanumeric())
        })
        .map(|(at, _)| at)
}

/// The id of the comment of `comment`'s own issue that `text` links first.
fn linked_comment(comment: &Comment, text: &str) -> Option<u64> {
    let issue = comment.url.split_once('#').map(|(issue, _)| issue)?;
    let prefix = format!("{issue}#issuecomment-");
    let (_, rest) = text.split_once(&prefix)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// A band by its display name, such as `Likely safe`.
fn band_named(name: &str) -> Option<Band> {
    BANDS
        .iter()
        .find(|entry| entry.2 == name)
        .map(|entry| entry.1)
}

/// A package's `**Confidence: <band>, N of 100.**` score with its `**Hard triggers:**` line.
fn package_score(lines: &[String]) -> Option<Score> {
    let rest = lines
        .iter()
        .find_map(|line| line.strip_prefix("**Confidence: "))?;
    let (band, rest) = rest.split_once(", ")?;
    let (value, _) = rest.split_once(" of 100.**")?;
    let hard_triggers = lines
        .iter()
        .find_map(|line| line.strip_prefix("**Hard triggers:** "))
        .map(|list| {
            list.split(',')
                .map(|name| name.trim().trim_matches('`').to_owned())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Some(Score {
        band: band_named(band)?,
        value: value.parse().ok()?,
        threshold: None,
        hard_triggers,
    })
}

/// A shadow record's score, from its Confidence and Hard triggers rows.
fn shadow_score(lines: &[String]) -> Option<Score> {
    let rest = lines
        .iter()
        .find_map(|line| line.strip_prefix("- **Confidence:** `"))?;
    let (band_value, rest) = rest.split_once('`')?;
    let (band, value) = band_value.split_once(" · ")?;
    let (_, threshold) = rest.split_once("(min_confidence ")?;
    let threshold: String = threshold.chars().take_while(char::is_ascii_digit).collect();
    let hard_triggers = lines
        .iter()
        .find_map(|line| line.strip_prefix("- **Hard triggers:** "))
        .filter(|list| *list != "none")
        .map(|list| {
            list.split(',')
                .map(|name| name.trim().trim_matches('`').to_owned())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Some(Score {
        band: band_named(band)?,
        value: value.parse().ok()?,
        threshold: Some(threshold.parse().ok()?),
        hard_triggers,
    })
}

/// The issue number of every line of `text` that, trimmed, starts with `regression of #N`, in any
/// case, in line order.
pub fn regression_lines(text: &str) -> Vec<u64> {
    const OPENING: &str = "regression of #";
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let head = line.get(..OPENING.len())?;
            if !head.eq_ignore_ascii_case(OPENING) {
                return None;
            }
            let digits: String = line[OPENING.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse().ok().filter(|n| *n > 0)
        })
        .collect()
}

/// The commit ids of every `This reverts commit <40 hex>` line of a commit `message`, as `git
/// revert` writes it, in line order.
pub fn reverted_commits(message: &str) -> Vec<String> {
    const OPENING: &str = "This reverts commit ";
    message
        .lines()
        .filter_map(|line| {
            let sha = line.trim().strip_prefix(OPENING)?.get(..40)?;
            sha.bytes()
                .all(|b| b.is_ascii_hexdigit())
                .then(|| sha.to_ascii_lowercase())
        })
        .collect()
}

/// The pull request a revert pull request reverts: a `title` opening `Revert "` with a `body`
/// line `Reverts <repo>#M`, as GitHub's revert button writes them; `None` for any other.
pub fn reverted_pull(title: &str, body: &str, repo: &str) -> Option<u64> {
    if !title.starts_with("Revert \"") {
        return None;
    }
    let prefix = format!("Reverts {repo}#");
    body.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(&prefix)?;
        (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            .then(|| rest.parse().ok())
            .flatten()
            .filter(|n| *n > 0)
    })
}
